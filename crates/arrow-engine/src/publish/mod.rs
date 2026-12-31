//! Publication of committed state as distinct, ordered wire frames.
//!
//! The network owner authenticates generations and owns queue backpressure.
//! This layer neither maintains a recipient cache nor performs socket I/O.

mod block;
mod chat;
mod entity;
mod inventory;
mod movement;

pub use block::{publish_block_ack, publish_block_destruction, publish_block_update};
pub use chat::{publish_disguised_chat, publish_player_chat, publish_system_chat};
pub use entity::{
    PickupAfter, publish_drop_pickup, publish_drop_spawn, publish_drop_update, publish_entity_move,
    publish_entity_relative_move, publish_entity_remove, publish_entity_spawn, publish_pickup_animation,
};
pub use inventory::{publish_abilities, publish_cursor_resync, publish_held_slot, publish_inventory_content, publish_inventory_slot};
pub use movement::{VISIBILITY_RADIUS, publish_movement, publish_player_position};

use std::collections::BTreeMap;

use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, ProtocolError, ProtocolState};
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

#[derive(Clone, Copy)]
enum FrameClass {
    Critical,
    Visual,
}

impl FrameClass {
    fn wrap(self, packet: EncodedPacket) -> OutboundFrame {
        match self {
            Self::Critical => OutboundFrame::Critical(packet),
            Self::Visual => OutboundFrame::Visual(packet),
        }
    }
}

fn publish_packet<P: ClientboundPacket>(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &P,
    class: FrameClass,
) -> Result<PublishReport, PublishError> {
    if P::STATE != ProtocolState::Play {
        return Err(PublishError::WrongPhase);
    }
    publish_grouped(sink, recipients, |framer| {
        Ok(vec![class.wrap(framer.encode_to_encoded(packet)?)])
    })
}

/// Pre-encode every profile before any enqueue, so an encoding error cannot
/// leave a partially sent batch. All members of a profile borrow the same
/// fully framed Bytes, rather than re-encoding or copying their payloads.
fn publish_grouped(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    mut encode: impl FnMut(&PacketFramer) -> Result<Vec<OutboundFrame>, PublishError>,
) -> Result<PublishReport, PublishError> {
    let mut ordered = recipients.to_vec();
    ordered.sort_unstable_by_key(|recipient| recipient.player);
    for pair in ordered.windows(2) {
        if pair[0].player == pair[1].player {
            return Err(PublishError::DuplicateRecipient(pair[0].player));
        }
    }
    let mut encoded = BTreeMap::new();
    for recipient in &ordered {
        if recipient.protocol_state != ProtocolState::Play {
            return Err(PublishError::WrongPhase);
        }
        let key = (recipient.compression_threshold, recipient.protocol_state.as_report_key());
        if let std::collections::btree_map::Entry::Vacant(entry) = encoded.entry(key) {
            let mut framer = PacketFramer::new();
            framer.set_compression_threshold(recipient.compression_threshold);
            entry.insert(encode(&framer)?);
        }
    }
    let mut report = PublishReport::default();
    for recipient in ordered {
        let key = (recipient.compression_threshold, recipient.protocol_state.as_report_key());
        let frames = &encoded[&key];
        enqueue(sink, recipient, frames, &mut report);
    }
    Ok(report)
}

fn enqueue(
    sink: &mut impl PublishSink,
    recipient: Recipient,
    frames: &[OutboundFrame],
    report: &mut PublishReport,
) {
    let progress = sink.enqueue_frames(recipient.player, recipient.conn_gen, frames);
    let valid = progress.consumed <= frames.len()
        && progress.visual_dropped <= frames[..progress.consumed].iter()
            .filter(|frame| matches!(frame, OutboundFrame::Visual(_))).count()
        && progress.stop.is_none() == (progress.consumed == frames.len())
        && progress.stop != Some(DeliveryStop::InvalidProgress);
    if !valid {
        // Do not guess what the broken sink accepted or blindly replay it.
        report.pending.push(PendingDelivery {
            recipient, frames: frames.to_vec(), reason: DeliveryStop::InvalidProgress,
        });
        return;
    }
    report.queued_frames += progress.consumed - progress.visual_dropped;
    report.dropped_visual_frames += progress.visual_dropped;
    if let Some(reason) = progress.stop {
        report.pending.push(PendingDelivery {
            recipient, frames: frames[progress.consumed..].to_vec(), reason,
        });
    }
}

/// Retry only the previously unconsumed suffix of a backpressured generation.
/// A stale/closed/indeterminate delivery must be reconciled by the caller,
/// never replayed at a replacement connection. Call before newer frames.
pub fn retry_pending(sink: &mut impl PublishSink, pending: PendingDelivery) -> PublishReport {
    let mut report = PublishReport::default();
    if pending.reason == DeliveryStop::Backpressure {
        enqueue(sink, pending.recipient, &pending.frames, &mut report);
    } else {
        report.pending.push(pending);
    }
    report
}

#[cfg(test)]
mod tests;
