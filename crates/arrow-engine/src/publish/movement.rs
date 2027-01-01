//! Movement publication using the owning world's real spatial index.

use arrow_game::types::{PlayerId, Vec3d};
use arrow_protocol::ProtocolState;
use arrow_protocol::packets::display::TeleportEntity;
use arrow_protocol::packets::play::{PlayerPosition, PlayerPositionFlags};

use crate::state::world::{SpatialCellGrid, SpatialId};

use super::{
    FrameClass, PublishError, PublishReport, PublishSink, Recipient, RecipientRead,
    SpatialPublishStats, publish_entity_move, publish_packet,
};

pub const VISIBILITY_RADIUS: f64 = 128.0;

/// Deterministic movement cadence within the existing visibility radius.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovementCadence {
    pub near_radius: u32,
    pub mid_radius: u32,
    pub mid_interval_ticks: u64,
    pub far_interval_ticks: u64,
}

impl Default for MovementCadence {
    fn default() -> Self {
        Self {
            near_radius: 32,
            mid_radius: 64,
            mid_interval_ticks: 2,
            far_interval_ticks: 4,
        }
    }
}

impl MovementCadence {
    fn is_valid(self) -> bool {
        self.near_radius != 0
            && self.near_radius <= self.mid_radius
            && f64::from(self.mid_radius) <= VISIBILITY_RADIUS
            && self.mid_interval_ticks != 0
            && self.far_interval_ticks != 0
    }
}

/// Logical scheduling inputs for a tiered movement publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovementSchedule {
    pub tick: u64,
    pub cadence: MovementCadence,
}

impl MovementSchedule {
    pub const fn new(tick: u64, cadence: MovementCadence) -> Self {
        Self { tick, cadence }
    }
}

/// Eligible movement refresh for the subject's phase of the logical tick.
/// Invalid input or a position beyond the visibility radius is not eligible.
pub fn should_publish_at_distance(
    distance_sq: f64,
    tick: u64,
    subject: PlayerId,
    cadence: MovementCadence,
) -> bool {
    if !cadence.is_valid()
        || !distance_sq.is_finite()
        || distance_sq < 0.0
        || distance_sq > VISIBILITY_RADIUS * VISIBILITY_RADIUS
    {
        return false;
    }
    let near = f64::from(cadence.near_radius);
    let mid = f64::from(cadence.mid_radius);
    if distance_sq <= near * near {
        true
    } else {
        let interval = if distance_sq <= mid * mid {
            cadence.mid_interval_ticks
        } else {
            cadence.far_interval_ticks
        };
        tick.wrapping_add(subject.0).is_multiple_of(interval)
    }
}

pub fn publish_movement(
    sink: &mut impl PublishSink,
    spatial: &SpatialCellGrid,
    read: &impl RecipientRead,
    subject: PlayerId,
    position: Vec3d,
    packet: &TeleportEntity,
) -> Result<PublishReport, PublishError> {
    let query = spatial
        .query_radius(position, VISIBILITY_RADIUS)
        .map_err(|error| PublishError::Spatial(format!("{error:?}")))?;
    let stats = SpatialPublishStats {
        visited_buckets: query.visited_buckets,
        examined_entries: query.examined_entries,
        matched_entries: query.entries.len(),
    };
    let mut recipients = Vec::new();
    let mut unavailable = Vec::new();
    for entry in query.entries {
        let SpatialId::Player(id) = entry.id else {
            continue;
        };
        if id == subject {
            continue;
        }
        match read.recipient(id) {
            Some(recipient) if recipient.player != id => {
                return Err(PublishError::InvalidInput(
                    "recipient owner returned a different player",
                ));
            }
            Some(recipient) if recipient.protocol_state == ProtocolState::Play => {
                recipients.push(recipient)
            }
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

/// Publish a self-contained pose on the subject's distance-tiered cadence.
/// The tick owner must refresh the latest pose on eligible ticks, including
/// after movement stops, and preserve the normal visibility/queue ordering.
pub fn publish_movement_tiered(
    sink: &mut impl PublishSink,
    spatial: &SpatialCellGrid,
    read: &impl RecipientRead,
    subject: PlayerId,
    position: Vec3d,
    schedule: MovementSchedule,
    packet: &TeleportEntity,
) -> Result<PublishReport, PublishError> {
    let MovementSchedule { tick, cadence } = schedule;
    if !cadence.is_valid() {
        return Err(PublishError::InvalidInput("invalid movement cadence"));
    }
    // A skipped relative pose or velocity increment would change the next
    // receiver baseline. Zero relative velocity preserves existing motion.
    let relative_pose = PlayerPositionFlags::X
        | PlayerPositionFlags::Y
        | PlayerPositionFlags::Z
        | PlayerPositionFlags::Y_ROT
        | PlayerPositionFlags::X_ROT
        | PlayerPositionFlags::ROTATE_DELTA;
    if packet.flags.intersects(relative_pose)
        || (packet.flags.contains(PlayerPositionFlags::DELTA_X) && packet.delta_movement.x != 0.0)
        || (packet.flags.contains(PlayerPositionFlags::DELTA_Y) && packet.delta_movement.y != 0.0)
        || (packet.flags.contains(PlayerPositionFlags::DELTA_Z) && packet.delta_movement.z != 0.0)
    {
        return Err(PublishError::InvalidInput(
            "tiered movement requires an absolute pose",
        ));
    }
    let query = spatial
        .query_radius(position, VISIBILITY_RADIUS)
        .map_err(|error| PublishError::Spatial(format!("{error:?}")))?;
    let stats = SpatialPublishStats {
        visited_buckets: query.visited_buckets,
        examined_entries: query.examined_entries,
        matched_entries: query.entries.len(),
    };
    let mut recipients = Vec::new();
    let mut unavailable = Vec::new();
    for entry in query.entries {
        let SpatialId::Player(id) = entry.id else {
            continue;
        };
        if id == subject
            || !should_publish_at_distance(
                position.distance_sq(entry.position),
                tick,
                subject,
                cadence,
            )
        {
            continue;
        }
        match read.recipient(id) {
            Some(recipient) if recipient.player != id => {
                return Err(PublishError::InvalidInput(
                    "recipient owner returned a different player",
                ));
            }
            Some(recipient) if recipient.protocol_state == ProtocolState::Play => {
                recipients.push(recipient)
            }
            _ => unavailable.push(id),
        }
    }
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
    if recipients.len() != 1
        || !packet.position.is_finite()
        || !packet.delta_movement.is_finite()
        || !packet.yaw.is_finite()
        || !packet.pitch.is_finite()
    {
        return Err(PublishError::InvalidInput(
            "invalid self-position correction",
        ));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}
