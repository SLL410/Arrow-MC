//! N2 inventory boundary: exact packet decoding and lossless supported item
//! conversion. State changes are planned and committed through the flow.
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, StateOp,
};
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{ConnGen, GameMode, PlayerId};

use crate::official::OfficialData;
use crate::state::player::PlayerStore;

mod ingress;
pub mod menu;

pub use ingress::{
    InventoryIngress, InventoryPublishError, ItemWireError, decode_inventory_packet,
    effective_max_stack, game_to_wire_stack, player_menu_slot, player_menu_wire_slot,
    publish_current_cursor, publish_current_held_slot, publish_current_inventory_slot,
    run_inventory_ingress, wire_to_game_stack,
};

/// R-550: plan both actual owner-coordinate hand writes in one transaction.
/// The packet owner must first reject an active nonzero container menu.
/// No packet-supplied stacks or alternate inventory mutation path.
/// Selection changes ToolEpoch without necessarily changing InventoryRev,
/// so fence both versions as well as generation and actual game mode.
/// A rejected plan has no generic resync hint: the ingress owns its exact
/// current-generation two-slot correction and sequence ACK.
pub fn plan_offhand_swap_tx(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
    official: &OfficialData,
) -> Result<PlannedTx, Reject> {
    let record = players
        .get(player)
        .filter(|record| record.conn_gen() == generation)
        .ok_or_else(|| {
            Reject::new(
                RejectCode::StalePrecondition,
                "stale offhand-swap generation",
                None,
            )
        })?;
    let mode = record.mode();
    if mode == GameMode::Spectator {
        return Err(Reject::new(
            RejectCode::PermissionDenied,
            "spectator cannot swap hands",
            None,
        ));
    }
    let inventory = record.inventory();
    let held = inventory.held_slot();
    if held.0 >= 9 {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "offhand swap has invalid selected slot",
            None,
        ));
    }
    let offhand = SlotIndex(40);
    let main_item = inventory.slot(held);
    let off_item = inventory.slot(offhand);
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::ConnGenIs {
        player,
        expected: generation,
    })
    .require(Precondition::InventoryRevIs {
        player,
        expected: inventory.revision(),
    })
    .require(Precondition::ToolEpochIs {
        player,
        slot: held,
        expected: inventory.tool_swap_epoch(),
    })
    .require(Precondition::PlayerAbilitiesAre {
        player,
        mode,
        allow_flight: record.allow_flight(),
    });
    if main_item != off_item {
        // Preflight the existing exact wire adapter before mutation. A
        // malformed/unsupported stack must not be moved into a state
        // whose authoritative correction cannot subsequently be encoded.
        for item in [main_item, off_item] {
            game_to_wire_stack(item, official).map_err(|error| {
                Reject::new(
                    RejectCode::InvalidInput,
                    format!("invalid offhand swap stack: {error}"),
                    None,
                )
            })?;
        }
        plan.push(StateOp::SetPlayerSlot {
            player,
            slot: held,
            item: off_item.cloned(),
        })?;
        plan.push(StateOp::SetPlayerSlot {
            player,
            slot: offhand,
            item: main_item.cloned(),
        })?;
    }
    // Empty or identical slots have real owner CAS but no write or receipt.
    // Changed slots get the usual one coalesced PlayerInventory receipt.
    Ok(plan.build())
}

#[cfg(test)]
mod tests;
