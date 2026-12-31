//! Status phase packets (`ProtocolState::Status`).

use bytes::{Bytes, BytesMut};
use serde::{Deserialize, Serialize};

use crate::generated::packet_ids::status;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::{MINECRAFT_VERSION, PROTOCOL_VERSION, ProtocolState};
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};

/// C2S `status/serverbound/minecraft:status_request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusRequest;

impl StatusRequest {
    pub fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

impl ServerboundPacket for StatusRequest {
    const STATE: ProtocolState = ProtocolState::Status;
    const PACKET_ID: i32 = status::serverbound::STATUS_REQUEST;

    fn decode(_reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
}

/// Structured server list status JSON payload for `StatusResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPayload {
    pub version: StatusVersion,
    pub players: StatusPlayers,
    pub description: StatusDescription,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(rename = "enforcesSecureChat", default)]
    pub enforces_secure_chat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusVersion {
    pub name: String,
    pub protocol: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPlayers {
    pub max: i32,
    pub online: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample: Vec<StatusPlayerSample>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPlayerSample {
    pub name: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDescription {
    pub text: String,
}

impl StatusPayload {
    /// Creates a standard Minecraft 26.3 (Protocol 777) status payload.
    pub fn new(motd: impl Into<String>, online: i32, max: i32) -> Self {
        Self {
            version: StatusVersion {
                name: MINECRAFT_VERSION.to_string(),
                protocol: PROTOCOL_VERSION,
            },
            players: StatusPlayers {
                max,
                online,
                sample: Vec::new(),
            },
            description: StatusDescription { text: motd.into() },
            favicon: None,
            enforces_secure_chat: false,
        }
    }
}

/// S2C `status/clientbound/minecraft:status_response`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusResponse {
    pub json: String,
}

impl StatusResponse {
    pub fn from_payload(payload: &StatusPayload) -> ProtocolResult<Self> {
        let json = serde_json::to_string(payload)
            .map_err(|e| ProtocolError::Nbt(format!("failed to serialize status json: {e}")))?;
        Ok(Self { json })
    }

    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let json = reader.read_string(DEFAULT_MAX_STRING_CHARS)?;
        Ok(Self { json })
    }
}

impl ClientboundPacket for StatusResponse {
    const STATE: ProtocolState = ProtocolState::Status;
    const PACKET_ID: i32 = status::clientbound::STATUS_RESPONSE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_string(&self.json, DEFAULT_MAX_STRING_CHARS)
    }
}

/// C2S `status/serverbound/minecraft:ping_request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingRequest {
    pub timestamp: i64,
}

impl PingRequest {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_i64(self.timestamp);
        Ok(())
    }
}

impl ServerboundPacket for PingRequest {
    const STATE: ProtocolState = ProtocolState::Status;
    const PACKET_ID: i32 = status::serverbound::PING_REQUEST;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            timestamp: reader.read_i64()?,
        })
    }
}

/// S2C `status/clientbound/minecraft:pong_response`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PongResponse {
    pub timestamp: i64,
}

/// Convenience alias for `PongResponse`.
pub type Pong = PongResponse;

impl PongResponse {
    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            timestamp: reader.read_i64()?,
        })
    }
}

impl ClientboundPacket for PongResponse {
    const STATE: ProtocolState = ProtocolState::Status;
    const PACKET_ID: i32 = status::clientbound::PONG_RESPONSE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_i64(self.timestamp);
        Ok(())
    }
}

/// Decoded Status C2S packet with graceful unknown-packet skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusServerbound {
    StatusRequest(StatusRequest),
    PingRequest(PingRequest),
    Unknown { id: i32, payload: Bytes },
}

impl StatusServerbound {
    pub fn decode(packet_id: i32, payload: Bytes) -> ProtocolResult<Self> {
        match packet_id {
            StatusRequest::PACKET_ID => {
                let mut r = PacketReader::new(&payload);
                Ok(Self::StatusRequest(StatusRequest::decode(&mut r)?))
            }
            PingRequest::PACKET_ID => {
                let mut r = PacketReader::new(&payload);
                Ok(Self::PingRequest(PingRequest::decode(&mut r)?))
            }
            id => Ok(Self::Unknown { id, payload }),
        }
    }
}
