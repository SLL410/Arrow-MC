//! Movement vertical slice: pure plan, real generic transaction, authoritative
//! post-commit observers. Position correction is a separate publication path.
mod ingress;
#[cfg(test)]
mod tests;
pub use ingress::{MovementPacket, decode_movement};

use crate::{
    flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook},
    publish::{
        PublishError, PublishReport, PublishSink, Recipient, RecipientRead, publish_movement,
        publish_player_position,
    },
    state::{player::PlayerRecord, world::SpatialCellGrid},
};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::packets::{
    display::TeleportEntity,
    play::{PlayerPosition, PlayerPositionFlags},
};
use glam::DVec3;

/// Read the authoritative state through D-006's short-lived read view,
/// immediately plan and execute in the same generic flow. No feature stores
/// a precomputed plan across actions or has direct player mutation access.
pub fn handle_movement<H: PreEventHook + PostEventHook>(
    player: PlayerId,
    conn_gen: ConnGen,
    packet: MovementPacket,
    executor: &mut CommitExecutor<'_>,
    hooks: &mut H,
) -> FlowOutcome {
    let plan = ingress::plan(player, conn_gen, packet, executor.read().players);
    FlowRunner::run(executor, plan, hooks)
}

#[derive(Debug)]
pub enum MovementPublishError {
    InvalidWireEntityId,
    StaleRecipient,
    Publish(PublishError),
}

/// Publish the current committed pose to actual neighboring recipients.
/// The authoritative commit owner has already updated the spatial index.
/// DELTA flags preserve receiver velocity because this slice does not own
/// movement velocity; the absolute position/rotation/ground are current.
pub fn publish_committed_movement(
    player: PlayerId,
    expected_conn_gen: ConnGen,
    record: &PlayerRecord,
    spatial: &SpatialCellGrid,
    recipients: &impl RecipientRead,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, MovementPublishError> {
    if record.conn_gen() != expected_conn_gen {
        return Err(MovementPublishError::StaleRecipient);
    }
    let entity_id = i32::try_from(record.entity_id().0)
        .map_err(|_| MovementPublishError::InvalidWireEntityId)?;
    let pos = record.position();
    let rot = record.rotation();
    let packet = TeleportEntity {
        entity_id,
        position: DVec3::new(pos.x, pos.y, pos.z),
        delta_movement: DVec3::ZERO,
        yaw: rot.yaw,
        pitch: rot.pitch,
        flags: PlayerPositionFlags::DELTA_X
            | PlayerPositionFlags::DELTA_Y
            | PlayerPositionFlags::DELTA_Z,
        on_ground: record.on_ground(),
    };
    publish_movement(sink, spatial, recipients, player, pos, &packet)
        .map_err(MovementPublishError::Publish)
}

/// Build a correction only for the live generation. The connection owner
/// supplies the reserved/ack-tracked teleport ID; this feature never allocates it.
/// The packet stays separate from observer movement.
fn position_correction(
    player: PlayerId,
    expected_conn_gen: ConnGen,
    record: &PlayerRecord,
    recipient: &Recipient,
    teleport_id: i32,
) -> Result<PlayerPosition, MovementPublishError> {
    if record.conn_gen() != expected_conn_gen
        || recipient.player != player
        || recipient.conn_gen != expected_conn_gen
    {
        return Err(MovementPublishError::StaleRecipient);
    }
    let pos = record.position();
    let rot = record.rotation();
    Ok(PlayerPosition {
        teleport_id,
        position: DVec3::new(pos.x, pos.y, pos.z),
        delta_movement: DVec3::ZERO,
        yaw: rot.yaw,
        pitch: rot.pitch,
        flags: PlayerPositionFlags::DELTA_X
            | PlayerPositionFlags::DELTA_Y
            | PlayerPositionFlags::DELTA_Z,
    })
}

/// Queue the authoritative PlayerPosition correction through the common
/// critical-frame publisher. The live connection owner reserves this ID via
/// `ConnectionIo::next_teleport_id` (disconnect on exhaustion) and checks its
/// ACK via `ConnectionIo::confirm_teleport_ack`. Retain any pending suffix
/// with the same reserved ID before enqueueing later frames.
pub fn publish_position_correction(
    player: PlayerId,
    expected_conn_gen: ConnGen,
    record: &PlayerRecord,
    recipient: Recipient,
    teleport_id: i32,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, MovementPublishError> {
    let packet = position_correction(player, expected_conn_gen, record, &recipient, teleport_id)?;
    publish_player_position(sink, &[recipient], &packet).map_err(MovementPublishError::Publish)
}
