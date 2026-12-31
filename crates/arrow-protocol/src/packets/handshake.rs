//! Handshake phase packets (`ProtocolState::Handshake`).

use bytes::{Bytes, BytesMut};

use crate::generated::packet_ids::handshake;
use crate::packets::ServerboundPacket;
use crate::state::ProtocolState;
use crate::types::{PacketReader, PacketWriter, ProtocolError, ProtocolResult};

/// Requested transition after the handshake `intention` packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum IntentionNextState {
    Status = 1,
    Login = 2,
    Transfer = 3,
}

impl TryFrom<i32> for IntentionNextState {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Status),
            2 => Ok(Self::Login),
            3 => Ok(Self::Transfer),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "IntentionNextState",
                value: other,
            }),
        }
    }
}

/// C2S `handshake/serverbound/minecraft:intention`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intention {
    pub protocol_version: i32,
    pub server_address: String,
    pub server_port: u16,
    pub next_state: IntentionNextState,
}

impl Intention {
    pub const MAX_ADDRESS_CHARS: usize = 255;

    /// Encodes this C2S packet body (useful for loopback/integration tests).
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.protocol_version);
        w.write_string(&self.server_address, Self::MAX_ADDRESS_CHARS)?;
        w.write_u16(self.server_port);
        w.write_varint(self.next_state as i32);
        Ok(())
    }
}

impl ServerboundPacket for Intention {
    const STATE: ProtocolState = ProtocolState::Handshake;
    const PACKET_ID: i32 = handshake::serverbound::INTENTION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let protocol_version = reader.read_varint()?;
        let server_address = reader.read_string(Self::MAX_ADDRESS_CHARS)?;
        let server_port = reader.read_u16()?;
        let next_state = IntentionNextState::try_from(reader.read_varint()?)?;
        Ok(Self {
            protocol_version,
            server_address,
            server_port,
            next_state,
        })
    }
}

/// Decoded Handshake C2S packet with graceful unknown-packet skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeServerbound {
    Intention(Intention),
    Unknown { id: i32, payload: Bytes },
}

impl HandshakeServerbound {
    pub fn decode(packet_id: i32, payload: Bytes) -> ProtocolResult<Self> {
        match packet_id {
            Intention::PACKET_ID => {
                let mut r = PacketReader::new(&payload);
                Ok(Self::Intention(Intention::decode(&mut r)?))
            }
            id => Ok(Self::Unknown { id, payload }),
        }
    }
}
