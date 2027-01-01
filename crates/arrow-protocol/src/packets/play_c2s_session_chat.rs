#![forbid(unsafe_code)]
//! Protocol 777 Play serverbound session/chat/ping bodies, not packet frames.
//! Outer and nested wire framing re-audited against pinned server-26.3.jar
//! SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
//! ArgumentSignatures list(8), Entry UTF8(16), MessageSignature 256 bytes,
//! LastSeenMessages.Update VAR_INT/fixedBitSet(20)/BYTE, RemoteChatSession
//! UUID/ProfilePublicKey (INSTANT, PUBLIC_KEY byteArray(512), byteArray(4096)).
//! DER/key/certificate/native signing semantics and live ABI admission
//! remain gated; wire field boundaries do not grant authentication.
use crate::{
    generated::packet_ids::play,
    packets::ServerboundPacket,
    state::ProtocolState,
    types::{
        DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError,
        ProtocolResult,
    },
};
use bytes::BytesMut;
use std::{collections::BTreeSet, fmt};
use uuid::Uuid;

pub const MAX_COMMAND_CHARS: usize = 256;
pub const MAX_ARGUMENTS: usize = 8;
pub const MAX_ARGUMENT_NAME_CHARS: usize = 16;
pub const MESSAGE_SIGNATURE_BYTES: usize = 256;
pub const LAST_SEEN_ACK_BYTES: usize = 3;
pub const LAST_SEEN_ACK_BITS: usize = 20;
pub const MAX_PUBLIC_KEY_DER: usize = 512;
pub const MAX_KEY_SIGNATURE: usize = 4096;
pub const MAX_COOKIE_BYTES: usize = 5120;
pub const MAX_CUSTOM_PAYLOAD_BYTES: usize = 32767; // DiscardedPayload fallback
const MAX_BRAND_PAYLOAD_BYTES: usize = DEFAULT_MAX_STRING_CHARS * 3 + 5;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Full native nested ABI acceptance remains false: byte framing alone is
/// not proof of valid DER/certificate, authenticated signature handling or
/// current end-to-end command admission. Do not turn this gate on from a
/// code-only audit.
pub const CURRENT_NESTED_CHAT_BYTECODE_COMPLETE: bool = false;
/// Native acceptance gate; pure codec tests are not live authorization.
/// Real crypto and native owner checks remain mandatory.
pub fn require_current_nested_chat_abi(packet_id: i32) -> ProtocolResult<()> {
    if !CURRENT_NESTED_CHAT_BYTECODE_COMPLETE
        && (packet_id == play::serverbound::CHAT_COMMAND_SIGNED
            || packet_id == play::serverbound::CHAT_SESSION_UPDATE)
    {
        return Err(invalid("current nested chat codec unverified", packet_id));
    }
    Ok(())
}

fn invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn limit(len: usize, max: usize) -> ProtocolResult<()> {
    if len > max {
        Err(ProtocolError::LengthExceedsLimit { len, max })
    } else {
        Ok(())
    }
}
fn end(r: &PacketReader<'_>, id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: id,
            remaining: r.remaining(),
        })
    }
}
fn body_limit(r: &PacketReader<'_>) -> ProtocolResult<()> {
    limit(r.remaining(), MAX_BODY_BYTES)
}
fn atomic(
    buf: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut staged = BytesMut::new();
    f(&mut PacketWriter::new(&mut staged))?;
    limit(staged.len(), MAX_BODY_BYTES)?;
    buf.extend_from_slice(&staged);
    Ok(())
}
/// Signed MC VarInt, not unsigned length. Reject fifth-byte overflow even if
/// generic Reader happened to truncate high bits. Canonical encode is minimal.
fn vi(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut x = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        x |= u32::from(b & 0x7f) << (i * 7);
        if b & 0x80 == 0 {
            return Ok(x as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(invalid(kind, v)) } else { Ok(v) }
}
fn len(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let v = vi(r)?;
    if v < 0 {
        return Err(ProtocolError::NegativeLength(v));
    }
    let n = v as usize;
    limit(n, max)?;
    Ok(n)
}
fn write_len(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    limit(n, max.min(i32::MAX as usize))?;
    w.write_varint(n as i32);
    Ok(())
}
fn prefixed(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<Vec<u8>> {
    let n = len(r, max)?;
    Ok(r.read_bytes(n)?.to_vec())
}
fn write_prefixed(w: &mut PacketWriter<'_>, b: &[u8], max: usize) -> ProtocolResult<()> {
    write_len(w, b.len(), max)?;
    w.write_slice(b);
    Ok(())
}
fn fixed<const N: usize>(r: &mut PacketReader<'_>) -> ProtocolResult<[u8; N]> {
    let mut a = [0; N];
    a.copy_from_slice(r.read_bytes(N)?);
    Ok(a)
}
/// Java readUtf bound is UTF-16 code units + max 3*n encoded bytes, not
/// Unicode scalar count. Enforce before cloning, preserve exact text.
fn utf_check(s: &str, max: usize) -> ProtocolResult<()> {
    let bytes = s.len();
    let units = s.encode_utf16().count();
    let max_bytes = max
        .checked_mul(3)
        .ok_or(ProtocolError::LengthExceedsLimit {
            len: max,
            max: usize::MAX / 3,
        })?;
    if bytes > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: bytes,
            max: max_bytes,
            max_chars: max,
        });
    }
    if units > max {
        return Err(ProtocolError::StringTooLong {
            len: units,
            max,
            max_chars: max,
        });
    }
    Ok(())
}
fn utf(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let cap = max
        .checked_mul(3)
        .ok_or(ProtocolError::LengthExceedsLimit {
            len: max,
            max: usize::MAX / 3,
        })?;
    let n = len(r, cap)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    utf_check(s, max)?;
    Ok(s.to_owned())
}
fn write_utf(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    utf_check(s, max)?;
    write_len(w, s.len(), max * 3)?;
    w.write_slice(s.as_bytes());
    Ok(())
}
fn read_id(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    let s = utf(r, DEFAULT_MAX_STRING_CHARS)?;
    // Don't reflect arbitrary invalid identifier text into packet logs.
    Identifier::parse(&s).map_err(|_| ProtocolError::InvalidIdentifier("<redacted>".into()))
}
fn write_id(w: &mut PacketWriter<'_>, id: &Identifier) -> ProtocolResult<()> {
    utf_check(id.as_str(), DEFAULT_MAX_STRING_CHARS)?;
    w.write_identifier(id)
}
// Strict local canonical nullable flag; don't interpret other values as true.
fn strict_flag(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(invalid("nullable boolean", i32::from(n))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatAckC2S {
    pub offset: i32,
}
impl ChatAckC2S {
    // Prior supplied schema requires nonnegative semantic offset; native
    // must also bind it to actual tracked last-seen window, not trust count.
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            offset: nonnegative(vi(r)?, "chat_ack offset")?,
        })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(nonnegative(self.offset, "chat_ack offset")?);
        Ok(())
    }
}
impl ChatAckC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CHAT_ACK)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for ChatAckC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHAT_ACK;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ChatCommandSignedC2S {
    pub command: String,
    pub timestamp_ms: i64,
    pub salt: i64,
    pub argument_signatures: Vec<(String, [u8; MESSAGE_SIGNATURE_BYTES])>,
    pub last_seen_offset: i32,
    pub last_seen_ack_bitset: [u8; LAST_SEEN_ACK_BYTES],
    pub last_seen_checksum: u8,
}
impl fmt::Debug for ChatCommandSignedC2S {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatCommandSignedC2S")
            .field("command_bytes", &self.command.len())
            .field("argument_count", &self.argument_signatures.len())
            .finish_non_exhaustive()
    }
}
impl ChatCommandSignedC2S {
    fn validate(&self) -> ProtocolResult<()> {
        utf_check(&self.command, MAX_COMMAND_CHARS)?;
        limit(self.argument_signatures.len(), MAX_ARGUMENTS)?;
        let mut names = BTreeSet::new();
        for (n, _) in &self.argument_signatures {
            utf_check(n, MAX_ARGUMENT_NAME_CHARS)?;
            // Stricter local ambiguity rejection: don't let a verifier choose
            // between two signatures for the same named argument.
            if !names.insert(n.as_str()) {
                return Err(invalid("duplicate signed argument name", 0));
            }
        }
        nonnegative(self.last_seen_offset, "last_seen offset")?;
        // 20 bits, LSB first in three fixed bytes. Reject nonzero unused bits.
        if self.last_seen_ack_bitset[2] & 0xf0 != 0 {
            return Err(invalid(
                "last_seen 20-bit padding",
                i32::from(self.last_seen_ack_bitset[2]),
            ));
        }
        Ok(())
    }
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Official signed command composite + nested list/entry/signature/ack.
        // No extra length on signature or fixed bitset; local command cap.
        let command = utf(r, MAX_COMMAND_CHARS)?;
        let timestamp_ms = r.read_i64()?;
        let salt = r.read_i64()?;
        let n = len(r, MAX_ARGUMENTS)?;
        let mut argument_signatures = Vec::with_capacity(n);
        for _ in 0..n {
            argument_signatures.push((
                utf(r, MAX_ARGUMENT_NAME_CHARS)?,
                fixed::<MESSAGE_SIGNATURE_BYTES>(r)?,
            ));
        }
        let last_seen_offset = nonnegative(vi(r)?, "last_seen offset")?;
        let p = Self {
            command,
            timestamp_ms,
            salt,
            argument_signatures,
            last_seen_offset,
            last_seen_ack_bitset: fixed::<LAST_SEEN_ACK_BYTES>(r)?,
            last_seen_checksum: r.read_u8()?,
        };
        p.validate()?;
        Ok(p)
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.validate()?;
        write_utf(w, &self.command, MAX_COMMAND_CHARS)?;
        w.write_i64(self.timestamp_ms);
        w.write_i64(self.salt);
        write_len(w, self.argument_signatures.len(), MAX_ARGUMENTS)?;
        for (n, sig) in &self.argument_signatures {
            write_utf(w, n, MAX_ARGUMENT_NAME_CHARS)?;
            w.write_slice(sig);
        }
        w.write_varint(self.last_seen_offset);
        w.write_slice(&self.last_seen_ack_bitset);
        w.write_u8(self.last_seen_checksum);
        Ok(())
    }
}
impl ChatCommandSignedC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CHAT_COMMAND_SIGNED)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for ChatCommandSignedC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHAT_COMMAND_SIGNED;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ChatSessionUpdateC2S {
    pub session_id: Uuid,
    pub expires_at_ms: i64,
    pub public_key_der: Vec<u8>,
    pub key_signature: Vec<u8>,
}
impl fmt::Debug for ChatSessionUpdateC2S {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatSessionUpdateC2S")
            .field("key_len", &self.public_key_der.len())
            .field("signature_len", &self.key_signature.len())
            .finish_non_exhaustive()
    }
}
impl ChatSessionUpdateC2S {
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Official RemoteChatSession.Data UUID + ProfilePublicKey.Data;
        // INSTANT milliseconds, length-prefixed PUBLIC_KEY(512) and
        // byteArray(4096). Raw DER preservation is not key verification.
        Ok(Self {
            session_id: r.read_uuid()?,
            expires_at_ms: r.read_i64()?,
            public_key_der: prefixed(r, MAX_PUBLIC_KEY_DER)?,
            key_signature: prefixed(r, MAX_KEY_SIGNATURE)?,
        })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        limit(self.public_key_der.len(), MAX_PUBLIC_KEY_DER)?;
        limit(self.key_signature.len(), MAX_KEY_SIGNATURE)?;
        w.write_uuid(&self.session_id);
        w.write_i64(self.expires_at_ms);
        write_prefixed(w, &self.public_key_der, MAX_PUBLIC_KEY_DER)?;
        write_prefixed(w, &self.key_signature, MAX_KEY_SIGNATURE)
    }
}
impl ChatSessionUpdateC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CHAT_SESSION_UPDATE)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for ChatSessionUpdateC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHAT_SESSION_UPDATE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientTickEndC2S;
impl ClientTickEndC2S {
    fn read_fields(_: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
    fn write_fields(&self, _: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CLIENT_TICK_END)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for ClientTickEndC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CLIENT_TICK_END;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfigurationAcknowledgedC2S;
impl ConfigurationAcknowledgedC2S {
    fn read_fields(_: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
    fn write_fields(&self, _: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CONFIGURATION_ACKNOWLEDGED)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for ConfigurationAcknowledgedC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CONFIGURATION_ACKNOWLEDGED;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CookieResponseC2S {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}
impl fmt::Debug for CookieResponseC2S {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieResponseC2S")
            .field("payload_len", &self.payload.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}
impl CookieResponseC2S {
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Official readIdentifier/readNullable and ClientboundStoreCookiePacket
        // PAYLOAD_STREAM_CODEC=ByteBufCodecs.byteArray(5120).
        let key = read_id(r)?;
        let payload = if strict_flag(r)? {
            Some(prefixed(r, MAX_COOKIE_BYTES)?)
        } else {
            None
        };
        Ok(Self { key, payload })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_id(w, &self.key)?;
        w.write_bool(self.payload.is_some());
        if let Some(v) = &self.payload {
            write_prefixed(w, v, MAX_COOKIE_BYTES)?;
        }
        Ok(())
    }
}
impl CookieResponseC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::COOKIE_RESPONSE)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for CookieResponseC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::COOKIE_RESPONSE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

/// The actual common dispatcher registers BrandPayload (UTF8(32767))
/// and otherwise uses the 32767-byte DiscardedPayload fallback. Keep the
/// outer opaque envelope for explicit registered native dispatch; do not
/// treat unknown channels as an authorized action. A complete valid Brand
/// may exceed the fallback byte budget, but only its own bounded codec
/// may admit that. The exact registered boundary validates Brand framing.
#[derive(Clone, PartialEq, Eq)]
pub struct CustomPayloadC2S {
    channel: Identifier,
    data: Vec<u8>,
}
impl fmt::Debug for CustomPayloadC2S {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomPayloadC2S")
            .field("payload_len", &self.data.len())
            .finish_non_exhaustive()
    }
}
impl CustomPayloadC2S {
    fn validate_brand(data: &[u8]) -> ProtocolResult<()> {
        let mut r = PacketReader::new(data);
        drop(utf(&mut r, DEFAULT_MAX_STRING_CHARS)?);
        end(&r, Self::PACKET_ID)
    }
    fn envelope_limit(channel: &Identifier, data: &[u8]) -> ProtocolResult<()> {
        if data.len() <= MAX_CUSTOM_PAYLOAD_BYTES {
            return Ok(());
        }
        if channel.as_str() != "minecraft:brand" {
            return limit(data.len(), MAX_CUSTOM_PAYLOAD_BYTES);
        }
        limit(data.len(), MAX_BRAND_PAYLOAD_BYTES)?;
        Self::validate_brand(data)
    }
    pub fn new_envelope(channel: Identifier, data: Vec<u8>) -> ProtocolResult<Self> {
        Self::envelope_limit(&channel, &data)?;
        utf_check(channel.as_str(), DEFAULT_MAX_STRING_CHARS)?;
        Ok(Self { channel, data })
    }
    pub fn channel(&self) -> &Identifier {
        &self.channel
    }
    pub fn payload_len(&self) -> usize {
        self.data.len()
    }
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let channel = read_id(r)?;
        let n = r.remaining();
        let data = r.read_bytes(n)?;
        Self::envelope_limit(&channel, data)?;
        Ok(Self {
            channel,
            data: data.to_vec(),
        })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Self::envelope_limit(&self.channel, &self.data)?;
        write_id(w, &self.channel)?;
        w.write_slice(&self.data);
        Ok(())
    }
    /// Native caller FIRST checks authenticated connection/phase + plugin
    /// namespace and registered EXACT channel codec. No default decoder.
    /// Validate actual BrandPayload UTF8 at the registered boundary before
    /// a caller can treat its opaque bytes as complete. Decoder remains pure.
    pub fn decode_registered<T>(
        &self,
        expected: &Identifier,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) -> ProtocolResult<T> {
        if self.channel.as_str() != expected.as_str() {
            return Err(invalid(
                "unregistered custom payload channel",
                Self::PACKET_ID,
            ));
        }
        if self.channel.as_str() == "minecraft:brand" {
            Self::validate_brand(&self.data)?;
        }
        let mut r = PacketReader::new(&self.data);
        let value = decode(&mut r)?;
        end(&r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl CustomPayloadC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::CUSTOM_PAYLOAD)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for CustomPayloadC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CUSTOM_PAYLOAD;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PingRequestC2S {
    pub time: i64,
}
impl PingRequestC2S {
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            time: r.read_i64()?,
        })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_i64(self.time);
        Ok(())
    }
}
impl PingRequestC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::PING_REQUEST)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for PingRequestC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PING_REQUEST;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PongC2S {
    pub id: i32,
}
impl PongC2S {
    fn read_fields(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self { id: r.read_i32()? })
    }
    fn write_fields(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_i32(self.id);
        Ok(())
    }
}
impl PongC2S {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_limit(r)?;
        let p = Self::read_fields(r)?;
        end(r, play::serverbound::PONG)?;
        Ok(p)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.write_fields(w))
    }
}
impl ServerboundPacket for PongC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PONG;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}

// Native acceptance (NOT this wire parser):
// - Keep require_current_nested_chat_abi for signed command/session live
//   admission pending cryptographic and actual native owner verification:
// - ChatAck & signed command: exact pending last-seen offset/bitset/checksum,
//   profile/session/key issuer+expiry, canonical signed bytes per named
//   argument, complete expected argument set, replay/salt/timestamp/chain,
//   permissions. Never downgrade signed command to unsigned on failure.
// - ChatSessionUpdate: validate actual key certificate, player identity,
//   connection membership and session rotation policy. No plaintext key logs.
// - CookieResponse: exact active connection/requested namespaced key + sole
//   outstanding challenge, one-time correlate, stale response rejected.
// - ClientTickEnd is not authority to advance unrestricted server simulation.
// - ConfigurationAcknowledged valid only for pending server-initiated Play
//   reconfiguration; state transition + generation update native.
// - Ping/Pong: matched outstanding request/ID and rate limit, not identity proof.

#[cfg(test)]
mod tests {
    use super::*;
    fn id(path: &str) -> Identifier {
        Identifier::new("test", path).unwrap()
    }
    fn cmd() -> ChatCommandSignedC2S {
        ChatCommandSignedC2S {
            command: "x".into(),
            timestamp_ms: 1,
            salt: -2,
            argument_signatures: vec![("a".into(), [0x5a; MESSAGE_SIGNATURE_BYTES])],
            last_seen_offset: 1,
            last_seen_ack_bitset: [1, 0, 15],
            last_seen_checksum: 0x77,
        }
    }
    fn session() -> ChatSessionUpdateC2S {
        ChatSessionUpdateC2S {
            session_id: Uuid::from_u128(1),
            expires_at_ms: 123456,
            public_key_der: vec![0x11; MAX_PUBLIC_KEY_DER],
            key_signature: vec![0x22; MAX_KEY_SIGNATURE],
        }
    }
    macro_rules! rt {
        ($t:ty,$v:expr) => {{
            let x = $v;
            let mut b = BytesMut::new();
            x.encode_body(&mut b).unwrap();
            let mut r = PacketReader::new(&b);
            let y = <$t as ServerboundPacket>::decode(&mut r).unwrap();
            assert_eq!(x, y);
            assert!(r.is_empty());
            let mut again = BytesMut::new();
            y.encode_body(&mut again).unwrap();
            assert_eq!(again, b);
            b
        }};
    }
    #[test]
    fn chat_ack_roundtrip() {
        let b = rt!(ChatAckC2S, ChatAckC2S { offset: 128 });
        assert_eq!(&b[..], &[0x80, 1]);
        assert!(
            ChatAckC2S::decode(&mut PacketReader::new(&[0xff, 0xff, 0xff, 0xff, 0x0f])).is_err()
        );
    }
    #[test]
    fn signed_command_roundtrip_golden() {
        let b = rt!(ChatCommandSignedC2S, cmd());
        assert_eq!(&b[..2], &[1, b'x']);
        assert_eq!(&b[2..10], &1i64.to_be_bytes());
        assert_eq!(&b[10..18], &(-2i64).to_be_bytes());
        assert_eq!(&b[18..21], &[1, 1, b'a']);
        assert_eq!(&b[21..277], &[0x5a; 256]);
        assert_eq!(&b[277..], &[1, 1, 0, 15, 0x77]); // no extra signature or ack length
    }
    #[test]
    fn chat_session_roundtrip_and_caps() {
        let b = rt!(ChatSessionUpdateC2S, session());
        assert_eq!(&b[..16], Uuid::from_u128(1).as_bytes());
        assert_eq!(&b[16..24], &123456i64.to_be_bytes());
        assert_eq!(&b[24..26], &[0x80, 4]); // 512
        assert_eq!(&b[538..540], &[0x80, 0x20]); // 4096
        let mut s = session();
        s.public_key_der.push(0);
        let mut out = BytesMut::from(&b"unchanged"[..]);
        assert!(s.encode_body(&mut out).is_err());
        assert_eq!(&out[..], b"unchanged");
    }
    #[test]
    fn tick_end_unit() {
        assert!(rt!(ClientTickEndC2S, ClientTickEndC2S).is_empty());
        assert!(matches!(
            ClientTickEndC2S::decode(&mut PacketReader::new(&[0])),
            Err(ProtocolError::TrailingBytes {
                packet_id: 13,
                remaining: 1
            })
        ));
    }
    #[test]
    fn configuration_ack_unit() {
        assert!(rt!(ConfigurationAcknowledgedC2S, ConfigurationAcknowledgedC2S).is_empty());
        assert!(matches!(
            ConfigurationAcknowledgedC2S::decode(&mut PacketReader::new(&[1])),
            Err(ProtocolError::TrailingBytes {
                packet_id: 16,
                remaining: 1
            })
        ));
    }
    #[test]
    fn cookie_nullable_distinct_and_cap() {
        let none = rt!(
            CookieResponseC2S,
            CookieResponseC2S {
                key: id("k"),
                payload: None
            }
        );
        let empty = rt!(
            CookieResponseC2S,
            CookieResponseC2S {
                key: id("k"),
                payload: Some(vec![])
            }
        );
        assert_eq!(&none[..], &[6, b't', b'e', b's', b't', b':', b'k', 0]);
        assert_ne!(none, empty);
        assert_eq!(&empty[7..], &[1, 0]);
        let _ = rt!(
            CookieResponseC2S,
            CookieResponseC2S {
                key: id("k"),
                payload: Some(vec![0x33; MAX_COOKIE_BYTES])
            }
        );
        let mut bad = none.to_vec();
        bad[7] = 2;
        assert!(CookieResponseC2S::decode(&mut PacketReader::new(&bad)).is_err());
    }
    #[test]
    fn custom_terminal_envelope_and_exact_inner() {
        let p = CustomPayloadC2S::new_envelope(id("channel"), vec![0, 1, 255]).unwrap();
        let b = rt!(CustomPayloadC2S, p.clone());
        assert_eq!(b[0], 12);
        assert_eq!(b.len(), 16);
        assert_eq!(&b[b.len() - 3..], &[0, 1, 255]); // no len prefix
        assert_eq!(
            p.decode_registered(&id("channel"), |r| Ok(r.read_bytes(3)?.to_vec()))
                .unwrap(),
            vec![0, 1, 255]
        );
        assert!(
            p.decode_registered(&id("channel"), |r| r.read_u8())
                .is_err()
        );
        assert!(p.decode_registered(&id("wrong"), |_| Ok(())).is_err());
        let _ = rt!(
            CustomPayloadC2S,
            CustomPayloadC2S::new_envelope(id("c"), vec![3; MAX_CUSTOM_PAYLOAD_BYTES]).unwrap()
        );
        assert!(
            CustomPayloadC2S::new_envelope(id("c"), vec![0; MAX_CUSTOM_PAYLOAD_BYTES + 1]).is_err()
        );
    }
    #[test]
    fn ping_request_long_be() {
        let time = -0x0102030405060708i64;
        let b = rt!(PingRequestC2S, PingRequestC2S { time });
        assert_eq!(&b[..], &time.to_be_bytes());
        assert!(PingRequestC2S::decode(&mut PacketReader::new(&b[..7])).is_err());
        let mut b = b.to_vec();
        b.push(0);
        assert!(matches!(
            PingRequestC2S::decode(&mut PacketReader::new(&b)),
            Err(ProtocolError::TrailingBytes {
                packet_id: 38,
                remaining: 1
            })
        ));
    }
    #[test]
    fn pong_int_be() {
        let id = -0x01020304i32;
        let b = rt!(PongC2S, PongC2S { id });
        assert_eq!(&b[..], &id.to_be_bytes());
        assert!(PongC2S::decode(&mut PacketReader::new(&b[..3])).is_err());
    }
    #[test]
    fn malformed_signed_arg_and_utf16() {
        let mut p = cmd();
        p.last_seen_ack_bitset[2] = 0x10;
        assert!(p.encode_body(&mut BytesMut::new()).is_err());
        let mut p = cmd();
        p.argument_signatures.push(p.argument_signatures[0].clone());
        assert!(p.encode_body(&mut BytesMut::new()).is_err());
        let mut p = cmd();
        p.command = "😀".repeat(128);
        let _ = rt!(ChatCommandSignedC2S, p.clone());
        p.command.push('😀');
        assert!(p.encode_body(&mut BytesMut::new()).is_err());
        let mut b = BytesMut::new();
        cmd().encode_body(&mut b).unwrap();
        b.truncate(21 + 255);
        assert!(ChatCommandSignedC2S::decode(&mut PacketReader::new(&b)).is_err());
        let mut b = BytesMut::new();
        let mut w = PacketWriter::new(&mut b);
        write_utf(&mut w, "x", MAX_COMMAND_CHARS).unwrap();
        w.write_i64(0);
        w.write_i64(0);
        w.write_varint(9);
        assert!(matches!(
            ChatCommandSignedC2S::decode(&mut PacketReader::new(&b)),
            Err(ProtocolError::LengthExceedsLimit { len: 9, max: 8 })
        ));
    }
    #[test]
    fn malicious_lengths_and_varint_overflow() {
        assert!(matches!(
            ChatAckC2S::decode(&mut PacketReader::new(&[0x80, 0x80, 0x80, 0x80, 0x10])),
            Err(ProtocolError::VarIntTooLong)
        ));
        let mut b = BytesMut::new();
        let mut w = PacketWriter::new(&mut b);
        w.write_uuid(&Uuid::from_u128(1));
        w.write_i64(0);
        w.write_varint(513);
        assert!(matches!(
            ChatSessionUpdateC2S::decode(&mut PacketReader::new(&b)),
            Err(ProtocolError::LengthExceedsLimit { len: 513, max: 512 })
        ));
        let mut b = BytesMut::new();
        let mut w = PacketWriter::new(&mut b);
        write_id(&mut w, &id("k")).unwrap();
        w.write_bool(true);
        w.write_varint(5121);
        assert!(matches!(
            CookieResponseC2S::decode(&mut PacketReader::new(&b)),
            Err(ProtocolError::LengthExceedsLimit {
                len: 5121,
                max: 5120
            })
        ));
        let mut b = BytesMut::new();
        let mut w = PacketWriter::new(&mut b);
        write_id(&mut w, &id("c")).unwrap();
        w.write_slice(&vec![0; 32768]);
        assert!(matches!(
            CustomPayloadC2S::decode(&mut PacketReader::new(&b)),
            Err(ProtocolError::LengthExceedsLimit {
                len: 32768,
                max: 32767
            })
        ));
    }
    #[test]
    fn ids_and_redaction() {
        assert!(require_current_nested_chat_abi(ChatCommandSignedC2S::PACKET_ID).is_err());
        assert!(require_current_nested_chat_abi(ChatSessionUpdateC2S::PACKET_ID).is_err());
        assert_eq!(
            [
                ChatAckC2S::PACKET_ID,
                ChatCommandSignedC2S::PACKET_ID,
                ChatSessionUpdateC2S::PACKET_ID,
                ClientTickEndC2S::PACKET_ID,
                ConfigurationAcknowledgedC2S::PACKET_ID,
                CookieResponseC2S::PACKET_ID,
                CustomPayloadC2S::PACKET_ID,
                PingRequestC2S::PACKET_ID,
                PongC2S::PACKET_ID
            ],
            [6, 8, 10, 13, 16, 21, 22, 38, 45]
        );
        let mut c = cmd();
        c.command = "synthetic-private-marker".into();
        assert!(!format!("{c:?}").contains("synthetic-private-marker"));
        let p = CookieResponseC2S {
            key: id("private"),
            payload: Some(vec![42, 43]),
        };
        assert!(!format!("{p:?}").contains("42, 43"));
        assert!(!format!("{:?}", session()).contains("17, 17"));
    }

    #[test]
    fn s11k_play_c2s_session_chat_and_chat_commands_263_roundtrip() {
        use crate::packets::chat_commands::{ChatMessage, CommandSuggestion};
        assert_eq!(
            [
                ChatAckC2S::PACKET_ID,
                ChatCommandSignedC2S::PACKET_ID,
                ChatMessage::PACKET_ID,
                ChatSessionUpdateC2S::PACKET_ID,
                ClientTickEndC2S::PACKET_ID,
                CommandSuggestion::PACKET_ID,
                ConfigurationAcknowledgedC2S::PACKET_ID,
                CookieResponseC2S::PACKET_ID,
                CustomPayloadC2S::PACKET_ID,
                PingRequestC2S::PACKET_ID,
                PongC2S::PACKET_ID
            ],
            [6, 8, 9, 10, 13, 15, 16, 21, 22, 38, 45]
        );
        let signed = ChatCommandSignedC2S {
            command: "say hi".into(),
            timestamp_ms: 3,
            salt: -4,
            argument_signatures: vec![("message".into(), [0xa5; 256])],
            last_seen_offset: 128,
            last_seen_ack_bitset: [0x01, 0x80, 0x08],
            last_seen_checksum: 0x81,
        };
        let bytes = rt!(ChatCommandSignedC2S, signed.clone());
        let mut expected = vec![6];
        expected.extend_from_slice(b"say hi");
        expected.extend_from_slice(&3i64.to_be_bytes());
        expected.extend_from_slice(&(-4i64).to_be_bytes());
        expected.extend_from_slice(&[1, 7]);
        expected.extend_from_slice(b"message");
        expected.extend_from_slice(&[0xa5; 256]);
        expected.extend_from_slice(&[0x80, 1, 0x01, 0x80, 0x08, 0x81]);
        assert_eq!(bytes.as_ref(), expected.as_slice());
        // Signature/key bytes are wire framing fixtures, not valid crypto.
        assert!(require_current_nested_chat_abi(ChatCommandSignedC2S::PACKET_ID).is_err());
        assert!(require_current_nested_chat_abi(ChatSessionUpdateC2S::PACKET_ID).is_err());
        let chat = ChatMessage {
            message: "x".into(),
            timestamp: 1,
            salt: -1,
            signature: None,
            message_count: 0,
            acknowledged: [0; 3],
            checksum: 2,
        };
        let mut bytes = BytesMut::new();
        chat.encode_body(&mut bytes).unwrap();
        let mut expected = vec![1, b'x'];
        expected.extend_from_slice(&1i64.to_be_bytes());
        expected.extend_from_slice(&(-1i64).to_be_bytes());
        expected.extend_from_slice(&[0, 0, 0, 0, 0, 2]);
        assert_eq!(bytes.as_ref(), expected.as_slice());
        assert_eq!(
            ChatMessage::decode(&mut PacketReader::new(&bytes)).unwrap(),
            chat
        );
        let suggestion = CommandSuggestion {
            transaction_id: 300,
            command: "x".repeat(32_500),
        };
        bytes.clear();
        suggestion.encode_body(&mut bytes).unwrap();
        assert_eq!(
            CommandSuggestion::decode(&mut PacketReader::new(&bytes)).unwrap(),
            suggestion
        );
        // Brand is its own verified UTF8 codec, not the 32767-byte
        // unknown/discarded channel fallback. This valid payload exceeds
        // that fallback but remains within the registered Brand bound.
        let brand = Identifier::minecraft("brand").unwrap();
        let value = "😀".repeat(8192);
        let mut inner = BytesMut::new();
        write_utf(
            &mut PacketWriter::new(&mut inner),
            &value,
            DEFAULT_MAX_STRING_CHARS,
        )
        .unwrap();
        assert!(inner.len() > MAX_CUSTOM_PAYLOAD_BYTES);
        let registered = CustomPayloadC2S::new_envelope(brand.clone(), inner.to_vec()).unwrap();
        let bytes = rt!(CustomPayloadC2S, registered);
        let decoded = CustomPayloadC2S::decode(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(
            decoded
                .decode_registered(&brand, |r| utf(r, DEFAULT_MAX_STRING_CHARS))
                .unwrap(),
            value
        );
        assert!(CustomPayloadC2S::new_envelope(id("channel"), inner.to_vec()).is_err());
        let invalid = CustomPayloadC2S::new_envelope(brand.clone(), vec![1, b'x', 0]).unwrap();
        assert!(
            invalid
                .decode_registered(&brand, |r| Ok(r.read_bytes(r.remaining())?.to_vec()))
                .is_err()
        );
    }
}
