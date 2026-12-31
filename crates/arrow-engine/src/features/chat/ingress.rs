//! Protocol 777 normal chat decoder; dedicated commands are routed separately.
use arrow_protocol::{
    PacketReader, ProtocolResult, ServerboundPacket,
    packets::chat_commands::ChatMessage,
};

pub fn decode_chat(packet_id: i32, payload: &[u8]) -> ProtocolResult<Option<ChatMessage>> {
    if packet_id != ChatMessage::PACKET_ID {
        return Ok(None);
    }
    ChatMessage::decode(&mut PacketReader::new(payload)).map(Some)
}
