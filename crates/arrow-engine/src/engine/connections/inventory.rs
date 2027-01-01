//! Actual client inventory delivery evidence; never a gameplay inventory owner.

use std::collections::BTreeMap;

use arrow_game::item::{InventoryRead, ItemStack, SlotIndex};
use arrow_game::types::InventoryRev;
use arrow_protocol::PacketFramer;
use arrow_protocol::packets::inventory::{ContainerSetSlot, SetHeldSlot};
use arrow_protocol::packets::play_s2c_items_trade_map::{SetCursorItemS2C, StackUse, StackWire};

use crate::features::inventory::{game_to_wire_stack, player_menu_wire_slot};
use crate::net::InboxMetrics;
use crate::official::OfficialData;
use crate::publish::{OutboundFrame, Recipient};
use crate::state::player::PlayerRecord;

use super::super::delivery::{DeliveryObservations, WireError, critical, inventory_content};
use super::super::ingress::ConnectionLifecycle;

/// Only the last completely queued window-zero image for this exact socket.
/// No mutation, planning, validation or persistence reads use this evidence.
pub(in crate::engine) struct InventoryBaseline {
    recipient: Recipient,
    revision: InventoryRev,
    state_id: i32,
    held: SlotIndex,
    cursor: Option<ItemStack>,
    slots: BTreeMap<SlotIndex, ItemStack>,
}

struct InventoryChanges {
    slots: Vec<(SlotIndex, Option<ItemStack>)>,
    // Outer None = unchanged, Some(None) = explicit empty cursor.
    cursor: Option<Option<ItemStack>>,
    held: bool,
}

enum InventoryRefresh {
    Full,
    Changed(InventoryChanges),
}

impl InventoryBaseline {
    fn capture(recipient: Recipient, record: &PlayerRecord) -> Self {
        let inventory = record.inventory();
        Self {
            recipient,
            revision: inventory.revision(),
            state_id: record.menu_state_id(),
            held: inventory.held_slot(),
            cursor: record.cursor_item().cloned(),
            slots: (0..=40)
                .filter_map(|index| {
                    let slot = SlotIndex(index);
                    inventory.slot(slot).map(|item| (slot, item.clone()))
                })
                .collect(),
        }
    }

    fn changes(&self, record: &PlayerRecord) -> Result<InventoryRefresh, WireError> {
        let inventory = record.inventory();
        let mut slots = Vec::new();
        // The authoritative owner exposes one content revision, not a
        // changed-slot journal. Skip even the bounded scan when unchanged;
        // on a changed revision compare native stacks and clone only deltas.
        if self.revision != inventory.revision() {
            for index in 0..=40 {
                let slot = SlotIndex(index);
                let current = inventory.slot(slot);
                if player_menu_wire_slot(slot).is_none() && current.is_some() {
                    return Err(WireError::Unavailable("unsupported persisted menu slot"));
                }
                if current != self.slots.get(&slot) {
                    slots.push((slot, current.cloned()));
                }
            }
        }
        // R586: SetCursorItem has no state ID. A cursor-only or coalesced
        // revert still needs the current window sequence on the wire.
        if slots.is_empty() && self.state_id != record.menu_state_id() {
            return Ok(InventoryRefresh::Full);
        }
        Ok(InventoryRefresh::Changed(InventoryChanges {
            slots,
            cursor: (self.cursor.as_ref() != record.cursor_item())
                .then(|| record.cursor_item().cloned()),
            held: self.held != inventory.held_slot(),
        }))
    }

    fn advance(&mut self, record: &PlayerRecord, changes: InventoryChanges) {
        self.revision = record.inventory().revision();
        self.state_id = record.menu_state_id();
        self.held = record.inventory().held_slot();
        if let Some(cursor) = changes.cursor {
            self.cursor = cursor;
        }
        for (slot, item) in changes.slots {
            if let Some(item) = item {
                self.slots.insert(slot, item);
            } else {
                self.slots.remove(&slot);
            }
        }
    }
}

fn cursor_frame(
    framer: &PacketFramer,
    frames: &mut Vec<OutboundFrame>,
    record: &PlayerRecord,
    official: &OfficialData,
) -> Result<(), WireError> {
    let item = game_to_wire_stack(record.cursor_item(), official)?;
    critical(
        framer,
        frames,
        &SetCursorItemS2C {
            contents: StackWire::from_stack(StackUse::Optional, &item)?,
        },
    )?;
    Ok(())
}

impl InventoryRefresh {
    fn frames(
        &self,
        recipient: Recipient,
        record: &PlayerRecord,
        official: &OfficialData,
    ) -> Result<Vec<OutboundFrame>, WireError> {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(recipient.compression_threshold);
        let mut frames = Vec::new();
        match self {
            Self::Full => {
                // Preserve the existing authoritative full resync sequence.
                critical(&framer, &mut frames, &inventory_content(record, official)?)?;
                critical(
                    &framer,
                    &mut frames,
                    &SetHeldSlot {
                        slot: i32::from(record.inventory().held_slot().0),
                    },
                )?;
                cursor_frame(&framer, &mut frames, record, official)?;
            }
            Self::Changed(changes) => {
                for (slot, item) in &changes.slots {
                    let wire_slot = player_menu_wire_slot(*slot)
                        .ok_or(WireError::Unavailable("unsupported inventory delta slot"))?;
                    critical(
                        &framer,
                        &mut frames,
                        &ContainerSetSlot {
                            container_id: 0,
                            state_id: record.menu_state_id(),
                            slot: wire_slot,
                            item: game_to_wire_stack(item.as_ref(), official)?,
                        },
                    )?;
                }
                if changes.held {
                    critical(
                        &framer,
                        &mut frames,
                        &SetHeldSlot {
                            slot: i32::from(record.inventory().held_slot().0),
                        },
                    )?;
                }
                if changes.cursor.is_some() {
                    cursor_frame(&framer, &mut frames, record, official)?;
                }
            }
        }
        Ok(frames)
    }
}

fn no_faults(observed: &DeliveryObservations) -> bool {
    observed.closed_connections == 0
        && observed.stale_frames == 0
        && observed.indeterminate_frames == 0
        && observed.closed_frames == 0
        && observed.visual_drops == 0
}

fn fully_queued(observed: &DeliveryObservations, count: usize) -> bool {
    no_faults(observed) && observed.queued_frames == count && observed.retained_frames == 0
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn invalidate_inventory_baseline(&mut self, recipient: Recipient) {
        if let Some(conn) = self.menu_owner_conn(recipient.player, recipient.conn_gen) {
            self.inventory_baselines.remove(&conn);
        }
    }

    /// The initial group owner calls this only after its full disposition
    /// check. A retained suffix is ordered but not yet queued; keep unknown.
    pub(in crate::engine) fn complete_initial_inventory(
        &mut self,
        recipient: Recipient,
        record: &PlayerRecord,
        observed: &DeliveryObservations,
        count: usize,
    ) {
        self.invalidate_inventory_baseline(recipient);
        if fully_queued(observed, count)
            && record.conn_gen() == recipient.conn_gen
            && let Some(conn) = self.menu_owner_conn(recipient.player, recipient.conn_gen)
            && self.play_recipient(conn) == Some(recipient)
        {
            self.inventory_baselines
                .insert(conn, InventoryBaseline::capture(recipient, record));
        }
    }

    /// Pre-encode the complete group before touching the FIFO. On partial
    /// queue acceptance, invalidate rather than leave an older image which
    /// could incorrectly suppress a later A->B->A change behind retained B.
    pub(in crate::engine) fn refresh_player_inventory(
        &mut self,
        recipient: Recipient,
        record: &PlayerRecord,
        official: &OfficialData,
        force_full: bool,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), WireError> {
        let conn = self
            .menu_owner_conn(recipient.player, recipient.conn_gen)
            .filter(|&conn| self.play_recipient(conn) == Some(recipient))
            .ok_or(WireError::Unavailable("inventory refresh recipient"))?;
        if record.conn_gen() != recipient.conn_gen {
            return Err(WireError::Unavailable("inventory refresh generation"));
        }
        let refresh = match self.inventory_baselines.get(&conn) {
            Some(baseline) if !force_full && baseline.recipient == recipient => {
                baseline.changes(record)?
            }
            _ => InventoryRefresh::Full,
        };
        let frames = refresh.frames(recipient, record, official)?;
        let count = frames.len();
        if count != 0 {
            let observed = self.publish_critical_frames(recipient, frames, metrics, cap);
            if !fully_queued(&observed, count) {
                self.inventory_baselines.remove(&conn);
                if no_faults(&observed)
                    && observed.queued_frames.checked_add(observed.retained_frames) != Some(count)
                {
                    return Err(WireError::Unavailable(
                        "inventory publication ownership mismatch",
                    ));
                }
                return Ok(());
            }
        }
        if self.play_recipient(conn) != Some(recipient) {
            self.inventory_baselines.remove(&conn);
            return Ok(());
        }
        match refresh {
            InventoryRefresh::Full => {
                self.inventory_baselines
                    .insert(conn, InventoryBaseline::capture(recipient, record));
            }
            InventoryRefresh::Changed(changes) => {
                let baseline = self
                    .inventory_baselines
                    .get_mut(&conn)
                    .ok_or(WireError::Unavailable("inventory baseline disappeared"))?;
                baseline.advance(record, changes);
            }
        }
        Ok(())
    }
}
