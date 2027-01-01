//! Mining packet construction uses the actual authoritative block state and
//! protocol codecs. The shared SpatialPublish owner delivers the packets.

use arrow_game::types::{BlockPos, BlockStateId, EntityId};
use arrow_protocol::{
    BlockPos as WireBlockPos,
    packets::{
        play::{BlockChangedAck, BlockUpdate},
        play_ext::BlockDestruction,
    },
};
use thiserror::Error;

use crate::publish::{
    PublishError, PublishReport, PublishSink, Recipient, publish_block_ack,
    publish_block_destruction, publish_block_update,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrackStage {
    Visible(u8),
    Clear,
}

#[derive(Debug, Error)]
pub enum MiningPublishError {
    #[error("block state does not fit protocol VarInt: {0:?}")]
    BlockStateRange(BlockStateId),
    #[error("breaker entity ID does not fit protocol VarInt: {0:?}")]
    EntityRange(EntityId),
    #[error("destruction visible stage must be 0..=9, got {0}")]
    InvalidCrackStage(u8),
    #[error("shared block publication failed: {0:?}")]
    Shared(PublishError),
}

fn wire_pos(pos: BlockPos) -> WireBlockPos {
    WireBlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

/// Use a current post-commit or reject-state read, not the requested state.
pub fn block_update(
    pos: BlockPos,
    actual_state: BlockStateId,
) -> Result<BlockUpdate, MiningPublishError> {
    Ok(BlockUpdate {
        pos: wire_pos(pos),
        block_state_id: i32::try_from(actual_state.0)
            .map_err(|_| MiningPublishError::BlockStateRange(actual_state))?,
    })
}

/// The protocol sequence belongs to the actual inbound action.
pub fn block_ack(sequence: i32) -> BlockChangedAck {
    BlockChangedAck { sequence }
}

pub fn block_destruction(
    breaker: EntityId,
    pos: BlockPos,
    stage: CrackStage,
) -> Result<BlockDestruction, MiningPublishError> {
    let stage = match stage {
        CrackStage::Visible(stage @ 0..=9) => stage,
        CrackStage::Visible(stage) => return Err(MiningPublishError::InvalidCrackStage(stage)),
        // The reused protocol codec defines any value outside 0..=9 as clear.
        CrackStage::Clear => u8::MAX,
    };
    Ok(BlockDestruction {
        breaker_entity_id: i32::try_from(breaker.0)
            .map_err(|_| MiningPublishError::EntityRange(breaker))?,
        pos: wire_pos(pos),
        stage,
    })
}

/// Publish authoritative state via the shared critical-frame publisher. The
/// caller must retain any pending delivery before sending a subsequent ack.
pub fn publish_current_block(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    pos: BlockPos,
    actual_state: BlockStateId,
) -> Result<PublishReport, MiningPublishError> {
    let packet = block_update(pos, actual_state)?;
    publish_block_update(sink, recipients, &packet).map_err(MiningPublishError::Shared)
}

/// Publish the exact client's sequence, only after any preceding critical
/// resync delivery has been accepted into that connection-generation queue.
pub fn publish_sequence_ack(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    sequence: i32,
) -> Result<PublishReport, MiningPublishError> {
    publish_block_ack(sink, recipients, &block_ack(sequence)).map_err(MiningPublishError::Shared)
}

/// The acknowledgement must remain behind any unaccepted resync suffix in
/// the actual network owner's generation-bound FIFO. NotAttempted is not
/// a queued/delivered ack; stale/closed/indeterminate generations reconcile
/// instead of replaying at their replacement. Attempted retains its real
/// PublishReport (including a pending ack), or the actual encoding error.
pub enum MiningAckOutcome {
    NotAttempted { recipient: Recipient, sequence: i32 },
    Attempted(Result<PublishReport, MiningPublishError>),
}

#[must_use = "retain the real pending resync/ack and reconcile its connection generation"]
pub struct MiningResyncAckReport {
    pub resync: PublishReport,
    pub ack: MiningAckOutcome,
}

/// W5 R197: the current block correction and sequence ack are distinct
/// critical frames for the exact action connection. The caller must first
/// drain earlier pending work for this generation. A single-recipient
/// resync has one critical frame; only real enqueue acceptance permits
/// attempting the ack. No retry queue or generation cache lives here.
pub fn publish_resync_then_ack(
    sink: &mut impl PublishSink,
    recipient: Recipient,
    pos: BlockPos,
    actual_state: BlockStateId,
    sequence: i32,
) -> Result<MiningResyncAckReport, MiningPublishError> {
    let recipients = std::slice::from_ref(&recipient);
    let resync = publish_current_block(sink, recipients, pos, actual_state)?;
    let accepted = resync.queued_frames == 1
        && resync.pending.is_empty()
        && resync.unavailable.is_empty()
        && resync.dropped_visual_frames == 0;
    let ack = if accepted {
        MiningAckOutcome::Attempted(publish_sequence_ack(sink, recipients, sequence))
    } else {
        MiningAckOutcome::NotAttempted {
            recipient,
            sequence,
        }
    };
    Ok(MiningResyncAckReport { resync, ack })
}

/// The shared publisher marks visible cracks visual and true final clear
/// critical. Pending results are returned intact to the publication owner.
pub fn publish_crack(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    breaker: EntityId,
    pos: BlockPos,
    stage: CrackStage,
) -> Result<PublishReport, MiningPublishError> {
    let packet = block_destruction(breaker, pos, stage)?;
    publish_block_destruction(sink, recipients, &packet).map_err(MiningPublishError::Shared)
}
