//! Authoritative container and abilities publication, never visual drops.

use arrow_protocol::packets::inventory::{ContainerSetContent, ContainerSetSlot, SetHeldSlot};
use arrow_protocol::packets::play::PlayerAbilities;
use arrow_protocol::packets::play_s2c_items_trade_map::SetCursorItemS2C;

use super::{FrameClass, PublishError, PublishReport, PublishSink, Recipient, publish_packet};

pub fn publish_inventory_slot(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &ContainerSetSlot,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_inventory_content(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &ContainerSetContent,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_abilities(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &PlayerAbilities,
) -> Result<PublishReport, PublishError> {
    if !packet.flying_speed.is_finite() || !packet.field_of_view_modifier.is_finite() {
        return Err(PublishError::InvalidInput("non-finite ability values"));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

/// Resynchronize the owner's actual selected slot; the protocol encoder
/// validates the hotbar range. This never changes the inventory itself.
pub fn publish_held_slot(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &SetHeldSlot,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

/// Resynchronize only the actual owning player's current cursor (optional
/// ItemStack wire codec). The caller supplies its authoritative cursor; do
/// not fabricate a complete menu or re-publish another owner's slot state.
pub fn publish_cursor_resync(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &SetCursorItemS2C,
) -> Result<PublishReport, PublishError> {
    if recipients.len() != 1 {
        return Err(PublishError::InvalidInput(
            "cursor resync requires one owning recipient",
        ));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}
