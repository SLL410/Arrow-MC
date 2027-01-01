#![forbid(unsafe_code)]

use crate::packets::play_s2c_items_trade_map::MapNameWire;
use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    state::ProtocolState,
    types::{BlockPos, PacketReader, PacketWriter, ProtocolError, ProtocolResult},
};
use bytes::BytesMut;
use std::collections::BTreeSet;

// Local resource guards, not claimed as Java's exact maximums.
pub const MAX_DEBUG_BODY_BYTES: usize = 1_048_576;
pub const MAX_DEBUG_SAMPLES: usize = 4096;

// Static 26.3 bytecode-verified codec flags (live client/server parity is
// tracked separately in verify/contracts/packets_263/).
pub const DEBUG_NESTED_CODECS_VERIFIED: bool = true; // static 26.3 DebugSubscriptions 1..=15
pub const DEBUG_SAMPLE_TYPE_VERIFIED: bool = true; // static enum table (0 = TICK_TIME)
pub const TEST_INSTANCE_STATUS_CODEC_VERIFIED: bool = true; // literal Component + optional Vec3i
pub const HIGHLIGHT_GETTERS_VERIFIED: bool = true; // static bootstrap getter order

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn unavailable(kind: &'static str) -> ProtocolError {
    // Existing supplied error enum has no UnsupportedCodec variant.
    // -1 is a diagnostic, not a wire discriminant.
    bad(kind, -1)
}
fn bound(n: usize, max: usize) -> ProtocolResult<()> {
    if n > max {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    } else {
        Ok(())
    }
}
fn read_vi(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut value = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        value |= ((b & 0x7f) as u32) << (7 * i);
        if b & 0x80 == 0 {
            if i > 0 && b == 0 {
                return Err(bad("noncanonical debug VarInt", value as i32));
            }
            return Ok(value as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn read_len(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = read_vi(r)?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    bound(n, max)?;
    Ok(n)
}
fn strict_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("noncanonical optional bool", v as i32)),
    }
}
fn exact<T>(
    data: &[u8],
    packet_id: i32,
    read: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    bound(data.len(), MAX_DEBUG_BODY_BYTES)?;
    let mut r = PacketReader::new(data);
    let value = read(&mut r)?;
    if !r.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: r.remaining(),
        });
    }
    Ok(value)
}
fn atomic(
    out: &mut BytesMut,
    write: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    write(&mut PacketWriter::new(&mut tmp))?;
    bound(tmp.len(), MAX_DEBUG_BODY_BYTES)?;
    out.extend_from_slice(&tmp);
    Ok(())
}

// BlockPos is a 26/12/26-bit packed coordinate in the supplied existing
// helper: x high 26, z middle 26, y low 12, fixed big-endian long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackedBlockPosition(i64);
impl PackedBlockPosition {
    pub fn new(x: i32, y: i32, z: i32) -> ProtocolResult<Self> {
        if !(-33_554_432..=33_554_431).contains(&x)
            || !(-33_554_432..=33_554_431).contains(&z)
            || !(-2048..=2047).contains(&y)
        {
            return Err(bad("BlockPos outside packed signed range", -1));
        }
        Ok(Self(BlockPos::new(x, y, z).pack()))
    }
    pub fn packed(self) -> i64 {
        self.0
    }
    pub fn to_block_pos(self) -> BlockPos {
        BlockPos::unpack(self.0)
    }
    fn write(self, w: &mut PacketWriter<'_>) {
        w.write_block_pos(self.to_block_pos());
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(r.read_block_pos()?.pack()))
    }
}

// DebugSubscriptions (pinned registry 0..15) registers ID 0 using
// registerSimple, which stores a null value codec. Update and Event
// lambdas requireNonNull(valueStreamCodec), therefore reject ID 0;
// tick-time samples use the separate DebugSample packet.
// IDs 1..15 bind exact value codecs. Update adds optional BOOL; Event
// has the same dispatched value without an optional marker.
const MAX_DEBUG_LIST: usize = 4096;
fn enum_id(v: i32, max: i32, kind: &'static str) -> ProtocolResult<i32> {
    if !(0..max).contains(&v) {
        Err(bad(kind, v))
    } else {
        Ok(v)
    }
}
fn sub_id(v: i32) -> ProtocolResult<i32> {
    if v == 0 {
        return Err(bad("debug subscription has no value codec", v));
    }
    enum_id(v, 16, "debug subscription")
}
fn read_text(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = read_len(r, max * 3)?;
    let text = std::str::from_utf8(r.read_bytes(n)?)?;
    bound(text.encode_utf16().count(), max)?;
    Ok(text.to_owned())
}
fn put_text(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    bound(s.encode_utf16().count(), max)?;
    bound(s.len(), max * 3)?;
    w.write_varint(s.len() as i32);
    w.write_slice(s.as_bytes());
    bound(w.inner_mut().len(), MAX_DEBUG_BODY_BYTES)
}
fn read_list<T>(
    r: &mut PacketReader<'_>,
    read: impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<Vec<T>> {
    let n = read_len(r, MAX_DEBUG_LIST)?;
    bound(n, r.remaining())?;
    let mut out = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        out.push(read(r)?);
    }
    Ok(out)
}
fn put_list<T>(
    w: &mut PacketWriter<'_>,
    list: &[T],
    put: impl Fn(&T, &mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    bound(list.len(), MAX_DEBUG_LIST)?;
    w.write_varint(list.len() as i32);
    for v in list {
        put(v, w)?;
        bound(w.inner_mut().len(), MAX_DEBUG_BODY_BYTES)?;
    }
    Ok(())
}
fn opt_pos(r: &mut PacketReader<'_>) -> ProtocolResult<Option<PackedBlockPosition>> {
    if strict_bool(r)? {
        Ok(Some(PackedBlockPosition::read(r)?))
    } else {
        Ok(None)
    }
}
fn put_opt_pos(w: &mut PacketWriter<'_>, v: Option<PackedBlockPosition>) {
    w.write_bool(v.is_some());
    if let Some(p) = v {
        p.write(w);
    }
}
fn read_positions(r: &mut PacketReader<'_>) -> ProtocolResult<Vec<PackedBlockPosition>> {
    read_list(r, PackedBlockPosition::read)
}
fn put_positions(w: &mut PacketWriter<'_>, p: &[PackedBlockPosition]) -> ProtocolResult<()> {
    put_list(w, p, |v, w| {
        v.write(w);
        Ok(())
    })
}
fn unique_positions(p: &[PackedBlockPosition]) -> ProtocolResult<()> {
    let mut set = BTreeSet::new();
    for v in p {
        if !set.insert(v.packed()) {
            return Err(bad("duplicate debug position", -1));
        }
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq)]
pub struct BrainDebug {
    pub name: String,
    pub profession: String,
    pub xp: i32,
    pub health: f32,
    pub max_health: f32,
    pub inventory: String,
    pub wants_golem: bool,
    pub anger_level: i32,
    pub activities: Vec<String>,
    pub behaviors: Vec<String>,
    pub memories: Vec<String>,
    pub gossips: Vec<String>,
    pub pois: Vec<PackedBlockPosition>,
    pub potential_pois: Vec<PackedBlockPosition>,
}
impl BrainDebug {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            name: read_text(r, 32767)?,
            profession: read_text(r, 32767)?,
            xp: r.read_i32()?,
            health: r.read_f32()?,
            max_health: r.read_f32()?,
            inventory: read_text(r, 32767)?,
            wants_golem: strict_bool(r)?,
            anger_level: r.read_i32()?,
            activities: read_list(r, |r| read_text(r, 32767))?,
            behaviors: read_list(r, |r| read_text(r, 32767))?,
            memories: read_list(r, |r| read_text(r, 32767))?,
            gossips: read_list(r, |r| read_text(r, 32767))?,
            pois: read_positions(r)?,
            potential_pois: read_positions(r)?,
        };
        unique_positions(&v.pois)?;
        unique_positions(&v.potential_pois)?;
        Ok(v)
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        unique_positions(&self.pois)?;
        unique_positions(&self.potential_pois)?;
        put_text(w, &self.name, 32767)?;
        put_text(w, &self.profession, 32767)?;
        w.write_i32(self.xp);
        w.write_f32(self.health);
        w.write_f32(self.max_health);
        put_text(w, &self.inventory, 32767)?;
        w.write_bool(self.wants_golem);
        w.write_i32(self.anger_level);
        for list in [
            &self.activities,
            &self.behaviors,
            &self.memories,
            &self.gossips,
        ] {
            put_list(w, list, |v, w| put_text(w, v, 32767))?;
        }
        put_positions(w, &self.pois)?;
        put_positions(w, &self.potential_pois)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct GoalDebug {
    pub priority: i32,
    pub running: bool,
    pub name: String,
}
impl GoalDebug {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            priority: read_vi(r)?,
            running: strict_bool(r)?,
            name: read_text(r, 255)?,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.priority);
        w.write_bool(self.running);
        put_text(w, &self.name, 255)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PathNodeDebug {
    pub pos: [i32; 3],
    pub walked_distance: f32,
    pub cost_malus: f32,
    pub closed: bool,
    pub path_type: i32,
    pub f: f32,
}
impl PathNodeDebug {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            pos: [r.read_i32()?, r.read_i32()?, r.read_i32()?],
            walked_distance: r.read_f32()?,
            cost_malus: r.read_f32()?,
            closed: strict_bool(r)?,
            path_type: enum_id(read_vi(r)?, 27, "PathType")?,
            f: r.read_f32()?,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        for p in self.pos {
            w.write_i32(p);
        }
        w.write_f32(self.walked_distance);
        w.write_f32(self.cost_malus);
        w.write_bool(self.closed);
        w.write_varint(enum_id(self.path_type, 27, "PathType")?);
        w.write_f32(self.f);
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PathDebug {
    pub reached: bool,
    pub next_node_index: i32,
    pub target: PackedBlockPosition,
    pub nodes: Vec<PathNodeDebug>,
    pub open_set: Vec<PathNodeDebug>,
    pub closed_set: Vec<PathNodeDebug>,
    pub target_nodes: Vec<PathNodeDebug>,
    pub max_node_distance: f32,
}
impl PathDebug {
    fn targets(v: &[PathNodeDebug]) -> ProtocolResult<()> {
        let mut ids = BTreeSet::new();
        for n in v {
            if !ids.insert(n.pos) {
                return Err(bad("duplicate debug target node", -1));
            }
        }
        Ok(())
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Path.DEBUG_STREAM_CODEC getter order reached, nextNodeIndex,
        // target, nodes, DebugData(open/closed/target set); Target uses
        // Node.createDebugStreamCodec as does Node, then maxNodeDistance.
        let v = Self {
            reached: strict_bool(r)?,
            next_node_index: r.read_i32()?,
            target: PackedBlockPosition::read(r)?,
            nodes: read_list(r, PathNodeDebug::read)?,
            open_set: read_list(r, PathNodeDebug::read)?,
            closed_set: read_list(r, PathNodeDebug::read)?,
            target_nodes: read_list(r, PathNodeDebug::read)?,
            max_node_distance: r.read_f32()?,
        };
        Self::targets(&v.target_nodes)?;
        Ok(v)
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        Self::targets(&self.target_nodes)?;
        w.write_bool(self.reached);
        w.write_i32(self.next_node_index);
        self.target.write(w);
        for v in [
            &self.nodes,
            &self.open_set,
            &self.closed_set,
            &self.target_nodes,
        ] {
            put_list(w, v, PathNodeDebug::put)?;
        }
        w.write_f32(self.max_node_distance);
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugBounds {
    pub min: PackedBlockPosition,
    pub max: PackedBlockPosition,
}
impl DebugBounds {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            min: PackedBlockPosition::read(r)?,
            max: PackedBlockPosition::read(r)?,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) {
        self.min.write(w);
        self.max.write(w);
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructurePieceDebug {
    pub bounds: DebugBounds,
    pub is_start: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureDebug {
    pub bounds: DebugBounds,
    pub pieces: Vec<StructurePieceDebug>,
}
impl StructureDebug {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            bounds: DebugBounds::read(r)?,
            pieces: read_list(r, |r| {
                Ok(StructurePieceDebug {
                    bounds: DebugBounds::read(r)?,
                    is_start: strict_bool(r)?,
                })
            })?,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.bounds.put(w);
        put_list(w, &self.pieces, |v, w| {
            v.bounds.put(w);
            w.write_bool(v.is_start);
            Ok(())
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum DebugValueWire {
    Bee {
        hive: Option<PackedBlockPosition>,
        flower: Option<PackedBlockPosition>,
        travel_ticks: i32,
        blacklisted_hives: Vec<PackedBlockPosition>,
    },
    Brain(Box<BrainDebug>),
    Breeze {
        attack_target: Option<i32>,
        jump_target: Option<PackedBlockPosition>,
    },
    Goals(Vec<GoalDebug>),
    Path(Box<PathDebug>),
    Intersection(i32),
    Hive {
        block_id: i32,
        occupant_count: i32,
        honey_level: i32,
        sedated: bool,
    },
    Poi {
        pos: PackedBlockPosition,
        poi_id: i32,
        free_tickets: i32,
    },
    RedstoneOrientation(i32),
    VillageSection,
    Raids(Vec<PackedBlockPosition>),
    Structures(Vec<StructureDebug>),
    GameEventListener(i32),
    NeighborUpdate(PackedBlockPosition),
    GameEvent {
        event_id: i32,
        pos: [f64; 3],
    },
}
impl DebugValueWire {
    pub fn subscription_id(&self) -> i32 {
        match self {
            Self::Bee { .. } => 1,
            Self::Brain(_) => 2,
            Self::Breeze { .. } => 3,
            Self::Goals(_) => 4,
            Self::Path(_) => 5,
            Self::Intersection(_) => 6,
            Self::Hive { .. } => 7,
            Self::Poi { .. } => 8,
            Self::RedstoneOrientation(_) => 9,
            Self::VillageSection => 10,
            Self::Raids(_) => 11,
            Self::Structures(_) => 12,
            Self::GameEventListener(_) => 13,
            Self::NeighborUpdate(_) => 14,
            Self::GameEvent { .. } => 15,
        }
    }
    fn read(id: i32, r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        sub_id(id)?;
        Ok(match id {
            1 => Self::Bee {
                hive: opt_pos(r)?,
                flower: opt_pos(r)?,
                travel_ticks: read_vi(r)?,
                blacklisted_hives: read_positions(r)?,
            },
            2 => Self::Brain(Box::new(BrainDebug::read(r)?)),
            3 => Self::Breeze {
                attack_target: if strict_bool(r)? {
                    Some(read_vi(r)?)
                } else {
                    None
                },
                jump_target: opt_pos(r)?,
            },
            4 => Self::Goals(read_list(r, GoalDebug::read)?),
            5 => Self::Path(Box::new(PathDebug::read(r)?)),
            6 => Self::Intersection(enum_id(read_vi(r)?, 3, "debug block intersection")?),
            7 => Self::Hive {
                block_id: enum_id(read_vi(r)?, 1286, "debug hive block registry")?,
                occupant_count: read_vi(r)?,
                honey_level: read_vi(r)?,
                sedated: strict_bool(r)?,
            },
            8 => Self::Poi {
                pos: PackedBlockPosition::read(r)?,
                poi_id: enum_id(read_vi(r)?, 21, "debug POI registry")?,
                free_tickets: read_vi(r)?,
            },
            9 => Self::RedstoneOrientation(enum_id(read_vi(r)?, 48, "redstone orientation")?),
            10 => Self::VillageSection,
            11 => Self::Raids(read_positions(r)?),
            12 => Self::Structures(read_list(r, StructureDebug::read)?),
            13 => Self::GameEventListener(read_vi(r)?),
            14 => Self::NeighborUpdate(PackedBlockPosition::read(r)?),
            15 => Self::GameEvent {
                event_id: enum_id(read_vi(r)?, 61, "game event registry")?,
                pos: [r.read_f64()?, r.read_f64()?, r.read_f64()?],
            },
            v => return Err(bad("debug subscription", v)),
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Bee {
                hive,
                flower,
                travel_ticks,
                blacklisted_hives,
            } => {
                put_opt_pos(w, *hive);
                put_opt_pos(w, *flower);
                w.write_varint(*travel_ticks);
                put_positions(w, blacklisted_hives)?;
            }
            Self::Brain(v) => v.put(w)?,
            Self::Breeze {
                attack_target,
                jump_target,
            } => {
                w.write_bool(attack_target.is_some());
                if let Some(id) = attack_target {
                    w.write_varint(*id);
                }
                put_opt_pos(w, *jump_target);
            }
            Self::Goals(v) => put_list(w, v, GoalDebug::put)?,
            Self::Path(v) => v.put(w)?,
            Self::Intersection(v) => w.write_varint(enum_id(*v, 3, "debug block intersection")?),
            Self::Hive {
                block_id,
                occupant_count,
                honey_level,
                sedated,
            } => {
                w.write_varint(enum_id(*block_id, 1286, "debug hive block registry")?);
                w.write_varint(*occupant_count);
                w.write_varint(*honey_level);
                w.write_bool(*sedated);
            }
            Self::Poi {
                pos,
                poi_id,
                free_tickets,
            } => {
                pos.write(w);
                w.write_varint(enum_id(*poi_id, 21, "debug POI registry")?);
                w.write_varint(*free_tickets);
            }
            Self::RedstoneOrientation(v) => {
                w.write_varint(enum_id(*v, 48, "redstone orientation")?)
            }
            Self::VillageSection => {}
            Self::Raids(v) => put_positions(w, v)?,
            Self::Structures(v) => put_list(w, v, StructureDebug::put)?,
            Self::GameEventListener(v) => w.write_varint(*v),
            Self::NeighborUpdate(p) => p.write(w),
            Self::GameEvent { event_id, pos } => {
                w.write_varint(enum_id(*event_id, 61, "game event registry")?);
                for v in pos {
                    w.write_f64(*v);
                }
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct DebugUpdateWire {
    pub subscription_id: i32,
    pub value: Option<DebugValueWire>,
}
impl DebugUpdateWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let subscription_id = sub_id(read_vi(r)?)?;
        let value = if strict_bool(r)? {
            Some(DebugValueWire::read(subscription_id, r)?)
        } else {
            None
        };
        Ok(Self {
            subscription_id,
            value,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(sub_id(self.subscription_id)?);
        w.write_bool(self.value.is_some());
        if let Some(value) = &self.value {
            if value.subscription_id() != self.subscription_id {
                return Err(bad("mismatched debug value type", self.subscription_id));
            }
            value.put(w)?;
        }
        Ok(())
    }
}

// Existing protected catalog explicitly names its old uninhabitable
// generic sentinel. Preserve compile compatibility without providing a
// production ClientboundPacket implementation for that sentinel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnverifiedNested {}
#[derive(Debug, Clone, PartialEq)]
pub struct DebugBlockValue<U = DebugUpdateWire> {
    pub block_pos: PackedBlockPosition,
    pub update: U,
}
impl DebugBlockValue<DebugUpdateWire> {
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            Ok(Self {
                block_pos: PackedBlockPosition::read(r)?,
                update: DebugUpdateWire::read(r)?,
            })
        })
    }
}
impl DebugBlockValue<UnverifiedNested> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited debug type"))
    }
}
impl ClientboundPacket for DebugBlockValue {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DEBUG_BLOCK_VALUE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            self.block_pos.write(w);
            self.update.put(w)
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct DebugChunkValue<C = [i32; 2], U = DebugUpdateWire> {
    pub chunk_pos: C,
    pub update: U,
}
impl DebugChunkValue<[i32; 2], DebugUpdateWire> {
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            let p = r.read_i64()?;
            Ok(Self {
                chunk_pos: [p as i32, (p >> 32) as i32],
                update: DebugUpdateWire::read(r)?,
            })
        })
    }
}
impl DebugChunkValue<UnverifiedNested, UnverifiedNested> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited debug type"))
    }
}
impl ClientboundPacket for DebugChunkValue {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DEBUG_CHUNK_VALUE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_i64(((self.chunk_pos[1] as i64) << 32) | i64::from(self.chunk_pos[0] as u32));
            self.update.put(w)
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct DebugEntityValue<U = DebugUpdateWire> {
    pub entity_id: i32,
    pub update: U,
}
impl DebugEntityValue<DebugUpdateWire> {
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            Ok(Self {
                entity_id: read_vi(r)?,
                update: DebugUpdateWire::read(r)?,
            })
        })
    }
}
impl DebugEntityValue<UnverifiedNested> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited debug type"))
    }
}
impl ClientboundPacket for DebugEntityValue {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DEBUG_ENTITY_VALUE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(self.entity_id);
            self.update.put(w)
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct DebugEvent<E = DebugValueWire> {
    pub event: E,
}
impl DebugEvent<DebugValueWire> {
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            let id = read_vi(r)?;
            Ok(Self {
                event: DebugValueWire::read(id, r)?,
            })
        })
    }
}
impl DebugEvent<UnverifiedNested> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited debug type"))
    }
}
impl ClientboundPacket for DebugEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DEBUG_EVENT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(self.event.subscription_id());
            self.event.put(w)
        })
    }
}

// 26.3 ClientboundDebugSamplePacket read/write calls FriendlyByteBuf
// readLongArray/writeLongArray (VarInt length + fixed BE i64 words) and
// readEnum/writeEnum (VarInt ordinal). RemoteDebugSampleType.<clinit>
// has exactly TICK_TIME, ordinal 0. The body bound is local admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugSample {
    pub sample: Vec<i64>,
    pub debug_sample_type_ordinal: i32,
}
impl DebugSample {
    fn validate_ordinal(value: i32) -> ProtocolResult<()> {
        if value != 0 {
            return Err(bad("RemoteDebugSampleType", value));
        }
        Ok(())
    }
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            let n = read_len(r, MAX_DEBUG_SAMPLES)?;
            let needed = n * 8 + 1;
            if needed > r.remaining() {
                return Err(ProtocolError::UnexpectedEof {
                    needed,
                    remaining: r.remaining(),
                });
            }
            let mut sample = Vec::with_capacity(n);
            for _ in 0..n {
                sample.push(r.read_i64()?);
            }
            let debug_sample_type_ordinal = read_vi(r)?;
            Self::validate_ordinal(debug_sample_type_ordinal)?;
            Ok(Self {
                sample,
                debug_sample_type_ordinal,
            })
        })
    }
}
impl ClientboundPacket for DebugSample {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DEBUG_SAMPLE;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        bound(self.sample.len(), MAX_DEBUG_SAMPLES)?;
        Self::validate_ordinal(self.debug_sample_type_ordinal)?;
        atomic(out, |w| {
            w.write_varint(self.sample.len() as i32);
            for word in &self.sample {
                w.write_i64(*word);
            }
            w.write_varint(self.debug_sample_type_ordinal);
            Ok(())
        })
    }
}

// 26.3 ClientboundGameTestHighlightPosPacket BootstrapMethods 1 and 2
// explicitly bind absolutePos then relativePos to two BlockPos codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameTestHighlightPos {
    pub absolute_pos: PackedBlockPosition,
    pub relative_pos: PackedBlockPosition,
}
impl GameTestHighlightPos {
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, Self::PACKET_ID, |r| {
            Ok(Self {
                absolute_pos: PackedBlockPosition::read(r)?,
                relative_pos: PackedBlockPosition::read(r)?,
            })
        })
    }
}
impl ClientboundPacket for GameTestHighlightPos {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::GAME_TEST_HIGHLIGHT_POS;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            self.absolute_pos.write(w);
            self.relative_pos.write(w);
            Ok(())
        })
    }
}

// ClientboundTestInstanceBlockStatus.<clinit> Component and optional
// Vec3i. Vec3i.<clinit> @21/29/37 three VAR_INT; Component remains
// restricted to the actual literal branch pending shared DFU semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestInstanceBlockStatus<C = MapNameWire, V = [i32; 3]> {
    pub status: C,
    pub size: Option<V>,
}
// Keep one decode_exact method so old generic sentinel and default typed
// callers both compile. Identity TryFrom is the production path; the
// explicitly uninhabited legacy type cannot construct a value.
impl TryFrom<MapNameWire> for UnverifiedNested {
    type Error = ProtocolError;
    fn try_from(_: MapNameWire) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited component type"))
    }
}
impl TryFrom<[i32; 3]> for UnverifiedNested {
    type Error = ProtocolError;
    fn try_from(_: [i32; 3]) -> ProtocolResult<Self> {
        Err(unavailable("legacy uninhabited Vec3i type"))
    }
}
impl<C, V> TestInstanceBlockStatus<C, V>
where
    C: TryFrom<MapNameWire>,
    V: TryFrom<[i32; 3]>,
{
    pub fn decode_exact(data: &[u8]) -> ProtocolResult<Self> {
        exact(data, play::clientbound::TEST_INSTANCE_BLOCK_STATUS, |r| {
            let status = C::try_from(MapNameWire::read_literal(r)?)
                .map_err(|_| unavailable("unsupported status component target"))?;
            let size = if strict_bool(r)? {
                Some(
                    V::try_from([read_vi(r)?, read_vi(r)?, read_vi(r)?])
                        .map_err(|_| unavailable("unsupported Vec3i target"))?,
                )
            } else {
                None
            };
            Ok(Self { status, size })
        })
    }
}
impl ClientboundPacket for TestInstanceBlockStatus {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TEST_INSTANCE_BLOCK_STATUS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            self.status.put_literal(w)?;
            w.write_bool(self.size.is_some());
            if let Some(v) = self.size {
                for n in v {
                    w.write_varint(n);
                }
            }
            Ok(())
        })
    }
}

// Wiring still required: permission + verified debug subscription and
// recipient connection generation/world/registry epoch before publication;
// only authorized subject data, no leak of unrelated entities/locations.
// GameTestHighlightPos/Status are view packets, not test execution or
// command authority. Do not auto-enable GameTest/debug from these DTOs.

#[cfg(test)]
mod tests {
    use super::*;
    fn blocked(p: &impl ClientboundPacket) {
        let mut out = BytesMut::from(&[0xAB][..]);
        assert!(p.encode(&mut out).is_err());
        assert_eq!(&out[..], &[0xAB]);
    }
    fn bytes(p: &impl ClientboundPacket) -> BytesMut {
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        b
    }
    #[test]
    fn ids_from_generated() {
        assert_eq!(DebugBlockValue::PACKET_ID, 26);
        assert_eq!(DebugChunkValue::PACKET_ID, 27);
        assert_eq!(DebugEntityValue::PACKET_ID, 28);
        assert_eq!(DebugEvent::PACKET_ID, 29);
        assert_eq!(DebugSample::PACKET_ID, 30);
        assert_eq!(GameTestHighlightPos::PACKET_ID, 41);
        assert_eq!(TestInstanceBlockStatus::PACKET_ID, 129);
    }
    #[test]
    fn debug_block_and_chunk_typed() {
        let pos = PackedBlockPosition::new(1, 2, 3).unwrap();
        let p = DebugBlockValue {
            block_pos: pos,
            update: DebugUpdateWire {
                subscription_id: 10,
                value: Some(DebugValueWire::VillageSection),
            },
        };
        let b = bytes(&p);
        assert_eq!(&b[..], &[0, 0, 0, 0x40, 0, 0, 0x30, 2, 10, 1]);
        assert_eq!(
            DebugBlockValue::<DebugUpdateWire>::decode_exact(&b).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(DebugBlockValue::<DebugUpdateWire>::decode_exact(&b[..cut]).is_err());
        }
        let q = DebugChunkValue {
            chunk_pos: [-3, 4],
            update: DebugUpdateWire {
                subscription_id: 1,
                value: None,
            },
        };
        let b = bytes(&q);
        assert_eq!(&b[..], &[0, 0, 0, 4, 0xff, 0xff, 0xff, 0xfd, 1, 0]);
        assert_eq!(
            DebugChunkValue::<[i32; 2], DebugUpdateWire>::decode_exact(&b).unwrap(),
            q
        );
    }
    #[test]
    fn debug_entity_and_event_typed() {
        let p = DebugEntityValue {
            entity_id: 300,
            update: DebugUpdateWire {
                subscription_id: 3,
                value: Some(DebugValueWire::Breeze {
                    attack_target: Some(7),
                    jump_target: None,
                }),
            },
        };
        let b = bytes(&p);
        assert_eq!(&b[..], &[0xac, 2, 3, 1, 1, 7, 0]);
        assert_eq!(
            DebugEntityValue::<DebugUpdateWire>::decode_exact(&b).unwrap(),
            p
        );
        let p = DebugEvent {
            event: DebugValueWire::GameEventListener(300),
        };
        let b = bytes(&p);
        assert_eq!(&b[..], &[13, 0xac, 2]);
        assert_eq!(DebugEvent::<DebugValueWire>::decode_exact(&b).unwrap(), p);
        assert!(DebugEvent::<DebugValueWire>::decode_exact(&[0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err()); // ID 0 is registerSimple
        assert!(DebugEntityValue::<DebugUpdateWire>::decode_exact(&[1, 0, 0]).is_err());
        assert!(DebugEvent::<DebugValueWire>::decode_exact(&[16, 0]).is_err());
        blocked(&DebugEntityValue {
            entity_id: 1,
            update: DebugUpdateWire {
                subscription_id: 1,
                value: Some(DebugValueWire::VillageSection),
            },
        });
    }
    #[test]
    fn all_debug_subscription_value_types() {
        let p = PackedBlockPosition::new(0, 0, 0).unwrap();
        let node = PathNodeDebug {
            pos: [1, 2, 3],
            walked_distance: 2.0,
            cost_malus: 0.5,
            closed: true,
            path_type: 26,
            f: 3.0,
        };
        let bounds = DebugBounds { min: p, max: p };
        let values = [
            DebugValueWire::Bee {
                hive: Some(p),
                flower: None,
                travel_ticks: 300,
                blacklisted_hives: vec![p],
            },
            DebugValueWire::Brain(Box::new(BrainDebug {
                name: "n".into(),
                profession: "p".into(),
                xp: 2,
                health: 3.0,
                max_health: 4.0,
                inventory: "i".into(),
                wants_golem: true,
                anger_level: -1,
                activities: vec!["a".into()],
                behaviors: vec!["b".into()],
                memories: vec!["m".into()],
                gossips: vec!["g".into()],
                pois: vec![p],
                potential_pois: vec![p],
            })),
            DebugValueWire::Breeze {
                attack_target: None,
                jump_target: Some(p),
            },
            DebugValueWire::Goals(vec![GoalDebug {
                priority: 1,
                running: false,
                name: "g".into(),
            }]),
            DebugValueWire::Path(Box::new(PathDebug {
                reached: true,
                next_node_index: 1,
                target: p,
                nodes: vec![node.clone()],
                open_set: vec![],
                closed_set: vec![node.clone()],
                target_nodes: vec![node],
                max_node_distance: 0.5,
            })),
            DebugValueWire::Intersection(2),
            DebugValueWire::Hive {
                block_id: 1285,
                occupant_count: 2,
                honey_level: 5,
                sedated: true,
            },
            DebugValueWire::Poi {
                pos: p,
                poi_id: 20,
                free_tickets: 1,
            },
            DebugValueWire::RedstoneOrientation(47),
            DebugValueWire::VillageSection,
            DebugValueWire::Raids(vec![p]),
            DebugValueWire::Structures(vec![StructureDebug {
                bounds: bounds.clone(),
                pieces: vec![StructurePieceDebug {
                    bounds,
                    is_start: true,
                }],
            }]),
            DebugValueWire::GameEventListener(16),
            DebugValueWire::NeighborUpdate(p),
            DebugValueWire::GameEvent {
                event_id: 60,
                pos: [1.25, -2.5, 3.0],
            },
        ];
        for value in values {
            let id = value.subscription_id();
            let p = DebugEvent { event: value };
            let b = bytes(&p);
            assert_eq!(b[0], id as u8);
            assert_eq!(DebugEvent::<DebugValueWire>::decode_exact(&b).unwrap(), p);
            for cut in 0..b.len() {
                assert!(DebugEvent::<DebugValueWire>::decode_exact(&b[..cut]).is_err());
            }
            let mut extra = b.clone();
            extra.extend_from_slice(&[0]);
            assert!(DebugEvent::<DebugValueWire>::decode_exact(&extra).is_err());
        }
        assert!(DebugEvent::<DebugValueWire>::decode_exact(&[9, 48]).is_err());
        assert!(DebugEvent::<DebugValueWire>::decode_exact(&[6, 3]).is_err());
    }
    #[test]
    fn debug_sample_26_3_tick_time_roundtrip() {
        let p = DebugSample {
            sample: vec![1, -2],
            debug_sample_type_ordinal: 0,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(
            &b[..],
            &[
                2, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0
            ]
        );
        assert_eq!(DebugSample::decode_exact(&b).unwrap(), p);
        for cut in 0..b.len() {
            assert!(DebugSample::decode_exact(&b[..cut]).is_err());
        }
        let mut bad = b.clone();
        bad[b.len() - 1] = 1;
        assert!(DebugSample::decode_exact(&bad).is_err());
        bad = b.clone();
        bad.extend_from_slice(&[0]);
        assert!(DebugSample::decode_exact(&bad).is_err());
        blocked(&DebugSample {
            sample: vec![1],
            debug_sample_type_ordinal: 1,
        });
    }
    #[test]
    fn debug_sample_bounds_and_truncation() {
        assert!(DebugSample::decode_exact(&[0x81, 0x20]).is_err()); // 4097
        assert!(DebugSample::decode_exact(&[1, 0]).is_err());
        assert!(DebugSample::decode_exact(&[0, 0, 0]).is_err());
        assert!(DebugSample::decode_exact(&[0x80, 0, 0]).is_err()); // noncanonical count
        assert!(DebugSample::decode_exact(&[0, 0x80, 0]).is_err()); // noncanonical ordinal
    }
    #[test]
    fn highlight_26_3_positions_roundtrip() {
        let p = GameTestHighlightPos {
            absolute_pos: PackedBlockPosition::new(1, 2, 3).unwrap(),
            relative_pos: PackedBlockPosition::new(0, -1, 0).unwrap(),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(
            &b[..],
            &[0, 0, 0, 0x40, 0, 0, 0x30, 2, 0, 0, 0, 0, 0, 0, 0x0f, 0xff]
        );
        assert_eq!(GameTestHighlightPos::decode_exact(&b).unwrap(), p);
        for cut in 0..b.len() {
            assert!(GameTestHighlightPos::decode_exact(&b[..cut]).is_err());
        }
        b.extend_from_slice(&[0]);
        assert!(GameTestHighlightPos::decode_exact(&b).is_err());
        assert!(PackedBlockPosition::new(33_554_432, 0, 0).is_err());
        assert!(PackedBlockPosition::new(0, 2048, 0).is_err());
    }
    #[test]
    fn instance_status_optional_vec3i() {
        type P = TestInstanceBlockStatus<MapNameWire, [i32; 3]>;
        for size in [None, Some([1, -2, 300])] {
            let p = P {
                status: MapNameWire::literal("x").unwrap(),
                size,
            };
            let b = bytes(&p);
            let expected: &[u8] = if size.is_some() {
                &[8, 0, 1, b'x', 1, 1, 0xfe, 0xff, 0xff, 0xff, 0x0f, 0xac, 2]
            } else {
                &[8, 0, 1, b'x', 0]
            };
            assert_eq!(&b[..], expected);
            assert_eq!(P::decode_exact(&b).unwrap(), p);
            for cut in 0..b.len() {
                assert!(P::decode_exact(&b[..cut]).is_err());
            }
        }
        assert!(P::decode_exact(&[8, 0, 0, 2]).is_err());
    }
    #[test]
    fn oversized_debug_body_rejected() {
        let b = vec![0u8; MAX_DEBUG_BODY_BYTES + 1];
        assert!(DebugEvent::<DebugValueWire>::decode_exact(&b).is_err());
    }
}

#[cfg(test)]
mod s8i_debug_status_tests {
    use super::*;

    #[test]
    fn s8i_play_s2c_debug_test_packets_263_roundtrip() {
        let rich = b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x01\x00";
        let p = TestInstanceBlockStatus {
            status: MapNameWire::from_text_bytes(rich).unwrap(),
            size: Some([127, -1, 3]),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let mut expected = rich.to_vec();
        expected.extend_from_slice(&[1, 127, 255, 255, 255, 255, 15, 3]);
        assert_eq!(&b[..], expected.as_slice());
        let got = TestInstanceBlockStatus::<MapNameWire, [i32; 3]>::decode_exact(&b).unwrap();
        assert_eq!(got, p);
        for cut in 0..b.len() {
            assert!(
                TestInstanceBlockStatus::<MapNameWire, [i32; 3]>::decode_exact(&b[..cut]).is_err()
            );
        }
        let position = PackedBlockPosition::new(3, 64, -7).unwrap();
        let neighbor = PackedBlockPosition::new(3, 65, -7).unwrap();
        let value = DebugBlockValue {
            block_pos: position,
            update: DebugUpdateWire {
                subscription_id: 14,
                value: Some(DebugValueWire::NeighborUpdate(neighbor)),
            },
        };
        let mut b = BytesMut::new();
        value.encode(&mut b).unwrap();
        let mut expected = position.packed().to_be_bytes().to_vec();
        expected.extend_from_slice(&[14, 1]);
        expected.extend_from_slice(&neighbor.packed().to_be_bytes());
        assert_eq!(&b[..], expected.as_slice());
        assert_eq!(
            DebugBlockValue::<DebugUpdateWire>::decode_exact(&b).unwrap(),
            value
        );
        for cut in 0..b.len() {
            assert!(DebugBlockValue::<DebugUpdateWire>::decode_exact(&b[..cut]).is_err());
        }
    }
}
