//! Lifecycle change ingress. The engine supplies actual preimages and
//! invokes the common transaction runner; inventory and toss rules remain
//! in the existing game/feature owners.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;

use arrow_game::change::{
    IndeterminateTicket, MutationCause, PlannedTx, PlannedTxBuilder,
    Precondition, Reject, ResyncHint, ScheduleTicket, StateOp, UnchangedEvidence,
};
use arrow_game::drops::player_toss_velocity;
use arrow_game::item::{InventoryError, InventoryRead};
use arrow_game::types::{ConnGen, DeterministicRng, PlayerId, Vec3d};
use std::sync::Arc;
use arrow_protocol::{offline_player_uuid, ProtocolState};
use arrow_protocol::packets::config::ClientInformation;
use thiserror::Error;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{ConnId, ConnDeliveryCounter, ConnectionIo, DisconnectReason, LoginDecision};
use crate::publish::{OutboundFrame, Recipient, RecipientRead};
use crate::persist::{PersistCommand, PersistEvent, PersistKey};
use crate::features::inventory::{effective_max_stack, ItemWireError};
use crate::flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook};
use crate::official::OfficialData;
use crate::state::player::PlayerRecord;

use super::connections::{
    admit_loaded_offline, remove_admitted, AdmissionError, AdmissionIds,
    AdmittedSession, OfflineLoginRequest,
};
use super::persistence::{FinalSaveError, FinalSaveFlow, PersistenceQueue};
use super::fault::{ActionFault, EngineFault};
use super::EngineState;
use super::packets::ActionSequences;

#[derive(Debug, Error)]
pub(super) enum CursorReturnError {
    #[error("player cursor return has no matching live generation")]
    StaleGeneration,
    #[error(transparent)]
    Inventory(#[from] InventoryError),
    #[error(transparent)]
    Item(#[from] ItemWireError),
    #[error("cursor return plan rejected: {0:?}")]
    Plan(Reject),
    #[error("cursor return inventory plan did not conserve the exact stack")]
    Conservation,
    #[error("cursor return drop pose unavailable")]
    InvalidDropPose,
    #[error("cursor return rejected: {0:?}")]
    Rejected(Reject),
    #[error("cursor return did not apply: {0:?}")]
    Unchanged(UnchangedEvidence),
    #[error("cursor return was scheduled, not committed: {0:?}")]
    Scheduled(ScheduleTicket),
    #[error("cursor return outcome indeterminate; do not retry: {0:?}")]
    Indeterminate(IndeterminateTicket),
    #[error("committed cursor return failed the actual postcondition")]
    Postcondition,
}

/// Report a real cursor return, or an actual absent cursor. A drop flag can
/// only originate from a plan whose sealed transaction actually applied.
pub(super) enum CursorReturn {
    AlreadyEmpty,
    Returned { spawned_drops: bool },
}

struct ReturnPlan {
    plan: PlannedTx,
    spawned_drops: bool,
    rng: DeterministicRng,
}

fn plan_cursor_return(
    official: &OfficialData,
    player: PlayerId,
    generation: ConnGen,
    current: &PlayerRecord,
    world: &crate::state::world::WorldState,
    rng: &DeterministicRng,
) -> Result<Option<ReturnPlan>, CursorReturnError> {
    if current.conn_gen() != generation {
        return Err(CursorReturnError::StaleGeneration);
    }
    let Some(cursor) = current.cursor_item() else {
        return Ok(None);
    };
    let max_stack = effective_max_stack(cursor, official)?;
    let inventory = current.inventory();
    let (changes, remainder) = inventory.plan_give_item(cursor.clone(), max_stack)?;
    let overflow_count = remainder.as_ref().map_or(0, |stack| stack.count);
    let placed_count = cursor
        .count
        .checked_sub(overflow_count)
        .ok_or(CursorReturnError::Conservation)?;
    let observed_placed = changes
        .iter()
        .try_fold(0_u32, |sum, (slot, replacement)| {
            let previous = inventory.slot(*slot).map_or(0, |stack| stack.count);
            let added = replacement.count.checked_sub(previous)?;
            sum.checked_add(u32::from(added))
        })
        .ok_or(CursorReturnError::Conservation)?;
    if observed_placed != u32::from(placed_count) {
        return Err(CursorReturnError::Conservation);
    }
    if let Some(remainder) = &remainder {
        let mut expected = cursor.clone();
        expected.count = overflow_count;
        if remainder != &expected || overflow_count == 0 {
            return Err(CursorReturnError::Conservation);
        }
    }

    let mut builder = PlannedTxBuilder::new(MutationCause::Tick);
    builder.require(Precondition::ConnGenIs { player, expected: generation });
    builder.require(Precondition::InventoryRevIs { player, expected: inventory.revision() });
    builder.require(Precondition::PlayerCursorIs { player, expected: Some(cursor.clone()) });
    builder.resync(ResyncHint::PlayerInventory(player));
    builder
        .push(StateOp::SetPlayerCursor { player, item: None })
        .map_err(CursorReturnError::Plan)?;
    if placed_count > 0 {
        let mut to_inventory = cursor.clone();
        to_inventory.count = placed_count;
        // The actual W1 GivePlayerItem stage rejects any remainder. Supply
        // only the portion the shared pure inventory planner proved fits.
        builder
            .push(StateOp::GivePlayerItem { player, item: to_inventory, max_stack })
            .map_err(CursorReturnError::Plan)?;
    }

    let mut trial_rng = rng.clone();
    if let Some(mut remainder) = remainder {
        let mut position = current.position();
        let chunk = super::delivery::chunk_of(position).map_err(|_| CursorReturnError::InvalidDropPose)?;
        if world.chunk(chunk).is_none() {
            // The cursor must not disappear when a player disconnects after
            // walking beyond the loaded world. Keep the whole atomic return.
            position = Vec3d::new(0.5, 65.0, 0.5);
            let fallback = super::delivery::chunk_of(position).map_err(|_| CursorReturnError::InvalidDropPose)?;
            if world.chunk(fallback).is_none() { return Err(CursorReturnError::InvalidDropPose); }
        }
        while remainder.count > 0 {
            let count = remainder.count.min(max_stack);
            let mut stack = remainder.clone();
            stack.count = count;
            remainder.count -= count;
            // Actual shared player-toss motion and its 40-tick pickup delay.
            // R319: actual loaded feet (or verified courtyard fallback)
            // and ordinary ownerless drops, not an invented owner.
            let velocity = player_toss_velocity(current.rotation(), &mut trial_rng)
                .ok_or(CursorReturnError::InvalidDropPose)?;
            builder
                .push(StateOp::SpawnItemDrop {
                    position,
                    velocity,
                    item: stack,
                    pickup_delay_ticks: 40,
                    pickup_owner: None,
                })
                .map_err(CursorReturnError::Plan)?;
        }
    }
    Ok(Some(ReturnPlan {
        plan: builder.build(),
        spawned_drops: overflow_count > 0,
        rng: trial_rng,
    }))
}

/// Called for disconnect/shutdown only, before the final durable player
/// snapshot. Actual common FlowRunner consumes the mint/receipt; no manual
/// cursor clearing, artificial backend, or fake success evidence.
pub(super) fn return_cursor_before_final_save<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    official: &OfficialData,
    player: PlayerId,
    generation: ConnGen,
    rng: &mut DeterministicRng,
    hooks: &mut H,
) -> Result<CursorReturn, CursorReturnError> {
    let planned = {
        let view = executor.read();
        let current = view.players.get(player).ok_or(CursorReturnError::StaleGeneration)?;
        plan_cursor_return(official, player, generation, current, view.world, rng)?
    };
    let Some(planned) = planned else {
        return Ok(CursorReturn::AlreadyEmpty);
    };
    let ReturnPlan { plan, spawned_drops, rng: trial_rng } = planned;
    match FlowRunner::run(executor, Ok(plan), hooks) {
        FlowOutcome::Applied(_) => {
            *rng = trial_rng;
            let current = executor
                .read()
                .players
                .get(player)
                .ok_or(CursorReturnError::Postcondition)?;
            if current.conn_gen() != generation || current.cursor_item().is_some() {
                return Err(CursorReturnError::Postcondition);
            }
            Ok(CursorReturn::Returned { spawned_drops })
        }
        FlowOutcome::Unchanged(evidence) => Err(CursorReturnError::Unchanged(evidence)),
        FlowOutcome::Scheduled(ticket) => Err(CursorReturnError::Scheduled(ticket)),
        FlowOutcome::Rejected(reject) => Err(CursorReturnError::Rejected(reject)),
        FlowOutcome::Indeterminate(ticket) => Err(CursorReturnError::Indeterminate(ticket)),
    }
}

pub(super) struct PendingLogin {
    request: OfflineLoginRequest,
    respond: oneshot::Sender<LoginDecision>,
}

pub(super) enum LifecyclePhase {
    Negotiating,
    Loading(PendingLogin),
    Admitted(AdmittedSession),
    LoginComplete(AdmittedSession),
    ConfigComplete {
        session: AdmittedSession,
        information: Option<ClientInformation>,
        initial_teleport: Option<i32>,
    },
    Ready(AdmittedSession),
    Closing,
}

impl LifecyclePhase {
    pub(super) fn session(&self) -> Option<&AdmittedSession> {
        match self {
            Self::Admitted(session) | Self::LoginComplete(session) | Self::Ready(session)
            | Self::ConfigComplete { session, .. } => Some(session),
            _ => None,
        }
    }
}

pub(super) struct ConnectionEntry {
    peer: SocketAddr,
    pub(super) delivery: Arc<ConnDeliveryCounter>,
    pub(super) compression: Option<usize>,
    pub(super) phase: LifecyclePhase,
}

/// Sole owner of actual connection endpoints, active identity mapping, and
/// pending disk-load correlation. No gameplay/player fields are duplicated.
/// ConfigComplete is deliberately not Ready: actual initial wire publication
/// must happen before the game ingress can service that connection.
pub(super) struct ConnectionLifecycle {
    pub(super) entries: BTreeMap<ConnId, ConnectionEntry>,
    pub(super) endpoints: BTreeMap<ConnId, ConnectionIo>,
    pub(super) active_by_player: BTreeMap<PlayerId, ConnId>,
    pub(super) pending_frames: BTreeMap<ConnId, VecDeque<OutboundFrame>>,
    pub(super) mining_acks: BTreeMap<ConnId, (Recipient, i32)>,
    pub(super) block_corrections: BTreeMap<(PlayerId, ConnGen, arrow_game::types::BlockPos), arrow_game::types::BlockStateId>,
    pub(super) chunk_views: BTreeMap<(PlayerId, ConnGen), super::delivery::ChunkView>,
    load_by_uuid: BTreeMap<Uuid, ConnId>,
    closing: VecDeque<AdmittedSession>,
    closing_scheduled: BTreeMap<(PlayerId, ConnGen), u64>,
    pub(super) ids: AdmissionIds,
    pub(super) closed_input_packets: u64,
    pub(super) closed_unsent_frames: usize,
    pub(super) abnormal_disconnects: u64,
    pub(super) unloaded_block_hints_discarded: u64,
    pub(super) unloaded_chunk_hints_discarded: u64,
    pub(super) chunk_encode_isolations: u64,
    pub(super) entity_isolations: u64,
}

/// The closing owner supplies the same per-player sequence authority as
/// packet ingress. A final-save transaction never consumes another player's
/// RNG; build a fresh local stream for the actual session.
struct ClosingSaveContext<'a, H> {
    official: &'a OfficialData,
    dispatcher: &'a mut crate::flow::PostCommitDispatcher,
    hooks: &'a mut H,
    action_sequences: &'a mut ActionSequences,
    world_seed: i64,
    tick: u64,
}

impl ConnectionLifecycle {
    pub(super) fn new(ids: AdmissionIds) -> Self {
        Self {
            entries: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            active_by_player: BTreeMap::new(),
            pending_frames: BTreeMap::new(),
            mining_acks: BTreeMap::new(),
            block_corrections: BTreeMap::new(),
            chunk_views: BTreeMap::new(),
            load_by_uuid: BTreeMap::new(),
            closing: VecDeque::new(),
            closing_scheduled: BTreeMap::new(),
            ids,
            closed_input_packets: 0,
            closed_unsent_frames: 0,
            abnormal_disconnects: 0,
            unloaded_block_hints_discarded: 0,
            unloaded_chunk_hints_discarded: 0,
            chunk_encode_isolations: 0,
            entity_isolations: 0,
        }
    }

    pub(super) fn connected(
        &mut self,
        conn: ConnId,
        peer: SocketAddr,
        io: ConnectionIo,
    ) -> Result<(), ActionFault> {
        if self.entries.contains_key(&conn) || self.endpoints.contains_key(&conn) {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        }
        let compression = io.compression_threshold();
        self.entries.insert(conn, ConnectionEntry {
            peer, compression, delivery: io.delivery_counter_handle(), phase: LifecyclePhase::Negotiating,
        });
        self.endpoints.insert(conn, io);
        Ok(())
    }

    /// Queue the real Load with a unique UUID correlation before admission.
    /// A full bounded owner queue explicitly denies the login; no lost load
    /// and no fake default inventory fallback.
    pub(super) fn login_requested(
        &mut self,
        config: &EngineConfig,
        persistence: &mut PersistenceQueue,
        conn: ConnId,
        username: String,
        uuid: Uuid,
        respond: oneshot::Sender<LoginDecision>,
    ) -> Result<(), ActionFault> {
        let duplicate_or_closing = self.active_by_player.values().any(|id| {
            self.entries.get(id).and_then(|other| other.phase.session()).is_some_and(|session| session.uuid == uuid)
        }) || self.closing.iter().any(|session| session.uuid == uuid);
        let Some(entry) = self.entries.get_mut(&conn) else {
            let _ = respond.send(LoginDecision::Deny { reason: "Connection closed".into() });
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        if !matches!(entry.phase, LifecyclePhase::Negotiating) {
            let _ = respond.send(LoginDecision::Deny { reason: "Unexpected login".into() });
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        }
        let allowed = config.offline_login
            && config.bind_addr.ip().is_loopback()
            && entry.peer.ip().is_loopback()
            && offline_player_uuid(&username) == uuid;
        if !allowed || self.load_by_uuid.contains_key(&uuid) || duplicate_or_closing || persistence.has_unsettled_player_save(uuid) {
            entry.phase = LifecyclePhase::Closing;
            let _ = respond.send(LoginDecision::Deny {
                reason: "Offline loopback policy or pending login denied".into(),
            });
            return Err(ActionFault::ConnectionFault { conn, reason: DisconnectReason::LoginDenied });
        }
        let command = PersistCommand::Load(PersistKey::Player(uuid));
        if persistence.enqueue(command).is_err() {
            // This load was not accepted anywhere. Explicit denial is its
            // disposition; no accepted command is discarded.
            entry.phase = LifecyclePhase::Closing;
            let _ = respond.send(LoginDecision::Deny {
                reason: "Player restore queue is busy".into(),
            });
            return Err(ActionFault::ConnectionFault { conn, reason: DisconnectReason::LoginDenied });
        }
        self.load_by_uuid.insert(uuid, conn);
        entry.phase = LifecyclePhase::Loading(PendingLogin {
            request: OfflineLoginRequest { peer: entry.peer, username, uuid },
            respond,
        });
        Ok(())
    }

    /// Route an actual completed player load exactly once. A disconnected
    /// pending login keeps its correlation until that accepted load returns;
    /// an old result can never hydrate a later session for the same UUID.
    pub(super) fn player_load_completed(
        &mut self,
        config: &EngineConfig,
        official: &OfficialData,
        state: &mut EngineState,
        persistence: &mut PersistenceQueue,
        event: &PersistEvent,
    ) -> Result<bool, ActionFault> {
        let (uuid, failed) = match event {
            PersistEvent::Loaded { key: PersistKey::Player(uuid), .. } => (*uuid, false),
            PersistEvent::Failed {
                command: PersistCommand::Load(PersistKey::Player(uuid)), ..
            } => (*uuid, true),
            _ => return Ok(false),
        };
        let Some(conn) = self.load_by_uuid.remove(&uuid) else {
            return Ok(false);
        };
        let Some(entry) = self.entries.get_mut(&conn) else {
            // Actual stale completion from a disconnected pending login.
            return Ok(true);
        };
        if !matches!(entry.phase, LifecyclePhase::Loading(_)) {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        }
        let LifecyclePhase::Loading(pending) =
            std::mem::replace(&mut entry.phase, LifecyclePhase::Closing)
        else {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        if failed || persistence.has_unsettled_player_save(uuid) {
            let _ = pending.respond.send(LoginDecision::Deny { reason: "Player restore failed or newer durable save pending".into() });
            return Err(ActionFault::ConnectionFault { conn, reason: DisconnectReason::LoginDenied });
        }

        match admit_loaded_offline(config, official, state, &mut self.ids, pending.request, event) {
            Ok(session) => {
                if self.active_by_player.contains_key(&session.player) {
                    let _ = pending.respond.send(LoginDecision::Deny { reason: "Duplicate player connection".into() });
                    remove_admitted(state, session.player, session.generation)
                        .map_err(|error| ActionFault::InvariantFault(format!("duplicate admission rollback failed: {error}")))?;
                    return Err(ActionFault::ConnectionFault { conn, reason: DisconnectReason::LoginDenied });
                }
                if pending.respond.send(session.decision()).is_err() {
                    // Peer ended before admission decision was accepted.
                    remove_admitted(state, session.player, session.generation)
                        .map_err(|error| ActionFault::InvariantFault(format!("closed admission rollback failed: {error}")))?;
                    return Ok(true);
                }
                // The actual player owner is installed and the transport
                // accepted its admission response. Fence old accepted final
                // save evidence before any other dirty-player dispatch.
                if let Err(error) = persistence.note_admission(session.player, session.generation) {
                    remove_admitted(state, session.player, session.generation)
                        .map_err(|rollback| ActionFault::InvariantFault(format!("admission save fence rollback failed: {rollback}")))?;
                    return Err(ActionFault::transport(conn, error));
                }
                self.active_by_player.insert(session.player, conn);
                entry.phase = LifecyclePhase::Admitted(session);
            }
            Err(error) => {
                let _ = pending.respond.send(LoginDecision::Deny { reason: "Player admission rejected".into() });
                if matches!(&error, AdmissionError::Rollback { .. }) {
                    return Err(ActionFault::InvariantFault(format!("player admission rollback failed: {error}")));
                }
                tracing::warn!(?conn, %error, "single player admission rejected");
                return Err(ActionFault::ConnectionFault { conn, reason: DisconnectReason::LoginDenied });
            }
        }
        Ok(true)
    }

    pub(super) fn login_complete(
        &mut self,
        state: &EngineState,
        conn: ConnId,
        username: &str,
        uuid: Uuid,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<(), ActionFault> {
        let entry = self.entries.get_mut(&conn).ok_or(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"))?;
        let LifecyclePhase::Admitted(session) = &entry.phase else {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        if session.player != player || session.generation != generation || session.uuid != uuid
            || state.players.get(player).is_none_or(|record| {
                record.conn_gen() != generation || record.uuid() != uuid || record.name() != username
            })
        {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        }
        let LifecyclePhase::Admitted(session) = std::mem::replace(&mut entry.phase, LifecyclePhase::Closing) else {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        entry.phase = LifecyclePhase::LoginComplete(session);
        Ok(())
    }

    pub(super) fn config_complete(
        &mut self,
        conn: ConnId,
        player: PlayerId,
        generation: ConnGen,
        information: Option<ClientInformation>,
    ) -> Result<(), ActionFault> {
        let entry = self.entries.get_mut(&conn).ok_or(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"))?;
        let LifecyclePhase::LoginComplete(session) = &entry.phase else {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        if session.player != player || session.generation != generation {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        }
        let LifecyclePhase::LoginComplete(session) = std::mem::replace(&mut entry.phase, LifecyclePhase::Closing) else {
            return Err(ActionFault::protocol(conn, "unexpected or stale lifecycle connection"));
        };
        entry.phase = LifecyclePhase::ConfigComplete { session, information, initial_teleport: None };
        Ok(())
    }

    /// ConnectionIo leaves the active transport map immediately, but a
    /// genuinely admitted player remains owned until final save acceptance
    /// and exact generation-fenced removal. Pending load correlation remains
    /// until the real stale disk completion arrives.
    pub(super) fn disconnected(&mut self, conn: ConnId) -> usize {
        if let Some(io) = self.endpoints.remove(&conn) {
            self.closed_input_packets = self.closed_input_packets.saturating_add(io.pending_packets() as u64);
        }
        self.mining_acks.remove(&conn);
        let unsent = self.pending_frames.remove(&conn).map_or(0, |pending| pending.len());
        self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(unsent);
        let Some(entry) = self.entries.remove(&conn) else { return unsent };
        let session = match entry.phase {
            LifecyclePhase::Admitted(session) | LifecyclePhase::LoginComplete(session)
            | LifecyclePhase::ConfigComplete { session, .. } | LifecyclePhase::Ready(session) => session,
            _ => return unsent,
        };
        self.active_by_player.remove(&session.player);
        self.chunk_views.remove(&(session.player, session.generation));
        self.block_corrections.retain(|&(id, generation, _), _| id != session.player || generation != session.generation);
        self.closing.push_back(session);
        // Explicit actual closed-connection suffix disposition, not a visual
        // drop or successful publication.
        unsent
    }

    /// Process final snapshots in lifecycle order. In particular R319 runs
    /// the genuine cursor-return transaction before the snapshot. A rejected
    /// transaction or an undrainable persistence backlog retains ownership.
    fn finish_disconnected<H: PreEventHook + PostEventHook>(
        &mut self,
        state: &mut EngineState,
        persistence: &mut PersistenceQueue,
        context: &mut ClosingSaveContext<'_, H>,
    ) -> Result<usize, EngineFault> {
        let mut finished = 0;
        // A blocked/isolated owner cannot starve unrelated disconnected
        // players. Iterate each actual closing session at most once.
        for _ in 0..self.closing.len() {
            let Some(session) = self.closing.pop_front() else { break };
            let mut footprint = arrow_game::types::Footprint::new();
            footprint.record_player(session.player);
            if context.dispatcher.is_footprint_isolated(&footprint) || self.closing_scheduled.contains_key(&(session.player, session.generation)) {
                self.closing.push_back(session);
                continue;
            }
            let action_seed = match context.action_sequences.next_seed(context.world_seed, context.tick, session.player) {
                Ok(seed) => seed,
                Err(fault) => { self.closing.push_front(session); return Err(fault); }
            };
            let mut rng = DeterministicRng::from_seed(action_seed);
            let mut flow = FinalSaveFlow {
                official: context.official, dispatcher: &mut *context.dispatcher,
                rng: &mut rng, hooks: &mut *context.hooks,
            };
            match persistence.queue_final_player_save(state, &session, &mut flow) {
                Ok(true) => {
                    flow.dispatcher.evict_player(session.player);
                    // Accepted final save must never be replayed even if
                    // the actual owner removal invariant has failed.
                    remove_admitted(state, session.player, session.generation)
                        .map_err(|error| EngineFault::InvariantFault(format!("accepted final-save owner removal failed: {error}")))?;
                    finished += 1;
                }
                Ok(false) => self.closing.push_back(session),
                Err(FinalSaveError::CursorReturn(CursorReturnError::Indeterminate(ticket))) => {
                    let fault = ActionFault::indeterminate(ticket.id(), flow.dispatcher);
                    self.closing.push_back(session);
                    match fault {
                        ActionFault::InvariantFault(reason) => return Err(EngineFault::InvariantFault(reason)),
                        other => {
                            self.entity_isolations = self.entity_isolations.saturating_add(1);
                            tracing::warn!(%other, "final save owner isolated; unrelated sessions continue");
                        }
                    }
                }
                Err(FinalSaveError::CursorReturn(CursorReturnError::Scheduled(ticket))) => {
                    tracing::warn!(player=?session.player,ticket=ticket.id(),"final cursor-return is scheduled; do not replay");
                    self.closing_scheduled.insert((session.player,session.generation),ticket.id());
                    self.closing.push_back(session);
                }
                Err(FinalSaveError::CursorReturn(CursorReturnError::Postcondition)) => {
                    self.closing.push_back(session);
                    return Err(EngineFault::InvariantFault("committed cursor-return postcondition failed; no replay".into()));
                }
                Err(error) => {
                    // Preserve exact owner/cursor and never fake a save.
                    // Other closing sessions still advance. A shutdown
                    // with a genuinely undrainable owner reports failure.
                    tracing::warn!(player=?session.player,generation=?session.generation,%error,"single closed player final snapshot deferred");
                    self.closing.push_back(session);
                }
            }
        }
        Ok(finished)
    }

    pub(super) fn closing_nonisolated_count(&self, dispatcher: &crate::flow::PostCommitDispatcher) -> usize {
        self.closing.iter().filter(|session| {
            let mut footprint = arrow_game::types::Footprint::new();
            footprint.record_player(session.player);
            !dispatcher.is_footprint_isolated(&footprint)
        }).count()
    }


    pub(super) fn close_all(&mut self) -> usize {
        let ids = self.entries.keys().copied().collect::<Vec<_>>();
        ids.into_iter().map(|id| self.disconnected(id)).sum()
    }

    /// Actual completed configuration phases, not a fabricated load count
    /// or proof that initial gameplay publication has completed.
    pub(super) fn configured_connections(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| matches!(entry.phase, LifecyclePhase::ConfigComplete { .. } | LifecyclePhase::Ready(_)))
            .count()
    }


}



use crossbeam_channel::TryRecvError;
use crate::net::OverloadAction;
use super::packets::EventFreeHooks;
use super::tick::{CompletionDisposition, drain_lifecycle, drain_persistence_completions};
use super::ArrowEngine;

impl ArrowEngine {
    fn observe_disconnected(&mut self, observations: Vec<(ConnId, DisconnectReason, usize)>) -> usize {
        let mut dropped = 0;
        for (conn, reason, unsent) in observations {
            if let Some(inbox) = self.inbox.remove(conn) { dropped += inbox.len(); }
            let before = self.inputs.len();
            self.inputs.retain(|(id, _)| *id != conn);
            dropped += before - self.inputs.len();
            if matches!(&reason, DisconnectReason::PacketFlood | DisconnectReason::OwnerClosed
                | DisconnectReason::NegotiationTimeout | DisconnectReason::Timeout(_) | DisconnectReason::Transport(_)
                | DisconnectReason::Protocol(_))
            {
                self.connections.abnormal_disconnects = self.connections.abnormal_disconnects.saturating_add(1);
            }
            tracing::debug!(?conn, ?reason, unsent, "actual connection closed");
        }
        dropped
    }

    pub(super) fn capture_lifecycle(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let observed = drain_lifecycle(tick, &self.config, &self.state, &self.net,
            &mut self.connections, &mut self.persistence)?;
        tracing::trace!(events = observed.events, status_responses = observed.status_responses, "lifecycle dispositions");
        let mut dropped = self.observe_disconnected(observed.disconnected);
        let observed = drain_persistence_completions(&self.config, &self.official, &mut self.state,
            &mut self.connections, &mut self.persistence);
        dropped += self.observe_disconnected(observed.disconnected);
        for completion in observed.completions {
            if let PersistEvent::Failed { command, error } = &completion.event {
                tracing::warn!(?command, %error, "actual persistence failure observed");
                // SaveHandled is W4's actual dirty/retry disposition; a
                // failed load is a connection-local denial. Neither is fatal.
                if !matches!(completion.disposition, CompletionDisposition::PlayerLoadHandled | CompletionDisposition::SaveHandled) {
                    tracing::warn!("unrouted failed command; no successful save assumed");
                }
            }
        }
        if let Some(error) = observed.fatal { return Err(error); }
        self.finish_closing()?;
        let delivery = self.connections.send_initial_play(&self.config, &self.official, &self.state,
            &self.initial_chunks, self.inbox.metrics_mut());
        for (conn, error) in delivery.faults {
            self.dispose_action_fault(ActionFault::transport(conn, error))?;
        }
        for report in delivery.reports {
            // W1's delivery owner closes every exact indeterminate initial
            // connection. No local observation is promoted to a tick fault.
            if report.indeterminate_frames != 0 {
                tracing::warn!(frames=report.indeterminate_frames, "initial publication closed affected connection");
            }
        }
        Ok(dropped)
    }

    pub(super) fn finish_closing(&mut self) -> Result<(), EngineFault> {
        let mut hooks = EventFreeHooks::default();
        let mut context = ClosingSaveContext {
            official: &self.official, dispatcher: &mut self.post_commit, hooks: &mut hooks,
            action_sequences: &mut self.action_sequences, world_seed: self.config.world_seed, tick: self.next_tick,
        };
        self.connections.finish_disconnected(&mut self.state, &mut self.persistence, &mut context)?;
        if let Some(reason) = hooks.into_fault() {
            self.dispose_action_fault(ActionFault::plugin("final cursor-return hook", reason))?;
        }
        Ok(())
    }

    pub(super) fn collect_inputs(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let mut dropped = 0;
        // Register actual current socket IDs and drain only when the owner
        // scheduler has room; never pull a packet only to silently discard it.
        let mut faults = Vec::new();
        for (&conn, io) in &self.connections.endpoints {
            if self.inbox.remaining_capacity(conn).is_none() && !self.inbox.register(conn) {
                faults.push(ActionFault::protocol(conn, "inbox registration inconsistent"));
                continue;
            }
            while self.inbox.remaining_capacity(conn).is_some_and(|remaining| remaining != 0) {
                match io.try_recv_packet() {
                    Ok(packet) => {
                        if let Err(error) = self.inbox.enqueue(conn, packet, OverloadAction::DeferToNextTick) {
                            faults.push(ActionFault::protocol(conn, format!("inbox enqueue: {error:?}")));
                            break;
                        }
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
        }
        for fault in faults { self.dispose_action_fault(fault)?; }
        self.inputs.extend(self.inbox.drain_tick(tick));
        // A connection may have an exact pending mining correction. Keep its
        // FIFO in the bounded staging queue; one stalled socket cannot grow
        // without limit or block unrelated connections.
        let mut counts = BTreeMap::<ConnId, usize>::new();
        for (conn, _) in &self.inputs { *counts.entry(*conn).or_default() += 1; }
        for (conn, count) in counts {
            if count > self.config.network.per_conn_inbox {
                tracing::warn!(?conn, count, "disconnecting bounded deferred input overflow");
                let before = self.inputs.len();
                self.inputs.retain(|(id, _)| *id != conn);
                dropped += before - self.inputs.len();
                if let Some(inbox) = self.inbox.remove(conn) { dropped += inbox.len(); }
                let unsent = self.connections.disconnected(conn);
                tracing::debug!(?conn, unsent, "discarded exact closed connection suffix");
                self.inbox.metrics_mut().kicked_flood_count += 1;
            }
        }
        Ok(dropped)
    }

}

impl ConnectionLifecycle {
    pub(super) fn fault_disconnect(&mut self, conn: ConnId, reason: DisconnectReason) -> usize {
        let unsent = self.disconnected(conn);
        tracing::warn!(?conn, ?reason, unsent, "connection-only fault disposed");
        unsent
    }

    /// Actual Play transport identity before or after initial teleport ACK.
    /// ConfigComplete is only suitable for rejection feedback/sequence ACK;
    /// it never grants gameplay readiness.
    pub(super) fn play_recipient(&self, conn: ConnId) -> Option<Recipient> {
        let entry = self.entries.get(&conn)?;
        let session = match &entry.phase {
            LifecyclePhase::ConfigComplete { session, initial_teleport: Some(_), .. } | LifecyclePhase::Ready(session) => session,
            _ => return None,
        };
        if self.active_by_player.get(&session.player) != Some(&conn) || !self.endpoints.contains_key(&conn) { return None; }
        Some(Recipient { player: session.player, conn_gen: session.generation,
            compression_threshold: entry.compression, protocol_state: ProtocolState::Play })
    }
}

impl ConnectionLifecycle {
    pub(super) fn ready_recipient(&self, conn: ConnId) -> Option<Recipient> {
        let entry = self.entries.get(&conn)?;
        let LifecyclePhase::Ready(session) = &entry.phase else { return None; };
        let recipient = self.read_directory().recipient(session.player)?;
        (recipient.conn_gen == session.generation).then_some(recipient)
    }

    pub(super) fn awaiting_initial_play(&self, conn: ConnId) -> bool {
        self.entries.get(&conn).is_some_and(|entry| matches!(entry.phase, LifecyclePhase::ConfigComplete { initial_teleport: None, .. }))
    }

    pub(super) fn has_pending_action_correction(&self, conn: ConnId) -> bool {
        self.mining_acks.contains_key(&conn)
    }
}
