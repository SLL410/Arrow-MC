//! Publication of committed state as distinct, ordered wire frames.
//!
//! The network owner authenticates generations and owns queue backpressure.
//! This layer neither maintains a recipient cache nor performs socket I/O.

mod block;
mod chat;
mod core;
mod entity;
mod inventory;
mod movement;

pub use self::core::retry_pending;
pub use block::{publish_block_ack, publish_block_destruction, publish_block_update};
pub use chat::{publish_disguised_chat, publish_player_chat, publish_system_chat};
pub use entity::{
    PickupAfter, publish_drop_motion, publish_drop_pickup, publish_drop_spawn, publish_drop_update,
    publish_entity_move, publish_entity_relative_move, publish_entity_remove, publish_entity_spawn,
    publish_pickup_animation,
};
pub use inventory::{
    publish_abilities, publish_cursor_resync, publish_held_slot, publish_inventory_content,
    publish_inventory_slot,
};
pub use movement::{
    MovementCadence, MovementSchedule, VISIBILITY_RADIUS, publish_movement,
    publish_movement_tiered, publish_player_position, should_publish_at_distance,
};

use self::core::{FrameClass, publish_grouped, publish_packet};

#[cfg(test)]
use std::collections::BTreeMap;

use arrow_game::types::{ConnGen, PlayerId};
#[cfg(test)]
use arrow_protocol::PacketFramer;
use arrow_protocol::{EncodedPacket, ProtocolError, ProtocolState};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub player: PlayerId,
    pub conn_gen: ConnGen,
    pub compression_threshold: Option<usize>,
    pub protocol_state: ProtocolState,
}

/// Narrow lookup on the actual network owner; no list or shadow map is copied.
pub trait RecipientRead {
    fn recipient(&self, player: PlayerId) -> Option<Recipient>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutboundFrame {
    Critical(EncodedPacket),
    Visual(EncodedPacket),
}

impl OutboundFrame {
    pub fn packet(&self) -> &EncodedPacket {
        match self {
            Self::Critical(packet) | Self::Visual(packet) => packet,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryStop {
    Backpressure,
    StaleConnection,
    Closed,
    InvalidProgress,
}

/// The number of consecutive input frames consumed, including explicitly
/// dropped visual frames. A stopped batch owns no frames beyond that prefix.
/// No critical frame may be reported as dropped or skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnqueueProgress {
    pub consumed: usize,
    pub visual_dropped: usize,
    pub stop: Option<DeliveryStop>,
}

pub trait PublishSink {
    /// Authenticate the exact connection generation and enqueue the separate
    /// frame list in order. Critical backpressure stops BEFORE the unqueued
    /// frame, preserving the entire suffix. Visual discards are counted;
    /// an old/closed connection must never be replaced by a new generation.
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress;
}

#[derive(Debug)]
pub struct PendingDelivery {
    pub recipient: Recipient,
    pub frames: Vec<OutboundFrame>,
    pub reason: DeliveryStop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialPublishStats {
    pub visited_buckets: usize,
    pub examined_entries: usize,
    pub matched_entries: usize,
}

#[must_use = "handle deferred critical deliveries and explicit visual losses"]
#[derive(Debug, Default)]
pub struct PublishReport {
    pub queued_frames: usize,
    pub dropped_visual_frames: usize,
    pub pending: Vec<PendingDelivery>,
    /// Spatially relevant players without an active recipient in the owner.
    pub unavailable: Vec<PlayerId>,
    pub spatial: Option<SpatialPublishStats>,
}

#[derive(Debug, Error)]
pub enum PublishError {
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("publish packet or recipient is not in Play phase")]
    WrongPhase,
    #[error("duplicate publish recipient {0:?}")]
    DuplicateRecipient(PlayerId),
    #[error("invalid publication input: {0}")]
    InvalidInput(&'static str),
    #[error("spatial query failed: {0}")]
    Spatial(String),
}

#[cfg(test)]
mod tests;
