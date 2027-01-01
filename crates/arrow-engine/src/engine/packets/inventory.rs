//! Authoritative hand swap and inventory correction for predicted player actions.

use arrow_game::change::{Reject, RejectCode};
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::BlockPos;
use arrow_protocol::packets::play::{PlayerAction, PlayerActionStatus};

use crate::engine::{ArrowEngine, fault::ActionFault};
use crate::features::inventory::{
    plan_offhand_swap_tx, publish_current_held_slot, publish_current_inventory_slot,
};
use crate::flow::{FlowOutcome, FlowRunner};
use crate::net::{ConnId, DisconnectReason};
use crate::publish::Recipient;

use super::{EventFreeHooks, PacketOwners};

impl ArrowEngine {
    fn retain_inventory_correction(
        &mut self,
        conn: ConnId,
        report: crate::publish::PublishReport,
    ) -> Result<(), ActionFault> {
        let observed = self
            .connections
            .retain_publication(report, self.config.network.critical_cap);
        if observed.indeterminate_frames != 0
            || observed.closed_connections != 0
            || observed.stale_frames != 0
        {
            return Err(ActionFault::transport(
                conn,
                "inventory correction could not be retained for current Play generation",
            ));
        }
        Ok(())
    }

    /// A predicted drop changes the selected inventory stack and a hand
    /// swap changes both held/offhand; send the actual current slot(s) and
    /// selected index, retaining each critical FIFO suffix before the ACK.
    fn resync_unsupported_inventory_action(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        swap: bool,
    ) -> Result<(), ActionFault> {
        let current = self
            .state
            .players
            .get(recipient.player)
            .filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| ActionFault::protocol(conn, "inventory correction recipient stale"))?;
        let held = current.inventory().held_slot();
        // This direct correction is outside receipt publication. Any queued
        // prefix may change the client's view before the next receipt.
        self.connections.invalidate_inventory_baseline(recipient);
        // Actual InventoryBox coordinates (0..8 hotbar, 40 offhand).
        let slots = [Some(held), swap.then_some(SlotIndex(40))];
        for slot in slots.into_iter().flatten() {
            let report = {
                let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
                publish_current_inventory_slot(
                    &self.state.players,
                    recipient.player,
                    recipient.conn_gen,
                    recipient,
                    slot,
                    &self.official,
                    &mut sink,
                )
                .map_err(|e| ActionFault::transport(conn, e))?
            };
            self.retain_inventory_correction(conn, report)?;
        }
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            publish_current_held_slot(
                &self.state.players,
                recipient.player,
                recipient.conn_gen,
                recipient,
                &mut sink,
            )
            .map_err(|e| ActionFault::transport(conn, e))?
        };
        self.retain_inventory_correction(conn, report)
    }

    /// R-550 Option A: the sole committed receipt publishes the current
    /// full player inventory (including both hand slots), not a second
    /// manual success publication. The action ACK may precede that later
    /// receipt dispatch and conveys disposition, not proof of mutation.
    /// The pinned vanilla handler has no active-menu guard or swap ACK and
    /// also stops item use. Menu rejection and ACK are this scoped Arrow
    /// boundary; the active-use lifecycle is not implemented on this path.
    fn swap_offhand_action(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        sequence: i32,
    ) -> Result<(), ActionFault> {
        if self.connections.play_recipient(conn) != Some(recipient)
            || self
                .state
                .players
                .get(recipient.player)
                .is_none_or(|record| record.conn_gen() != recipient.conn_gen)
        {
            return Err(ActionFault::protocol(conn, "stale offhand-swap recipient"));
        }
        let plan = if self
            .connections
            .menus()
            .active(recipient.player, recipient.conn_gen)
            .is_some()
        {
            Err(Reject::new(
                RejectCode::InvalidInput,
                "offhand swap with active nonzero menu unsupported",
                None,
            ))
        } else if self.pending_teleport(conn) {
            Err(Reject::new(
                RejectCode::InvalidInput,
                "waiting for teleport acknowledgement",
                None,
            ))
        } else {
            plan_offhand_swap_tx(
                &self.state.players,
                recipient.player,
                recipient.conn_gen,
                &self.official,
            )
        };
        let action_seed = self.next_action_seed(recipient.player, self.next_tick)?;
        let mut hooks = EventFreeHooks::default();
        let outcome = {
            let mut owners = PacketOwners {
                state: &mut self.state,
                dispatcher: &mut self.post_commit,
                official: &self.official,
                mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata,
                action_seed,
                offline_login: self.config.offline_login,
            };
            FlowRunner::run(&mut owners.executor(), plan, &mut hooks)
        };
        if let Some(reason) = hooks.into_fault() {
            return Err(ActionFault::plugin("offhand swap event-free hook", reason));
        }
        let result = match outcome {
            FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_) => Ok(()),
            FlowOutcome::Rejected(reject) => {
                if self.connections.play_recipient(conn) != Some(recipient)
                    || self
                        .state
                        .players
                        .get(recipient.player)
                        .is_none_or(|record| record.conn_gen() != recipient.conn_gen)
                {
                    return Err(ActionFault::protocol(
                        conn,
                        "stale offhand-swap rejection recipient",
                    ));
                }
                if self.post_commit.is_player_isolated(recipient.player) {
                    return Err(ActionFault::transport(
                        conn,
                        "offhand swap rejected for isolated player; no uncertain correction",
                    ));
                }
                self.resync_unsupported_inventory_action(conn, recipient, true)?;
                Err(ActionFault::input(reject.message))
            }
            FlowOutcome::Scheduled(ticket) => {
                self.connections.fence_scheduled_final_save(
                    recipient.player,
                    recipient.conn_gen,
                    ticket.id(),
                );
                return Err(ActionFault::transport(
                    conn,
                    format!(
                        "offhand swap scheduled as ticket {}; no replay",
                        ticket.id()
                    ),
                ));
            }
            FlowOutcome::Indeterminate(ticket) => {
                self.connections.fault_disconnect(
                    conn,
                    DisconnectReason::Transport("indeterminate offhand swap".into()),
                );
                return Err(ActionFault::indeterminate(ticket.id(), &self.post_commit));
            }
        };
        self.connections
            .publish_sequence_ack_only(
                conn,
                recipient,
                sequence,
                self.inbox.metrics_mut(),
                self.config.network.critical_cap,
            )
            .map_err(|error| ActionFault::transport(conn, error))?;
        result
    }

    pub(super) fn reject_player_action(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        action: PlayerAction,
    ) -> Result<(), ActionFault> {
        match action.status {
            PlayerActionStatus::SwapItemWithOffhand => {
                return self.swap_offhand_action(conn, recipient, action.sequence);
            }
            PlayerActionStatus::DropAllItems | PlayerActionStatus::DropItem => {
                self.resync_unsupported_inventory_action(conn, recipient, false)?;
                self.connections
                    .publish_sequence_ack_only(
                        conn,
                        recipient,
                        action.sequence,
                        self.inbox.metrics_mut(),
                        self.config.network.critical_cap,
                    )
                    .map_err(|e| ActionFault::transport(conn, e))?;
            }
            PlayerActionStatus::StartDestroyBlock
            | PlayerActionStatus::ChangeDestroyDirection
            | PlayerActionStatus::AbortDestroyBlock
            | PlayerActionStatus::StopDestroyBlock
            | PlayerActionStatus::ReleaseUseItem
            | PlayerActionStatus::Stab => {
                let target = BlockPos::new(action.location.x, action.location.y, action.location.z);
                self.acknowledge_target(conn, recipient, target, action.sequence)?;
            }
        }
        Err(ActionFault::input("unsupported PlayerAction status"))
    }
}
