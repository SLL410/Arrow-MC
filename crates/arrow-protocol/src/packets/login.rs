//! Login phase packets (`ProtocolState::Login`).

use bytes::{Bytes, BytesMut};
use uuid::Uuid;

use crate::generated::packet_ids::login;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};

/// C2S `login/serverbound/minecraft:hello` (Login Start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginHello {
    pub username: String,
    pub player_uuid: Uuid,
}

impl LoginHello {
    pub const MAX_USERNAME_CHARS: usize = 16;

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_string(&self.username, Self::MAX_USERNAME_CHARS)?;
        w.write_uuid(&self.player_uuid);
        Ok(())
    }
}

impl ServerboundPacket for LoginHello {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::serverbound::HELLO;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let username = reader.read_string(Self::MAX_USERNAME_CHARS)?;
        let player_uuid = reader.read_uuid()?;
        Ok(Self {
            username,
            player_uuid,
        })
    }
}

/// S2C `login/clientbound/minecraft:hello` (Encryption Request).
///
/// Verified against Minecraft 26.3 `ClientboundHelloPacket`:
/// `server_id` (`Utf8 <= 20`), `public_key` (`ByteArray`), `verify_token` (`ByteArray`),
/// `should_authenticate` (`bool`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginEncryptionRequest {
    pub server_id: String,
    pub public_key: Vec<u8>,
    pub verify_token: Vec<u8>,
    pub should_authenticate: bool,
}

impl LoginEncryptionRequest {
    pub const MAX_SERVER_ID_CHARS: usize = 20;
    // Local bounded admission policy; the official ByteArray layout remains
    // unchanged. The native RSA owner validates the actual key/token lengths.
    pub const MAX_PUBLIC_KEY_BYTES: usize = 4096;
    pub const MAX_TOKEN_BYTES: usize = 256;

    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let server_id = reader.read_string(Self::MAX_SERVER_ID_CHARS)?;
        let public_key = reader
            .read_prefixed_bytes(Self::MAX_PUBLIC_KEY_BYTES)?
            .to_vec();
        let verify_token = reader.read_prefixed_bytes(Self::MAX_TOKEN_BYTES)?.to_vec();
        let should_authenticate = reader.read_bool()?;
        Ok(Self {
            server_id,
            public_key,
            verify_token,
            should_authenticate,
        })
    }
}

impl ClientboundPacket for LoginEncryptionRequest {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::HELLO;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        for (len, max) in [
            (self.public_key.len(), Self::MAX_PUBLIC_KEY_BYTES),
            (self.verify_token.len(), Self::MAX_TOKEN_BYTES),
        ] {
            if len > max {
                return Err(ProtocolError::LengthExceedsLimit { len, max });
            }
        }
        let mut body = BytesMut::new();
        let mut w = PacketWriter::new(&mut body);
        w.write_string(&self.server_id, Self::MAX_SERVER_ID_CHARS)?;
        w.write_prefixed_bytes(&self.public_key)?;
        w.write_prefixed_bytes(&self.verify_token)?;
        w.write_bool(self.should_authenticate);
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// C2S `login/serverbound/minecraft:key` (Encryption Response).
///
/// Verified against Minecraft 26.3 `ServerboundKeyPacket`:
/// `shared_secret` (`keybytes: ByteArray`), `verify_token` (`encryptedChallenge: ByteArray`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginKey {
    pub shared_secret: Vec<u8>,
    pub verify_token: Vec<u8>,
}

impl LoginKey {
    pub const MAX_CIPHERTEXT_BYTES: usize = 512;

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        for len in [self.shared_secret.len(), self.verify_token.len()] {
            if len > Self::MAX_CIPHERTEXT_BYTES {
                return Err(ProtocolError::LengthExceedsLimit {
                    len,
                    max: Self::MAX_CIPHERTEXT_BYTES,
                });
            }
        }
        let mut body = BytesMut::new();
        let mut w = PacketWriter::new(&mut body);
        w.write_prefixed_bytes(&self.shared_secret)?;
        w.write_prefixed_bytes(&self.verify_token)?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

impl ServerboundPacket for LoginKey {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::serverbound::KEY;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let shared_secret = reader
            .read_prefixed_bytes(Self::MAX_CIPHERTEXT_BYTES)?
            .to_vec();
        let verify_token = reader
            .read_prefixed_bytes(Self::MAX_CIPHERTEXT_BYTES)?
            .to_vec();
        Ok(Self {
            shared_secret,
            verify_token,
        })
    }
}

/// S2C `login/clientbound/minecraft:login_compression`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginCompression {
    /// Compression threshold in bytes; negative values disable compression.
    pub threshold: i32,
}

impl LoginCompression {
    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            threshold: reader.read_varint()?,
        })
    }
}

impl ClientboundPacket for LoginCompression {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::LOGIN_COMPRESSION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_varint(self.threshold);
        Ok(())
    }
}

/// Game profile property (e.g. player skin `"textures"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

/// S2C `login/clientbound/minecraft:login_finished` (Login Success).
///
/// Verified against Minecraft 26.3: encodes `GameProfile` (`uuid`, `username`, `properties`)
/// followed by a 16-byte `session_id` UUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFinished {
    pub uuid: Uuid,
    pub username: String,
    pub properties: Vec<GameProfileProperty>,
    /// Per-connection session UUID introduced in 26.3 (`ClientboundLoginFinishedPacket.sessionId`).
    pub session_id: Uuid,
}

impl LoginFinished {
    pub const MAX_PROPERTIES: usize = 16;

    pub fn new(
        uuid: Uuid,
        username: String,
        properties: Vec<GameProfileProperty>,
        session_id: Uuid,
    ) -> Self {
        Self {
            uuid,
            username,
            properties,
            session_id,
        }
    }

    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let uuid = reader.read_uuid()?;
        let username = reader.read_string(LoginHello::MAX_USERNAME_CHARS)?;
        let properties = reader.read_vec(Self::MAX_PROPERTIES, |r| {
            let name = r.read_string(64)?;
            let value = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
            let signature = r.read_option(|r2| r2.read_string(1024))?;
            Ok(GameProfileProperty {
                name,
                value,
                signature,
            })
        })?;
        let session_id = reader.read_uuid()?;
        Ok(Self {
            uuid,
            username,
            properties,
            session_id,
        })
    }
}

impl ClientboundPacket for LoginFinished {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::LOGIN_FINISHED;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        if self.properties.len() > Self::MAX_PROPERTIES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.properties.len(),
                max: Self::MAX_PROPERTIES,
            });
        }
        let mut body = BytesMut::new();
        let mut w = PacketWriter::new(&mut body);
        w.write_uuid(&self.uuid);
        w.write_string(&self.username, LoginHello::MAX_USERNAME_CHARS)?;
        w.write_varint(self.properties.len() as i32);
        for prop in &self.properties {
            w.write_string(&prop.name, 64)?;
            w.write_string(&prop.value, DEFAULT_MAX_STRING_CHARS)?;
            match &prop.signature {
                Some(sig) => {
                    w.write_bool(true);
                    w.write_string(sig, 1024)?;
                }
                None => w.write_bool(false),
            }
        }
        w.write_uuid(&self.session_id);
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// C2S `login/serverbound/minecraft:login_acknowledged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoginAcknowledged;

impl LoginAcknowledged {
    pub fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

impl ServerboundPacket for LoginAcknowledged {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::serverbound::LOGIN_ACKNOWLEDGED;

    fn decode(_reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
}

/// S2C `login/clientbound/minecraft:login_disconnect`.
///
/// Verified against Minecraft 26.3: encodes reason as a lenient JSON text component string (max 262,144 chars).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginDisconnect {
    pub reason_json: String,
}

impl LoginDisconnect {
    pub const MAX_REASON_CHARS: usize = 262_144;

    pub fn plain(message: &str) -> Self {
        let json = serde_json::json!({ "text": message }).to_string();
        Self { reason_json: json }
    }

    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            reason_json: reader.read_string(Self::MAX_REASON_CHARS)?,
        })
    }
}

impl ClientboundPacket for LoginDisconnect {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::LOGIN_DISCONNECT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_string(&self.reason_json, Self::MAX_REASON_CHARS)
    }
}

/// Decoded Login C2S packet with graceful unknown-packet skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginServerbound {
    Hello(LoginHello),
    Key(LoginKey),
    LoginAcknowledged(LoginAcknowledged),
    Unknown { id: i32, payload: Bytes },
}

impl LoginServerbound {
    pub fn decode(packet_id: i32, payload: Bytes) -> ProtocolResult<Self> {
        let mut r = PacketReader::new(&payload);
        let decoded: ProtocolResult<Self> = match packet_id {
            LoginHello::PACKET_ID => Ok(Self::Hello(LoginHello::decode(&mut r)?)),
            LoginKey::PACKET_ID => Ok(Self::Key(LoginKey::decode(&mut r)?)),
            LoginAcknowledged::PACKET_ID => {
                Ok(Self::LoginAcknowledged(LoginAcknowledged::decode(&mut r)?))
            }
            id => return Ok(Self::Unknown { id, payload }),
        };
        let decoded = decoded?;
        if !r.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id,
                remaining: r.remaining(),
            });
        }
        Ok(decoded)
    }
}

#[cfg(test)]
mod login_config_777_tests {
    use super::*;
    use crate::packet_catalog_phase::phase_wire_matrix_report;

    #[test]
    fn login_packet_ids_and_roundtrip() {
        assert_eq!(crate::state::PROTOCOL_VERSION, 777);
        let report_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../generated/reports/packets.json");
        let official: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(report_path).expect("pinned official packet report"),
        )
        .unwrap();
        let phase = &official["login"];
        assert_eq!(phase["clientbound"].as_object().unwrap().len(), 6);
        assert_eq!(phase["serverbound"].as_object().unwrap().len(), 5);
        let audit = phase_wire_matrix_report().expect("existing real body/frame witness matrix");
        let cases: Vec<_> = audit
            .cases
            .iter()
            .filter(|c| c.packet.state == ProtocolState::Login)
            .collect();
        assert_eq!(cases.len(), 11);
        for c in cases {
            assert_eq!(
                phase[c.packet.direction][c.packet.name]["protocol_id"].as_i64(),
                Some(i64::from(c.packet.id)),
                "{}",
                c.packet.name
            );
            assert!(c.checks.body_samples > 0, "{}", c.packet.name);
            assert!(
                c.checks.frame_roundtrips >= 3 * c.checks.body_samples,
                "{}",
                c.packet.name
            );
            assert_eq!(
                c.checks.frame_roundtrips, c.checks.incomplete_frame_holds,
                "{}",
                c.packet.name
            );
            println!(
                "{} {} {} {:?} {:?}",
                c.packet.direction, c.packet.id, c.packet.name, c.coverage, c.checks
            );
        }

        // Java UUID.nameUUIDFromBytes("OfflinePlayer:Notch") independently
        // known vector; client-supplied UUID is not the offline identity.
        assert_eq!(
            crate::types::offline_player_uuid("Notch").to_string(),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
    }
}
