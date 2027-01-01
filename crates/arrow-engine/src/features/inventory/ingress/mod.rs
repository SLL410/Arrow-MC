//! Decode inventory ingress and adapt authoritative current-state publications.

mod actions;
mod click;

pub use actions::{
    ItemWireError, effective_max_stack, game_to_wire_stack, run_inventory_ingress,
    wire_to_game_stack,
};
pub use click::{player_menu_slot, player_menu_wire_slot};

use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::packets::inventory::{
    ContainerClickC2S, ContainerSetSlot, ItemStack as WireItemStack, SetCarriedItemC2S, SetHeldSlot,
};
use arrow_protocol::packets::play_s2c_items_trade_map::{SetCursorItemS2C, StackUse, StackWire};
use arrow_protocol::packets::vanilla_play::SetCreativeModeSlotC2S;
use arrow_protocol::{
    PacketReader, ProtocolError, ProtocolResult, ProtocolState, RawPacket, ServerboundPacket,
};

use crate::official::OfficialData;
use crate::publish::{
    PublishError, PublishReport, PublishSink, Recipient, publish_cursor_resync, publish_held_slot,
    publish_inventory_slot,
};
use crate::state::player::{PlayerRecord, PlayerStore};

type CreativeSlot = SetCreativeModeSlotC2S<WireItemStack>;

/// The wire decoder only selects an inventory action. It is not authority for
/// a player, connection generation, slot state, cursor, or any item mutation.
#[derive(Debug)]
pub enum InventoryIngress {
    SelectHotbar(SetCarriedItemC2S),
    CreativeSlot(CreativeSlot),
    ContainerClick(ContainerClickC2S),
}

/// Decode exactly the three assigned Minecraft 26.3 inventory packet bodies.
/// Other packet IDs belong to other feature slices.
pub fn decode_inventory_packet(packet: &RawPacket) -> ProtocolResult<Option<InventoryIngress>> {
    let mut reader = PacketReader::new(&packet.payload);
    match packet.id {
        SetCarriedItemC2S::PACKET_ID => SetCarriedItemC2S::decode(&mut reader)
            .map(InventoryIngress::SelectHotbar)
            .map(Some),
        CreativeSlot::PACKET_ID => CreativeSlot::decode(&mut reader)
            .map(InventoryIngress::CreativeSlot)
            .map(Some),
        ContainerClickC2S::PACKET_ID => ContainerClickC2S::decode(&mut reader)
            .map(InventoryIngress::ContainerClick)
            .map(Some),
        _ => Ok(None),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InventoryPublishError {
    #[error("stale or non-Play inventory recipient")]
    StaleConnection,
    #[error("unsupported player menu slot")]
    UnsupportedSlot,
    #[error(transparent)]
    Item(#[from] ItemWireError),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error(transparent)]
    Publish(#[from] PublishError),
}

fn publication_player(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
    recipient: Recipient,
) -> Result<&PlayerRecord, InventoryPublishError> {
    if recipient.player != player
        || recipient.conn_gen != generation
        || recipient.protocol_state != ProtocolState::Play
    {
        return Err(InventoryPublishError::StaleConnection);
    }
    players
        .get(player)
        .filter(|record| record.conn_gen() == generation)
        .ok_or(InventoryPublishError::StaleConnection)
}

/// Current-state publication for W9's sole generic receipt/resync dispatcher.
/// Use the real menu sequence and one supported slot; no synthetic crafting
/// content. Retain the returned pending critical suffix before later frames.
pub fn publish_current_inventory_slot(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
    recipient: Recipient,
    slot: SlotIndex,
    official: &OfficialData,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, InventoryPublishError> {
    let record = publication_player(players, player, generation, recipient)?;
    let wire_slot = player_menu_wire_slot(slot).ok_or(InventoryPublishError::UnsupportedSlot)?;
    let item = game_to_wire_stack(record.inventory().slot(slot), official)?;
    let packet = ContainerSetSlot {
        container_id: 0,
        state_id: record.menu_state_id(),
        slot: wire_slot,
        item,
    };
    Ok(publish_inventory_slot(sink, &[recipient], &packet)?)
}

/// R-258: read the actual cursor owner including legitimate empty state.
pub fn publish_current_cursor(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
    recipient: Recipient,
    official: &OfficialData,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, InventoryPublishError> {
    let record = publication_player(players, player, generation, recipient)?;
    let wire = game_to_wire_stack(record.cursor_item(), official)?;
    let packet = SetCursorItemS2C {
        contents: StackWire::from_stack(StackUse::Optional, &wire)?,
    };
    Ok(publish_cursor_resync(sink, &[recipient], &packet)?)
}

pub fn publish_current_held_slot(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
    recipient: Recipient,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, InventoryPublishError> {
    let record = publication_player(players, player, generation, recipient)?;
    let packet = SetHeldSlot {
        slot: i32::from(record.inventory().held_slot().0),
    };
    Ok(publish_held_slot(sink, &[recipient], &packet)?)
}
