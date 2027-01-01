//! Play ingress, recipient fences and lossless cursor return.

use std::collections::BTreeMap;

use arrow_game::change::{
    IndeterminateTicket, MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject,
    ResyncHint, ScheduleTicket, StateOp, UnchangedEvidence,
};
use arrow_game::drops::player_toss_velocity;
use arrow_game::item::{InventoryError, InventoryRead};
use arrow_game::types::{ConnGen, DeterministicRng, PlayerId, Vec3d};
use arrow_protocol::ProtocolState;
use thiserror::Error;

use crate::features::inventory::{ItemWireError, effective_max_stack};
use crate::flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook};
use crate::net::{ConnId, DisconnectReason};
use crate::official::OfficialData;
use crate::publish::{Recipient, RecipientRead};
use crate::state::player::PlayerRecord;

use super::super::ArrowEngine;
use super::super::fault::{ActionFault, EngineFault};
use super::{ConnectionLifecycle, LifecyclePhase};

#[derive(Debug, Error)]
pub(in crate::engine) enum CursorReturnError {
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
pub(in crate::engine) enum CursorReturn {
    AlreadyEmpty,
    Returned { spawned_drops: bool },
}

#[derive(Clone, Copy)]
enum CursorReturnMode {
    FinalSave,
    LiveClose,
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
    mode: CursorReturnMode,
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

    let cause = match mode {
        CursorReturnMode::FinalSave => MutationCause::Tick,
        CursorReturnMode::LiveClose => MutationCause::PlayerAction,
    };
    let mut builder = PlannedTxBuilder::new(cause);
    builder.require(Precondition::ConnGenIs {
        player,
        expected: generation,
    });
    builder.require(Precondition::InventoryRevIs {
        player,
        expected: inventory.revision(),
    });
    builder.require(Precondition::PlayerCursorIs {
        player,
        expected: Some(cursor.clone()),
    });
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
            .push(StateOp::GivePlayerItem {
                player,
                item: to_inventory,
                max_stack,
            })
            .map_err(CursorReturnError::Plan)?;
    }

    let mut trial_rng = rng.clone();
    if let Some(mut remainder) = remainder {
        let mut position = current.position();
        let chunk = super::super::delivery::chunk_of(position)
            .map_err(|_| CursorReturnError::InvalidDropPose)?;
        if world.chunk(chunk).is_none() {
            if matches!(mode, CursorReturnMode::LiveClose) {
                return Err(CursorReturnError::InvalidDropPose);
            }
            // The cursor must not disappear when a player disconnects after
            // walking beyond the loaded world. Keep the whole atomic return.
            position = Vec3d::new(0.5, 65.0, 0.5);
            let fallback = super::super::delivery::chunk_of(position)
                .map_err(|_| CursorReturnError::InvalidDropPose)?;
            if world.chunk(fallback).is_none() {
                return Err(CursorReturnError::InvalidDropPose);
            }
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
pub(in crate::engine) fn return_cursor_before_final_save<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    official: &OfficialData,
    player: PlayerId,
    generation: ConnGen,
    rng: &mut DeterministicRng,
    hooks: &mut H,
) -> Result<CursorReturn, CursorReturnError> {
    return_cursor(
        executor,
        official,
        player,
        generation,
        rng,
        hooks,
        CursorReturnMode::FinalSave,
    )
}

fn return_cursor<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    official: &OfficialData,
    player: PlayerId,
    generation: ConnGen,
    rng: &mut DeterministicRng,
    hooks: &mut H,
    mode: CursorReturnMode,
) -> Result<CursorReturn, CursorReturnError> {
    let planned = {
        let view = executor.read();
        let current = view
            .players
            .get(player)
            .ok_or(CursorReturnError::StaleGeneration)?;
        plan_cursor_return(official, player, generation, current, view.world, rng, mode)?
    };
    let Some(planned) = planned else {
        return Ok(CursorReturn::AlreadyEmpty);
    };
    let ReturnPlan {
        plan,
        spawned_drops,
        rng: trial_rng,
    } = planned;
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

impl ArrowEngine {
    pub(in crate::engine) fn collect_inputs(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let mut dropped = 0;
        // Register socket IDs on demand and drain only when the owner
        // scheduler has room; never pull a packet only to silently discard it.
        let mut faults = Vec::new();
        for (&conn, io) in &self.connections.endpoints {
            // An empty transport queue needs no scheduler lookup. Any
            // late arrival remains transport-owned until the next drain
            // or lifecycle close disposition.
            if io.pending_packets() == 0 {
                continue;
            }
            if self.inbox.remaining_capacity(conn).is_none() && !self.inbox.register(conn) {
                faults.push(ActionFault::protocol(
                    conn,
                    "inbox registration inconsistent",
                ));
                continue;
            }
            // Only this owner can enqueue into the scheduler, and no drain
            // happens until this collection pass finishes.
            if self
                .inbox
                .enqueue_available(conn, || io.try_recv_packet().ok())
                .is_none()
            {
                faults.push(ActionFault::protocol(
                    conn,
                    "inbox registration inconsistent",
                ));
            }
        }
        for fault in faults {
            self.dispose_action_fault(fault)?;
        }
        // Always drain: queued packets may remain even with empty socket
        // queues. The scheduler's empty path advances its fair cursor and
        // resets wait telemetry without allocating a packet buffer.
        let was_empty = self.inputs.is_empty();
        let drained = self.inbox.drain_tick(tick);
        if drained.is_empty() && self.inputs.is_empty() {
            return Ok(dropped);
        }
        // Still account for any staged FIFO from a previous tick even when
        // the scheduler delivered nothing new.
        self.inputs.extend(drained);
        // The scheduler uses this same boot-time network tick budget and
        // visits each active connection at most once per drain. With no
        // prior staging, each connection therefore contributes at most
        // max_per_conn_tick inputs, regardless of the aggregate length.
        let cap = self.config.network.per_conn_inbox;
        if self.inputs.len() <= cap || (was_empty && self.config.network.max_per_conn_tick <= cap) {
            return Ok(dropped);
        }
        // Residual staging or a larger tick budget still needs the exact
        // overflow pass when the aggregate exceeds the cap.
        // A connection may have an exact pending mining correction. Keep its
        // FIFO in the bounded staging queue; one stalled socket cannot grow
        // without limit or block unrelated connections.
        let mut counts = BTreeMap::<ConnId, usize>::new();
        for (conn, _) in &self.inputs {
            *counts.entry(*conn).or_default() += 1;
        }
        let overflowed = counts
            .into_iter()
            .filter(|&(_, count)| count > self.config.network.per_conn_inbox)
            .collect::<BTreeMap<_, _>>();
        if !overflowed.is_empty() {
            let before = self.inputs.len();
            self.inputs.retain(|(id, _)| !overflowed.contains_key(id));
            dropped += before - self.inputs.len();
            for (conn, count) in overflowed {
                tracing::warn!(
                    ?conn,
                    count,
                    "disconnecting bounded deferred input overflow"
                );
                if let Some(inbox) = self.inbox.remove(conn) {
                    dropped += inbox.len();
                }
                let unsent = self.connections.disconnected(conn);
                tracing::debug!(?conn, unsent, "discarded exact closed connection suffix");
                self.inbox.metrics_mut().kicked_flood_count += 1;
            }
        }
        Ok(dropped)
    }
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn fault_disconnect(
        &mut self,
        conn: ConnId,
        reason: DisconnectReason,
    ) -> usize {
        let unsent = self.disconnected(conn);
        tracing::warn!(?conn, ?reason, unsent, "connection-only fault disposed");
        unsent
    }

    /// Actual Play transport identity before or after initial teleport ACK.
    /// ConfigComplete is only suitable for rejection feedback/sequence ACK;
    /// it never grants gameplay readiness.
    pub(in crate::engine) fn play_recipient(&self, conn: ConnId) -> Option<Recipient> {
        let entry = self.entries.get(&conn)?;
        let session = match &entry.phase {
            LifecyclePhase::ConfigComplete {
                session,
                initial_teleport: Some(_),
                ..
            }
            | LifecyclePhase::Ready(session) => session,
            _ => return None,
        };
        if self.active_by_player.get(&session.player) != Some(&conn)
            || !self.endpoints.contains_key(&conn)
        {
            return None;
        }
        Some(Recipient {
            player: session.player,
            conn_gen: session.generation,
            compression_threshold: entry.compression,
            protocol_state: ProtocolState::Play,
        })
    }
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn ready_recipient(&self, conn: ConnId) -> Option<Recipient> {
        let entry = self.entries.get(&conn)?;
        let LifecyclePhase::Ready(session) = &entry.phase else {
            return None;
        };
        let recipient = self.read_directory().recipient(session.player)?;
        (recipient.conn_gen == session.generation).then_some(recipient)
    }

    pub(in crate::engine) fn awaiting_initial_play(&self, conn: ConnId) -> bool {
        self.entries.get(&conn).is_some_and(|entry| {
            matches!(
                entry.phase,
                LifecyclePhase::ConfigComplete {
                    initial_teleport: None,
                    ..
                }
            )
        })
    }

    pub(in crate::engine) fn has_pending_action_correction(&self, conn: ConnId) -> bool {
        self.mining_acks.contains_key(&conn)
    }
}

impl ArrowEngine {
    /// Return the actual cursor before closing a live nonzero window. The
    /// final-save owner retains unresolved scheduled/indeterminate work.
    pub(in crate::engine) fn close_active_menu(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        tick: u64,
    ) -> Result<(), ActionFault> {
        let Some(menu) = self
            .connections
            .menus()
            .active(recipient.player, recipient.conn_gen)
            .copied()
        else {
            return Ok(());
        };
        if self.connections.play_recipient(conn) != Some(recipient) {
            return Err(ActionFault::protocol(conn, "menu close recipient stale"));
        }
        let seed = self
            .action_sequences
            .next_seed(self.config.world_seed, tick, recipient.player)
            .map_err(ActionFault::from)?;
        let mut rng = DeterministicRng::from_seed(seed);
        let mut hooks = super::super::packets::EventFreeHooks::default();
        let result = {
            let mut executor = CommitExecutor::new_with_official(
                &mut self.state.world,
                &mut self.state.players,
                &mut self.state.entities,
                &mut self.state.shared,
                &mut self.post_commit,
                &self.official,
            );
            return_cursor(
                &mut executor,
                &self.official,
                recipient.player,
                recipient.conn_gen,
                &mut rng,
                &mut hooks,
                CursorReturnMode::LiveClose,
            )
        };
        if let Some(reason) = hooks.into_fault() {
            self.connections
                .fault_disconnect(conn, DisconnectReason::Protocol(reason.clone()));
            return Err(ActionFault::plugin("live cursor-return hook", reason));
        }
        match result {
            Ok(CursorReturn::AlreadyEmpty | CursorReturn::Returned { .. }) => {}
            Err(CursorReturnError::Scheduled(ticket)) => {
                self.connections.fence_scheduled_final_save(
                    recipient.player,
                    recipient.conn_gen,
                    ticket.id(),
                );
                return Err(ActionFault::transport(
                    conn,
                    "cursor return scheduled; final-save owner must not replay",
                ));
            }
            Err(CursorReturnError::Indeterminate(ticket)) => {
                self.connections.fault_disconnect(
                    conn,
                    DisconnectReason::Transport("indeterminate cursor return".into()),
                );
                return Err(ActionFault::indeterminate(ticket.id(), &self.post_commit));
            }
            Err(CursorReturnError::Postcondition) => {
                return Err(ActionFault::InvariantFault(
                    "committed live cursor return postcondition failed; no replay".into(),
                ));
            }
            Err(error) => return Err(ActionFault::input(error.to_string())),
        }
        self.connections
            .menus_mut()
            .close(
                &self.state.players,
                recipient.player,
                recipient.conn_gen,
                menu.window_id,
            )
            .map_err(|error| {
                ActionFault::InvariantFault(format!(
                    "live close preimage lost after cursor disposition: {error}"
                ))
            })?;
        self.menu_delivery()
            .close(recipient, menu)
            .map_err(|error| ActionFault::transport(conn, error))
    }
}
