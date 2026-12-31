//! Authoritative inventory correction for unsupported predicted player actions.

use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::BlockPos;
use arrow_protocol::packets::play::{PlayerAction, PlayerActionStatus};

use crate::engine::{ArrowEngine, fault::ActionFault};
use crate::features::inventory::{publish_current_held_slot, publish_current_inventory_slot};
use crate::net::ConnId;
use crate::publish::Recipient;

impl ArrowEngine {
    fn retain_inventory_correction(&mut self, conn: ConnId, report: crate::publish::PublishReport) -> Result<(), ActionFault> {
        let observed = self.connections.retain_publication(report, self.config.network.critical_cap);
        if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 {
            return Err(ActionFault::transport(conn, "inventory correction could not be retained for current Play generation"));
        }
        Ok(())
    }

    /// A predicted drop changes the selected inventory stack and a hand
    /// swap changes both held/offhand; send the actual current slot(s) and
    /// selected index, retaining each critical FIFO suffix before the ACK.
    fn resync_unsupported_inventory_action(&mut self, conn: ConnId, recipient: Recipient, swap: bool) -> Result<(), ActionFault> {
        let current = self.state.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| ActionFault::protocol(conn, "inventory correction recipient stale"))?;
        let held = current.inventory().held_slot();
        // Actual InventoryBox coordinates (0..8 hotbar, 40 offhand).
        let slots = [Some(held), swap.then_some(SlotIndex(40))];
        for slot in slots.into_iter().flatten() {
            let report = {
                let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
                publish_current_inventory_slot(&self.state.players, recipient.player, recipient.conn_gen, recipient, slot, &self.official, &mut sink)
                    .map_err(|e| ActionFault::transport(conn, e))?
            };
            self.retain_inventory_correction(conn, report)?;
        }
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            publish_current_held_slot(&self.state.players, recipient.player, recipient.conn_gen, recipient, &mut sink)
                .map_err(|e| ActionFault::transport(conn, e))?
        };
        self.retain_inventory_correction(conn, report)
    }

    pub(super) fn reject_player_action(&mut self, conn: ConnId, recipient: Recipient, action: PlayerAction) -> Result<(), ActionFault> {
        match action.status {
            PlayerActionStatus::DropAllItems | PlayerActionStatus::DropItem | PlayerActionStatus::SwapItemWithOffhand => {
                self.resync_unsupported_inventory_action(conn, recipient, action.status == PlayerActionStatus::SwapItemWithOffhand)?;
                self.connections.publish_sequence_ack_only(conn, recipient, action.sequence, self.inbox.metrics_mut(), self.config.network.critical_cap)
                    .map_err(|e| ActionFault::transport(conn, e))?;
            }
            PlayerActionStatus::StartDestroyBlock | PlayerActionStatus::ChangeDestroyDirection |
            PlayerActionStatus::AbortDestroyBlock | PlayerActionStatus::StopDestroyBlock |
            PlayerActionStatus::ReleaseUseItem | PlayerActionStatus::Stab => {
                let target = BlockPos::new(action.location.x, action.location.y, action.location.z);
                self.acknowledge_target(conn, recipient, target, action.sequence)?;
            }
        }
        Err(ActionFault::input("unsupported PlayerAction status"))
    }
}
