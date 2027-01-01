#![forbid(unsafe_code)]
//! Minecraft 26.3 protocol 777, PLAY S2C body codecs only (no frame/ID).
//! Current supplied javap establishes the outer fields. Prior actual
//! 26.3 audit seq2592 (same nested jar) resolves DamageEvent, SwingAnimation,
//! holderRegistry and network-NBT/Identifier conventions; prior supplied
//! seq2994 resolves MobEffect numeric holder ID. Neither is a new JAR run.
//! Pinned named 26.3 jar a362163e... verifies UpdateMobEffect full reader/writer.
//! Trusted components below cover strictly parsed text/translate/keybind
//! and list branches; registry-dependent rich style/content remain partial.
//! No gameplay mutation. Native committed player/entity/scope/visibility/
//! connection-registry generation must be validated before queue publication.
use crate::generated::packet_ids::play;
use crate::packets::ClientboundPacket;
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};
use bytes::BytesMut;
use std::collections::BTreeSet;
const MAX_STATS: usize = 4096;
const MAX_STATS_BODY: usize = 1024 * 1024;
const MAX_COMPONENT: usize = 256 * 1024;
const MAX_EFFECT_TAIL: usize = 1;
const MAX_IDENT_BYTES: usize = DEFAULT_MAX_STRING_CHARS * 3;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn limit(len: usize, max: usize) -> ProtocolResult<()> {
    if len > max {
        Err(ProtocolError::LengthExceedsLimit { len, max })
    } else {
        Ok(())
    }
}
fn nonneg(v: i32, k: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(bad(k, v)) } else { Ok(v) }
}
fn vi(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut bits = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        bits |= u32::from(b & 0x7f) << (i * 7);
        if b & 0x80 == 0 {
            if i > 0 && b == 0 {
                return Err(bad("noncanonical combat VarInt", bits as i32));
            }
            return Ok(bits as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = vi(r)?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    limit(n, max)?;
    Ok(n)
}
fn bool_read(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("boolean", i32::from(v))),
    }
}
fn end<T: ClientboundPacket>(r: &PacketReader<'_>) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: T::PACKET_ID,
            remaining: r.remaining(),
        })
    }
}
fn ident(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    let n = count(r, MAX_IDENT_BYTES)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    let chars = s.encode_utf16().count();
    if chars > DEFAULT_MAX_STRING_CHARS {
        return Err(ProtocolError::StringTooLong {
            len: chars,
            max: DEFAULT_MAX_STRING_CHARS,
            max_chars: DEFAULT_MAX_STRING_CHARS,
        });
    }
    Identifier::parse(s)
}
fn write_ident(w: &mut PacketWriter<'_>, id: &Identifier) -> ProtocolResult<()> {
    let s = id.as_str();
    limit(s.len(), MAX_IDENT_BYTES)?;
    limit(s.encode_utf16().count(), DEFAULT_MAX_STRING_CHARS)?;
    w.write_identifier(id)
}
fn read_opt_entity(r: &mut PacketReader<'_>) -> ProtocolResult<Option<i32>> {
    let n = nonneg(vi(r)?, "optional entity id")?;
    Ok(if n == 0 { None } else { Some(n - 1) })
}
fn write_opt_entity(w: &mut PacketWriter<'_>, v: Option<i32>) -> ProtocolResult<()> {
    let n = match v {
        None => 0,
        Some(v) => nonneg(v, "entity id")?
            .checked_add(1)
            .ok_or_else(|| bad("optional entity id overflow", v))?,
    };
    w.write_varint(n);
    Ok(())
}
fn check_point(p: [f64; 3]) -> ProtocolResult<[f64; 3]> {
    if p.iter().all(|x| x.is_finite()) {
        Ok(p)
    } else {
        Err(bad("nonfinite source position", 0))
    }
}
trait Body: Sized {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self>;
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()>;
}

/// Official MC 26.3 Stat.STREAM_CODEC identity:
/// `stat_type_id` (0..=8) dispatched to its value registry:
/// 0=mined (block 0..1286), 1..=5 (item 0..1658), 6..=7 (entity_type 0..161), 8=custom (custom_stat 0..78).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StatIdentity {
    pub stat_type_id: i32,
    pub value_id: i32,
}
impl StatIdentity {
    fn validate(self) -> ProtocolResult<Self> {
        let known_value = match self.stat_type_id {
            // The generated build does not expose block or custom_stat
            // entry tables; exact verified contiguous report ranges.
            0 => (0..1286).contains(&self.value_id),
            1..=5 => crate::generated::registries::item::by_id(self.value_id).is_some(),
            6..=7 => crate::generated::registries::entity_type::by_id(self.value_id).is_some(),
            8 => (0..78).contains(&self.value_id),
            other => return Err(bad("stat type registry id", other)),
        };
        if !known_value {
            return Err(bad("stat value registry id", self.value_id));
        }
        Ok(self)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatKey {
    identity: StatIdentity,
    wire: Vec<u8>,
}
impl StatKey {
    pub fn identity(&self) -> StatIdentity {
        self.identity
    }
    pub fn new(identity: StatIdentity) -> ProtocolResult<Self> {
        let identity = identity.validate()?;
        let mut buf = BytesMut::new();
        let mut w = PacketWriter::new(&mut buf);
        w.write_varint(identity.stat_type_id);
        w.write_varint(identity.value_id);
        Ok(Self {
            identity,
            wire: buf.to_vec(),
        })
    }
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let stat_type_id = vi(r)?;
        let value_id = vi(r)?;
        Self::new(StatIdentity {
            stat_type_id,
            value_id,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatEntry {
    pub key: StatKey,
    pub value: i32,
}
/// id 3: ByteBufCodecs.map(Stat.STREAM_CODEC, VAR_INT).
/// MC 26.3 Stat.STREAM_CODEC encodes 2 canonical VarInts: stat_type_id (0..=8)
/// followed by the bounded value registry ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwardStatsS2C {
    pub stats: Vec<StatEntry>,
}
impl Body for AwardStatsS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        limit(r.remaining(), MAX_STATS_BODY)?;
        let n = count(r, MAX_STATS)?;
        let mut stats = Vec::with_capacity(n.min(256));
        let mut keys = BTreeSet::new();
        for _ in 0..n {
            let key = StatKey::read_from(r)?;
            if !keys.insert(key.identity) {
                return Err(bad("duplicate stat identity", key.identity.stat_type_id));
            }
            stats.push(StatEntry { key, value: vi(r)? });
        }
        Ok(Self { stats })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        limit(self.stats.len(), MAX_STATS)?;
        let mut keys = BTreeSet::new();
        let mut bytes = 5usize;
        for e in &self.stats {
            e.key.identity.validate()?;
            if !keys.insert(e.key.identity) {
                return Err(bad("duplicate stat identity", e.key.identity.stat_type_id));
            }
            bytes = bytes.checked_add(e.key.wire.len() + 5).ok_or(
                ProtocolError::LengthExceedsLimit {
                    len: usize::MAX,
                    max: MAX_STATS_BODY,
                },
            )?;
            limit(bytes, MAX_STATS_BODY)?;
        }
        w.write_varint(self.stats.len() as i32);
        for e in &self.stats {
            w.write_slice(&e.key.wire);
            w.write_varint(e.value);
        }
        Ok(())
    }
}
impl ClientboundPacket for AwardStatsS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::AWARD_STATS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl AwardStatsS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 22: Identifier cooldown group, not numeric item registry ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CooldownS2C {
    pub cooldown_group: Identifier,
    pub duration: i32,
}
impl Body for CooldownS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            cooldown_group: ident(r)?,
            duration: vi(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_ident(w, &self.cooldown_group)?;
        w.write_varint(self.duration);
        Ok(())
    }
}
impl ClientboundPacket for CooldownS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::COOLDOWN;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl CooldownS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 25: holderRegistry ID (NOT direct-holder ID+1), cause/direct entity
/// optionals each 0=None / n+1=Some(n), then independent position optional
/// (bool followed by 3 big-endian f64, NOT LpVec3). No damage amount field.
#[derive(Clone, Debug, PartialEq)]
pub struct DamageEventS2C {
    pub entity_id: i32,
    pub source_type_id: i32,
    pub source_cause_id: Option<i32>,
    pub source_direct_id: Option<i32>,
    pub source_position: Option<[f64; 3]>,
}
impl Body for DamageEventS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = vi(r)?;
        let source_type_id = nonneg(vi(r)?, "damage type registry id")?;
        let source_cause_id = read_opt_entity(r)?;
        let source_direct_id = read_opt_entity(r)?;
        let source_position = if bool_read(r)? {
            Some(check_point([r.read_f64()?, r.read_f64()?, r.read_f64()?])?)
        } else {
            None
        };
        Ok(Self {
            entity_id,
            source_type_id,
            source_cause_id,
            source_direct_id,
            source_position,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.entity_id);
        w.write_varint(nonneg(self.source_type_id, "damage type registry id")?);
        write_opt_entity(w, self.source_cause_id)?;
        write_opt_entity(w, self.source_direct_id)?;
        w.write_bool(self.source_position.is_some());
        if let Some(p) = self.source_position {
            for v in check_point(p)? {
                w.write_f64(v);
            }
        }
        Ok(())
    }
}
impl ClientboundPacket for DamageEventS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DAMAGE_EVENT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl DamageEventS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 67: duration VarInt ONLY, no old opponent entity field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerCombatEndS2C {
    pub duration: i32,
}
impl Body for PlayerCombatEndS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self { duration: vi(r)? })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.duration);
        Ok(())
    }
}
impl ClientboundPacket for PlayerCombatEndS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_COMBAT_END;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl PlayerCombatEndS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 68: StreamCodec.unit(INSTANCE), zero-byte body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PlayerCombatEnterS2C;
impl Body for PlayerCombatEnterS2C {
    fn read(_: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
    fn write(&self, _: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Ok(())
    }
}
impl ClientboundPacket for PlayerCombatEnterS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_COMBAT_ENTER;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl PlayerCombatEnterS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

// Current NbtTag helper declarations/semantic Component codec absent.
// Prior audited TRUSTED_STREAM_CODEC network NBT convention: root type byte, no name, no outer
// length. Literal text can safely use root TAG_String (8), u16 MUTF-8 length.
// Other trusted Component variants require actual native semantic validation.
fn nbt_error(msg: &str) -> ProtocolError {
    ProtocolError::Nbt(msg.into())
}
pub(crate) fn mutf8_encode(s: &str) -> ProtocolResult<Vec<u8>> {
    // UTF-8 length never exceeds MUTF-8 length for valid Rust Unicode.
    limit(s.len(), u16::MAX as usize)?;
    // Before allocation, validate UTF-16 MUTF output length without overflow.
    let n = s.encode_utf16().try_fold(0usize, |n, u| {
        let z = if (1..=0x7f).contains(&u) {
            1
        } else if u <= 0x7ff {
            2
        } else {
            3
        };
        n.checked_add(z)
            .ok_or_else(|| nbt_error("MUTF length overflow"))
    })?;
    limit(n, u16::MAX as usize)?;
    let mut out = Vec::with_capacity(n);
    for u in s.encode_utf16() {
        if (1..=0x7f).contains(&u) {
            out.push(u as u8);
        } else if u <= 0x7ff {
            out.push((0xc0 | (u >> 6)) as u8);
            out.push((0x80 | (u & 63)) as u8);
        } else {
            out.push((0xe0 | (u >> 12)) as u8);
            out.push((0x80 | ((u >> 6) & 63)) as u8);
            out.push((0x80 | (u & 63)) as u8);
        }
    }
    Ok(out)
}
pub(crate) fn mutf8_decode(raw: &[u8]) -> ProtocolResult<String> {
    limit(raw.len(), u16::MAX as usize)?;
    let mut i = 0;
    let mut units = Vec::with_capacity(raw.len());
    while i < raw.len() {
        let a = raw[i];
        i += 1;
        let u = match a {
            1..=0x7f => u16::from(a),
            0xc0..=0xdf => {
                let b = *raw.get(i).ok_or_else(|| nbt_error("short MUTF pair"))?;
                i += 1;
                if b & 0xc0 != 0x80 {
                    return Err(nbt_error("MUTF continuation"));
                }
                let u = (u16::from(a & 31) << 6) | u16::from(b & 63);
                if u != 0 && u < 0x80 {
                    return Err(nbt_error("noncanonical MUTF pair"));
                }
                u
            }
            0xe0..=0xef => {
                let b = *raw.get(i).ok_or_else(|| nbt_error("short MUTF triple"))?;
                let c = *raw
                    .get(i + 1)
                    .ok_or_else(|| nbt_error("short MUTF triple"))?;
                i += 2;
                if b & 0xc0 != 0x80 || c & 0xc0 != 0x80 {
                    return Err(nbt_error("MUTF continuation"));
                }
                let u = (u16::from(a & 15) << 12) | (u16::from(b & 63) << 6) | u16::from(c & 63);
                if u < 0x800 {
                    return Err(nbt_error("noncanonical MUTF triple"));
                }
                u
            }
            _ => return Err(nbt_error("invalid MUTF lead byte")),
        };
        units.push(u);
    }
    String::from_utf16(&units).map_err(|_| nbt_error("unpaired MUTF surrogate"))
}
/// Context-independent fields from the MC 26.3 Style.Serializer MAP_CODEC.
/// The registry-dependent click/hover fields and array-form shadow color
/// remain intentionally unsupported, rather than accepting arbitrary NBT.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BasicTextStyle {
    pub color: Option<String>,
    pub shadow_color: Option<i32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
    pub insertion: Option<String>,
    pub font: Option<Identifier>,
}
impl BasicTextStyle {
    fn read_field(&mut self, name: &str, id: u8, r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
        // TextColor.parseColor: named ChatFormatting colors or a nonnegative
        // hexadecimal RGB in the 24-bit range; not arbitrary formatting text.
        let boolean = |r: &mut PacketReader<'_>| bool_read(r);
        match (name, id) {
            ("color", 8) => {
                let v = text_string(r)?;
                let named = matches!(
                    v.as_str(),
                    "black"
                        | "dark_blue"
                        | "dark_green"
                        | "dark_aqua"
                        | "dark_red"
                        | "dark_purple"
                        | "gold"
                        | "gray"
                        | "dark_gray"
                        | "blue"
                        | "green"
                        | "aqua"
                        | "red"
                        | "light_purple"
                        | "yellow"
                        | "white"
                );
                let hex = v
                    .strip_prefix('#')
                    .and_then(|s| i32::from_str_radix(s, 16).ok())
                    .is_some_and(|n| (0..=0xffffff).contains(&n));
                if !named && !hex {
                    return Err(nbt_error("invalid text color"));
                }
                self.color = Some(v);
            }
            ("shadow_color", 3) => self.shadow_color = Some(r.read_i32()?),
            ("bold", 1) => self.bold = Some(boolean(r)?),
            ("italic", 1) => self.italic = Some(boolean(r)?),
            ("underlined", 1) => self.underlined = Some(boolean(r)?),
            ("strikethrough", 1) => self.strikethrough = Some(boolean(r)?),
            ("obfuscated", 1) => self.obfuscated = Some(boolean(r)?),
            ("insertion", 8) => self.insertion = Some(text_string(r)?),
            ("font", 8) => self.font = Some(Identifier::parse(&text_string(r)?)?),
            _ => return Ok(false),
        }
        Ok(true)
    }
}
/// An exact validated Style NBT branch. Preserve the source bytes (including
/// field order); no opaque or guessed registry-dependent event fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BasicStyleWire {
    wire: Vec<u8>,
    meaning: BasicTextStyle,
}
impl BasicStyleWire {
    pub fn from_style_bytes(wire: &[u8]) -> ProtocolResult<Self> {
        limit(wire.len(), MAX_COMPONENT)?;
        let mut r = PacketReader::new(wire);
        let style = Self::read_embedded(&mut r)?;
        if !r.is_empty() {
            return Err(nbt_error("trailing Style bytes"));
        }
        Ok(style)
    }
    pub fn meaning(&self) -> &BasicTextStyle {
        &self.meaning
    }
    pub fn is_default(&self) -> bool {
        self.meaning == BasicTextStyle::default()
    }
    pub(crate) fn read_embedded(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let input = r.remaining_slice();
        let mut q = PacketReader::new(&input[..input.len().min(MAX_COMPONENT)]);
        if q.read_u8()? != 10 {
            return Err(nbt_error("Style requires compound root"));
        }
        let mut meaning = BasicTextStyle::default();
        let mut seen = BTreeSet::new();
        loop {
            let id = q.read_u8()?;
            if id == 0 {
                break;
            }
            let key = text_string(&mut q)?;
            if !seen.insert(key.clone()) {
                return Err(nbt_error("duplicate Style field"));
            }
            if !meaning.read_field(&key, id, &mut q)? {
                return Err(nbt_error(
                    "Style field outside concrete noninteractive subset",
                ));
            }
        }
        let n = input.len().min(MAX_COMPONENT) - q.remaining();
        Ok(Self {
            wire: r.read_bytes(n)?.to_vec(),
            meaning,
        })
    }
    pub(crate) fn put(&self, w: &mut PacketWriter<'_>) {
        w.write_slice(&self.wire);
    }
}
/// Exact numeric NBT primitives in a TranslatableContents argument, not
/// standalone Components. Float/double bits are retained without coercion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranslationNumber {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    FloatBits(u32),
    DoubleBits(u64),
}
/// Concrete semantic portion of the actual recursive Component codec.
/// Literal, translatable primitive/component arguments, keybind, sequences
/// and the noninteractive Style subset are represented, not opaque NBT.
/// Score/selector/NBT/object/hover and other unsupported fields fail closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustedText {
    Literal(String),
    Translation {
        key: String,
        fallback: Option<String>,
        args: Vec<TrustedText>,
    },
    Keybind(String),
    Sequence(Vec<TrustedText>),
    WithSiblings {
        content: Box<TrustedText>,
        extra: Vec<TrustedText>,
    },
    Styled {
        content: Box<TrustedText>,
        style: BasicTextStyle,
    },
    TranslationNumber(TranslationNumber),
}
const MAX_COMPONENT_DEPTH: usize = 32;
const MAX_COMPONENT_NODES: usize = 4096;
fn text_string(r: &mut PacketReader<'_>) -> ProtocolResult<String> {
    let n = usize::from(r.read_u16()?);
    mutf8_decode(r.read_bytes(n)?)
}
fn put_text_string(out: &mut Vec<u8>, text: &str) -> ProtocolResult<()> {
    let b = mutf8_encode(text)?;
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(&b);
    limit(out.len(), MAX_COMPONENT)
}
fn visit_text(depth: usize, nodes: &mut usize) -> ProtocolResult<()> {
    limit(depth, MAX_COMPONENT_DEPTH)?;
    *nodes = nodes
        .checked_add(1)
        .ok_or_else(|| nbt_error("component nodes"))?;
    limit(*nodes, MAX_COMPONENT_NODES)
}
fn read_text_value(
    r: &mut PacketReader<'_>,
    tag: u8,
    depth: usize,
    nodes: &mut usize,
    arguments: bool,
) -> ProtocolResult<TrustedText> {
    if arguments && (1..=6).contains(&tag) {
        visit_text(depth, nodes)?;
        let v = match tag {
            1 => TranslationNumber::Byte(r.read_i8()?),
            2 => TranslationNumber::Short(r.read_i16()?),
            3 => TranslationNumber::Int(r.read_i32()?),
            4 => TranslationNumber::Long(r.read_i64()?),
            5 => TranslationNumber::FloatBits(r.read_f32()?.to_bits()),
            6 => TranslationNumber::DoubleBits(r.read_f64()?.to_bits()),
            _ => return Err(nbt_error("invalid translation primitive")),
        };
        Ok(TrustedText::TranslationNumber(v))
    } else {
        read_text_node(r, tag, depth, nodes)
    }
}
fn read_text_list(
    r: &mut PacketReader<'_>,
    depth: usize,
    nodes: &mut usize,
    arguments: bool,
) -> ProtocolResult<Vec<TrustedText>> {
    let tag = r.read_u8()?;
    let count = r.read_i32()?;
    let n = usize::try_from(count).map_err(|_| ProtocolError::NegativeLength(count))?;
    limit(n, MAX_COMPONENT_NODES.saturating_sub(*nodes))?;
    let allowed = matches!(tag, 8..=10) || (arguments && (1..=6).contains(&tag));
    if n == 0 {
        if tag == 0 || allowed {
            return Ok(Vec::new());
        }
        return Err(nbt_error("invalid empty component list type"));
    }
    if !allowed {
        return Err(nbt_error("invalid Component list element type"));
    }
    let mut result = Vec::with_capacity(n);
    for _ in 0..n {
        // MC 26.3 ListTag.tryUnwrap: a raw compound element with exactly
        // one empty-name tag denotes that element (mixed list shape).
        // Require both the empty key and immediate end after its sole value.
        let wrapper = tag == 10
            && r.remaining_slice().first().is_some_and(|v| *v != 0)
            && r.remaining_slice().get(1..3) == Some(&[0, 0]);
        if wrapper {
            visit_text(depth + 1, nodes)?;
            let wrapped = r.read_u8()?;
            if r.read_u16()? != 0 {
                return Err(nbt_error("invalid list wrapper key"));
            }
            let value = read_text_value(r, wrapped, depth + 2, nodes, arguments)?;
            if r.read_u8()? != 0 {
                return Err(nbt_error("invalid mixed Component list wrapper"));
            }
            result.push(value);
        } else {
            result.push(read_text_value(r, tag, depth + 1, nodes, arguments)?);
        }
    }
    Ok(result)
}
fn read_text_node(
    r: &mut PacketReader<'_>,
    tag: u8,
    depth: usize,
    nodes: &mut usize,
) -> ProtocolResult<TrustedText> {
    visit_text(depth, nodes)?;
    match tag {
        8 => Ok(TrustedText::Literal(text_string(r)?)),
        9 => {
            let a = read_text_list(r, depth, nodes, false)?;
            if a.is_empty() {
                return Err(nbt_error("empty component sequence"));
            }
            Ok(TrustedText::Sequence(a))
        }
        10 => {
            let mut seen = BTreeSet::new();
            let (mut text, mut translate, mut fallback, mut keybind, mut kind) =
                (None, None, None, None, None);
            let (mut args, mut extra) = (None, None);
            let mut style = BasicTextStyle::default();
            loop {
                let id = r.read_u8()?;
                if id == 0 {
                    break;
                }
                let name = text_string(r)?;
                if !seen.insert(name.clone()) {
                    return Err(nbt_error("duplicate Component field"));
                }
                match (name.as_str(), id) {
                    ("text", 8) => text = Some(text_string(r)?),
                    ("translate", 8) => translate = Some(text_string(r)?),
                    ("fallback", 8) => fallback = Some(text_string(r)?),
                    ("keybind", 8) => keybind = Some(text_string(r)?),
                    ("type", 8) => kind = Some(text_string(r)?),
                    ("with", 9) => args = Some(read_text_list(r, depth, nodes, true)?),
                    ("extra", 9) => {
                        let a = read_text_list(r, depth, nodes, false)?;
                        if a.is_empty() {
                            return Err(nbt_error("empty extra list"));
                        }
                        extra = Some(a);
                    }
                    _ => {
                        if !style.read_field(&name, id, r)? {
                            return Err(nbt_error("Component field outside concrete text subset"));
                        }
                    }
                }
            }
            let content = match (text, translate, keybind) {
                (Some(t), None, None)
                    if fallback.is_none()
                        && args.is_none()
                        && kind.as_deref().is_none_or(|s| s == "text") =>
                {
                    TrustedText::Literal(t)
                }
                (None, Some(key), None) if kind.as_deref().is_none_or(|s| s == "translatable") => {
                    TrustedText::Translation {
                        key,
                        fallback,
                        args: args.unwrap_or_default(),
                    }
                }
                (None, None, Some(k))
                    if fallback.is_none()
                        && args.is_none()
                        && kind.as_deref().is_none_or(|s| s == "keybind") =>
                {
                    TrustedText::Keybind(k)
                }
                _ => return Err(nbt_error("invalid or ambiguous text Component content")),
            };
            let content = match extra {
                Some(extra) => TrustedText::WithSiblings {
                    content: Box::new(content),
                    extra,
                },
                None => content,
            };
            Ok(if style == BasicTextStyle::default() {
                content
            } else {
                TrustedText::Styled {
                    content: Box::new(content),
                    style,
                }
            })
        }
        _ => Err(nbt_error(
            "Component root is not supported text/string/list/compound",
        )),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedComponentWire {
    wire: Vec<u8>,
    meaning: TrustedText,
}
impl TrustedComponentWire {
    pub fn literal(s: &str) -> ProtocolResult<Self> {
        let raw = mutf8_encode(s)?;
        let mut wire = Vec::with_capacity(raw.len() + 3);
        wire.push(8);
        wire.extend_from_slice(&(raw.len() as u16).to_be_bytes());
        wire.extend(raw);
        Ok(Self {
            wire,
            meaning: TrustedText::Literal(s.to_owned()),
        })
    }
    /// Native death messages with ordinary text arguments. The NBT map
    /// uses the exact TranslatableContents field names and string list
    /// encoding from its actual CODEC, no arbitrary unverified bytes.
    pub fn translatable(key: &str, args: &[String]) -> ProtocolResult<Self> {
        limit(args.len(), MAX_COMPONENT_NODES - 1)?;
        let mut out = vec![10, 8];
        put_text_string(&mut out, "translate")?;
        put_text_string(&mut out, key)?;
        if !args.is_empty() {
            out.push(9);
            put_text_string(&mut out, "with")?;
            out.push(8);
            out.extend_from_slice(&(args.len() as i32).to_be_bytes());
            for arg in args {
                put_text_string(&mut out, arg)?;
            }
        }
        out.push(0);
        Self::from_text_bytes(&out)
    }
    pub fn meaning(&self) -> &TrustedText {
        &self.meaning
    }
    pub fn from_text_bytes(wire: &[u8]) -> ProtocolResult<Self> {
        limit(wire.len(), MAX_COMPONENT)?;
        let mut r = PacketReader::new(wire);
        let value = Self::read_embedded(&mut r)?;
        if !r.is_empty() {
            return Err(nbt_error("trailing trusted Component text"));
        }
        Ok(value)
    }
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.wire
    }
    /// Embedded Components have exactly one anonymous NBT root and no
    /// extra length prefix. Parse in a bounded cursor, then advance the
    /// real reader by precisely the consumed semantic component bytes.
    pub(crate) fn read_embedded(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let input = r.remaining_slice();
        let cap = input.len().min(MAX_COMPONENT);
        let mut q = PacketReader::new(&input[..cap]);
        let tag = q.read_u8()?;
        let mut nodes = 0;
        let meaning = read_text_node(&mut q, tag, 0, &mut nodes)?;
        let used = cap - q.remaining();
        Ok(Self {
            wire: r.read_bytes(used)?.to_vec(),
            meaning,
        })
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let n = r.remaining();
        limit(n, MAX_COMPONENT)?;
        Self::from_text_bytes(r.read_bytes(n)?)
    }
}
/// id 69: VAR_INT player ID, trusted network-NBT Component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerCombatKillS2C {
    pub player_id: i32,
    pub message: TrustedComponentWire,
}
impl Body for PlayerCombatKillS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            player_id: vi(r)?,
            message: TrustedComponentWire::read(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        limit(self.message.wire.len(), MAX_COMPONENT)?;
        w.write_varint(self.player_id);
        w.write_slice(&self.message.wire);
        Ok(())
    }
}
impl ClientboundPacket for PlayerCombatKillS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_COMBAT_KILL;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl PlayerCombatKillS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 79: entity VarInt, numeric MobEffect registry holder (no offset).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoveMobEffectS2C {
    pub entity_id: i32,
    pub effect_id: i32,
}
impl Body for RemoveMobEffectS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: vi(r)?,
            effect_id: nonneg(vi(r)?, "mob effect registry id")?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.entity_id);
        w.write_varint(nonneg(self.effect_id, "mob effect registry id")?);
        Ok(())
    }
}
impl ClientboundPacket for RemoveMobEffectS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::REMOVE_MOB_EFFECT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl RemoveMobEffectS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// Four flags from the actual MC 26.3 ClientboundUpdateMobEffectPacket
/// constructor and write; precisely one final BYTE, no optional tail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectFlags {
    pub ambient: bool,
    pub visible: bool,
    pub show_icon: bool,
    pub blend: bool,
}
impl EffectFlags {
    pub const fn bits(self) -> u8 {
        self.ambient as u8
            | ((self.visible as u8) << 1)
            | ((self.show_icon as u8) << 2)
            | ((self.blend as u8) << 3)
    }
    pub fn from_bits(n: u8) -> ProtocolResult<Self> {
        if n & !0x0f != 0 {
            return Err(bad("mob effect flags", i32::from(n)));
        }
        Ok(Self {
            ambient: n & 1 != 0,
            visible: n & 2 != 0,
            show_icon: n & 4 != 0,
            blend: n & 8 != 0,
        })
    }
}
/// Actual final one-byte flags; no arbitrary tail adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectTail {
    flags: EffectFlags,
}
impl EffectTail {
    pub fn flags(&self) -> EffectFlags {
        self.flags
    }
    pub fn new(flags: EffectFlags) -> Self {
        Self { flags }
    }
    pub fn from_bytes(wire: &[u8]) -> ProtocolResult<Self> {
        limit(wire.len(), MAX_EFFECT_TAIL)?;
        let mut r = PacketReader::new(wire);
        let value = Self::new(EffectFlags::from_bits(r.read_u8()?)?);
        if !r.is_empty() {
            return Err(bad("effect tail boundary", r.remaining() as i32));
        }
        Ok(value)
    }
}
/// id 135: entity, effect holder, amplifier, duration, then verified tail.
/// Duration is signed VarInt; -1 (infinite) is not converted to an unsigned
/// timeout. Native effect policy checks amplifier/duration validity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateMobEffectS2C {
    pub entity_id: i32,
    pub effect_id: i32,
    pub effect_amplifier: i32,
    pub effect_duration_ticks: i32,
    pub tail: EffectTail,
}
fn effect_registry_id(id: i32) -> ProtocolResult<i32> {
    // Official pinned vanilla registries.json: exactly 40 contiguous IDs.
    if (0..40).contains(&id) {
        Ok(id)
    } else {
        Err(bad("mob effect registry ID", id))
    }
}
impl Body for UpdateMobEffectS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = vi(r)?;
        let effect_id = effect_registry_id(vi(r)?)?;
        let effect_amplifier = vi(r)?;
        let effect_duration_ticks = vi(r)?;
        let tail = EffectTail::new(EffectFlags::from_bits(r.read_u8()?)?);
        Ok(Self {
            entity_id,
            effect_id,
            effect_amplifier,
            effect_duration_ticks,
            tail,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.entity_id);
        w.write_varint(effect_registry_id(self.effect_id)?);
        w.write_varint(self.effect_amplifier);
        w.write_varint(self.effect_duration_ticks);
        w.write_u8(self.tail.flags.bits());
        Ok(())
    }
}
impl ClientboundPacket for UpdateMobEffectS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::UPDATE_MOB_EFFECT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl UpdateMobEffectS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SwingHand {
    Main = 0,
    Off = 1,
}
impl SwingHand {
    fn read(n: i32) -> ProtocolResult<Self> {
        match n {
            0 => Ok(Self::Main),
            1 => Ok(Self::Off),
            _ => Err(bad("interaction hand", n)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SwingKind {
    None = 0,
    Whack = 1,
    Stab = 2,
}
impl SwingKind {
    fn read(n: i32) -> ProtocolResult<Self> {
        match n {
            0 => Ok(Self::None),
            1 => Ok(Self::Whack),
            2 => Ok(Self::Stab),
            _ => Err(bad("swing animation", n)),
        }
    }
}
/// id 123 in prior same-26.3 bytecode audit: four VarInts, not legacy
/// animate(u8 action), not a C2S swing packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwingAnimationS2C {
    pub entity_id: i32,
    pub hand: SwingHand,
    pub animation: SwingKind,
    pub duration_ticks: i32,
}
impl Body for SwingAnimationS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: vi(r)?,
            hand: SwingHand::read(vi(r)?)?,
            animation: SwingKind::read(vi(r)?)?,
            duration_ticks: vi(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.entity_id);
        w.write_varint(self.hand as i32);
        w.write_varint(self.animation as i32);
        w.write_varint(self.duration_ticks);
        Ok(())
    }
}
impl ClientboundPacket for SwingAnimationS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SWING_ANIMATION;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl SwingAnimationS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 127, three VarInts. This packet depicts a committed item pickup;
/// actual entity removal/inventory/cursor transaction is native authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeItemEntityS2C {
    pub item_id: i32,
    pub player_id: i32,
    pub amount: i32,
}
impl Body for TakeItemEntityS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            item_id: vi(r)?,
            player_id: vi(r)?,
            amount: vi(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.item_id);
        w.write_varint(self.player_id);
        w.write_varint(self.amount);
        Ok(())
    }
}
impl ClientboundPacket for TakeItemEntityS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TAKE_ITEM_ENTITY;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl TakeItemEntityS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! rt {
        ($t:ty,$v:expr,$expected:expr) => {
            let val: $t = $v;
            let mut b = BytesMut::new();
            val.encode(&mut b).unwrap();
            assert_eq!(&b[..], &$expected[..]);
            assert_eq!(<$t>::decode(&mut PacketReader::new(&b)).unwrap(), val);
        };
    }
    #[test]
    fn stats_empty() {
        rt!(AwardStatsS2C, AwardStatsS2C { stats: vec![] }, [0]);
    }
    #[test]
    fn stats_concrete_mc263_dispatch() {
        let key = StatKey::new(StatIdentity {
            stat_type_id: 5,
            value_id: 7,
        })
        .unwrap();
        let custom = StatKey::new(StatIdentity {
            stat_type_id: 8,
            value_id: 77,
        })
        .unwrap();
        let p = AwardStatsS2C {
            stats: vec![
                StatEntry { key, value: 300 },
                StatEntry {
                    key: custom,
                    value: 4,
                },
            ],
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[2, 5, 7, 0xac, 2, 8, 77, 4]);
        assert_eq!(
            AwardStatsS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        assert!(AwardStatsS2C::decode(&mut PacketReader::new(&[1, 8, 78, 1])).is_err());
        assert!(AwardStatsS2C::decode(&mut PacketReader::new(&[1, 9, 0, 1])).is_err());
        assert!(AwardStatsS2C::decode(&mut PacketReader::new(&[1, 0, 0x86, 0x0a, 1])).is_err());
    }
    #[test]
    fn cooldown() {
        rt!(
            CooldownS2C,
            CooldownS2C {
                cooldown_group: Identifier::parse("m:a").unwrap(),
                duration: 128
            },
            [3, b'm', b':', b'a', 0x80, 1]
        );
    }
    #[test]
    fn damage_event() {
        rt!(
            DamageEventS2C,
            DamageEventS2C {
                entity_id: 300,
                source_type_id: 4,
                source_cause_id: None,
                source_direct_id: Some(0),
                source_position: None
            },
            [0xac, 2, 4, 0, 1, 0]
        );
        let p = DamageEventS2C {
            entity_id: 1,
            source_type_id: 0,
            source_cause_id: Some(1),
            source_direct_id: None,
            source_position: Some([1., -2., 0.]),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..6], &[1, 0, 2, 0, 1, 0x3f]);
        assert_eq!(b.len(), 29);
        assert_eq!(
            DamageEventS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
    }
    #[test]
    fn combat_end() {
        rt!(
            PlayerCombatEndS2C,
            PlayerCombatEndS2C { duration: 300 },
            [0xac, 2]
        );
    }
    #[test]
    fn combat_enter() {
        rt!(PlayerCombatEnterS2C, PlayerCombatEnterS2C, [] as [u8; 0]);
    }
    #[test]
    fn combat_kill_literal_and_translatable() {
        rt!(
            PlayerCombatKillS2C,
            PlayerCombatKillS2C {
                player_id: 1,
                message: TrustedComponentWire::literal("A\0😀").unwrap()
            },
            [
                1, 8, 0, 9, 0x41, 0xc0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80
            ]
        );
        let tr = PlayerCombatKillS2C {
            player_id: 7,
            message: TrustedComponentWire::translatable(
                "death.attack.mob",
                &["Alex".into(), "Zombie".into()],
            )
            .unwrap(),
        };
        let mut b = BytesMut::new();
        tr.encode(&mut b).unwrap();
        assert_eq!(
            PlayerCombatKillS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            tr
        );
    }
    #[test]
    fn remove_effect() {
        rt!(
            RemoveMobEffectS2C,
            RemoveMobEffectS2C {
                entity_id: 3,
                effect_id: 300
            },
            [3, 0xac, 2]
        );
    }
    #[test]
    fn update_effect_concrete_mc263() {
        let tail = EffectTail::from_bytes(&[0x0d]).unwrap();
        assert_eq!(tail.flags().bits(), 0x0d);
        let p = UpdateMobEffectS2C {
            entity_id: 1,
            effect_id: 0,
            effect_amplifier: 300,
            effect_duration_ticks: -1,
            tail,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[1, 0, 0xac, 2, 0xff, 0xff, 0xff, 0xff, 0x0f, 0x0d]);
        assert_eq!(
            UpdateMobEffectS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        assert!(UpdateMobEffectS2C::decode(&mut PacketReader::new(&[1, 40, 0, 20, 0])).is_err());
        assert!(UpdateMobEffectS2C::decode(&mut PacketReader::new(&[1, 0, 0, 20, 0x10])).is_err());
    }
    #[test]
    fn swing() {
        rt!(
            SwingAnimationS2C,
            SwingAnimationS2C {
                entity_id: 128,
                hand: SwingHand::Off,
                animation: SwingKind::Stab,
                duration_ticks: 6
            },
            [0x80, 1, 1, 2, 6]
        );
    }
    #[test]
    fn pickup() {
        rt!(
            TakeItemEntityS2C,
            TakeItemEntityS2C {
                item_id: 300,
                player_id: 4,
                amount: 64
            },
            [0xac, 2, 4, 64]
        );
    }
    #[test]
    fn reject_duplicate_stats() {
        assert!(AwardStatsS2C::decode(&mut PacketReader::new(&[2, 5, 7, 1, 5, 7, 2])).is_err());
    }
    #[test]
    fn reject_bad_component() {
        assert!(PlayerCombatKillS2C::decode(&mut PacketReader::new(&[1, 8, 0, 1, 0xff])).is_err());
        assert!(PlayerCombatKillS2C::decode(&mut PacketReader::new(&[1, 10, 0])).is_err());
        assert!(TrustedComponentWire::literal(&"가".repeat(21846)).is_err());
    }
    #[test]
    fn reject_invalid_optional_or_flags() {
        assert!(DamageEventS2C::decode(&mut PacketReader::new(&[1, 0, 0, 0, 2])).is_err());
        assert!(EffectTail::from_bytes(&[0x10]).is_err());
        assert!(EffectTail::from_bytes(&[1, 0]).is_err());
        let p = DamageEventS2C {
            entity_id: 1,
            source_type_id: 0,
            source_cause_id: Some(i32::MAX),
            source_direct_id: None,
            source_position: None,
        };
        let mut b = BytesMut::from(&b"old"[..]);
        assert!(p.encode(&mut b).is_err());
        assert_eq!(&b[..], b"old");
    }
    #[test]
    fn reject_nonfinite_position() {
        let p = DamageEventS2C {
            entity_id: 1,
            source_type_id: 0,
            source_cause_id: None,
            source_direct_id: None,
            source_position: Some([f64::NAN, 0., 0.]),
        };
        let mut b = BytesMut::new();
        assert!(p.encode(&mut b).is_err());
        assert!(b.is_empty());
    }
    #[test]
    fn reject_trailing_and_bad_enum() {
        assert!(PlayerCombatEnterS2C::decode(&mut PacketReader::new(&[0])).is_err());
        assert!(SwingAnimationS2C::decode(&mut PacketReader::new(&[1, 1, 3, 6])).is_err());
        assert!(
            TakeItemEntityS2C::decode(&mut PacketReader::new(&[0xff, 0xff, 0xff, 0xff, 0x1f]))
                .is_err()
        );
    }
    #[test]
    fn expected_ids() {
        assert_eq!(
            [
                AwardStatsS2C::PACKET_ID,
                CooldownS2C::PACKET_ID,
                DamageEventS2C::PACKET_ID,
                PlayerCombatEndS2C::PACKET_ID,
                PlayerCombatEnterS2C::PACKET_ID,
                PlayerCombatKillS2C::PACKET_ID,
                RemoveMobEffectS2C::PACKET_ID,
                UpdateMobEffectS2C::PACKET_ID,
                SwingAnimationS2C::PACKET_ID,
                TakeItemEntityS2C::PACKET_ID
            ],
            [3, 22, 25, 67, 68, 69, 79, 135, 123, 127]
        );
    }
}

#[cfg(test)]
mod s8i_combat_motion_tests {
    use super::*;
    use crate::packets::play_s2c_entities_motion::{
        EntityPositionSync, PositionPath, ProjectilePower, SetEntityLink,
    };

    #[test]
    fn s8i_play_s2c_combat_effects_and_entities_motion_263_roundtrip() {
        // Translation arguments are a mixed NBT list wrapped in compounds
        // with one empty-name tag; the numeric argument is not a text root.
        let wire=b"\x0a\x08\x00\x09translate\x00\x08test.key\x09\x00\x04with\x0a\x00\x00\x00\x02\x08\x00\x00\x00\x04Alex\x00\x03\x00\x00\x00\x00\x00\x2a\x00\x00";
        let component = TrustedComponentWire::from_text_bytes(wire).unwrap();
        assert_eq!(
            component.meaning(),
            &TrustedText::Translation {
                key: "test.key".into(),
                fallback: None,
                args: vec![
                    TrustedText::Literal("Alex".into()),
                    TrustedText::TranslationNumber(TranslationNumber::Int(42)),
                ]
            }
        );
        let p = PlayerCombatKillS2C {
            player_id: 300,
            message: component,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..2], &[0xac, 2]);
        assert_eq!(&b[2..], wire);
        assert_eq!(
            PlayerCombatKillS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(PlayerCombatKillS2C::decode(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let link = SetEntityLink {
            source_id: 0x01020304,
            dest_id: -7,
        };
        let mut b = BytesMut::new();
        link.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[1, 2, 3, 4, 255, 255, 255, 249]);
        assert_eq!(
            SetEntityLink::decode_body(&mut PacketReader::new(&b)).unwrap(),
            link
        );
        b.extend_from_slice(&[0]);
        assert!(SetEntityLink::decode_body(&mut PacketReader::new(&b)).is_err());
        let projectile = ProjectilePower {
            id: 300,
            acceleration_power: 0.25,
        };
        let mut b = BytesMut::new();
        projectile.encode(&mut b).unwrap();
        assert_eq!(&b[..2], &[0xac, 2]);
        assert_eq!(&b[2..], &0.25f64.to_be_bytes());
        assert_eq!(
            ProjectilePower::decode_body(&mut PacketReader::new(&b)).unwrap(),
            projectile
        );
        b.extend_from_slice(&[0]);
        assert!(ProjectilePower::decode_body(&mut PacketReader::new(&b)).is_err());
        let p = EntityPositionSync {
            id: 2,
            position: PositionPath::Linear([1.0, 2.0, -3.0]),
            y_rot: 90.0,
            x_rot: -12.25,
            on_ground: true,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let mut expected = vec![2, 0];
        for v in [1.0f64, 2.0, -3.0] {
            expected.extend_from_slice(&v.to_be_bytes());
        }
        for v in [90.0f32, -12.25] {
            expected.extend_from_slice(&v.to_be_bytes());
        }
        expected.push(1);
        assert_eq!(&b[..], expected.as_slice());
        assert_eq!(
            EntityPositionSync::decode_body(&mut PacketReader::new(&b)).unwrap(),
            p
        );
    }
}
