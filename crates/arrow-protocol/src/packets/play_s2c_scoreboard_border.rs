#![forbid(unsafe_code)]
//! Protocol 777 Play CLIENTBOUND scoreboard/border/tick bodies.
//! Pinned Java packet field, enum, NumberFormat registry and ResourceKey
//! evidence. Concrete semantic text Component and basic noninteractive Style
//! branches are supported; other fields fail closed. Wire values
//! are not authorization to mutate world, gamerule or scoreboard state.
use crate::packets::play_s2c_combat_effects::BasicStyleWire;
use crate::packets::play_s2c_items_trade_map::MapNameWire;
use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    state::ProtocolState,
    types::{Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult},
};
use bytes::BytesMut;
use std::collections::BTreeSet;

const MAX_BODY: usize = 1024 * 1024;
const MAX_TEXT: usize = 32_767;
const MAX_RULES: usize = 256;
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn hold(kind: &'static str) -> ProtocolError {
    bad(kind, -1)
}
fn bound(n: usize, max: usize) -> ProtocolResult<usize> {
    if n <= max {
        Ok(n)
    } else {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    }
}
fn varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut n = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        n |= u32::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            if i > 0 && b == 0 {
                return Err(hold("noncanonical scoreboard VarInt"));
            }
            return Ok(n as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn varlong(r: &mut PacketReader<'_>) -> ProtocolResult<i64> {
    let mut n = 0u64;
    for i in 0..10 {
        let b = r.read_u8()?;
        if i == 9 && b & 0xfe != 0 {
            return Err(ProtocolError::VarLongTooLong);
        }
        n |= u64::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            if i > 0 && b == 0 {
                return Err(hold("noncanonical scoreboard VarLong"));
            }
            return Ok(n as i64);
        }
    }
    Err(ProtocolError::VarLongTooLong)
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bound(n as usize, max)
}
fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    bound(n, max.min(i32::MAX as usize))?;
    w.write_varint(n as i32);
    Ok(())
}
fn str_check(s: &str, max: usize) -> ProtocolResult<()> {
    bound(s.len(), max.saturating_mul(3))?;
    let n = s.encode_utf16().count();
    if n > max {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max,
            max_chars: max,
        });
    }
    Ok(())
}
fn string(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = count(r, max.saturating_mul(3))?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    str_check(s, max)?;
    Ok(s.to_owned())
}
fn put_string(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    str_check(s, max)?;
    put_count(w, s.len(), max.saturating_mul(3))?;
    w.write_slice(s.as_bytes());
    Ok(())
}
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("noncanonical boolean", i32::from(v))),
    }
}
fn end(r: &PacketReader<'_>, id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            remaining: r.remaining(),
            packet_id: id,
        })
    }
}
fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
    if v >= 0 { Ok(v) } else { Err(bad(kind, v)) }
}
fn body_check(r: &PacketReader<'_>) -> ProtocolResult<()> {
    bound(r.remaining(), MAX_BODY).map(|_| ())
}
fn staged(
    buf: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut b = BytesMut::new();
    f(&mut PacketWriter::new(&mut b))?;
    bound(b.len(), MAX_BODY)?;
    buf.extend_from_slice(&b);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetScoreS2C {
    pub owner: String,
    pub objective_name: Option<String>,
}
// readNullable/writeNullable in current raw evidence; bool+UTF8 payload
// follows supplied prior Option<String> schema, nested bootstrap not shown.
impl ClientboundPacket for ResetScoreS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RESET_SCORE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            put_string(w, &s.owner, MAX_TEXT)?;
            w.write_bool(s.objective_name.is_some());
            if let Some(v) = &s.objective_name {
                put_string(w, v, MAX_TEXT)?;
            }
            Ok(())
        })
    }
}
impl ResetScoreS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let owner = string(r, MAX_TEXT)?;
            let objective_name = if boolean(r)? {
                Some(string(r, MAX_TEXT)?)
            } else {
                None
            };
            Ok(Self {
                owner,
                objective_name,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

fn display_slot(v: i32) -> ProtocolResult<i32> {
    if (0..=18).contains(&v) {
        Ok(v)
    } else {
        Err(bad("display slot", v))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetDisplayObjectiveS2C {
    pub slot: i32,
    pub objective_name: String,
}
impl ClientboundPacket for SetDisplayObjectiveS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_DISPLAY_OBJECTIVE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            w.write_varint(display_slot(s.slot)?);
            put_string(w, &s.objective_name, MAX_TEXT)
        })
    }
}
impl SetDisplayObjectiveS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                slot: display_slot(varint(r)?)?,
                objective_name: string(r, MAX_TEXT)?,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

// Empty objectiveName clears the slot; it is NOT an optional string on wire.
// VarInt slot range from prior supplied seq2989; current readById tail omitted.

// NumberFormatTypes registry dispatch (pinned report 0 Blank, 1 Styled,
// 2 Fixed): Blank uses unit, Styled trusted Style, Fixed trusted Component.
// Shared semantic text Component and basic noninteractive Style branches
// are supported; other DFU fields remain fail-closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedComponentWire(MapNameWire);
impl TrustedComponentWire {
    pub fn literal(s: &str) -> ProtocolResult<Self> {
        Ok(Self(MapNameWire::literal(s)?))
    }
    pub fn from_text_bytes(bytes: &[u8]) -> ProtocolResult<Self> {
        Ok(Self(MapNameWire::from_text_bytes(bytes)?))
    }
    pub fn raw(&self) -> &[u8] {
        self.0.as_bytes()
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(MapNameWire::read_literal(r)?))
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.0.put_literal(w)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StyleWire {
    Default,
    Basic(BasicStyleWire),
}
impl StyleWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let style = BasicStyleWire::read_embedded(r)?;
        if style.is_default() {
            Ok(Self::Default)
        } else {
            Ok(Self::Basic(style))
        }
    }
    fn put(&self, w: &mut PacketWriter<'_>) {
        match self {
            Self::Default => w.write_slice(&[10, 0]),
            Self::Basic(style) => style.put(w),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NumberFormatWire {
    Blank,
    Styled(StyleWire),
    Fixed(TrustedComponentWire),
}
impl NumberFormatWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(match varint(r)? {
            0 => Self::Blank,
            1 => Self::Styled(StyleWire::read(r)?),
            2 => Self::Fixed(TrustedComponentWire::read(r)?),
            v => return Err(bad("number format id", v)),
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Blank => w.write_varint(0),
            Self::Styled(s) => {
                w.write_varint(1);
                s.put(w);
            }
            Self::Fixed(c) => {
                w.write_varint(2);
                c.put(w)?;
            }
        }
        Ok(())
    }
}
fn read_format(r: &mut PacketReader<'_>) -> ProtocolResult<Option<NumberFormatWire>> {
    if boolean(r)? {
        Ok(Some(NumberFormatWire::read(r)?))
    } else {
        Ok(None)
    }
}
fn put_format(w: &mut PacketWriter<'_>, n: &Option<NumberFormatWire>) -> ProtocolResult<()> {
    w.write_bool(n.is_some());
    if let Some(n) = n {
        n.put(w)?;
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum RenderType {
    Integer = 0,
    Hearts = 1,
}
impl RenderType {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::Integer),
            1 => Ok(Self::Hearts),
            v => Err(bad("render type", v)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectiveData {
    pub display_name: TrustedComponentWire,
    pub render_type: RenderType,
    pub number_format: Option<NumberFormatWire>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectiveChange {
    Add(ObjectiveData),
    Remove,
    Update(ObjectiveData),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetObjectiveS2C {
    pub objective_name: String,
    pub change: ObjectiveChange,
}
impl SetObjectiveS2C {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(r)?;
        let objective_name = string(r, MAX_TEXT)?;
        let method = r.read_u8()?;
        let change = match method {
            1 => ObjectiveChange::Remove,
            0 | 2 => {
                let d = ObjectiveData {
                    display_name: TrustedComponentWire::read(r)?,
                    render_type: RenderType::read(r)?,
                    number_format: read_format(r)?,
                };
                if method == 0 {
                    ObjectiveChange::Add(d)
                } else {
                    ObjectiveChange::Update(d)
                }
            }
            v => return Err(bad("objective method", i32::from(v))),
        };
        end(r, Self::PACKET_ID)?;
        Ok(Self {
            objective_name,
            change,
        })
    }
}
impl ClientboundPacket for SetObjectiveS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_OBJECTIVE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        staged(buf, |w| {
            put_string(w, &self.objective_name, MAX_TEXT)?;
            let (method, data) = match &self.change {
                ObjectiveChange::Add(d) => (0, Some(d)),
                ObjectiveChange::Remove => (1, None),
                ObjectiveChange::Update(d) => (2, Some(d)),
            };
            w.write_u8(method);
            if let Some(d) = data {
                d.display_name.put(w)?;
                w.write_varint(d.render_type as i32);
                put_format(w, &d.number_format)?;
            }
            Ok(())
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetScoreS2C {
    pub owner: String,
    pub objective_name: String,
    pub score: i32,
    pub display: Option<TrustedComponentWire>,
    pub number_format: Option<NumberFormatWire>,
}
impl SetScoreS2C {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(r)?;
        let owner = string(r, MAX_TEXT)?;
        let objective_name = string(r, MAX_TEXT)?;
        let score = varint(r)?;
        let display = if boolean(r)? {
            Some(TrustedComponentWire::read(r)?)
        } else {
            None
        };
        let number_format = read_format(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self {
            owner,
            objective_name,
            score,
            display,
            number_format,
        })
    }
}
impl ClientboundPacket for SetScoreS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_SCORE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        staged(buf, |w| {
            put_string(w, &self.owner, MAX_TEXT)?;
            put_string(w, &self.objective_name, MAX_TEXT)?;
            w.write_varint(self.score);
            w.write_bool(self.display.is_some());
            if let Some(d) = &self.display {
                d.put(w)?;
            }
            put_format(w, &self.number_format)
        })
    }
}

fn border_size(v: f64) -> ProtocolResult<f64> {
    if v.is_finite() && (1.0..=60_000_000.0).contains(&v) {
        Ok(v)
    } else {
        Err(hold("border size outside local finite bound"))
    }
}
fn lerp_time(v: i64) -> ProtocolResult<i64> {
    if v >= 0 {
        Ok(v)
    } else {
        Err(hold("negative border lerp time"))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SetBorderLerpSizeS2C {
    pub old_size: f64,
    pub new_size: f64,
    pub lerp_time_ms: i64,
}
impl ClientboundPacket for SetBorderLerpSizeS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_BORDER_LERP_SIZE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            w.write_f64(border_size(s.old_size)?);
            w.write_f64(border_size(s.new_size)?);
            w.write_varlong(lerp_time(s.lerp_time_ms)?);
            Ok(())
        })
    }
}
impl SetBorderLerpSizeS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                old_size: border_size(r.read_f64()?)?,
                new_size: border_size(r.read_f64()?)?,
                lerp_time_ms: lerp_time(varlong(r)?)?,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetBorderWarningDelayS2C {
    pub seconds: i32,
}
impl ClientboundPacket for SetBorderWarningDelayS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_BORDER_WARNING_DELAY;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            w.write_varint(nonnegative(s.seconds, "warning delay")?);
            Ok(())
        })
    }
}
impl SetBorderWarningDelayS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                seconds: nonnegative(varint(r)?, "warning delay")?,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetBorderWarningDistanceS2C {
    pub blocks: i32,
}
impl ClientboundPacket for SetBorderWarningDistanceS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_BORDER_WARNING_DISTANCE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            w.write_varint(nonnegative(s.blocks, "warning blocks")?);
            Ok(())
        })
    }
}
impl SetBorderWarningDistanceS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                blocks: nonnegative(varint(r)?, "warning blocks")?,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickingStepS2C {
    pub tick_steps: i32,
}
impl ClientboundPacket for TickingStepS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TICKING_STEP;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let s = self;
        staged(buf, |w| -> ProtocolResult<()> {
            w.write_varint(nonnegative(s.tick_steps, "tick steps")?);
            Ok(())
        })
    }
}
impl TickingStepS2C {
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(reader)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                tick_steps: nonnegative(varint(r)?, "tick steps")?,
            })
        })()?;
        end(r, Self::PACKET_ID)?;
        Ok(value)
    }
}

// Codec output is an owner-selected snapshot, never a border/tick mutation,
// simulated tick execution, or receipt of applied client state.

// ClientboundChangeDifficulty.<clinit> @0 Difficulty.STREAM_CODEC,
// @8 BOOL. Difficulty.<clinit> @106 idMapper is VarInt, legal 0..3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeDifficultyS2C {
    difficulty: u8,
    pub locked: bool,
}
impl ChangeDifficultyS2C {
    pub fn new(difficulty: u8, locked: bool) -> ProtocolResult<Self> {
        if difficulty > 3 {
            return Err(bad("difficulty", i32::from(difficulty)));
        }
        Ok(Self { difficulty, locked })
    }
    pub fn difficulty(&self) -> u8 {
        self.difficulty
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(r)?;
        let difficulty = varint(r)?;
        let difficulty = u8::try_from(difficulty).map_err(|_| bad("difficulty", difficulty))?;
        let s = Self::new(difficulty, boolean(r)?)?;
        end(r, Self::PACKET_ID)?;
        Ok(s)
    }
}
impl ClientboundPacket for ChangeDifficultyS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CHANGE_DIFFICULTY;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        staged(buf, |w| {
            w.write_varint(i32::from(self.difficulty));
            w.write_bool(self.locked);
            Ok(())
        })
    }
}
// ClientboundGameRuleValues.<clinit> @8 ResourceKey.streamCodec,
// @11 STRING_UTF8, @14 ByteBufCodecs.map. ResourceKey.streamCodec is
// Identifier.STREAM_CODEC mapped to its fixed registry, not numeric ID.
// Actual world policy/registered rule names remain an owner decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameRuleValuesS2C {
    entries: Vec<(Identifier, String)>,
}
impl GameRuleValuesS2C {
    pub fn new(entries: Vec<(Identifier, String)>) -> ProtocolResult<Self> {
        bound(entries.len(), MAX_RULES)?;
        let mut seen = BTreeSet::new();
        for (id, v) in &entries {
            str_check(id.as_str(), MAX_TEXT)?;
            if !seen.insert(id.as_str()) {
                return Err(hold("duplicate game rule"));
            }
            str_check(v, MAX_TEXT)?;
        }
        Ok(Self { entries })
    }
    pub fn values(&self) -> impl Iterator<Item = (&Identifier, &str)> {
        self.entries.iter().map(|(k, v)| (k, v.as_str()))
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        body_check(r)?;
        let n = count(r, MAX_RULES)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            let key = Identifier::parse(&string(r, MAX_TEXT)?)?;
            entries.push((key, string(r, MAX_TEXT)?));
        }
        end(r, Self::PACKET_ID)?;
        Self::new(entries)
    }
}
impl ClientboundPacket for GameRuleValuesS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::GAME_RULE_VALUES;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        staged(buf, |w| {
            put_count(w, self.entries.len(), MAX_RULES)?;
            for (k, v) in &self.entries {
                put_string(w, k.as_str(), MAX_TEXT)?;
                put_string(w, v, MAX_TEXT)?;
                bound(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}
// All registry-bearing packets require check_registry_epoch(actual viewer)
// immediately before native queueing. Score owner/objective visibility,
// game rule/difficulty/border state and owner generation handled in runtime.
// No packet sent, no configuration changed, no actual receipt here.

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes<T: ClientboundPacket>(s: &T) -> BytesMut {
        let mut b = BytesMut::new();
        s.encode(&mut b).unwrap();
        b
    }
    macro_rules! rt {
        ($ty:ty,$v:expr) => {{
            let v = $v;
            let b = bytes(&v);
            assert_eq!(<$ty>::decode_body(&mut PacketReader::new(&b)).unwrap(), v);
            let mut extra = b.clone();
            extra.extend_from_slice(&[0]);
            assert!(<$ty>::decode_body(&mut PacketReader::new(&extra)).is_err());
            b
        }};
    }
    #[test]
    fn reset() {
        rt!(
            ResetScoreS2C,
            ResetScoreS2C {
                owner: "a".into(),
                objective_name: Some("o".into())
            }
        );
        let b = rt!(
            ResetScoreS2C,
            ResetScoreS2C {
                owner: "a".into(),
                objective_name: None
            }
        );
        assert_eq!(&b[..], &[1, b'a', 0]);
    }
    #[test]
    fn display() {
        let b = rt!(
            SetDisplayObjectiveS2C,
            SetDisplayObjectiveS2C {
                slot: 18,
                objective_name: "".into()
            }
        );
        assert_eq!(&b[..], &[18, 0]);
    }
    fn literal() -> TrustedComponentWire {
        TrustedComponentWire::literal("x").unwrap()
    }
    #[test]
    fn objective() {
        let b = rt!(
            SetObjectiveS2C,
            SetObjectiveS2C {
                objective_name: "o".into(),
                change: ObjectiveChange::Remove
            }
        );
        assert_eq!(&b[..], &[1, b'o', 1]);
        let b = rt!(
            SetObjectiveS2C,
            SetObjectiveS2C {
                objective_name: "o".into(),
                change: ObjectiveChange::Add(ObjectiveData {
                    display_name: literal(),
                    render_type: RenderType::Hearts,
                    number_format: Some(NumberFormatWire::Blank)
                })
            }
        );
        assert_eq!(&b[..], &[1, b'o', 0, 8, 0, 1, b'x', 1, 1, 0]);
        for cut in 0..b.len() {
            assert!(SetObjectiveS2C::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let update = SetObjectiveS2C {
            objective_name: "o".into(),
            change: ObjectiveChange::Update(ObjectiveData {
                display_name: literal(),
                render_type: RenderType::Integer,
                number_format: Some(NumberFormatWire::Fixed(literal())),
            }),
        };
        let b = rt!(SetObjectiveS2C, update);
        assert_eq!(b[2], 2);
        assert!(SetObjectiveS2C::decode_body(&mut PacketReader::new(&[1, b'o', 3])).is_err());
        assert!(
            SetObjectiveS2C::decode_body(&mut PacketReader::new(&[1, b'o', 0, 8, 0, 0, 2, 0]))
                .is_err()
        );
        assert!(
            SetObjectiveS2C::decode_body(&mut PacketReader::new(&[1, b'o', 0, 8, 0, 0, 0, 1, 3]))
                .is_err()
        );
    }
    #[test]
    fn score() {
        let b = rt!(
            SetScoreS2C,
            SetScoreS2C {
                owner: "a".into(),
                objective_name: "o".into(),
                score: -1,
                display: None,
                number_format: None
            }
        );
        assert_eq!(&b[..], &[1, b'a', 1, b'o', 255, 255, 255, 255, 15, 0, 0]);
        let s = SetScoreS2C {
            owner: "a".into(),
            objective_name: "o".into(),
            score: 300,
            display: Some(literal()),
            number_format: Some(NumberFormatWire::Styled(StyleWire::Default)),
        };
        let b = rt!(SetScoreS2C, s);
        assert_eq!(
            &b[..],
            &[1, b'a', 1, b'o', 0xac, 2, 1, 8, 0, 1, b'x', 1, 1, 10, 0]
        );
        for cut in 0..b.len() {
            assert!(SetScoreS2C::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
    }
    #[test]
    fn lerp() {
        let b = rt!(
            SetBorderLerpSizeS2C,
            SetBorderLerpSizeS2C {
                old_size: 16.0,
                new_size: 32.0,
                lerp_time_ms: 300
            }
        );
        assert_eq!(&b[..8], &16.0f64.to_be_bytes());
        assert_eq!(&b[8..16], &32.0f64.to_be_bytes());
        assert_eq!(&b[16..], &[0xac, 2]);
        assert!(
            SetBorderLerpSizeS2C {
                old_size: f64::NAN,
                new_size: 32.,
                lerp_time_ms: 1
            }
            .encode(&mut BytesMut::new())
            .is_err()
        );
    }
    #[test]
    fn warning_delay() {
        assert_eq!(
            &rt!(
                SetBorderWarningDelayS2C,
                SetBorderWarningDelayS2C { seconds: 300 }
            )[..],
            &[0xac, 2]
        );
    }
    #[test]
    fn warning_distance() {
        rt!(
            SetBorderWarningDistanceS2C,
            SetBorderWarningDistanceS2C { blocks: 12 }
        );
    }
    #[test]
    fn ticking_step() {
        rt!(TickingStepS2C, TickingStepS2C { tick_steps: 200 });
        assert!(
            TickingStepS2C { tick_steps: -1 }
                .encode(&mut BytesMut::new())
                .is_err()
        );
    }
    #[test]
    fn difficulty() {
        for n in 0..=3 {
            let b = rt!(
                ChangeDifficultyS2C,
                ChangeDifficultyS2C::new(n, true).unwrap()
            );
            assert_eq!(&b[..], &[n, 1]);
            assert!(ChangeDifficultyS2C::decode_body(&mut PacketReader::new(&b[..1])).is_err());
        }
        assert!(ChangeDifficultyS2C::new(4, false).is_err());
        assert!(ChangeDifficultyS2C::decode_body(&mut PacketReader::new(&[4, 0])).is_err());
        assert!(ChangeDifficultyS2C::decode_body(&mut PacketReader::new(&[2, 2])).is_err());
        assert!(ChangeDifficultyS2C::decode_body(&mut PacketReader::new(&[0x82, 0, 1])).is_err());
    }
    #[test]
    fn rules() {
        let key = || Identifier::minecraft("keep_inventory").unwrap();
        let s = GameRuleValuesS2C::new(vec![(key(), "true".into())]).unwrap();
        let b = bytes(&s);
        assert_eq!(&b[..], b"\x01\x18minecraft:keep_inventory\x04true");
        assert_eq!(
            GameRuleValuesS2C::decode_body(&mut PacketReader::new(&b)).unwrap(),
            s
        );
        for cut in 0..b.len() {
            assert!(GameRuleValuesS2C::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
        assert_eq!(
            &rt!(GameRuleValuesS2C, GameRuleValuesS2C::new(vec![]).unwrap())[..],
            &[0]
        );
        assert!(
            GameRuleValuesS2C::new(vec![(key(), "true".into()), (key(), "false".into())]).is_err()
        );
    }
    #[test]
    fn literal_component_boundary() {
        let p = TrustedComponentWire::literal("A\0").unwrap();
        assert_eq!(p.raw(), &[8, 0, 3, b'A', 0xc0, 0x80]);
        assert!(TrustedComponentWire::read(&mut PacketReader::new(&[8, 0, 1, 0])).is_err());
        assert!(TrustedComponentWire::read(&mut PacketReader::new(&[10, 0])).is_err()); // rich Component dependency
    }
}

#[cfg(test)]
mod s8i_scoreboard_world_tests {
    use super::*;
    use crate::packets::play_s2c_world_blocks::{
        LightProfile, LightUpdate, LightUpdateData, SetChunkCacheRadius,
    };
    use crate::types::BitSet;

    #[test]
    fn s8i_play_s2c_scoreboard_border_and_world_blocks_263_roundtrip() {
        let style = b"\x0a\x08\x00\x05color\x00\x03red\x01\x00\x04bold\x01\x00";
        let rich = b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x01\x00";
        let p = SetScoreS2C {
            owner: "a".into(),
            objective_name: "b".into(),
            score: -1,
            display: Some(TrustedComponentWire::from_text_bytes(rich).unwrap()),
            number_format: Some(NumberFormatWire::Styled(StyleWire::Basic(
                BasicStyleWire::from_style_bytes(style).unwrap(),
            ))),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let mut expected = vec![1, b'a', 1, b'b', 255, 255, 255, 255, 15, 1];
        expected.extend_from_slice(rich);
        expected.extend_from_slice(&[1, 1]);
        expected.extend_from_slice(style);
        assert_eq!(&b[..], expected.as_slice());
        assert_eq!(
            SetScoreS2C::decode_body(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(SetScoreS2C::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let lerp = SetBorderLerpSizeS2C {
            old_size: 10.0,
            new_size: 20.0,
            lerp_time_ms: 128,
        };
        let mut b = BytesMut::new();
        lerp.encode(&mut b).unwrap();
        assert_eq!(&b[16..], &[128, 1]);
        assert_eq!(
            SetBorderLerpSizeS2C::decode_body(&mut PacketReader::new(&b)).unwrap(),
            lerp
        );
        let mut invalid = b[..16].to_vec();
        invalid.extend_from_slice(&[128; 9]);
        invalid.push(2);
        assert!(SetBorderLerpSizeS2C::decode_body(&mut PacketReader::new(&invalid)).is_err());
        let profile = LightProfile {
            section_min_y: 0,
            section_count: 1,
            has_sky: true,
        };
        let p = LightUpdate {
            x: 300,
            z: -1,
            profile,
            light: LightUpdateData {
                sky_y_mask: BitSet::new(),
                block_y_mask: BitSet::new(),
                empty_sky_y_mask: BitSet::new(),
                empty_block_y_mask: BitSet::new(),
                sky_updates: Vec::new(),
                block_updates: Vec::new(),
            },
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[0xac, 2, 255, 255, 255, 255, 15, 0, 0, 0, 0, 0, 0]);
        let q = LightUpdate::decode_body(&mut PacketReader::new(&b), profile).unwrap();
        let mut again = BytesMut::new();
        q.encode(&mut again).unwrap();
        assert_eq!(b, again);
        let mut alias = b[..7].to_vec();
        alias.extend_from_slice(&[128, 128, 128, 128, 16]);
        alias.extend_from_slice(&b[8..]);
        assert!(LightUpdate::decode_body(&mut PacketReader::new(&alias), profile).is_err());
        assert!(
            SetChunkCacheRadius::decode_body(&mut PacketReader::new(&[128, 128, 128, 128, 16]))
                .is_err()
        );
    }
}
