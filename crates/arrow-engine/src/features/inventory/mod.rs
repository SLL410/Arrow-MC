//! N2 inventory boundary: exact packet decoding and lossless supported item
//! conversion. State changes are planned and committed through the flow.
mod ingress;
pub mod menu;

pub use ingress::{
    InventoryIngress, InventoryPublishError, ItemWireError, decode_inventory_packet,
    effective_max_stack, game_to_wire_stack, player_menu_slot, player_menu_wire_slot,
    publish_current_cursor, publish_current_held_slot, publish_current_inventory_slot,
    run_inventory_ingress, wire_to_game_stack,
};

#[cfg(test)]
mod tests;
