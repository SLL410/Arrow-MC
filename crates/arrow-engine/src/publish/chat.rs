//! Chat frames: share recipient-independent components, retain the actual
//! recipient binding of player-chat cache/signature wire packets.

use arrow_protocol::packets::chat_commands::DisguisedChat;
use arrow_protocol::packets::play::SystemChat;
use arrow_protocol::packets::play_s2c_chat_screens::{ClientboundPlayerChat, CodecBinding};
use arrow_protocol::{ClientboundPacket, EncodedPacket};
use bytes::BytesMut;
use uuid::Uuid;

use super::{
    FrameClass, OutboundFrame, PublishError, PublishReport, PublishSink, Recipient,
    publish_grouped, publish_packet,
};

pub fn publish_system_chat(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &SystemChat,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

/// Unsigned/disguised chat uses its own real protocol packet, never forged
/// player signatures. The owner supplies the typed bound chat decoration.
pub fn publish_disguised_chat(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &DisguisedChat,
) -> Result<PublishReport, PublishError> {
    publish_packet(sink, recipients, packet, FrameClass::Critical)
}

/// Signed/cache-sensitive chat cannot be shared just because two compression
/// thresholds match. The authoritative chat owner supplies the matching
/// current and original codec stamps for one recipient; no fake verification.
pub fn publish_player_chat(
    sink: &mut impl PublishSink,
    recipient: Recipient,
    recipient_uuid: Uuid,
    packet: &ClientboundPlayerChat,
    expected: CodecBinding,
    current: CodecBinding,
) -> Result<PublishReport, PublishError> {
    if expected.recipient != recipient_uuid
        || current.recipient != recipient_uuid
        || expected.connection_generation != recipient.conn_gen.0
        || current.connection_generation != recipient.conn_gen.0
    {
        return Err(PublishError::InvalidInput(
            "stale player-chat recipient binding",
        ));
    }
    publish_grouped(sink, &[recipient], |framer| {
        let mut payload = BytesMut::new();
        packet.encode_bound(expected, current, &mut payload)?;
        let mut frame = BytesMut::new();
        framer.encode_raw(ClientboundPlayerChat::PACKET_ID, &payload, &mut frame)?;
        Ok(vec![OutboundFrame::Critical(EncodedPacket::from(frame))])
    })
}
