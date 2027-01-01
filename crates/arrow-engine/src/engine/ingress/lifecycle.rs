//! Actual admission, disconnect, final-save and lifecycle dispatch.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;

use arrow_game::types::{ConnGen, DeterministicRng, PlayerId};
use arrow_protocol::offline_player_uuid;
use arrow_protocol::packets::config::ClientInformation;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::flow::{PostEventHook, PreEventHook};
use crate::net::{ConnId, ConnectionIo, DisconnectReason, LoginDecision};
use crate::official::OfficialData;
use crate::persist::{PersistCommand, PersistEvent, PersistKey};

use super::super::connections::{
    AdmissionError, AdmissionIds, OfflineLoginRequest, admit_loaded_offline, remove_admitted,
};
use super::super::fault::{ActionFault, EngineFault};
use super::super::packets::EventFreeHooks;
use super::super::persistence::{FinalSaveError, FinalSaveFlow, PersistenceQueue};
use super::super::tick::{CompletionDisposition, drain_lifecycle, drain_persistence_completions};
use super::super::{ArrowEngine, EngineState};
use super::{
    ClosingSaveContext, ConnectionEntry, ConnectionLifecycle, CursorReturnError, LifecyclePhase,
    PendingLogin,
};

impl ConnectionLifecycle {
    pub(in crate::engine) fn new(ids: AdmissionIds) -> Self {
        Self {
            entries: BTreeMap::new(),
            movement_dispatch: Default::default(),
            initial_eligible: BTreeSet::new(),
            endpoints: BTreeMap::new(),
            active_by_player: BTreeMap::new(),
            pending_frames: BTreeMap::new(),
            mining_acks: BTreeMap::new(),
            inventory_baselines: BTreeMap::new(),
            block_corrections: BTreeMap::new(),
            chunk_views: BTreeMap::new(),
            ready_topology_rev: 0,
            ready_topology_wrapped: false,
            all_chunks_idle_proof: None,
            chunk_batch_feedback_rev: 0,
            chunk_feedback_wrapped: false,
            initial_play_cache: None,
            menus: crate::features::inventory::menu::ContainerMenuTracker::new(),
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

    pub(in crate::engine) fn connected(
        &mut self,
        conn: ConnId,
        peer: SocketAddr,
        io: ConnectionIo,
    ) -> Result<(), ActionFault> {
        if self.entries.contains_key(&conn) || self.endpoints.contains_key(&conn) {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        }
        let compression = io.compression_threshold();
        self.entries.insert(
            conn,
            ConnectionEntry {
                peer,
                compression,
                delivery: io.delivery_counter_handle(),
                phase: LifecyclePhase::Negotiating,
            },
        );
        self.endpoints.insert(conn, io);
        Ok(())
    }

    /// Queue the real Load with a unique UUID correlation before admission.
    /// A full bounded owner queue explicitly denies the login; no lost load
    /// and no fake default inventory fallback.
    pub(in crate::engine) fn login_requested(
        &mut self,
        config: &EngineConfig,
        state: &EngineState,
        persistence: &mut PersistenceQueue,
        conn: ConnId,
        (username, uuid): (String, Uuid),
        respond: oneshot::Sender<LoginDecision>,
    ) -> Result<(), ActionFault> {
        let duplicate_or_closing = state.players.by_uuid(uuid).is_some()
            || self.closing.iter().any(|session| session.uuid == uuid);
        let Some(entry) = self.entries.get_mut(&conn) else {
            let _ = respond.send(LoginDecision::Deny {
                reason: "Connection closed".into(),
            });
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        if !matches!(entry.phase, LifecyclePhase::Negotiating) {
            let _ = respond.send(LoginDecision::Deny {
                reason: "Unexpected login".into(),
            });
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        }
        let allowed = config.offline_login
            && config.bind_addr.ip().is_loopback()
            && entry.peer.ip().is_loopback()
            && offline_player_uuid(&username) == uuid;
        if !allowed
            || self.load_by_uuid.contains_key(&uuid)
            || duplicate_or_closing
            || persistence.has_unsettled_player_save(uuid)
        {
            entry.phase = LifecyclePhase::Closing;
            let _ = respond.send(LoginDecision::Deny {
                reason: "Offline loopback policy or pending login denied".into(),
            });
            return Err(ActionFault::ConnectionFault {
                conn,
                reason: DisconnectReason::LoginDenied,
            });
        }
        let command = PersistCommand::Load(PersistKey::Player(uuid));
        if persistence.enqueue(command).is_err() {
            // This load was not accepted anywhere. Explicit denial is its
            // disposition; no accepted command is discarded.
            entry.phase = LifecyclePhase::Closing;
            let _ = respond.send(LoginDecision::Deny {
                reason: "Player restore queue is busy".into(),
            });
            return Err(ActionFault::ConnectionFault {
                conn,
                reason: DisconnectReason::LoginDenied,
            });
        }
        self.load_by_uuid.insert(uuid, conn);
        entry.phase = LifecyclePhase::Loading(PendingLogin {
            request: OfflineLoginRequest {
                peer: entry.peer,
                username,
                uuid,
            },
            respond,
        });
        Ok(())
    }

    /// Route an actual completed player load exactly once. A disconnected
    /// pending login keeps its correlation until that accepted load returns;
    /// an old result can never hydrate a later session for the same UUID.
    pub(in crate::engine) fn player_load_completed(
        &mut self,
        config: &EngineConfig,
        official: &OfficialData,
        state: &mut EngineState,
        persistence: &mut PersistenceQueue,
        event: &PersistEvent,
    ) -> Result<bool, ActionFault> {
        let (uuid, failed) = match event {
            PersistEvent::Loaded {
                key: PersistKey::Player(uuid),
                ..
            } => (*uuid, false),
            PersistEvent::Failed {
                command: PersistCommand::Load(PersistKey::Player(uuid)),
                ..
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
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        }
        let LifecyclePhase::Loading(pending) =
            std::mem::replace(&mut entry.phase, LifecyclePhase::Closing)
        else {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        if failed || persistence.has_unsettled_player_save(uuid) {
            let _ = pending.respond.send(LoginDecision::Deny {
                reason: "Player restore failed or newer durable save pending".into(),
            });
            return Err(ActionFault::ConnectionFault {
                conn,
                reason: DisconnectReason::LoginDenied,
            });
        }

        match admit_loaded_offline(
            config,
            official,
            state,
            &mut self.ids,
            pending.request,
            event,
        ) {
            Ok(session) => {
                if self.active_by_player.contains_key(&session.player) {
                    let _ = pending.respond.send(LoginDecision::Deny {
                        reason: "Duplicate player connection".into(),
                    });
                    remove_admitted(state, session.player, session.generation).map_err(
                        |error| {
                            ActionFault::InvariantFault(format!(
                                "duplicate admission rollback failed: {error}"
                            ))
                        },
                    )?;
                    return Err(ActionFault::ConnectionFault {
                        conn,
                        reason: DisconnectReason::LoginDenied,
                    });
                }
                if pending.respond.send(session.decision()).is_err() {
                    // Peer ended before admission decision was accepted.
                    remove_admitted(state, session.player, session.generation).map_err(
                        |error| {
                            ActionFault::InvariantFault(format!(
                                "closed admission rollback failed: {error}"
                            ))
                        },
                    )?;
                    return Ok(true);
                }
                // The actual player owner is installed and the transport
                // accepted its admission response. Fence old accepted final
                // save evidence before any other dirty-player dispatch.
                if let Err(error) = persistence.note_admission(session.player, session.generation) {
                    remove_admitted(state, session.player, session.generation).map_err(
                        |rollback| {
                            ActionFault::InvariantFault(format!(
                                "admission save fence rollback failed: {rollback}"
                            ))
                        },
                    )?;
                    return Err(ActionFault::transport(conn, error));
                }
                // A recovered pose differs from the actual durable record.
                // Fence the new generation first, then coalesce a real dirty
                // player save before exposing the admitted session.
                if session.relocated_from_unloaded() {
                    let failure =
                        match persistence.mark_player_dirty(&mut state.players, session.player) {
                            Ok(true) => None,
                            Ok(false) => Some(ActionFault::InvariantFault(
                                "relocated player has no current dirty-save owner".into(),
                            )),
                            Err(error) => Some(ActionFault::transport(conn, error)),
                        };
                    if let Some(fault) = failure {
                        remove_admitted(state, session.player, session.generation).map_err(
                            |rollback| {
                                ActionFault::InvariantFault(format!(
                                    "relocated admission dirty-save rollback failed: {rollback}"
                                ))
                            },
                        )?;
                        return Err(fault);
                    }
                }
                self.active_by_player.insert(session.player, conn);
                entry.phase = LifecyclePhase::Admitted(session);
            }
            Err(error) => {
                let _ = pending.respond.send(LoginDecision::Deny {
                    reason: "Player admission rejected".into(),
                });
                if matches!(&error, AdmissionError::Rollback { .. }) {
                    return Err(ActionFault::InvariantFault(format!(
                        "player admission rollback failed: {error}"
                    )));
                }
                tracing::warn!(?conn, %error, "single player admission rejected");
                return Err(ActionFault::ConnectionFault {
                    conn,
                    reason: DisconnectReason::LoginDenied,
                });
            }
        }
        Ok(true)
    }

    pub(in crate::engine) fn login_complete(
        &mut self,
        state: &EngineState,
        conn: ConnId,
        username: &str,
        uuid: Uuid,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<(), ActionFault> {
        let entry = self.entries.get_mut(&conn).ok_or(ActionFault::protocol(
            conn,
            "unexpected or stale lifecycle connection",
        ))?;
        let LifecyclePhase::Admitted(session) = &entry.phase else {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        if session.player != player
            || session.generation != generation
            || session.uuid != uuid
            || state.players.get(player).is_none_or(|record| {
                record.conn_gen() != generation
                    || record.uuid() != uuid
                    || record.name() != username
            })
        {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        }
        let LifecyclePhase::Admitted(session) =
            std::mem::replace(&mut entry.phase, LifecyclePhase::Closing)
        else {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        entry.phase = LifecyclePhase::LoginComplete(session);
        Ok(())
    }

    pub(in crate::engine) fn config_complete(
        &mut self,
        conn: ConnId,
        player: PlayerId,
        generation: ConnGen,
        information: Option<ClientInformation>,
    ) -> Result<(), ActionFault> {
        let entry = self.entries.get_mut(&conn).ok_or(ActionFault::protocol(
            conn,
            "unexpected or stale lifecycle connection",
        ))?;
        let LifecyclePhase::LoginComplete(session) = &entry.phase else {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        if session.player != player || session.generation != generation {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        }
        let LifecyclePhase::LoginComplete(session) =
            std::mem::replace(&mut entry.phase, LifecyclePhase::Closing)
        else {
            return Err(ActionFault::protocol(
                conn,
                "unexpected or stale lifecycle connection",
            ));
        };
        entry.phase = LifecyclePhase::ConfigComplete {
            session,
            information,
            initial_teleport: None,
        };
        self.initial_eligible.insert(conn);
        Ok(())
    }

    /// ConnectionIo leaves the active transport map immediately, but a
    /// genuinely admitted player remains owned until final save acceptance
    /// and exact generation-fenced removal. Pending load correlation remains
    /// until the real stale disk completion arrives.
    pub(in crate::engine) fn disconnected(&mut self, conn: ConnId) -> usize {
        // Drop the retained suffix before its exact endpoint releases the
        // local byte charge. Listener queue and writer charges have separate
        // RAII ownership and are never released a second time here.
        let unsent = self
            .pending_frames
            .remove(&conn)
            .map_or(0, |pending| pending.len());
        if let Some(io) = self.endpoints.remove(&conn) {
            self.closed_input_packets = self
                .closed_input_packets
                .saturating_add(io.pending_packets() as u64);
        }
        self.mining_acks.remove(&conn);
        self.inventory_baselines.remove(&conn);
        self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(unsent);
        self.initial_eligible.remove(&conn);
        let Some(entry) = self.entries.remove(&conn) else {
            return unsent;
        };
        self.bump_ready_topology();
        let session = match entry.phase {
            LifecyclePhase::Admitted(session)
            | LifecyclePhase::LoginComplete(session)
            | LifecyclePhase::ConfigComplete { session, .. }
            | LifecyclePhase::Ready(session) => session,
            _ => return unsent,
        };
        self.active_by_player.remove(&session.player);
        self.chunk_views
            .remove(&(session.player, session.generation));
        let _ = self.menus.evict(session.player, session.generation);
        self.block_corrections.retain(|&(id, generation, _), _| {
            id != session.player || generation != session.generation
        });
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
            let Some(session) = self.closing.pop_front() else {
                break;
            };
            let mut footprint = arrow_game::types::Footprint::new();
            footprint.record_player(session.player);
            if context.dispatcher.is_footprint_isolated(&footprint)
                || self
                    .closing_scheduled
                    .contains_key(&(session.player, session.generation))
            {
                self.closing.push_back(session);
                continue;
            }
            let action_seed = match context.action_sequences.next_seed(
                context.world_seed,
                context.tick,
                session.player,
            ) {
                Ok(seed) => seed,
                Err(fault) => {
                    self.closing.push_front(session);
                    return Err(fault);
                }
            };
            let mut rng = DeterministicRng::from_seed(action_seed);
            let mut flow = FinalSaveFlow {
                official: context.official,
                dispatcher: &mut *context.dispatcher,
                rng: &mut rng,
                hooks: &mut *context.hooks,
            };
            match persistence.queue_final_player_save(state, &session, &mut flow) {
                Ok(true) => {
                    flow.dispatcher.evict_player(session.player);
                    // Accepted final save must never be replayed even if
                    // the actual owner removal invariant has failed.
                    remove_admitted(state, session.player, session.generation).map_err(
                        |error| {
                            EngineFault::InvariantFault(format!(
                                "accepted final-save owner removal failed: {error}"
                            ))
                        },
                    )?;
                    finished += 1;
                }
                Ok(false) => self.closing.push_back(session),
                Err(FinalSaveError::CursorReturn(CursorReturnError::Indeterminate(ticket))) => {
                    let fault = ActionFault::indeterminate(ticket.id(), flow.dispatcher);
                    self.closing.push_back(session);
                    match fault {
                        ActionFault::Fatal(error) => return Err(error),
                        ActionFault::InvariantFault(reason) => {
                            return Err(EngineFault::InvariantFault(reason));
                        }
                        other => {
                            self.entity_isolations = self.entity_isolations.saturating_add(1);
                            tracing::warn!(%other, "final save owner isolated; unrelated sessions continue");
                        }
                    }
                }
                Err(FinalSaveError::CursorReturn(CursorReturnError::Scheduled(ticket))) => {
                    tracing::warn!(player=?session.player,ticket=ticket.id(),"final cursor-return is scheduled; do not replay");
                    self.closing_scheduled
                        .insert((session.player, session.generation), ticket.id());
                    self.closing.push_back(session);
                }
                Err(FinalSaveError::CursorReturn(CursorReturnError::Postcondition)) => {
                    self.closing.push_back(session);
                    return Err(EngineFault::InvariantFault(
                        "committed cursor-return postcondition failed; no replay".into(),
                    ));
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

    pub(in crate::engine) fn closing_nonisolated_count(
        &self,
        dispatcher: &crate::flow::PostCommitDispatcher,
    ) -> usize {
        self.closing
            .iter()
            .filter(|session| {
                let mut footprint = arrow_game::types::Footprint::new();
                footprint.record_player(session.player);
                !dispatcher.is_footprint_isolated(&footprint)
            })
            .count()
    }

    pub(in crate::engine) fn close_all(&mut self) -> usize {
        let ids = self.entries.keys().copied().collect::<Vec<_>>();
        ids.into_iter().map(|id| self.disconnected(id)).sum()
    }

    /// Actual completed configuration phases, not a fabricated load count
    /// or proof that initial gameplay publication has completed.
    pub(in crate::engine) fn configured_connections(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| {
                matches!(
                    entry.phase,
                    LifecyclePhase::ConfigComplete { .. } | LifecyclePhase::Ready(_)
                )
            })
            .count()
    }
}

impl ArrowEngine {
    fn observe_disconnected(
        &mut self,
        observations: Vec<(ConnId, DisconnectReason, usize)>,
    ) -> usize {
        let mut dropped = 0;
        for (conn, reason, unsent) in observations {
            if let Some(inbox) = self.inbox.remove(conn) {
                dropped += inbox.len();
            }
            let before = self.inputs.len();
            self.inputs.retain(|(id, _)| *id != conn);
            dropped += before - self.inputs.len();
            if matches!(
                &reason,
                DisconnectReason::PacketFlood
                    | DisconnectReason::OwnerClosed
                    | DisconnectReason::NegotiationTimeout
                    | DisconnectReason::Timeout(_)
                    | DisconnectReason::Transport(_)
                    | DisconnectReason::Protocol(_)
            ) {
                self.connections.abnormal_disconnects =
                    self.connections.abnormal_disconnects.saturating_add(1);
            }
            tracing::debug!(?conn, ?reason, unsent, "actual connection closed");
        }
        dropped
    }

    pub(in crate::engine) fn capture_lifecycle(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let observed = drain_lifecycle(
            tick,
            &self.config,
            &self.state,
            &self.net,
            &mut self.connections,
            &mut self.persistence,
        )?;
        tracing::trace!(
            events = observed.events,
            status_responses = observed.status_responses,
            "lifecycle dispositions"
        );
        let mut dropped = self.observe_disconnected(observed.disconnected);
        self.persistence
            .dispatch_ready_loads(&self.connections.ids, &self.post_commit)
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        let observed = drain_persistence_completions(
            &self.config,
            &self.official,
            &mut self.state,
            &mut self.connections,
            &mut self.persistence,
        );
        dropped += self.observe_disconnected(observed.disconnected);
        for completion in observed.completions {
            if let PersistEvent::Failed { command, error } = &completion.event {
                tracing::warn!(?command, %error, "actual persistence failure observed");
                // SaveHandled is W4's actual dirty/retry disposition; a
                // failed load is a connection-local denial. Neither is fatal.
                if !matches!(
                    completion.disposition,
                    CompletionDisposition::PlayerLoadHandled | CompletionDisposition::SaveHandled
                ) {
                    tracing::warn!("unrouted failed command; no successful save assumed");
                }
            }
        }
        if let Some(error) = observed.fatal {
            return Err(error);
        }
        self.finish_closing()?;
        let delivery = self.connections.send_initial_play(
            &self.config,
            &self.official,
            &self.state,
            &self.initial_chunks,
            self.inbox.metrics_mut(),
        );
        for (conn, error) in delivery.faults {
            self.dispose_action_fault(ActionFault::transport(conn, error))?;
        }
        for report in delivery.reports {
            // W1's delivery owner closes every exact indeterminate initial
            // connection. No local observation is promoted to a tick fault.
            if report.indeterminate_frames != 0 {
                tracing::warn!(
                    frames = report.indeterminate_frames,
                    "initial publication closed affected connection"
                );
            }
        }
        Ok(dropped)
    }

    pub(in crate::engine) fn finish_closing(&mut self) -> Result<(), EngineFault> {
        let mut hooks = EventFreeHooks::default();
        let mut context = ClosingSaveContext {
            official: &self.official,
            dispatcher: &mut self.post_commit,
            hooks: &mut hooks,
            action_sequences: &mut self.action_sequences,
            world_seed: self.config.world_seed,
            tick: self.next_tick,
        };
        self.connections.finish_disconnected(
            &mut self.state,
            &mut self.persistence,
            &mut context,
        )?;
        if let Some(reason) = hooks.into_fault() {
            self.dispose_action_fault(ActionFault::plugin("final cursor-return hook", reason))?;
        }
        Ok(())
    }
}
