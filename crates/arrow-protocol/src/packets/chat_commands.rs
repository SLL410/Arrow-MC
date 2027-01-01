//! Play chat, completion, disguised chat, and Brigadier command graph codecs
//! verified against Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
#![forbid(unsafe_code)]

use bytes::BytesMut;
use std::collections::{BTreeSet, VecDeque};
use uuid::Uuid;

use crate::generated::packet_ids::play;
use crate::nbt::NbtTag;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};

/// Width-checked signed C2S VarInt. The common reader accepts high bits in
/// byte five through integer truncation; do not let a malformed client
/// alias a smaller length, enum, registry ID or transaction.
pub(super) fn strict_c2s_varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut bits = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        bits |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(bits as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}

/// Width-checked signed C2S VarLong, accepting all canonical i64 values.
pub(super) fn strict_c2s_varlong(r: &mut PacketReader<'_>) -> ProtocolResult<i64> {
    let mut bits = 0u64;
    for i in 0..10 {
        let b = r.read_u8()?;
        if i == 9 && b & 0xfe != 0 {
            return Err(ProtocolError::VarLongTooLong);
        }
        bits |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(bits as i64);
        }
    }
    Err(ProtocolError::VarLongTooLong)
}
fn c2s_string(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = strict_c2s_varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let len = n as usize;
    let max_bytes = max.saturating_mul(3);
    if len > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len,
            max: max_bytes,
            max_chars: max,
        });
    }
    let text = std::str::from_utf8(r.read_bytes(len)?)?;
    let units = text.encode_utf16().count();
    if units > max {
        return Err(ProtocolError::StringTooLong {
            len: units,
            max,
            max_chars: max,
        });
    }
    Ok(text.to_owned())
}

pub(super) mod wire {
    use super::*;

    pub const MAX_LIST: usize = 65_536;
    pub const MAX_UTF16: usize = DEFAULT_MAX_STRING_CHARS;
    pub const MAX_BLOB: usize = 1_048_576;

    pub fn bad(kind: &'static str, value: i32) -> ProtocolError {
        ProtocolError::InvalidDiscriminant { kind, value }
    }

    pub fn bounded(n: usize, max: usize) -> ProtocolResult<usize> {
        if n > max || n > i32::MAX as usize {
            Err(ProtocolError::LengthExceedsLimit {
                len: n,
                max: max.min(i32::MAX as usize),
            })
        } else {
            Ok(n)
        }
    }

    pub fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
        let n = r.read_varint()?;
        if n < 0 {
            return Err(ProtocolError::NegativeLength(n));
        }
        bounded(n as usize, max)
    }

    pub fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
        w.write_varint(bounded(n, max)? as i32);
        Ok(())
    }

    pub fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
        if v < 0 { Err(bad(kind, v)) } else { Ok(v) }
    }

    pub fn byte_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
        r.read_bool()
    }

    pub fn fixed<const N: usize>(r: &mut PacketReader<'_>) -> ProtocolResult<[u8; N]> {
        let slice = r.read_bytes(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    pub fn put_raw(w: &mut PacketWriter<'_>, b: &[u8]) {
        w.write_slice(b);
    }

    pub fn blob(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<Vec<u8>> {
        let n = count(r, max)?;
        Ok(r.read_bytes(n)?.to_vec())
    }

    pub fn put_blob(w: &mut PacketWriter<'_>, v: &[u8], max: usize) -> ProtocolResult<()> {
        put_count(w, v.len(), max)?;
        w.write_slice(v);
        Ok(())
    }

    pub fn string(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
        r.read_string(max)
    }

    pub fn put_string(w: &mut PacketWriter<'_>, v: &str, max: usize) -> ProtocolResult<()> {
        w.write_string(v, max)
    }

    pub fn validate_id(v: &str) -> ProtocolResult<()> {
        let (ns, path) = v.split_once(':').unwrap_or(("minecraft", v));
        let valid_ns = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c);
        if ns.is_empty()
            || path.is_empty()
            || !ns.bytes().all(valid_ns)
            || !path.bytes().all(|c| valid_ns(c) || c == b'/')
        {
            return Err(ProtocolError::InvalidIdentifier(v.to_owned()));
        }
        Ok(())
    }

    pub fn id(r: &mut PacketReader<'_>) -> ProtocolResult<String> {
        let v = string(r, MAX_UTF16)?;
        validate_id(&v)?;
        Ok(v)
    }

    pub fn put_id(w: &mut PacketWriter<'_>, v: &str) -> ProtocolResult<()> {
        validate_id(v)?;
        put_string(w, v, MAX_UTF16)
    }

    pub fn uuid(r: &mut PacketReader<'_>) -> ProtocolResult<Uuid> {
        r.read_uuid()
    }

    pub fn put_uuid(w: &mut PacketWriter<'_>, v: Uuid) {
        w.write_uuid(&v);
    }

    pub fn nbt(r: &mut PacketReader<'_>) -> ProtocolResult<NbtTag> {
        NbtTag::decode_network(r)
    }

    pub fn put_nbt(w: &mut PacketWriter<'_>, t: &NbtTag) -> ProtocolResult<()> {
        t.encode_network(w.inner_mut())
    }

    pub fn opt_nbt(r: &mut PacketReader<'_>) -> ProtocolResult<Option<NbtTag>> {
        if byte_bool(r)? {
            Ok(Some(nbt(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn put_opt_nbt(w: &mut PacketWriter<'_>, t: &Option<NbtTag>) -> ProtocolResult<()> {
        w.write_bool(t.is_some());
        if let Some(v) = t {
            put_nbt(w, v)?;
        }
        Ok(())
    }

    pub fn finite(v: f32, kind: &'static str) -> ProtocolResult<f32> {
        if v.is_finite() {
            Ok(v)
        } else {
            Err(bad(kind, v.to_bits() as i32))
        }
    }

    pub fn finite64(v: f64, kind: &'static str) -> ProtocolResult<f64> {
        if v.is_finite() {
            Ok(v)
        } else {
            Err(bad(kind, -1))
        }
    }

    pub fn end(r: &mut PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
        let remaining = r.remaining();
        if remaining == 0 {
            Ok(())
        } else {
            Err(ProtocolError::TrailingBytes {
                remaining,
                packet_id,
            })
        }
    }
}

use wire::*;

/// C2S `play/serverbound/minecraft:chat` (ID 9).
///
/// Verified against 26.3 `ServerboundChatPacket.STREAM_CODEC` and `LastSeenMessages$Update.STREAM_CODEC`:
/// `stringUtf8(256)`, `INSTANT (i64 ms)`, `LONG (salt)`, `Optional<MessageSignature (256B)>`,
/// `VAR_INT (offset)`, `fixedBitSet(20) (3B)`, `BYTE (checksum)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub message: String,
    pub timestamp: i64,
    pub salt: i64,
    pub signature: Option<[u8; 256]>,
    pub message_count: i32,
    /// `FixedBitSet(20)`, little-endian bit numbering within 3 bytes (upper 4 bits of byte 2 must be 0).
    pub acknowledged: [u8; 3],
    pub checksum: u8,
}

impl ChatMessage {
    fn validate(&self) -> ProtocolResult<()> {
        nonnegative(self.message_count, "last-seen message count")?;
        if self.acknowledged[2] & 0xf0 != 0 {
            return Err(bad("FixedBitSet(20) padding", self.acknowledged[2].into()));
        }
        Ok(())
    }

    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut staged = BytesMut::new();
        let mut w = PacketWriter::new(&mut staged);
        put_string(&mut w, &self.message, 256)?;
        w.write_i64(self.timestamp);
        w.write_i64(self.salt);
        w.write_bool(self.signature.is_some());
        if let Some(sig) = &self.signature {
            put_raw(&mut w, sig);
        }
        w.write_varint(self.message_count);
        put_raw(&mut w, &self.acknowledged);
        w.write_u8(self.checksum);
        buf.extend_from_slice(&staged);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            message: c2s_string(r, 256)?,
            timestamp: r.read_i64()?,
            salt: r.read_i64()?,
            signature: if byte_bool(r)? {
                Some(fixed::<256>(r)?)
            } else {
                None
            },
            message_count: strict_c2s_varint(r)?,
            acknowledged: fixed::<3>(r)?,
            checksum: r.read_u8()?,
        };
        v.validate()?;
        Ok(v)
    }
}

impl ServerboundPacket for ChatMessage {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHAT;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// C2S `play/serverbound/minecraft:command_suggestion` (ID 15).
///
/// Verified against 26.3 `ServerboundCommandSuggestionPacket.STREAM_CODEC`:
/// `VAR_INT (id)`, `stringUtf8(32500) (command)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSuggestion {
    pub transaction_id: i32,
    pub command: String,
}

impl CommandSuggestion {
    /// Verified from `ServerboundCommandSuggestionPacket.<clinit>`: `createStreamCodec(32500)`.
    pub const MAX_COMMAND_CHARS: usize = 32_500;

    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let mut w = PacketWriter::new(&mut staged);
        w.write_varint(self.transaction_id);
        put_string(&mut w, &self.command, Self::MAX_COMMAND_CHARS)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            transaction_id: strict_c2s_varint(r)?,
            command: c2s_string(r, Self::MAX_COMMAND_CHARS)?,
        })
    }
}

impl ServerboundPacket for CommandSuggestion {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::COMMAND_SUGGESTION;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// Single completion candidate in `ClientboundCommandSuggestionsPacket$Entry`.
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionMatch {
    pub text: String,
    pub tooltip: Option<NbtTag>,
}

/// S2C `play/clientbound/minecraft:command_suggestions` (ID 15).
///
/// Verified against 26.3 `ClientboundCommandSuggestionsPacket.STREAM_CODEC` and `Entry.STREAM_CODEC`:
/// `VAR_INT (id)`, `VAR_INT (start)`, `VAR_INT (length)`,
/// `List<(STRING_UTF8, TRUSTED_OPTIONAL_STREAM_CODEC Component)>`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSuggestions {
    pub transaction_id: i32,
    /// Offsets in Java UTF-16 code units, not Rust byte offsets.
    pub start: i32,
    pub length: i32,
    pub matches: Vec<SuggestionMatch>,
}

impl CommandSuggestions {
    fn validate(&self) -> ProtocolResult<()> {
        nonnegative(self.start, "suggestion start")?;
        nonnegative(self.length, "suggestion length")?;
        self.start
            .checked_add(self.length)
            .ok_or_else(|| bad("suggestion range overflow", -1))?;
        bounded(self.matches.len(), MAX_LIST)?;
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let transaction_id = r.read_varint()?;
        let start = r.read_varint()?;
        let length = r.read_varint()?;
        let n = count(r, MAX_LIST)?;
        let mut matches = Vec::with_capacity(n);
        for _ in 0..n {
            matches.push(SuggestionMatch {
                text: string(r, MAX_UTF16)?,
                tooltip: opt_nbt(r)?,
            });
        }
        let v = Self {
            transaction_id,
            start,
            length,
            matches,
        };
        v.validate()?;
        Ok(v)
    }
}

impl ClientboundPacket for CommandSuggestions {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::COMMAND_SUGGESTIONS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.transaction_id);
        w.write_varint(self.start);
        w.write_varint(self.length);
        put_count(&mut w, self.matches.len(), MAX_LIST)?;
        for v in &self.matches {
            put_string(&mut w, &v.text, MAX_UTF16)?;
            put_opt_nbt(&mut w, &v.tooltip)?;
        }
        Ok(())
    }
}

/// Bound chat formatting metadata (`ChatType$Bound.STREAM_CODEC` in 26.3).
///
/// Verified against 26.3 `ChatType$Bound.STREAM_CODEC`:
/// `ChatType.STREAM_CODEC (Holder: VarInt registry_id + 1)`,
/// `ComponentSerialization.TRUSTED_STREAM_CODEC (name)`,
/// `ComponentSerialization.TRUSTED_OPTIONAL_STREAM_CODEC (targetName)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTypeBound {
    /// Registry ID in `minecraft:chat_type` (encoded on the wire as `id + 1`).
    pub chat_type_id: i32,
    pub name: NbtTag,
    pub target_name: Option<NbtTag>,
}

impl ChatTypeBound {
    fn encode(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        let id = nonnegative(self.chat_type_id, "chat_type registry ID")?;
        let holder = id
            .checked_add(1)
            .ok_or_else(|| bad("chat_type holder overflow", id))?;
        w.write_varint(holder);
        put_nbt(w, &self.name)?;
        put_opt_nbt(w, &self.target_name)
    }

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let holder = r.read_varint()?;
        if holder <= 0 {
            return Err(bad("inline ChatType holder unsupported", holder));
        }
        Ok(Self {
            chat_type_id: holder - 1,
            name: nbt(r)?,
            target_name: opt_nbt(r)?,
        })
    }
}

/// S2C `play/clientbound/minecraft:disguised_chat` (ID 33).
///
/// Verified against 26.3 `ClientboundDisguisedChatPacket.STREAM_CODEC`:
/// `ComponentSerialization.TRUSTED_STREAM_CODEC (message)`, `ChatType$Bound.STREAM_CODEC`.
#[derive(Debug, Clone, PartialEq)]
pub struct DisguisedChat {
    pub message: NbtTag,
    pub chat_type: ChatTypeBound,
}

impl DisguisedChat {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            message: nbt(r)?,
            chat_type: ChatTypeBound::decode(r)?,
        })
    }
}

impl ClientboundPacket for DisguisedChat {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DISGUISED_CHAT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_nbt(&mut w, &self.message)?;
        self.chat_type.encode(&mut w)
    }
}

/// Wire property layout for a Brigadier `ArgumentTypeInfo` entry in 26.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParserSchema {
    Empty,
    Float,
    Double,
    Integer,
    Long,
    String,
    Entity,
    ScoreHolder,
    Time,
    Registry,
}

/// Verified Minecraft 26.3 (Protocol 777) `minecraft:command_argument_type` registry ID (0..=61)
/// to [`ParserSchema`] mapping.
///
/// Verified via `javap -c net.minecraft.commands.synchronization.ArgumentTypeInfos.bootstrap`
/// and `reports/registries.json`:
/// - `1` (`brigadier:float`) -> `FloatArgumentInfo`
/// - `2` (`brigadier:double`) -> `DoubleArgumentInfo`
/// - `3` (`brigadier:integer`) -> `IntegerArgumentInfo`
/// - `4` (`brigadier:long`) -> `LongArgumentInfo`
/// - `5` (`brigadier:string`) -> `StringArgumentSerializer`
/// - `6` (`minecraft:entity`) -> `EntityArgument$Info`
/// - `31` (`minecraft:score_holder`) -> `ScoreHolderArgument$Info`
/// - `43` (`minecraft:time`) -> `TimeArgument$Info` (signed BE `i32` min)
/// - `44..=48` (`resource_or_tag`, `resource_or_tag_key`, `resource`, `resource_key`,
///   `resource_selector`) -> `writeResourceKey` (`Identifier`)
/// - All remaining IDs in `0..=61` -> `SingletonArgumentInfo` (`Empty`).
#[must_use]
pub const fn parser_schema_26_3(parser_id: i32) -> Option<ParserSchema> {
    match parser_id {
        1 => Some(ParserSchema::Float),
        2 => Some(ParserSchema::Double),
        3 => Some(ParserSchema::Integer),
        4 => Some(ParserSchema::Long),
        5 => Some(ParserSchema::String),
        6 => Some(ParserSchema::Entity),
        31 => Some(ParserSchema::ScoreHolder),
        43 => Some(ParserSchema::Time),
        44..=48 => Some(ParserSchema::Registry),
        0 | 7..=30 | 32..=42 | 49..=61 => Some(ParserSchema::Empty),
        _ => None,
    }
}

/// Serialized properties for a Brigadier argument node in `ClientboundCommandsPacket`.
#[derive(Debug, Clone, PartialEq)]
pub enum ParserProperties {
    Empty,
    Float {
        min: Option<f32>,
        max: Option<f32>,
    },
    Double {
        min: Option<f64>,
        max: Option<f64>,
    },
    Integer {
        min: Option<i32>,
        max: Option<i32>,
    },
    Long {
        min: Option<i64>,
        max: Option<i64>,
    },
    /// `SINGLE_WORD = 0`, `QUOTABLE_PHRASE = 1`, `GREEDY_PHRASE = 2`.
    String {
        mode: i32,
    },
    /// `SINGLE = 0x01`, `PLAYERS_ONLY = 0x02`.
    Entity {
        flags: u8,
    },
    /// `MULTIPLE = 0x01`.
    ScoreHolder {
        flags: u8,
    },
    /// Signed big-endian `i32` minimum ticks (`TimeArgument$Info.serializeToNetwork`).
    Time {
        minimum: i32,
    },
    /// Target registry `Identifier` (`FriendlyByteBuf.writeResourceKey`).
    Registry {
        registry: String,
    },
}

fn range_flags<T>(min: &Option<T>, max: &Option<T>) -> u8 {
    u8::from(min.is_some()) | (u8::from(max.is_some()) << 1)
}

fn flags(r: &mut PacketReader<'_>, allowed: u8, name: &'static str) -> ProtocolResult<u8> {
    let b = r.read_u8()?;
    if b & !allowed == 0 {
        Ok(b)
    } else {
        Err(bad(name, b.into()))
    }
}

fn ordered<T: PartialOrd>(min: &Option<T>, max: &Option<T>) -> ProtocolResult<()> {
    if let (Some(a), Some(b)) = (min, max)
        && (a > b || a.partial_cmp(b).is_none())
    {
        return Err(bad("parser range", -1));
    }
    Ok(())
}

impl ParserProperties {
    pub fn schema(&self) -> ParserSchema {
        match self {
            Self::Empty => ParserSchema::Empty,
            Self::Float { .. } => ParserSchema::Float,
            Self::Double { .. } => ParserSchema::Double,
            Self::Integer { .. } => ParserSchema::Integer,
            Self::Long { .. } => ParserSchema::Long,
            Self::String { .. } => ParserSchema::String,
            Self::Entity { .. } => ParserSchema::Entity,
            Self::ScoreHolder { .. } => ParserSchema::ScoreHolder,
            Self::Time { .. } => ParserSchema::Time,
            Self::Registry { .. } => ParserSchema::Registry,
        }
    }

    fn encode(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Empty => {}
            Self::Float { min, max } => {
                ordered(min, max)?;
                w.write_u8(range_flags(min, max));
                if let Some(v) = min {
                    w.write_f32(finite(*v, "float min")?);
                }
                if let Some(v) = max {
                    w.write_f32(finite(*v, "float max")?);
                }
            }
            Self::Double { min, max } => {
                ordered(min, max)?;
                w.write_u8(range_flags(min, max));
                if let Some(v) = min {
                    w.write_f64(finite64(*v, "double min")?);
                }
                if let Some(v) = max {
                    w.write_f64(finite64(*v, "double max")?);
                }
            }
            Self::Integer { min, max } => {
                ordered(min, max)?;
                w.write_u8(range_flags(min, max));
                if let Some(v) = min {
                    w.write_i32(*v);
                }
                if let Some(v) = max {
                    w.write_i32(*v);
                }
            }
            Self::Long { min, max } => {
                ordered(min, max)?;
                w.write_u8(range_flags(min, max));
                if let Some(v) = min {
                    w.write_i64(*v);
                }
                if let Some(v) = max {
                    w.write_i64(*v);
                }
            }
            Self::String { mode } => {
                if !(0..=2).contains(mode) {
                    return Err(bad("Brigadier string mode", *mode));
                }
                w.write_varint(*mode);
            }
            Self::Entity { flags: b } => {
                if b & !3 != 0 {
                    return Err(bad("entity parser flags", (*b).into()));
                }
                w.write_u8(*b);
            }
            Self::ScoreHolder { flags: b } => {
                if b & !1 != 0 {
                    return Err(bad("score holder flags", (*b).into()));
                }
                w.write_u8(*b);
            }
            Self::Time { minimum } => w.write_i32(*minimum),
            Self::Registry { registry } => put_id(w, registry)?,
        }
        Ok(())
    }

    fn decode(r: &mut PacketReader<'_>, schema: ParserSchema) -> ProtocolResult<Self> {
        macro_rules! range {
            ($variant:ident, $read:expr) => {{
                let bits = flags(r, 3, "parser range flags")?;
                let min = if bits & 1 != 0 { Some($read) } else { None };
                let max = if bits & 2 != 0 { Some($read) } else { None };
                ordered(&min, &max)?;
                Self::$variant { min, max }
            }};
        }
        Ok(match schema {
            ParserSchema::Empty => Self::Empty,
            ParserSchema::Float => range!(Float, finite(r.read_f32()?, "float parser bound")?),
            ParserSchema::Double => {
                range!(Double, finite64(r.read_f64()?, "double parser bound")?)
            }
            ParserSchema::Integer => range!(Integer, r.read_i32()?),
            ParserSchema::Long => range!(Long, r.read_i64()?),
            ParserSchema::String => {
                let mode = r.read_varint()?;
                if !(0..=2).contains(&mode) {
                    return Err(bad("Brigadier string mode", mode));
                }
                Self::String { mode }
            }
            ParserSchema::Entity => Self::Entity {
                flags: flags(r, 3, "entity parser flags")?,
            },
            ParserSchema::ScoreHolder => Self::ScoreHolder {
                flags: flags(r, 1, "score holder flags")?,
            },
            ParserSchema::Time => Self::Time {
                minimum: r.read_i32()?,
            },
            ParserSchema::Registry => Self::Registry { registry: id(r)? },
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandNodeKind {
    Root,
    Literal {
        name: String,
    },
    Argument {
        name: String,
        parser_id: i32,
        properties: ParserProperties,
        suggestions: Option<String>,
    },
}

/// Single node in `ClientboundCommandsPacket`.
///
/// Verified flags in 26.3 `ClientboundCommandsPacket`:
/// `MASK_TYPE = 0x03`, `FLAG_EXECUTABLE = 0x04`, `FLAG_REDIRECT = 0x08`,
/// `FLAG_CUSTOM_SUGGESTIONS = 0x10`, `FLAG_RESTRICTED = 0x20`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandNode {
    pub kind: CommandNodeKind,
    pub executable: bool,
    pub restricted: bool,
    pub children: Vec<i32>,
    pub redirect: Option<i32>,
}

/// S2C `play/clientbound/minecraft:commands` (ID 16).
///
/// Verified against 26.3 `ClientboundCommandsPacket`, `Entry`, and `ArgumentNodeStub`.
/// Constructed via [`Commands::new_26_3`], [`Commands::decode_26_3`], [`Commands::new`], or
/// [`Commands::decode_with`] so every argument node's parser ID and property layout is validated.
#[derive(Debug, Clone, PartialEq)]
pub struct Commands {
    nodes: Vec<CommandNode>,
    root_index: i32,
}

impl Commands {
    /// Constructs a validated 26.3 Brigadier command graph using [`parser_schema_26_3`].
    pub fn new_26_3(nodes: Vec<CommandNode>, root_index: i32) -> ProtocolResult<Self> {
        Self::new(nodes, root_index, parser_schema_26_3)
    }

    /// Decodes a 26.3 `ClientboundCommandsPacket` body using [`parser_schema_26_3`].
    pub fn decode_26_3(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_with(r, parser_schema_26_3)
    }

    pub fn new(
        nodes: Vec<CommandNode>,
        root_index: i32,
        schema_of: impl Fn(i32) -> Option<ParserSchema>,
    ) -> ProtocolResult<Self> {
        let v = Self { nodes, root_index };
        v.validate()?;
        for node in &v.nodes {
            if let CommandNodeKind::Argument {
                parser_id,
                properties,
                ..
            } = &node.kind
                && schema_of(*parser_id) != Some(properties.schema())
            {
                return Err(bad("Brigadier parser ID/layout", *parser_id));
            }
        }
        Ok(v)
    }

    pub fn nodes(&self) -> &[CommandNode] {
        &self.nodes
    }

    pub fn root_index(&self) -> i32 {
        self.root_index
    }

    fn validate(&self) -> ProtocolResult<()> {
        let n = bounded(self.nodes.len(), MAX_LIST)?;
        let index = |i: i32| -> ProtocolResult<usize> {
            if i >= 0 && (i as usize) < n {
                Ok(i as usize)
            } else {
                Err(bad("Brigadier node index", i))
            }
        };
        let root = index(self.root_index)?;
        if !matches!(&self.nodes[root].kind, CommandNodeKind::Root) {
            return Err(bad("Brigadier root", self.root_index));
        }
        let mut indegree = vec![0usize; n];
        let mut edges = 0usize;
        for (i, node) in self.nodes.iter().enumerate() {
            if matches!(&node.kind, CommandNodeKind::Root)
                && (i != root || node.executable || node.restricted || node.redirect.is_some())
            {
                return Err(bad("Brigadier root flags", i as i32));
            }
            if let Some(j) = node.redirect {
                index(j)?;
            }
            bounded(node.children.len(), MAX_LIST)?;
            edges = edges
                .checked_add(node.children.len())
                .ok_or_else(|| bad("Brigadier edges", -1))?;
            bounded(edges, 1_048_576)?;
            let mut seen = BTreeSet::new();
            for &j in &node.children {
                let j = index(j)?;
                if j == root || !seen.insert(j) {
                    return Err(bad("Brigadier child", j as i32));
                }
                indegree[j] += 1;
            }
            if let CommandNodeKind::Argument { parser_id, .. } = &node.kind {
                nonnegative(*parser_id, "Brigadier parser ID")?;
            }
        }
        let mut queue: VecDeque<_> = indegree
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (*d == 0).then_some(i))
            .collect();
        let mut visited = 0;
        while let Some(i) = queue.pop_front() {
            visited += 1;
            for &j in &self.nodes[i].children {
                let j = j as usize;
                indegree[j] -= 1;
                if indegree[j] == 0 {
                    queue.push_back(j);
                }
            }
        }
        if visited != n {
            return Err(bad("Brigadier child cycle", -1));
        }
        Ok(())
    }

    pub fn decode_with(
        r: &mut PacketReader<'_>,
        schema_of: impl Fn(i32) -> Option<ParserSchema>,
    ) -> ProtocolResult<Self> {
        let n = count(r, MAX_LIST)?;
        let mut nodes = Vec::with_capacity(n);
        let mut edges = 0usize;
        for _ in 0..n {
            // Verified 26.3 ClientboundCommandsPacket flags: bits 0..=5 (0x3f).
            let f = flags(r, 0x3f, "Brigadier node flags")?;
            let k = count(r, MAX_LIST)?;
            edges = edges
                .checked_add(k)
                .ok_or_else(|| bad("Brigadier edges", -1))?;
            bounded(edges, 1_048_576)?;
            let mut children = Vec::with_capacity(k);
            for _ in 0..k {
                children.push(r.read_varint()?);
            }
            let redirect = if f & 0x08 != 0 {
                Some(r.read_varint()?)
            } else {
                None
            };
            if f & 0x10 != 0 && f & 3 != 2 {
                return Err(bad("Brigadier suggestions flag", f.into()));
            }
            let kind = match f & 3 {
                0 => CommandNodeKind::Root,
                1 => CommandNodeKind::Literal {
                    name: string(r, MAX_UTF16)?,
                },
                2 => {
                    let name = string(r, MAX_UTF16)?;
                    let parser_id = nonnegative(r.read_varint()?, "Brigadier parser ID")?;
                    let schema = schema_of(parser_id)
                        .ok_or_else(|| bad("unknown Brigadier parser", parser_id))?;
                    let properties = ParserProperties::decode(r, schema)?;
                    let suggestions = if f & 0x10 != 0 { Some(id(r)?) } else { None };
                    CommandNodeKind::Argument {
                        name,
                        parser_id,
                        properties,
                        suggestions,
                    }
                }
                v => return Err(bad("Brigadier node type", v.into())),
            };
            nodes.push(CommandNode {
                kind,
                executable: f & 0x04 != 0,
                restricted: f & 0x20 != 0,
                children,
                redirect,
            });
        }
        Self::new(nodes, r.read_varint()?, schema_of)
    }
}

impl ClientboundPacket for Commands {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::COMMANDS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        put_count(&mut w, self.nodes.len(), MAX_LIST)?;
        for node in &self.nodes {
            let mut f = match &node.kind {
                CommandNodeKind::Root => 0,
                CommandNodeKind::Literal { .. } => 1,
                CommandNodeKind::Argument { suggestions, .. } => {
                    2 | if suggestions.is_some() { 0x10 } else { 0 }
                }
            };
            if node.executable {
                f |= 0x04;
            }
            if node.redirect.is_some() {
                f |= 0x08;
            }
            if node.restricted {
                f |= 0x20;
            }
            w.write_u8(f);
            put_count(&mut w, node.children.len(), MAX_LIST)?;
            for &child in &node.children {
                w.write_varint(child);
            }
            if let Some(redirect) = node.redirect {
                w.write_varint(redirect);
            }
            match &node.kind {
                CommandNodeKind::Root => {}
                CommandNodeKind::Literal { name } => put_string(&mut w, name, MAX_UTF16)?,
                CommandNodeKind::Argument {
                    name,
                    parser_id,
                    properties,
                    suggestions,
                } => {
                    put_string(&mut w, name, MAX_UTF16)?;
                    w.write_varint(*parser_id);
                    properties.encode(&mut w)?;
                    if let Some(s) = suggestions {
                        put_id(&mut w, s)?;
                    }
                }
            }
        }
        w.write_varint(self.root_index);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_round_trip() {
        for signature in [None, Some([0xa5; 256])] {
            let p = ChatMessage {
                message: "hello 한글".into(),
                timestamp: 1234,
                salt: -7,
                signature,
                message_count: 11,
                acknowledged: [0x81, 0x40, 0x0f],
                checksum: 0xfe,
            };
            let mut b = BytesMut::new();
            p.encode_body(&mut b).unwrap();
            let q = ChatMessage::decode(&mut PacketReader::new(&b)).unwrap();
            assert_eq!(q, p);
        }
    }

    #[test]
    fn suggestion_request_round_trip_and_32500_cap() {
        let p = CommandSuggestion {
            transaction_id: 42,
            command: "/say a".into(),
        };
        let mut b = BytesMut::new();
        p.encode_body(&mut b).unwrap();
        assert_eq!(
            CommandSuggestion::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        // 26.3 ServerboundCommandSuggestionPacket caps command at 32500 UTF-16 units.
        let too_long = CommandSuggestion {
            transaction_id: 1,
            command: "a".repeat(32_501),
        };
        assert!(too_long.encode_body(&mut BytesMut::new()).is_err());
    }

    #[test]
    fn suggestions_round_trip() {
        let p = CommandSuggestions {
            transaction_id: 42,
            start: 5,
            length: 1,
            matches: vec![
                SuggestionMatch {
                    text: "abc".into(),
                    tooltip: None,
                },
                SuggestionMatch {
                    text: "def".into(),
                    tooltip: Some(NbtTag::String("hint".into())),
                },
            ],
        };
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        let mut r = PacketReader::new(&a);
        let q = CommandSuggestions::decode_body(&mut r).unwrap();
        end(&mut r, CommandSuggestions::PACKET_ID).unwrap();
        assert_eq!(p, q);
    }

    #[test]
    fn disguised_chat_round_trip() {
        let p = DisguisedChat {
            message: NbtTag::String("hello".into()),
            chat_type: ChatTypeBound {
                chat_type_id: 0,
                name: NbtTag::String("Server".into()),
                target_name: Some(NbtTag::String("Alex".into())),
            },
        };
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        let mut r = PacketReader::new(&a);
        let q = DisguisedChat::decode_body(&mut r).unwrap();
        end(&mut r, DisguisedChat::PACKET_ID).unwrap();
        assert_eq!(p, q);
    }

    #[test]
    fn commands_26_3_round_trip_including_restricted_flag() {
        let p = Commands::new_26_3(
            vec![
                CommandNode {
                    kind: CommandNodeKind::Root,
                    executable: false,
                    restricted: false,
                    children: vec![1],
                    redirect: None,
                },
                CommandNode {
                    kind: CommandNodeKind::Literal {
                        name: "test".into(),
                    },
                    executable: true,
                    restricted: true,
                    children: vec![2, 3],
                    redirect: None,
                },
                CommandNode {
                    kind: CommandNodeKind::Argument {
                        name: "number".into(),
                        parser_id: 3, // brigadier:integer
                        properties: ParserProperties::Integer {
                            min: Some(-1),
                            max: Some(42),
                        },
                        suggestions: Some("minecraft:ask_server".into()),
                    },
                    executable: true,
                    restricted: false,
                    children: vec![],
                    redirect: Some(0),
                },
                CommandNode {
                    kind: CommandNodeKind::Argument {
                        name: "item".into(),
                        parser_id: 46, // minecraft:resource
                        properties: ParserProperties::Registry {
                            registry: "minecraft:item".into(),
                        },
                        suggestions: None,
                    },
                    executable: true,
                    restricted: false,
                    children: vec![],
                    redirect: None,
                },
            ],
            0,
        )
        .unwrap();
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        let mut r = PacketReader::new(&a);
        let q = Commands::decode_26_3(&mut r).unwrap();
        end(&mut r, Commands::PACKET_ID).unwrap();
        assert_eq!(p, q);
        assert!(parser_schema_26_3(62).is_none());
        assert_eq!(parser_schema_26_3(61), Some(ParserSchema::Empty));
    }

    #[test]
    fn s11k_play_c2s_rejects_malformed_and_oversized_client_frames() {
        use crate::packets::inventory::{
            Attack, ContainerClickC2S, HashedStack, Interact, UseItem,
        };
        use crate::packets::play::InteractionHand;
        use crate::packets::play_c2s_blocks_books::BlockEntityTagQueryC2S;
        let overflow = [0x80, 0x80, 0x80, 0x80, 0x10];
        let bad_suggestion = [overflow.as_slice(), &[0]].concat();
        assert!(matches!(
            CommandSuggestion::decode(&mut PacketReader::new(&bad_suggestion)),
            Err(ProtocolError::VarIntTooLong)
        ));
        let bad_chat = [overflow.as_slice(), &[0; 22]].concat();
        assert!(matches!(
            ChatMessage::decode(&mut PacketReader::new(&bad_chat)),
            Err(ProtocolError::VarIntTooLong)
        ));
        assert!(matches!(
            ChatMessage::decode(&mut PacketReader::new(&[0x81, 6])),
            Err(ProtocolError::StringTooLong {
                len: 769,
                max: 768,
                ..
            })
        ));
        assert!(matches!(
            Attack::decode(&mut PacketReader::new(&overflow)),
            Err(ProtocolError::VarIntTooLong)
        ));
        let bad_tag = [overflow.as_slice(), &[0; 8]].concat();
        assert!(matches!(
            BlockEntityTagQueryC2S::decode(&mut PacketReader::new(&bad_tag)),
            Err(ProtocolError::VarIntTooLong)
        ));
        let bad_lp = [&[1, 0, 4, 0, 0, 0, 0, 0][..], overflow.as_slice(), &[0]].concat();
        assert!(matches!(
            Interact::decode(&mut PacketReader::new(&bad_lp)),
            Err(ProtocolError::VarIntTooLong)
        ));
        let bad_hash = [&[1, 1, 1][..], overflow.as_slice(), &[0]].concat();
        assert!(matches!(
            HashedStack::decode_exact(&bad_hash),
            Err(ProtocolError::VarIntTooLong)
        ));
        let bad_click = [0, 0, 0, 0, 0, 0, 0x81, 1];
        assert!(matches!(
            ContainerClickC2S::decode(&mut PacketReader::new(&bad_click)),
            Err(ProtocolError::LengthExceedsLimit { len: 129, max: 128 })
        ));
        let huge = vec![0; 8 * 1024 * 1024 + 1];
        assert!(matches!(
            ContainerClickC2S::decode(&mut PacketReader::new(&huge)),
            Err(ProtocolError::LengthExceedsLimit { .. })
        ));
        let mut out = BytesMut::from(&b"keep"[..]);
        let bad = CommandSuggestion {
            transaction_id: 1,
            command: "x".repeat(32_501),
        };
        assert!(bad.encode_body(&mut out).is_err());
        assert_eq!(out.as_ref(), b"keep");
        let bad = UseItem {
            hand: InteractionHand::MainHand,
            sequence: 0,
            yaw: 0.0,
            pitch: f32::NAN,
        };
        assert!(bad.encode_body(&mut out).is_err());
        assert_eq!(out.as_ref(), b"keep");
        let mut oversized = BytesMut::new();
        let mut w = PacketWriter::new(&mut oversized);
        w.write_varint(0);
        w.write_varint(97_501);
        assert!(matches!(
            CommandSuggestion::decode(&mut PacketReader::new(&oversized)),
            Err(ProtocolError::StringTooLong {
                len: 97_501,
                max: 97_500,
                ..
            })
        ));
    }
}
