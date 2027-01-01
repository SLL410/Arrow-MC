//! Basic pickup clicks and the supported player menu slot mapping.

use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use arrow_game::item::{InventoryRead, ItemStack, SlotIndex};
use arrow_game::types::{ConnGen, GameMode, PlayerId};
use arrow_protocol::packets::inventory::{ClickType, ContainerClickC2S};

use crate::official::OfficialData;
use crate::state::player::PlayerRecord;

use super::actions::{ItemWireError, effective_max_stack, game_to_wire_stack};

/// Official player inventory menu mapping for the explicitly approved N2
/// storage, hotbar and offhand subset. Crafting and armor are not silently
/// mapped to another slot. N2 never accepts a negative creative drop index.
pub fn player_menu_slot(menu_slot: i16) -> Option<SlotIndex> {
    let internal = match menu_slot {
        9..=35 => menu_slot,
        36..=44 => menu_slot - 36,
        45 => 40,
        _ => return None,
    };
    SlotIndex::new(u8::try_from(internal).ok()?).ok()
}

/// Inverse of the same R-230 N2 player slot mapping for publication from
/// the owner, not an implicit mapping of crafting or equipment menus.
pub fn player_menu_wire_slot(slot: SlotIndex) -> Option<i16> {
    match slot.0 {
        0..=8 => Some(i16::from(slot.0) + 36),
        9..=35 => Some(i16::from(slot.0)),
        40 => Some(45),
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
enum PickupClickError {
    #[error("only player inventory container 0 is supported")]
    UnsupportedContainer,
    #[error("stale player inventory menu state")]
    StaleMenuState,
    #[error("only basic Pickup clicks are supported")]
    UnsupportedClick,
    #[error("unsupported player inventory menu slot")]
    UnsupportedSlot,
    #[error("unsupported pickup mouse button {0}")]
    UnsupportedButton(i8),
    #[error("item-specific click override is outside the basic N2 pickup path")]
    ItemClickOverride,
    #[error(transparent)]
    Item(#[from] ItemWireError),
}

/// R-230 admission is based on the real owner's menu sequence (distinct
/// from InventoryRev). Client hashes are predictions, never owner inputs.
fn pickup_target(
    packet: &ContainerClickC2S,
    owner_menu_state_id: i32,
) -> Result<SlotIndex, PickupClickError> {
    if packet.container_id != 0 {
        return Err(PickupClickError::UnsupportedContainer);
    }
    if owner_menu_state_id < 0 || packet.state_id != owner_menu_state_id {
        return Err(PickupClickError::StaleMenuState);
    }
    if packet.click_type != ClickType::Pickup {
        return Err(PickupClickError::UnsupportedClick);
    }
    if !matches!(packet.button, 0 | 1) {
        return Err(PickupClickError::UnsupportedButton(packet.button));
    }
    player_menu_slot(packet.slot).ok_or(PickupClickError::UnsupportedSlot)
}

struct PickupTransfer {
    slot: Option<ItemStack>,
    cursor: Option<ItemStack>,
}

fn with_count(stack: &ItemStack, count: u16) -> Option<ItemStack> {
    if count == 0 {
        None
    } else {
        let mut next = stack.clone();
        next.count = count;
        Some(next)
    }
}

/// Basic ordinary Pickup rules (R-230) only. No trust in packet-provided
/// changed-slot or carried hashes: both stacks are immutable actual-owner
/// preimages. The v3 cursor+slot CAS transaction consumes this plan.
fn plan_pickup_transfer(
    slot: Option<&ItemStack>,
    cursor: Option<&ItemStack>,
    button: i8,
    official: &OfficialData,
) -> Result<PickupTransfer, PickupClickError> {
    if !matches!(button, 0 | 1) {
        return Err(PickupClickError::UnsupportedButton(button));
    }
    for item in [slot, cursor].into_iter().flatten() {
        // Preflight the real outgoing representation, so an unsupported opaque
        // or unknown item is rejected before any state change. Bundle override
        // behavior (not ordinary Pickup) belongs to the later item feature.
        game_to_wire_stack(Some(item), official)?;
        if official
            .item_components(item.item)
            .is_some_and(|components| components.contains_key("minecraft:bundle_contents"))
            || item
                .components
                .unknown_raw
                .contains_key("minecraft:bundle_contents")
        {
            return Err(PickupClickError::ItemClickOverride);
        }
    }
    let result = match (slot, cursor) {
        (None, None) => PickupTransfer {
            slot: None,
            cursor: None,
        },
        (Some(existing), None) => {
            let take = if button == 0 {
                existing.count
            } else {
                existing.count.div_ceil(2)
            };
            PickupTransfer {
                slot: with_count(existing, existing.count - take),
                cursor: with_count(existing, take),
            }
        }
        (None, Some(carried)) => {
            let put = if button == 0 { carried.count } else { 1 };
            PickupTransfer {
                slot: with_count(carried, put),
                cursor: with_count(carried, carried.count - put),
            }
        }
        (Some(existing), Some(carried)) if existing.can_stack_with(carried) => {
            let limit = effective_max_stack(existing, official)?;
            let requested = if button == 0 { carried.count } else { 1 };
            let put = requested.min(limit - existing.count);
            PickupTransfer {
                slot: with_count(existing, existing.count + put),
                cursor: with_count(carried, carried.count - put),
            }
        }
        (Some(existing), Some(carried)) => {
            // Ordinary storage/hotbar/offhand accept any otherwise-valid stack.
            // Dissimilar valid stacks exchange as a whole; no item is discarded.
            PickupTransfer {
                slot: Some(carried.clone()),
                cursor: Some(existing.clone()),
            }
        }
    };
    Ok(result)
}

pub(super) fn plan_container_click(
    player: PlayerId,
    generation: ConnGen,
    record: &PlayerRecord,
    packet: &ContainerClickC2S,
    official: &OfficialData,
) -> Result<PlannedTx, Reject> {
    let resync = ResyncHint::PlayerInventory(player);
    if record.mode() == GameMode::Spectator {
        return Err(Reject::new(
            RejectCode::PermissionDenied,
            "spectators cannot mutate player inventory",
            Some(resync),
        ));
    }
    let slot = pickup_target(packet, record.menu_state_id()).map_err(|error| {
        let code = if matches!(error, PickupClickError::StaleMenuState) {
            RejectCode::StalePrecondition
        } else {
            RejectCode::InvalidInput
        };
        Reject::new(code, error.to_string(), Some(resync.clone()))
    })?;
    let inventory = record.inventory();
    let before_slot = inventory.slot(slot);
    let before_cursor = record.cursor_item();
    let transfer = plan_pickup_transfer(before_slot, before_cursor, packet.button, official)
        .map_err(|error| {
            Reject::new(
                RejectCode::InvalidInput,
                error.to_string(),
                Some(resync.clone()),
            )
        })?;
    // R230/R235/R288: slot content and cursor have distinct preimages.
    // A cursor-only change cannot bump the InventoryBox content revision.
    // There is no pre-event on this synchronous ingress plan.
    let mut tx = PlannedTxBuilder::new(MutationCause::PlayerAction);
    tx.resync(resync)
        .require(Precondition::ConnGenIs {
            player,
            expected: generation,
        })
        .require(Precondition::InventoryRevIs {
            player,
            expected: inventory.revision(),
        })
        .require(Precondition::PlayerCursorIs {
            player,
            expected: before_cursor.cloned(),
        });
    if transfer.slot.as_ref() != before_slot {
        tx.push(StateOp::SetPlayerSlot {
            player,
            slot,
            item: transfer.slot,
        })?;
    }
    if transfer.cursor.as_ref() != before_cursor {
        tx.push(StateOp::SetPlayerCursor {
            player,
            item: transfer.cursor,
        })?;
    }
    // Actual StateOp record/receipt work collapses duplicate same-generation
    // PlayerInventory hints. No feature-owned duplicate network resync.
    Ok(tx.build())
}
