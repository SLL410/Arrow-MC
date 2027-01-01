//! Authoritative block updates/acks and separate mining crack visuals.

use arrow_protocol::BlockPos;
use arrow_protocol::packets::play::{BlockChangedAck, BlockUpdate};
use arrow_protocol::packets::play_ext::BlockDestruction;

use super::{FrameClass, PublishError, PublishReport, PublishSink, Recipient, publish_packet};

fn validate_position(pos: BlockPos) -> Result<(), PublishError> {
    // The wire codec masks fixed-width fields; reject a lossy coordinate
    // instead of silently publishing a different location.
    if BlockPos::unpack(pos.pack()) != pos {
        return Err(PublishError::InvalidInput(
            "block position outside packed wire range",
        ));
    }
    Ok(())
}

pub fn publish_block_update(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &BlockUpdate,
) -> Result<PublishReport, PublishError> {
    validate_position(packet.pos)?;
    if packet.block_state_id < 0 {
        return Err(PublishError::InvalidInput("negative block state"));
    }
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_block_ack(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &BlockChangedAck,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

pub fn publish_block_destruction(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &BlockDestruction,
) -> Result<PublishReport, PublishError> {
    validate_position(packet.pos)?;
    // Progress is visual. The clear packet is critical so a discarded final
    // frame cannot leave a stale crack indefinitely on a client's block.
    let class = if packet.stage <= 9 {
        FrameClass::Visual
    } else {
        FrameClass::Critical
    };
    publish_packet(sink, recipients, packet, class)
}
