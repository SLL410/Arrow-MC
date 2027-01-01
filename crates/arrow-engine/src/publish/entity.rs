//! Committed entity and drop packet publication. Wire IDs and item component
//! patches are supplied by the authoritative owner at the protocol boundary.

use arrow_protocol::packets::display::{
    AddEntity, MoveEntityPosRot, RemoveEntities, TeleportEntity,
};
use arrow_protocol::packets::inventory::ItemStack;
use arrow_protocol::packets::play_ext::{EntityMetadataBuilder, SetEntityMetadata, entity_id};
use arrow_protocol::packets::play_s2c_combat_effects::TakeItemEntityS2C;

use super::{
    FrameClass, OutboundFrame, PublishError, PublishReport, PublishSink, Recipient,
    publish_grouped, publish_packet,
};

fn validate_spawn(packet: &AddEntity) -> Result<(), PublishError> {
    if packet.entity_id < 0
        || packet.entity_type < 0
        || !packet.position.is_finite()
        || !packet.velocity.is_finite()
    {
        return Err(PublishError::InvalidInput("invalid entity spawn"));
    }
    Ok(())
}

pub fn publish_entity_spawn(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &AddEntity,
) -> Result<PublishReport, PublishError> {
    validate_spawn(packet)?;
    if packet.entity_type == entity_id::ITEM {
        return Err(PublishError::InvalidInput(
            "item spawn requires its committed stack metadata",
        ));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_entity_move(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &TeleportEntity,
) -> Result<PublishReport, PublishError> {
    if packet.entity_id < 0
        || !packet.position.is_finite()
        || !packet.delta_movement.is_finite()
        || !packet.yaw.is_finite()
        || !packet.pitch.is_finite()
    {
        return Err(PublishError::InvalidInput("invalid entity position"));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

/// Publish a committed item drop's absolute position and velocity. The
/// receipt owner supplies the current viewers and on-ground state; this
/// helper uses the same critical, compression-profile-grouped entity path.
pub fn publish_drop_motion(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &TeleportEntity,
) -> Result<PublishReport, PublishError> {
    if !packet.flags.is_empty() {
        return Err(PublishError::InvalidInput(
            "drop motion requires absolute position and velocity",
        ));
    }
    publish_entity_move(sink, recipients, packet)
}

pub fn publish_entity_relative_move(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &MoveEntityPosRot,
) -> Result<PublishReport, PublishError> {
    if packet.entity_id < 0 {
        return Err(PublishError::InvalidInput("negative entity ID"));
    }
    // Relative position deltas are stateful and must never be discarded.
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_entity_remove(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &RemoveEntities,
) -> Result<PublishReport, PublishError> {
    if packet.entity_ids.is_empty() || packet.entity_ids.iter().any(|id| *id < 0) {
        return Err(PublishError::InvalidInput("invalid removed entity IDs"));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

fn drop_metadata(id: i32, stack: &ItemStack) -> Result<SetEntityMetadata, PublishError> {
    if id < 0 || matches!(stack, ItemStack::Empty) {
        return Err(PublishError::InvalidInput("invalid drop metadata"));
    }
    let mut metadata = EntityMetadataBuilder::new();
    // Actual protocol 777 ItemEntity.DATA_ITEM serializer/index.
    metadata.item(stack.clone())?;
    Ok(SetEntityMetadata {
        entity_id: id,
        metadata,
    })
}

pub fn publish_drop_spawn(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &AddEntity,
    stack: &ItemStack,
) -> Result<PublishReport, PublishError> {
    validate_spawn(packet)?;
    if packet.entity_type != entity_id::ITEM {
        return Err(PublishError::InvalidInput("drop must have ItemEntity type"));
    }
    let metadata = drop_metadata(packet.entity_id, stack)?;
    publish_grouped(sink, recipients, |framer| {
        Ok(vec![
            OutboundFrame::Critical(framer.encode_to_encoded(packet)?),
            OutboundFrame::Critical(framer.encode_to_encoded(&metadata)?),
        ])
    })
}

pub fn publish_drop_update(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    entity_id: i32,
    stack: &ItemStack,
) -> Result<PublishReport, PublishError> {
    let metadata = drop_metadata(entity_id, stack)?;
    publish_packet(sink, recipients, &metadata, FrameClass::Critical)
}

/// Actual committed drop state after pickup, not inferred from animation.
pub enum PickupAfter<'a> {
    Remaining(&'a ItemStack),
    Removed,
}

/// Use when the receipt dispatcher is the single critical publication owner.
/// The call follows a genuine applied pickup, before any actual removal
/// packet to those observers. This wrapper never republishes drop state.
pub fn publish_pickup_animation(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &TakeItemEntityS2C,
) -> Result<PublishReport, PublishError> {
    validate_pickup(packet)?;
    publish_packet(sink, recipients, packet, FrameClass::Visual)
}

fn validate_pickup(packet: &TakeItemEntityS2C) -> Result<(), PublishError> {
    if packet.item_id < 0 || packet.player_id < 0 || packet.amount <= 0 {
        return Err(PublishError::InvalidInput("invalid pickup animation"));
    }
    Ok(())
}

/// Use only when this one dispatch owns BOTH pickup animation and the
/// authoritative drop update/removal. Never combine with a duplicate generic
/// critical entity-state publication from the receipt dispatcher.
pub fn publish_drop_pickup(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &TakeItemEntityS2C,
    after: PickupAfter<'_>,
) -> Result<PublishReport, PublishError> {
    validate_pickup(packet)?;
    match after {
        PickupAfter::Remaining(stack) => {
            let metadata = drop_metadata(packet.item_id, stack)?;
            publish_grouped(sink, recipients, |framer| {
                Ok(vec![
                    OutboundFrame::Visual(framer.encode_to_encoded(packet)?),
                    OutboundFrame::Critical(framer.encode_to_encoded(&metadata)?),
                ])
            })
        }
        PickupAfter::Removed => {
            let remove = RemoveEntities {
                entity_ids: vec![packet.item_id],
            };
            publish_grouped(sink, recipients, |framer| {
                Ok(vec![
                    OutboundFrame::Visual(framer.encode_to_encoded(packet)?),
                    OutboundFrame::Critical(framer.encode_to_encoded(&remove)?),
                ])
            })
        }
    }
}
