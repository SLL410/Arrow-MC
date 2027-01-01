#![forbid(unsafe_code)]
//! Configuration protocol 777 packet bodies, NOT transport/framing. Caller
//! must pass exactly ONE length-delimited packet body (no packet ID, no next
//! packet). This module does not grant cookie/channel/transfer/report access.
//! Pinned local inner 26.3 server jar SHA256
//! a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
//! Vanilla configuration registers BrandPayload and discards unknown channels.
//! Rich link components have a distinct structural/semantic validation boundary.
use crate::{
    generated::packet_ids::configuration,
    packets::{ClientboundPacket, ServerboundPacket},
    state::ProtocolState,
    types::{
        DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter,
        ProtocolError, ProtocolResult, varint_len,
    },
};
use bytes::BytesMut;
use std::collections::BTreeSet;

// Local admission budgets, NOT claims of Mojang's omitted default constants.
const MAX_BODY: usize = DEFAULT_MAX_ARRAY_LEN; // 1,048,576 supplied Rust limit
const MAX_POST_EFFECTS: usize = 4096;
const MAX_COOKIE_WIRE: usize = 5120 + 5;
const MAX_COOKIE_VALUE: usize = 5120; // StoreCookie.<clinit> @16 byteArray(5120)
const MAX_LINKS_WIRE: usize = MAX_BODY;
const MAX_LINKS_COUNT: usize = 1024; // local admission cap, Java list() unbounded int
const MAX_S2C_PAYLOAD: usize = MAX_BODY;
// Exact ServerboundCustomPayloadPacket.lambda$static$0 @1 sipush 32767,
// applicable to the DiscardedPayload fallback, NOT all registered codecs.
const MAX_C2S_DISCARDED: usize = 32_767;
// CustomReportDetails.<clinit> @5,@11,@17.
const MAX_REPORT_KEY: usize = 128;
const MAX_REPORT_VALUE: usize = 4096;
const MAX_REPORT_COUNT: usize = 32;
const MAX_UTF: usize = DEFAULT_MAX_STRING_CHARS;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn bounded(n: usize, max: usize) -> ProtocolResult<usize> {
    if n > max || n > i32::MAX as usize {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: max.min(i32::MAX as usize),
        })
    } else {
        Ok(n)
    }
}
fn start(r: &PacketReader<'_>) -> ProtocolResult<()> {
    bounded(r.remaining(), MAX_BODY).map(|_| ())
}
fn end(r: &PacketReader<'_>, id: i32) -> ProtocolResult<()> {
    let remaining = r.remaining();
    if remaining == 0 {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            remaining,
            packet_id: id,
        })
    }
}
// Reject noncanonical/overflowing VarInts at this ingress. This is a stricter
// local malformed-input policy, not a claim Java rejects all overlong encodings.
fn varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut v = 0u32;
    for i in 0..5usize {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(bad("configuration VarInt overflow", i32::from(b)));
        }
        v |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let result = v as i32;
            if varint_len(result) != i + 1 {
                return Err(bad("configuration noncanonical VarInt", result));
            }
            return Ok(result);
        }
    }
    Err(bad("configuration VarInt length", 5))
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bounded(n as usize, max)
}
fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    w.write_varint(bounded(n, max)? as i32);
    Ok(())
}
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        x => Err(bad("configuration boolean", i32::from(x))),
    }
}
fn utf_len(s: &str, max: usize) -> ProtocolResult<()> {
    // Java String.length is UTF-16 code units, not Rust Unicode scalar count.
    bounded(s.len(), max.saturating_mul(3))?;
    bounded(s.encode_utf16().count(), max)?;
    Ok(())
}
fn get_utf(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = count(r, max.saturating_mul(3))?;
    let raw = r.read_bytes(n)?;
    let s = std::str::from_utf8(raw).map_err(|_| bad("configuration UTF-8", -1))?;
    utf_len(s, max)?;
    Ok(s.to_owned())
}
fn put_utf(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    utf_len(s, max)?;
    w.write_string(s, max)
}
fn get_id(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    Identifier::parse(&get_utf(r, MAX_UTF)?)
}
fn put_id(w: &mut PacketWriter<'_>, id: &Identifier) -> ProtocolResult<()> {
    utf_len(id.as_str(), MAX_UTF)?;
    w.write_identifier(id)
}
fn atomic(
    buf: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    bounded(tmp.len(), MAX_BODY)?;
    buf.extend_from_slice(&tmp);
    Ok(())
}

pub struct ClientboundCookieRequest {
    pub key: Identifier,
}
impl ClientboundCookieRequest {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let key = get_id(r)?;
        end(r, configuration::clientbound::COOKIE_REQUEST)?;
        Ok(Self { key })
    }
}
impl ClientboundPacket for ClientboundCookieRequest {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::COOKIE_REQUEST;
    // constructor @2 readIdentifier; write @5 writeIdentifier.
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| put_id(w, &self.key))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadDirection {
    Clientbound,
    Serverbound,
}
/// Legacy source compatibility only. The concrete Config263Codec is the
/// actual verified implementation. Caller-provided codecs never confer
/// channel permission or convert discarded data into a registered payload.
pub trait VerifiedCustomPayloadCodec {
    fn validate(
        &self,
        direction: PayloadDirection,
        channel: &Identifier,
        bytes: &[u8],
    ) -> ProtocolResult<()>;
}
pub struct Config263Codec;
impl VerifiedCustomPayloadCodec for Config263Codec {
    fn validate(
        &self,
        direction: PayloadDirection,
        channel: &Identifier,
        bytes: &[u8],
    ) -> ProtocolResult<()> {
        if channel.as_str() == "minecraft:brand" {
            let mut r = PacketReader::new(bytes);
            drop(get_utf(&mut r, MAX_UTF)?);
            end(&r, payload_packet_id(direction))
        } else {
            // Unknown is not a registered channel. Vanilla discards bytes;
            // canonical DiscardedPayload encoder emits no channel body.
            bounded(bytes.len(), discard_limit(direction))?;
            if !bytes.is_empty() {
                return Err(bad("unregistered payload is discard-only", -1));
            }
            Ok(())
        }
    }
}
fn payload_packet_id(direction: PayloadDirection) -> i32 {
    match direction {
        PayloadDirection::Clientbound => configuration::clientbound::CUSTOM_PAYLOAD,
        PayloadDirection::Serverbound => configuration::serverbound::CUSTOM_PAYLOAD,
    }
}
fn discard_limit(direction: PayloadDirection) -> usize {
    match direction {
        PayloadDirection::Clientbound => MAX_S2C_PAYLOAD,
        PayloadDirection::Serverbound => MAX_C2S_DISCARDED,
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationPayload {
    Brand(String),
    Discarded { received_bytes: usize },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadEnvelope {
    channel: Identifier,
    payload: ConfigurationPayload,
    canonical_bytes: Vec<u8>,
}
impl PayloadEnvelope {
    pub fn channel(&self) -> &Identifier {
        &self.channel
    }
    /// Canonical body of a real registered channel; empty for unknown
    /// discarded payloads. Never forward unknown bytes to plugin handlers.
    pub fn bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }
    pub fn payload(&self) -> &ConfigurationPayload {
        &self.payload
    }
    pub fn brand(&self) -> Option<&str> {
        match &self.payload {
            ConfigurationPayload::Brand(name) => Some(name),
            ConfigurationPayload::Discarded { .. } => None,
        }
    }
    pub fn discarded_bytes(&self) -> usize {
        match &self.payload {
            ConfigurationPayload::Discarded { received_bytes } => *received_bytes,
            ConfigurationPayload::Brand(_) => 0,
        }
    }
    fn new_brand(brand: String) -> ProtocolResult<Self> {
        let mut body = BytesMut::new();
        put_utf(&mut PacketWriter::new(&mut body), &brand, MAX_UTF)?;
        Ok(Self {
            channel: Identifier::minecraft("brand")?,
            payload: ConfigurationPayload::Brand(brand),
            canonical_bytes: body.to_vec(),
        })
    }
    fn new_discarded(channel: Identifier, received_bytes: usize) -> ProtocolResult<Self> {
        if channel.as_str() == "minecraft:brand" {
            return Err(bad("cannot discard a registered brand payload", -1));
        }
        Ok(Self {
            channel,
            payload: ConfigurationPayload::Discarded { received_bytes },
            canonical_bytes: Vec::new(),
        })
    }
    fn read(r: &mut PacketReader<'_>, direction: PayloadDirection) -> ProtocolResult<Self> {
        // CONFIG_STREAM_CODEC and serverbound STREAM_CODEC both register
        // only BrandPayload. Unknown fallback: skip remaining bounded bytes
        // (DiscardedPayload.lambda$codec$1), NOT a length-prefixed byte array.
        let channel = get_id(r)?;
        if channel.as_str() == "minecraft:brand" {
            let brand = get_utf(r, MAX_UTF)?;
            end(r, payload_packet_id(direction))?;
            Self::new_brand(brand)
        } else {
            let n = bounded(r.remaining(), discard_limit(direction))?;
            r.read_bytes(n)?;
            Self::new_discarded(channel, n)
        }
    }
    fn write(&self, w: &mut PacketWriter<'_>, direction: PayloadDirection) -> ProtocolResult<()> {
        Config263Codec.validate(direction, &self.channel, &self.canonical_bytes)?;
        put_id(w, &self.channel)?;
        // DiscardedPayload.lambda$codec$0 is empty. Do not re-emit discarded
        // opaque input; canonical roundtrip is deliberately only for typed
        // Brand and canonical empty discarded messages.
        w.write_slice(&self.canonical_bytes);
        Ok(())
    }
}
pub struct ClientboundCustomPayload {
    payload: PayloadEnvelope,
}
impl ClientboundCustomPayload {
    pub fn new_brand(brand: String) -> ProtocolResult<Self> {
        Ok(Self {
            payload: PayloadEnvelope::new_brand(brand)?,
        })
    }
    pub fn new_discarded(channel: Identifier) -> ProtocolResult<Self> {
        Ok(Self {
            payload: PayloadEnvelope::new_discarded(channel, 0)?,
        })
    }
    pub fn new_checked(
        channel: Identifier,
        bytes: Vec<u8>,
        _codec: &dyn VerifiedCustomPayloadCodec,
    ) -> ProtocolResult<Self> {
        Config263Codec.validate(PayloadDirection::Clientbound, &channel, &bytes)?;
        if channel.as_str() == "minecraft:brand" {
            Self::new_brand(get_utf(&mut PacketReader::new(&bytes), MAX_UTF)?)
        } else {
            Self::new_discarded(channel)
        }
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            payload: PayloadEnvelope::read(r, PayloadDirection::Clientbound)?,
        })
    }
    pub fn decode_with_codec(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedCustomPayloadCodec,
    ) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
    pub fn payload(&self) -> &PayloadEnvelope {
        &self.payload
    }
}
impl ClientboundPacket for ClientboundCustomPayload {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::CUSTOM_PAYLOAD;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.payload.write(w, PayloadDirection::Clientbound))
    }
}
pub struct ClientboundPing {
    pub id: i32,
}
impl ClientboundPing {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let id = r.read_i32()?;
        end(r, configuration::clientbound::PING)?;
        Ok(Self { id })
    }
}
impl ClientboundPacket for ClientboundPing {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::PING;
    // readInt/writeInt, fixed signed BE i32 (not VarInt).
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_i32(self.id);
            Ok(())
        })
    }
}
pub struct ClientboundResetChat;
impl ClientboundResetChat {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        end(r, configuration::clientbound::RESET_CHAT)?;
        Ok(Self)
    }
}
impl ClientboundPacket for ClientboundResetChat {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::RESET_CHAT;
    // StreamCodec.unit @13.
    fn encode(&self, _: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}
pub struct ClientboundPostEffects {
    pub post_effects: Vec<Identifier>,
}
impl ClientboundPostEffects {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let n = count(r, MAX_POST_EFFECTS)?;
        let mut post_effects = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            post_effects.push(get_id(r)?)
        }
        end(r, configuration::clientbound::POST_EFFECTS)?;
        Ok(Self { post_effects })
    }
}
impl ClientboundPacket for ClientboundPostEffects {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::POST_EFFECTS;
    // <clinit> @0 Identifier.STREAM_CODEC @3 ByteBufCodecs.list().
    // VarInt-prefixed ordered list per supplied list convention. Exact Java
    // default list maximum not shown, MAX_POST_EFFECTS is local policy.
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_count(w, self.post_effects.len(), MAX_POST_EFFECTS)?;
            for id in &self.post_effects {
                put_id(w, id)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}

// ClientboundStoreCookiePacket.<clinit> @16/19 byteArray(5120);
// ByteBufCodecs$11 and FriendlyByteBuf.read/writeByteArray: VarInt byte count.
pub trait VerifiedCookiePayloadCodec {
    fn encode_payload(
        &self,
        value: &[u8],
        writer: &mut PacketWriter<'_>,
        max_wire: usize,
    ) -> ProtocolResult<()>;
    fn decode_payload(
        &self,
        reader: &mut PacketReader<'_>,
        max_value: usize,
    ) -> ProtocolResult<Vec<u8>>;
}
impl VerifiedCookiePayloadCodec for Config263Codec {
    fn encode_payload(
        &self,
        value: &[u8],
        w: &mut PacketWriter<'_>,
        max_wire: usize,
    ) -> ProtocolResult<()> {
        bounded(value.len(), MAX_COOKIE_VALUE)?;
        bounded(
            varint_len(value.len() as i32) + value.len(),
            max_wire.min(MAX_COOKIE_WIRE),
        )?;
        w.write_prefixed_bytes(value)
    }
    fn decode_payload(
        &self,
        r: &mut PacketReader<'_>,
        max_value: usize,
    ) -> ProtocolResult<Vec<u8>> {
        let n = count(r, max_value.min(MAX_COOKIE_VALUE))?;
        Ok(r.read_bytes(n)?.to_vec())
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct CookiePayload {
    value: Vec<u8>,
}
impl CookiePayload {
    pub fn new(value: Vec<u8>) -> ProtocolResult<Self> {
        bounded(value.len(), MAX_COOKIE_VALUE)?;
        Ok(Self { value })
    }
    pub fn new_checked(
        value: &[u8],
        _codec: &dyn VerifiedCookiePayloadCodec,
    ) -> ProtocolResult<Self> {
        bounded(value.len(), MAX_COOKIE_VALUE)?;
        Self::new(value.to_vec())
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(Config263Codec.decode_payload(r, MAX_COOKIE_VALUE)?)
    }
    pub fn value(&self) -> &[u8] {
        &self.value
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Config263Codec.encode_payload(&self.value, w, MAX_COOKIE_WIRE)
    }
}
pub struct ClientboundStoreCookie {
    pub key: Identifier,
    pub payload: CookiePayload,
}
impl ClientboundStoreCookie {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let key = get_id(r)?;
        let payload = CookiePayload::read(r)?;
        end(r, configuration::clientbound::STORE_COOKIE)?;
        Ok(Self { key, payload })
    }
    pub fn decode_with_codec(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedCookiePayloadCodec,
    ) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
}
impl ClientboundPacket for ClientboundStoreCookie {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::STORE_COOKIE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_id(w, &self.key)?;
            self.payload.write(w)
        })
    }
}

pub struct ClientboundTransfer {
    pub host: String,
    pub port: i32,
}
impl ClientboundTransfer {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let host = get_utf(r, MAX_UTF)?;
        let port = varint(r)?;
        end(r, configuration::clientbound::TRANSFER)?;
        Ok(Self { host, port })
    }
}
impl ClientboundPacket for ClientboundTransfer {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::TRANSFER;
    // readUtf/writeUtf then readVarInt/writeVarInt. Preserve i32 at wire
    // layer; actual transfer endpoint/port and authorization are host policy.
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_utf(w, &self.host, MAX_UTF)?;
            w.write_varint(self.port);
            Ok(())
        })
    }
}
pub struct ClientboundCustomReportDetails {
    pub details: Vec<(String, String)>,
}
impl ClientboundCustomReportDetails {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let n = count(r, MAX_REPORT_COUNT)?;
        let mut details = Vec::with_capacity(n);
        for _ in 0..n {
            let key = get_utf(r, MAX_REPORT_KEY)?;
            let value = get_utf(r, MAX_REPORT_VALUE)?;
            if details.iter().any(|(k, _)| k == &key) {
                return Err(bad("duplicate report key", -1));
            }
            details.push((key, value));
        }
        end(r, configuration::clientbound::CUSTOM_REPORT_DETAILS)?;
        Ok(Self { details })
    }
}
impl ClientboundPacket for ClientboundCustomReportDetails {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::CUSTOM_REPORT_DETAILS;
    // VarInt-prefixed map as supplied collection convention; ByteBufCodecs.map
    // helper internals not shown. Preserve caller/decoded entry order, no sorting. Local policy
    // rejects duplicate keys; don't claim that Java's map decoder does.
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_count(w, self.details.len(), MAX_REPORT_COUNT)?;
            for (i, (key, value)) in self.details.iter().enumerate() {
                if self.details[..i].iter().any(|(k, _)| k == key) {
                    return Err(bad("duplicate report key", -1));
                }
                put_utf(w, key, MAX_REPORT_KEY)?;
                put_utf(w, value, MAX_REPORT_VALUE)?;
            }
            Ok(())
        })
    }
}

// ServerLinks.<clinit> @13 KnownLinkType.STREAM_CODEC, @16 trusted
// context-free component, @19 either; $29 uses bool true=left/known.
// UntrustedEntry.<clinit> @0 type, @8 STRING_UTF8 link; outer VarInt list.
// URLs remain untrusted strings; parsing does not fetch or authorize links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum KnownLinkType {
    BugReport = 0,
    CommunityGuidelines = 1,
    Support = 2,
    Status = 3,
    Feedback = 4,
    Community = 5,
    Website = 6,
    Forums = 7,
    News = 8,
    Announcements = 9,
}
impl KnownLinkType {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::BugReport),
            1 => Ok(Self::CommunityGuidelines),
            2 => Ok(Self::Support),
            3 => Ok(Self::Status),
            4 => Ok(Self::Feedback),
            5 => Ok(Self::Community),
            6 => Ok(Self::Website),
            7 => Ok(Self::Forums),
            8 => Ok(Self::News),
            9 => Ok(Self::Announcements),
            v => Err(bad("KnownLinkType", v)),
        }
    }
}
/// The ComponentSerialization context-free stream codec uses anonymous NBT.
/// A string literal is fully resolved as Java UTF-16; rich maps/lists retain
/// complete structurally validated wire but require component/style semantic
/// decoding before rendering. Do not call syntactic NBT full DFU semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkComponent {
    wire: Vec<u8>,
    literal: Option<Vec<u16>>,
}
impl LinkComponent {
    pub fn literal(text: &str) -> ProtocolResult<Self> {
        let byte_count = text.encode_utf16().try_fold(0usize, |n, u| {
            let width = if u == 0 {
                2
            } else if u <= 0x7f {
                1
            } else if u <= 0x7ff {
                2
            } else {
                3
            };
            bounded(n.saturating_add(width), usize::from(u16::MAX))
        })?;
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut bytes = Vec::with_capacity(byte_count);
        for &u in &units {
            match u {
                1..=0x7f => bytes.push(u as u8),
                0..=0x7ff => {
                    bytes.push(0xc0 | ((u >> 6) as u8));
                    bytes.push(0x80 | ((u & 63) as u8));
                }
                _ => {
                    bytes.push(0xe0 | ((u >> 12) as u8));
                    bytes.push(0x80 | (((u >> 6) & 63) as u8));
                    bytes.push(0x80 | ((u & 63) as u8));
                }
            }
        }
        let n = bounded(bytes.len(), usize::from(u16::MAX))? as u16;
        let mut wire = vec![8];
        wire.extend_from_slice(&n.to_be_bytes());
        wire.extend_from_slice(&bytes);
        Ok(Self {
            wire,
            literal: Some(units),
        })
    }
    pub fn from_wire(wire: &[u8]) -> ProtocolResult<Self> {
        bounded(wire.len(), MAX_LINKS_WIRE)?;
        let mut r = PacketReader::new(wire);
        let c = Self::read(&mut r)?;
        end(&r, configuration::clientbound::SERVER_LINKS)?;
        Ok(c)
    }
    pub fn bytes(&self) -> &[u8] {
        &self.wire
    }
    pub fn literal_utf16(&self) -> Option<&[u16]> {
        self.literal.as_deref()
    }
    pub fn requires_component_validation(&self) -> bool {
        self.literal.is_none()
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        let mut scan = LinkNbtScan {
            reader: PacketReader::new(before),
            nodes: 0,
        };
        let tag = scan.reader.read_u8()?;
        let literal = match tag {
            8 => Some(scan.mutf()?),
            9 | 10 => {
                scan.payload(tag, 0, true)?;
                None
            }
            _ => return Err(lnbt("invalid component root")),
        };
        let n = before
            .len()
            .checked_sub(scan.reader.remaining())
            .ok_or_else(|| lnbt("component cursor mismatch"))?;
        bounded(n, MAX_LINKS_WIRE)?;
        Ok(Self {
            wire: r.read_bytes(n)?.to_vec(),
            literal,
        })
    }
}
fn lnbt(s: &str) -> ProtocolError {
    ProtocolError::Nbt(s.into())
}
const MAX_LINK_NBT_NODES: usize = 65_536;
const MAX_LINK_NBT_DEPTH: usize = 64;
struct LinkNbtScan<'a> {
    reader: PacketReader<'a>,
    nodes: usize,
}
impl LinkNbtScan<'_> {
    fn len(&mut self) -> ProtocolResult<usize> {
        let n = self.reader.read_i32()?;
        if n < 0 {
            return Err(ProtocolError::NegativeLength(n));
        }
        bounded(n as usize, MAX_LINK_NBT_NODES)
    }
    fn mutf(&mut self) -> ProtocolResult<Vec<u16>> {
        let n = usize::from(self.reader.read_u16()?);
        let data = self.reader.read_bytes(n)?;
        let mut out = Vec::with_capacity(n);
        let mut i = 0;
        let cont = |v: u8| v & 0xc0 == 0x80;
        while i < data.len() {
            let b = data[i];
            match b {
                1..=0x7f => {
                    out.push(u16::from(b));
                    i += 1;
                }
                0xc0..=0xdf => {
                    let x = *data.get(i + 1).ok_or_else(|| lnbt("truncated MUTF-8"))?;
                    let v = (u16::from(b & 31) << 6) | u16::from(x & 63);
                    if !cont(x) || (v < 0x80 && v != 0) {
                        return Err(lnbt("noncanonical MUTF-8"));
                    }
                    out.push(v);
                    i += 2;
                }
                0xe0..=0xef => {
                    let x = *data.get(i + 1).ok_or_else(|| lnbt("truncated MUTF-8"))?;
                    let y = *data.get(i + 2).ok_or_else(|| lnbt("truncated MUTF-8"))?;
                    let v =
                        (u16::from(b & 15) << 12) | (u16::from(x & 63) << 6) | u16::from(y & 63);
                    if !cont(x) || !cont(y) || v < 0x800 {
                        return Err(lnbt("invalid MUTF-8"));
                    }
                    out.push(v);
                    i += 3;
                }
                _ => return Err(lnbt("invalid MUTF-8 byte")),
            }
        }
        Ok(out)
    }
    fn payload(&mut self, tag: u8, depth: usize, root: bool) -> ProtocolResult<()> {
        bounded(depth, MAX_LINK_NBT_DEPTH)?;
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or_else(|| lnbt("NBT node overflow"))?;
        bounded(self.nodes, MAX_LINK_NBT_NODES)?;
        match tag {
            1 => {
                self.reader.read_bytes(1)?;
            }
            2 => {
                self.reader.read_bytes(2)?;
            }
            3 | 5 => {
                self.reader.read_bytes(4)?;
            }
            4 | 6 => {
                self.reader.read_bytes(8)?;
            }
            7 | 11 | 12 => {
                let n = self.len()?;
                let width = if tag == 7 {
                    1
                } else if tag == 11 {
                    4
                } else {
                    8
                };
                self.reader
                    .read_bytes(n.checked_mul(width).ok_or_else(|| lnbt("array overflow"))?)?;
            }
            8 => drop(self.mutf()?),
            9 => {
                let kind = self.reader.read_u8()?;
                let n = self.len()?;
                if kind > 12
                    || (kind == 0 && n != 0)
                    || (root && (n == 0 || !matches!(kind, 8..=10)))
                {
                    return Err(lnbt("invalid component/NBT list"));
                }
                for _ in 0..n {
                    self.payload(kind, depth + 1, false)?;
                }
            }
            10 => {
                let mut names = BTreeSet::new();
                loop {
                    let kind = self.reader.read_u8()?;
                    if kind == 0 {
                        break;
                    }
                    if kind > 12 {
                        return Err(lnbt("invalid NBT compound tag"));
                    }
                    if !names.insert(self.mutf()?) {
                        return Err(lnbt("duplicate NBT compound name"));
                    }
                    self.payload(kind, depth + 1, false)?;
                }
                if root && names.is_empty() {
                    return Err(lnbt("empty component map"));
                }
            }
            _ => return Err(lnbt("invalid NBT tag")),
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerLinkKind {
    Known(KnownLinkType),
    Custom(LinkComponent),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerLinkEntry {
    pub kind: ServerLinkKind,
    pub link: String,
}
impl ServerLinkEntry {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let kind = if boolean(r)? {
            ServerLinkKind::Known(KnownLinkType::read(r)?)
        } else {
            ServerLinkKind::Custom(LinkComponent::read(r)?)
        };
        let link = get_utf(r, MAX_UTF)?;
        Ok(Self { kind, link })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match &self.kind {
            ServerLinkKind::Known(kind) => {
                w.write_bool(true);
                w.write_varint(*kind as i32);
            }
            ServerLinkKind::Custom(c) => {
                w.write_bool(false);
                w.write_slice(c.bytes());
            }
        }
        put_utf(w, &self.link, MAX_UTF)
    }
}
/// Legacy interface backed by a real structural entry decoder. It does not
/// pretend a rich NBT label is semantically verified by the host.
pub trait VerifiedServerLinksCodec {
    fn validate_body(&self, reader: &mut PacketReader<'_>, max_wire: usize) -> ProtocolResult<()>;
}
impl VerifiedServerLinksCodec for Config263Codec {
    fn validate_body(&self, r: &mut PacketReader<'_>, max_wire: usize) -> ProtocolResult<()> {
        bounded(r.remaining(), max_wire.min(MAX_LINKS_WIRE))?;
        drop(ClientboundServerLinks::decode_body(r)?);
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientboundServerLinks {
    entries: Vec<ServerLinkEntry>,
    wire: Vec<u8>,
}
impl ClientboundServerLinks {
    pub fn new(entries: Vec<ServerLinkEntry>) -> ProtocolResult<Self> {
        let mut wire = BytesMut::new();
        atomic(&mut wire, |w| Self::write_entries(&entries, w))?;
        Ok(Self {
            entries,
            wire: wire.to_vec(),
        })
    }
    fn write_entries(entries: &[ServerLinkEntry], w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        put_count(w, entries.len(), MAX_LINKS_COUNT)?;
        for entry in entries {
            entry.write(w)?;
            bounded(w.inner_mut().len(), MAX_LINKS_WIRE)?;
        }
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let n = count(r, MAX_LINKS_COUNT)?;
        let mut entries = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            entries.push(ServerLinkEntry::read(r)?);
        }
        end(r, configuration::clientbound::SERVER_LINKS)?;
        Self::new(entries)
    }
    pub fn new_checked(
        wire: Vec<u8>,
        _codec: &dyn VerifiedServerLinksCodec,
    ) -> ProtocolResult<Self> {
        Config263Codec.validate_body(&mut PacketReader::new(&wire), MAX_LINKS_WIRE)?;
        Self::decode_body(&mut PacketReader::new(&wire))
    }
    pub fn decode_with_codec(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedServerLinksCodec,
    ) -> ProtocolResult<Self> {
        Self::decode_body(r)
    }
    pub fn entries(&self) -> &[ServerLinkEntry] {
        &self.entries
    }
    pub fn encoded_links(&self) -> &[u8] {
        &self.wire
    }
}
impl ClientboundPacket for ClientboundServerLinks {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::SERVER_LINKS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| Self::write_entries(&self.entries, w))
    }
}
pub struct ClientboundCodeOfConduct {
    pub code_of_conduct: String,
}
impl ClientboundCodeOfConduct {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let code_of_conduct = get_utf(r, MAX_UTF)?;
        end(r, configuration::clientbound::CODE_OF_CONDUCT)?;
        Ok(Self { code_of_conduct })
    }
}
impl ClientboundPacket for ClientboundCodeOfConduct {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::CODE_OF_CONDUCT;
    // ByteBufCodecs.STRING_UTF8 @0; pinned ByteBufCodecs.<clinit>
    // @172/@175 initializes this codec with stringUtf8(32767).
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| put_utf(w, &self.code_of_conduct, MAX_UTF))
    }
}

pub struct ServerboundCookieResponse {
    pub key: Identifier,
    pub payload: Option<CookiePayload>,
}
impl ServerboundCookieResponse {
    pub fn decode_with_codec(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedCookiePayloadCodec,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_id(w, &self.key)?;
            w.write_bool(self.payload.is_some());
            if let Some(p) = &self.payload {
                p.write(w)?;
            }
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundCookieResponse {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::COOKIE_RESPONSE;
    // readNullable/writeNullable -> canonical bool + byteArray(5120) if present.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let key = get_id(r)?;
        let payload = if boolean(r)? {
            Some(CookiePayload::read(r)?)
        } else {
            None
        };
        end(r, Self::PACKET_ID)?;
        Ok(Self { key, payload })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadDisposition {
    DiscardOnly,
    CodecValidated,
}
pub struct ServerboundCustomPayload {
    payload: PayloadEnvelope,
}
impl ServerboundCustomPayload {
    pub fn new_brand(brand: String) -> ProtocolResult<Self> {
        Ok(Self {
            payload: PayloadEnvelope::new_brand(brand)?,
        })
    }
    pub fn payload(&self) -> &PayloadEnvelope {
        &self.payload
    }
    pub fn disposition(&self) -> PayloadDisposition {
        match self.payload.payload() {
            ConfigurationPayload::Brand(_) => PayloadDisposition::CodecValidated,
            ConfigurationPayload::Discarded { .. } => PayloadDisposition::DiscardOnly,
        }
    }
    pub fn decode_with_codec(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedCustomPayloadCodec,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.payload.write(w, PayloadDirection::Serverbound))
    }
}
impl ServerboundPacket for ServerboundCustomPayload {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::CUSTOM_PAYLOAD;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            payload: PayloadEnvelope::read(r, PayloadDirection::Serverbound)?,
        })
    }
}
pub struct ServerboundPong {
    pub id: i32,
}
impl ServerboundPong {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_i32(self.id);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundPong {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::PONG;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let id = r.read_i32()?;
        end(r, configuration::serverbound::PONG)?;
        Ok(Self { id })
    }
}
pub struct ServerboundAcceptCodeOfConduct;
impl ServerboundAcceptCodeOfConduct {
    pub fn encode_body(&self, _: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}
impl ServerboundPacket for ServerboundAcceptCodeOfConduct {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::ACCEPT_CODE_OF_CONDUCT;
    // StreamCodec.unit @13. Native session must correlate actual pending
    // conduct version + connection generation; empty packet isn't blanket consent.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        end(r, configuration::serverbound::ACCEPT_CODE_OF_CONDUCT)?;
        Ok(Self)
    }
}
// None of these 14 bodies has an evidenced BIT_SET or fixed bitmap field.
// Do not insert one. Elsewhere 26.3 BIT_SET uses VarInt BYTE length + LE
// BitSet.toByteArray; fixed bitsets are separate codecs.

#[cfg(test)]
mod tests {
    use super::*;
    fn id(s: &str) -> Identifier {
        Identifier::parse(s).unwrap()
    }
    macro_rules! rt_cb {
        ($v:expr,$t:ty) => {{
            let mut b = BytesMut::new();
            $v.encode(&mut b).unwrap();
            let mut r = PacketReader::new(&b);
            let d = <$t>::decode_body(&mut r).unwrap();
            let mut z = BytesMut::new();
            d.encode(&mut z).unwrap();
            assert_eq!(b, z);
            b
        }};
    }
    macro_rules! rt_sb {
        ($v:expr,$t:ty) => {{
            let mut b = BytesMut::new();
            $v.encode_body(&mut b).unwrap();
            let mut r = PacketReader::new(&b);
            let d = <$t as ServerboundPacket>::decode(&mut r).unwrap();
            let mut z = BytesMut::new();
            d.encode_body(&mut z).unwrap();
            assert_eq!(b, z);
            b
        }};
    }
    #[test]
    fn cookie_request() {
        let b = rt_cb!(
            ClientboundCookieRequest { key: id("x:k") },
            ClientboundCookieRequest
        );
        assert_eq!(&b[..], b"\x03x:k");
    }
    #[test]
    fn custom_payload_s2c() {
        let p = ClientboundCustomPayload::new_brand("vanilla".into()).unwrap();
        let b = rt_cb!(p, ClientboundCustomPayload);
        assert_eq!(&b[..], b"\x0fminecraft:brand\x07vanilla");
        let unknown =
            ClientboundCustomPayload::decode_body(&mut PacketReader::new(b"\x03x:k\x13\x37"))
                .unwrap();
        assert_eq!(unknown.payload().discarded_bytes(), 2);
        assert!(unknown.payload().bytes().is_empty());
        let mut canonical = BytesMut::new();
        unknown.encode(&mut canonical).unwrap();
        assert_eq!(&canonical[..], b"\x03x:k");
        assert!(
            ClientboundCustomPayload::new_checked(id("x:k"), vec![0x13, 0x37], &Config263Codec)
                .is_err()
        );
    }
    #[test]
    fn ping() {
        let b = rt_cb!(ClientboundPing { id: -2 }, ClientboundPing);
        assert_eq!(&b[..], &[255, 255, 255, 254]);
    }
    #[test]
    fn reset_chat() {
        assert!(rt_cb!(ClientboundResetChat, ClientboundResetChat).is_empty());
    }
    #[test]
    fn post_effects() {
        let b = rt_cb!(
            ClientboundPostEffects {
                post_effects: vec![id("x:a"), id("x:b")]
            },
            ClientboundPostEffects
        );
        assert_eq!(&b[..], b"\x02\x03x:a\x03x:b");
    }
    #[test]
    fn store_cookie_layout_fixture() {
        let p = ClientboundStoreCookie {
            key: id("x:k"),
            payload: CookiePayload::new(b"f".to_vec()).unwrap(),
        };
        let b = rt_cb!(p, ClientboundStoreCookie);
        assert_eq!(&b[..], b"\x03x:k\x01f");
        let q = ClientboundStoreCookie::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.payload.value(), b"f");
        for cut in 0..b.len() {
            assert!(
                ClientboundStoreCookie::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
            );
        }
        let mut trailing = b.clone();
        trailing.extend_from_slice(&[0]);
        assert!(ClientboundStoreCookie::decode_body(&mut PacketReader::new(&trailing)).is_err());
        let p = ClientboundStoreCookie {
            key: id("x:k"),
            payload: CookiePayload::new(vec![0; MAX_COOKIE_VALUE]).unwrap(),
        };
        let b = rt_cb!(p, ClientboundStoreCookie);
        assert_eq!(&b[4..6], &[0x80, 0x28]);
        assert!(CookiePayload::new(vec![0; MAX_COOKIE_VALUE + 1]).is_err());
        assert!(
            ClientboundStoreCookie::decode_body(&mut PacketReader::new(b"\x03x:k\x81\x28"))
                .is_err()
        );
    }
    #[test]
    fn transfer() {
        let b = rt_cb!(
            ClientboundTransfer {
                host: "example.invalid".into(),
                port: 25565
            },
            ClientboundTransfer
        );
        assert_eq!(&b[b.len() - 3..], &[0xdd, 0xc7, 0x01]);
    }
    #[test]
    fn custom_report_details() {
        let b = rt_cb!(
            ClientboundCustomReportDetails {
                details: vec![("k".into(), "v".into())]
            },
            ClientboundCustomReportDetails
        );
        assert_eq!(&b[..], b"\x01\x01k\x01v");
    }
    #[test]
    fn server_links_layout_fixture() {
        let p = ClientboundServerLinks::new(vec![
            ServerLinkEntry {
                kind: ServerLinkKind::Known(KnownLinkType::Website),
                link: "https://example.invalid".into(),
            },
            ServerLinkEntry {
                kind: ServerLinkKind::Custom(LinkComponent::literal("ok").unwrap()),
                link: "x".into(),
            },
        ])
        .unwrap();
        let b = rt_cb!(p, ClientboundServerLinks);
        let expected = [
            b"\x02\x01\x06\x17https://example.invalid".as_slice(),
            b"\x00\x08\x00\x02ok\x01x",
        ]
        .concat();
        assert_eq!(&b[..], expected.as_slice());
        let q = ClientboundServerLinks::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.entries().len(), 2);
        for cut in 0..b.len() {
            assert!(
                ClientboundServerLinks::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
            );
        }
        let mut trailing = b.clone();
        trailing.extend_from_slice(&[0]);
        assert!(ClientboundServerLinks::decode_body(&mut PacketReader::new(&trailing)).is_err());
        for known in 0..10 {
            let wire = vec![1, 1, known, 0];
            let q = ClientboundServerLinks::decode_body(&mut PacketReader::new(&wire)).unwrap();
            assert_eq!(&rt_cb!(q, ClientboundServerLinks)[..], wire.as_slice());
        }
        for wire in [
            vec![1, 2],
            vec![1, 1, 10, 0],
            vec![1, 0, 0, 0],
            vec![1, 0, 9, 8, 0, 0, 0, 0, 0],
            vec![1, 0, 8, 0, 2, 0xc0, 0x81, 0],
        ] {
            assert!(ClientboundServerLinks::decode_body(&mut PacketReader::new(&wire)).is_err());
        }
        let rich = LinkComponent::from_wire(&[10, 8, 0, 4, b't', b'e', b'x', b't', 0, 1, b'x', 0])
            .unwrap();
        assert!(rich.requires_component_validation());
        let literal = LinkComponent::literal("a\0😀").unwrap();
        assert_eq!(
            literal.bytes(),
            &[
                8, 0, 9, b'a', 0xc0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80
            ]
        );
        assert_eq!(LinkComponent::from_wire(literal.bytes()).unwrap(), literal);
    }
    #[test]
    fn code_of_conduct() {
        let b = rt_cb!(
            ClientboundCodeOfConduct {
                code_of_conduct: "ok".into()
            },
            ClientboundCodeOfConduct
        );
        assert_eq!(&b[..], b"\x02ok");
    }
    #[test]
    fn cookie_response() {
        let b = rt_sb!(
            ServerboundCookieResponse {
                key: id("x:k"),
                payload: None
            },
            ServerboundCookieResponse
        );
        assert_eq!(&b[..], b"\x03x:k\x00");
        let p = ServerboundCookieResponse {
            key: id("x:k"),
            payload: Some(CookiePayload::new(vec![]).unwrap()),
        };
        let b = rt_sb!(p, ServerboundCookieResponse);
        assert_eq!(&b[..], b"\x03x:k\x01\x00");
        let q = ServerboundCookieResponse::decode(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.payload.as_ref().unwrap().value(), b"");
        let p = ServerboundCookieResponse {
            key: id("x:k"),
            payload: Some(CookiePayload::new(vec![1; MAX_COOKIE_VALUE]).unwrap()),
        };
        let b = rt_sb!(p, ServerboundCookieResponse);
        assert_eq!(&b[4..7], &[1, 0x80, 0x28]);
        for tail in [
            &[0, 1][..],
            &[1][..],
            &[1, 0x81, 0x28][..],
            &[1, 0x80, 0][..],
        ] {
            let wire = [b"\x03x:k".as_slice(), tail].concat();
            assert!(ServerboundCookieResponse::decode(&mut PacketReader::new(&wire)).is_err());
        }
    }
    #[test]
    fn custom_payload_c2s() {
        let q =
            ServerboundCustomPayload::decode(&mut PacketReader::new(b"\x03x:k\xaa\xbb")).unwrap();
        assert_eq!(q.disposition(), PayloadDisposition::DiscardOnly);
        assert_eq!(q.payload().discarded_bytes(), 2);
        assert!(q.payload().bytes().is_empty());
        let mut b = BytesMut::new();
        q.encode_body(&mut b).unwrap();
        assert_eq!(&b[..], b"\x03x:k");
        assert_eq!(
            &rt_sb!(
                ServerboundCustomPayload::new_brand("vanilla".into()).unwrap(),
                ServerboundCustomPayload
            )[..],
            b"\x0fminecraft:brand\x07vanilla"
        );
        let q = ServerboundCustomPayload::decode(&mut PacketReader::new(
            b"\x0fminecraft:brand\x07vanilla",
        ))
        .unwrap();
        assert_eq!(q.disposition(), PayloadDisposition::CodecValidated);
        assert_eq!(q.payload().brand(), Some("vanilla"));
        for malformed in [
            b"\x0fminecraft:brand".as_slice(),
            b"\x0fminecraft:brand\x01\xff",
            b"\x0fminecraft:brand\x00\x01",
        ] {
            assert!(ServerboundCustomPayload::decode(&mut PacketReader::new(malformed)).is_err());
        }
    }
    #[test]
    fn pong() {
        let b = rt_sb!(ServerboundPong { id: i32::MIN }, ServerboundPong);
        assert_eq!(&b[..], &[0x80, 0, 0, 0]);
    }
    #[test]
    fn accept_conduct() {
        assert!(
            rt_sb!(
                ServerboundAcceptCodeOfConduct,
                ServerboundAcceptCodeOfConduct
            )
            .is_empty()
        );
    }
    #[test]
    fn malformed_and_trailing() {
        assert!(ClientboundResetChat::decode_body(&mut PacketReader::new(&[0])).is_err());
        assert!(ServerboundPong::decode(&mut PacketReader::new(&[0, 0, 0, 0, 0])).is_err());
        assert!(
            ClientboundPostEffects::decode_body(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x10
            ]))
            .is_err()
        );
        assert!(
            ClientboundPostEffects::decode_body(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x0f
            ]))
            .is_err()
        );
        assert!(ServerboundCookieResponse::decode(&mut PacketReader::new(b"\x03x:k\x02")).is_err());
    }
    #[test]
    fn report_bounds_atomic() {
        let mut b = BytesMut::from(&b"prefix"[..]);
        let p = ClientboundCustomReportDetails {
            details: vec![("😀".repeat(65), "v".into())],
        };
        assert!(p.encode(&mut b).is_err());
        assert_eq!(&b[..], b"prefix");
        assert!(
            ClientboundCustomReportDetails::decode_body(&mut PacketReader::new(&[33])).is_err()
        );
    }
    #[test]
    fn discarded_cap_and_brand() {
        let mut b = Vec::from(&b"\x03x:k"[..]);
        b.resize(b.len() + MAX_C2S_DISCARDED + 1, 0);
        assert!(ServerboundCustomPayload::decode(&mut PacketReader::new(&b)).is_err());
        assert!(
            ServerboundCustomPayload::decode(&mut PacketReader::new(b"\x0fminecraft:brand"))
                .is_err()
        );
    }
}
