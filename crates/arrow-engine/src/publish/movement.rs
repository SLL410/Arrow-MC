//! Movement publication using the owning world's real spatial index.

use arrow_game::types::{PlayerId, Vec3d};
use arrow_protocol::ProtocolState;
use arrow_protocol::packets::display::TeleportEntity;
use arrow_protocol::packets::play::PlayerPosition;

use crate::state::world::{SpatialCellGrid, SpatialId};

use super::{FrameClass, PublishError, PublishReport, PublishSink, Recipient, RecipientRead, SpatialPublishStats, publish_entity_move, publish_packet};

pub const VISIBILITY_RADIUS: f64 = 128.0;

pub fn publish_movement(
    sink: &mut impl PublishSink,
    spatial: &SpatialCellGrid,
    read: &impl RecipientRead,
    subject: PlayerId,
    position: Vec3d,
    packet: &TeleportEntity,
) -> Result<PublishReport, PublishError> {
    let query = spatial.query_radius(position, VISIBILITY_RADIUS)
        .map_err(|error| PublishError::Spatial(format!("{error:?}")))?;
    let stats = SpatialPublishStats {
        visited_buckets: query.visited_buckets,
        examined_entries: query.examined_entries,
        matched_entries: query.entries.len(),
    };
    let mut recipients = Vec::new();
    let mut unavailable = Vec::new();
    for entry in query.entries {
        let SpatialId::Player(id) = entry.id else { continue };
        if id == subject {
            continue;
        }
        match read.recipient(id) {
            Some(recipient) if recipient.player != id => {
                return Err(PublishError::InvalidInput("recipient owner returned a different player"));
            }
            Some(recipient) if recipient.protocol_state == ProtocolState::Play => recipients.push(recipient),
            _ => unavailable.push(id),
        }
    }
    // The generic publisher groups by negotiated framing profile and sends
    // in deterministic player order. No per-player packet re-encoding.
    let mut report = publish_entity_move(sink, &recipients, packet)?;
    report.unavailable = unavailable;
    report.spatial = Some(stats);
    Ok(report)
}

/// Correct the owner's own position with the actual network-owned teleport ID.
/// This packet is connection-specific; never derive an ID from a player ID.
pub fn publish_player_position(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &PlayerPosition,
) -> Result<PublishReport, PublishError> {
    if recipients.len() != 1 || !packet.position.is_finite() || !packet.delta_movement.is_finite()
        || !packet.yaw.is_finite() || !packet.pitch.is_finite()
    {
        return Err(PublishError::InvalidInput("invalid self-position correction"));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}
