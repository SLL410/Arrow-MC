#![forbid(unsafe_code)]
//! Protocol-777 PLAY C2S bodies. Reader MUST be restricted to one complete
//! frame's payload (packet ID already removed). No handler permission implied.
//! Verified wire layouts: generated/reports/packets.json SHA256
//! 2f0486311f18b7d3ec232028f3bff82c657d2f0240d2d65a3df40408db926886,
//! nested server-26.3.jar SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
//! Registry-dependent semantic validation and native handler permissions are
//! separate from decoding complete packet bytes.
use crate::{
    generated::packet_ids::play,
    packets::ServerboundPacket,
    state::ProtocolState,
    types::{
        BlockPos, DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader,
        PacketWriter, ProtocolError, ProtocolResult, varint_len,
    },
};
use bytes::BytesMut;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
// Local admission budgets, not claimed Java defaults.
const MAX_BODY: usize = DEFAULT_MAX_ARRAY_LEN;
const MAX_RULES: usize = 1024;
// Official entry = ResourceKey UTF8 + STRING_UTF8. Allow their full
// bounded byte lengths within the overall frame budget; debug IDs remain
// limited by the strict VarInt decoder.
const MAX_ENTRY: usize = 2 * (MAX_UTF * 3 + 5);
const MAX_TEST_BODY: usize = MAX_BODY;
const MAX_UTF: usize = DEFAULT_MAX_STRING_CHARS;
const MAX_DEBUG_SUBSCRIPTIONS: usize = 32; // actual collection(...,32) @11
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}

/// Official MC 26.3 (`generated/reports/registries.json`) `minecraft:debug_subscription`
/// entries indexed by exact protocol ID `0..=15`.
pub const OFFICIAL_26_3_DEBUG_SUBSCRIPTIONS: [&str; 16] = [
    "minecraft:dedicated_server_tick_time",
    "minecraft:bees",
    "minecraft:brains",
    "minecraft:breezes",
    "minecraft:goal_selectors",
    "minecraft:entity_paths",
    "minecraft:entity_block_intersections",
    "minecraft:bee_hives",
    "minecraft:pois",
    "minecraft:redstone_wire_orientations",
    "minecraft:village_sections",
    "minecraft:raids",
    "minecraft:structures",
    "minecraft:game_event_listeners",
    "minecraft:neighbor_updates",
    "minecraft:game_events",
];

/// Official MC 26.3 (`generated/reports/registries.json`) `minecraft:game_rule` keys
/// (all 59 entries, strictly ASCII-sorted for binary search).
pub const OFFICIAL_26_3_GAME_RULES: [&str; 59] = [
    "minecraft:advance_time",
    "minecraft:advance_weather",
    "minecraft:allow_entering_nether_using_portals",
    "minecraft:block_drops",
    "minecraft:block_explosion_drop_decay",
    "minecraft:command_block_output",
    "minecraft:command_blocks_work",
    "minecraft:drowning_damage",
    "minecraft:elytra_movement_check",
    "minecraft:ender_pearls_vanish_on_death",
    "minecraft:entity_drops",
    "minecraft:fall_damage",
    "minecraft:fire_damage",
    "minecraft:fire_spread_radius_around_player",
    "minecraft:forgive_dead_players",
    "minecraft:freeze_damage",
    "minecraft:global_sound_events",
    "minecraft:immediate_respawn",
    "minecraft:keep_inventory",
    "minecraft:lava_source_conversion",
    "minecraft:limited_crafting",
    "minecraft:locator_bar",
    "minecraft:log_admin_commands",
    "minecraft:max_block_modifications",
    "minecraft:max_command_forks",
    "minecraft:max_command_sequence_length",
    "minecraft:max_entity_cramming",
    "minecraft:max_minecart_speed",
    "minecraft:max_snow_accumulation_height",
    "minecraft:mob_drops",
    "minecraft:mob_explosion_drop_decay",
    "minecraft:mob_griefing",
    "minecraft:natural_health_regeneration",
    "minecraft:player_movement_check",
    "minecraft:players_nether_portal_creative_delay",
    "minecraft:players_nether_portal_default_delay",
    "minecraft:players_sleeping_percentage",
    "minecraft:projectiles_can_break_blocks",
    "minecraft:pvp",
    "minecraft:raids",
    "minecraft:random_tick_speed",
    "minecraft:reduced_debug_info",
    "minecraft:respawn_radius",
    "minecraft:send_command_feedback",
    "minecraft:show_advancement_messages",
    "minecraft:show_death_messages",
    "minecraft:spawn_mobs",
    "minecraft:spawn_monsters",
    "minecraft:spawn_patrols",
    "minecraft:spawn_phantoms",
    "minecraft:spawn_wandering_traders",
    "minecraft:spawn_wardens",
    "minecraft:spawner_blocks_work",
    "minecraft:spectators_generate_chunks",
    "minecraft:spread_vines",
    "minecraft:tnt_explodes",
    "minecraft:tnt_explosion_drop_decay",
    "minecraft:universal_anger",
    "minecraft:water_source_conversion",
];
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
    if remaining != 0 {
        Err(ProtocolError::TrailingBytes {
            remaining,
            packet_id: id,
        })
    } else {
        Ok(())
    }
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
// Strict local malformed-input policy; Java may accept noncanonical forms.
fn varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut v = 0u32;
    for i in 0..5usize {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(bad("play VarInt overflow", i32::from(b)));
        }
        v |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let v = v as i32;
            if varint_len(v) != i + 1 {
                return Err(bad("play noncanonical VarInt", v));
            }
            return Ok(v);
        }
    }
    Err(bad("play VarInt length", 5))
}
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        x => Err(bad("play boolean", i32::from(x))),
    }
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
fn utf_bound(s: &str, max: usize) -> ProtocolResult<()> {
    bounded(s.len(), max.saturating_mul(3))?;
    bounded(s.encode_utf16().count(), max)?;
    Ok(())
}
fn read_utf(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = count(r, max.saturating_mul(3))?;
    let txt = std::str::from_utf8(r.read_bytes(n)?).map_err(|_| bad("play UTF-8", -1))?;
    utf_bound(txt, max)?;
    Ok(txt.to_owned())
}
fn read_id(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    Identifier::parse(&read_utf(r, MAX_UTF)?)
}
fn put_id(w: &mut PacketWriter<'_>, id: &Identifier) -> ProtocolResult<()> {
    utf_bound(id.as_str(), MAX_UTF)?;
    w.write_identifier(id)
}
fn put_pos(w: &mut PacketWriter<'_>, pos: BlockPos) -> ProtocolResult<()> {
    // The existing protocol BlockPos must be Copy+Eq (derive omitted in
    // supplied symbol list), and packing must round-trip without truncation.
    if BlockPos::unpack(pos.pack()) != pos {
        return Err(bad("packed block position", -1));
    }
    w.write_block_pos(pos);
    Ok(())
}

// ByteBufCodecs.idMapper ($31) uses VarInt. Java WRAP/ZERO fallback
// for invalid IDs is deliberately rejected by local strict policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum DifficultyValue {
    Peaceful = 0,
    Easy = 1,
    Normal = 2,
    Hard = 3,
}
impl DifficultyValue {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::Peaceful),
            1 => Ok(Self::Easy),
            2 => Ok(Self::Normal),
            3 => Ok(Self::Hard),
            v => Err(bad("Difficulty", v)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehiclePose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}
impl VehiclePose {
    fn finite(&self) -> ProtocolResult<()> {
        if self.x.is_finite()
            && self.y.is_finite()
            && self.z.is_finite()
            && self.yaw.is_finite()
            && self.pitch.is_finite()
        {
            Ok(())
        } else {
            Err(bad("vehicle nonfinite pose", -1))
        }
    }
    // PositionAndRotation.<clinit> @0 Vec3.STREAM_CODEC ($1 readDouble
    // @5,9,13), bootstrap getters yRot then xRot for FLOAT @8,@16.
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let pose = Self {
            x: r.read_f64()?,
            y: r.read_f64()?,
            z: r.read_f64()?,
            yaw: r.read_f32()?,
            pitch: r.read_f32()?,
        };
        pose.finite()?;
        Ok(pose)
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.finite()?;
        w.write_f64(self.x);
        w.write_f64(self.y);
        w.write_f64(self.z);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SeenActionKind {
    OpenedTab = 0,
    ClosedScreen = 1,
}
impl SeenActionKind {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::OpenedTab),
            1 => Ok(Self::ClosedScreen),
            v => Err(bad("SeenAdvancements.Action", v)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum TestBlockMode {
    Start = 0,
    Log = 1,
    Fail = 2,
    Accept = 3,
}
impl TestBlockMode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Log => "log",
            Self::Fail => "fail",
            Self::Accept => "accept",
        }
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::Start),
            1 => Ok(Self::Log),
            2 => Ok(Self::Fail),
            3 => Ok(Self::Accept),
            v => Err(bad("TestBlockMode", v)),
        }
    }
    fn from_name(name: &str) -> ProtocolResult<Self> {
        match name {
            "start" => Ok(Self::Start),
            "log" => Ok(Self::Log),
            "fail" => Ok(Self::Fail),
            "accept" => Ok(Self::Accept),
            _ => Err(bad("TestBlockMode name", -1)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestBlockFields {
    pub mode: String,
    pub message: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum TestInstanceAction {
    Init = 0,
    Query = 1,
    Set = 2,
    Reset = 3,
    Save = 4,
    Export = 5,
    Run = 6,
}
impl TestInstanceAction {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Query => "query",
            Self::Set => "set",
            Self::Reset => "reset",
            Self::Save => "save",
            Self::Export => "export",
            Self::Run => "run",
        }
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::Init),
            1 => Ok(Self::Query),
            2 => Ok(Self::Set),
            3 => Ok(Self::Reset),
            4 => Ok(Self::Save),
            5 => Ok(Self::Export),
            6 => Ok(Self::Run),
            v => Err(bad("TestInstanceBlockAction.Action", v)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum TestInstanceRotation {
    None = 0,
    Clockwise90 = 1,
    Clockwise180 = 2,
    Counterclockwise90 = 3,
}
impl TestInstanceRotation {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::None),
            1 => Ok(Self::Clockwise90),
            2 => Ok(Self::Clockwise180),
            3 => Ok(Self::Counterclockwise90),
            v => Err(bad("Rotation", v)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum TestInstanceStatus {
    Cleared = 0,
    Running = 1,
    Finished = 2,
}
impl TestInstanceStatus {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => Ok(Self::Cleared),
            1 => Ok(Self::Running),
            2 => Ok(Self::Finished),
            v => Err(bad("TestInstanceBlockEntity.Status", v)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestInstanceView {
    pub pos: BlockPos,
    pub action: String,
}

/// Exact bounded anonymous NBT wire envelope of ComponentSerialization.
/// Fully preserves data; rich component/style/hover semantic resolution
/// against the active Java-equivalent registry remains the native boundary.
/// A string literal needs no registry. No handler may interpret unvalidated
/// component maps or lists as already semantically resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentNbt {
    wire: Vec<u8>,
    literal: bool,
}
impl ComponentNbt {
    pub fn new_checked(wire: &[u8]) -> ProtocolResult<Self> {
        bounded(wire.len(), MAX_TEST_BODY)?;
        let mut r = PacketReader::new(wire);
        let value = Self::read(&mut r)?;
        end(&r, play::serverbound::TEST_INSTANCE_BLOCK_ACTION)?;
        Ok(value)
    }
    pub fn bytes(&self) -> &[u8] {
        &self.wire
    }
    pub fn requires_registry_component_resolution(&self) -> bool {
        !self.literal
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        let mut scanner = NbtScanner {
            reader: PacketReader::new(before),
            nodes: 0,
        };
        let tag = scanner.reader.read_u8()?;
        // ComponentSerialization.createCodec: string | nonempty list | map.
        if !matches!(tag, 8..=10) {
            return Err(nbt_bad("component root must be string, list or map"));
        }
        scanner.payload(tag, 0, true)?;
        let n = before
            .len()
            .checked_sub(scanner.reader.remaining())
            .ok_or_else(|| nbt_bad("component cursor"))?;
        bounded(n, MAX_TEST_BODY)?;
        let wire = r.read_bytes(n)?.to_vec();
        Ok(Self {
            wire,
            literal: tag == 8,
        })
    }
}
fn nbt_bad(message: &str) -> ProtocolError {
    ProtocolError::Nbt(message.into())
}
const MAX_NBT_NODES: usize = 65_536;
const MAX_COMPONENT_NBT_DEPTH: usize = 64;
// Bounded structural scan, no length prefix around NBT root and no huge
// list allocation. NBT string is Java modified UTF-8, not ordinary UTF-8.
struct NbtScanner<'a> {
    reader: PacketReader<'a>,
    nodes: usize,
}
impl NbtScanner<'_> {
    fn length(&mut self) -> ProtocolResult<usize> {
        let n = self.reader.read_i32()?;
        if n < 0 {
            return Err(ProtocolError::NegativeLength(n));
        }
        bounded(n as usize, MAX_NBT_NODES)
    }
    fn mutf(&mut self) -> ProtocolResult<Vec<u16>> {
        let n = usize::from(self.reader.read_u16()?);
        let bytes = self.reader.read_bytes(n)?;
        let mut out = Vec::with_capacity(n);
        let mut i = 0;
        let cont = |b: u8| b & 0xc0 == 0x80;
        while i < bytes.len() {
            let b = bytes[i];
            match b {
                1..=0x7f => {
                    out.push(u16::from(b));
                    i += 1;
                }
                0xc0..=0xdf => {
                    let x = *bytes
                        .get(i + 1)
                        .ok_or_else(|| nbt_bad("truncated MUTF-8"))?;
                    let v = (u16::from(b & 31) << 6) | u16::from(x & 63);
                    if !cont(x) || (v < 0x80 && v != 0) {
                        return Err(nbt_bad("noncanonical MUTF-8"));
                    }
                    out.push(v);
                    i += 2;
                }
                0xe0..=0xef => {
                    let x = *bytes
                        .get(i + 1)
                        .ok_or_else(|| nbt_bad("truncated MUTF-8"))?;
                    let y = *bytes
                        .get(i + 2)
                        .ok_or_else(|| nbt_bad("truncated MUTF-8"))?;
                    let v =
                        (u16::from(b & 15) << 12) | (u16::from(x & 63) << 6) | u16::from(y & 63);
                    if !cont(x) || !cont(y) || v < 0x800 {
                        return Err(nbt_bad("invalid MUTF-8"));
                    }
                    out.push(v);
                    i += 3;
                }
                _ => return Err(nbt_bad("invalid MUTF-8 tag byte")),
            }
        }
        Ok(out)
    }
    fn payload(&mut self, tag: u8, depth: usize, component_root: bool) -> ProtocolResult<()> {
        bounded(depth, MAX_COMPONENT_NBT_DEPTH)?;
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or_else(|| nbt_bad("NBT node overflow"))?;
        bounded(self.nodes, MAX_NBT_NODES)?;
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
                let n = self.length()?;
                let width = if tag == 7 {
                    1
                } else if tag == 11 {
                    4
                } else {
                    8
                };
                let bytes = n
                    .checked_mul(width)
                    .ok_or_else(|| nbt_bad("NBT array overflow"))?;
                self.reader.read_bytes(bytes)?;
            }
            8 => drop(self.mutf()?),
            9 => {
                let kind = self.reader.read_u8()?;
                let n = self.length()?;
                if kind > 12 || (kind == 0 && n != 0) || (component_root && n == 0) {
                    return Err(nbt_bad("invalid NBT list"));
                }
                if component_root && !matches!(kind, 8..=10) {
                    return Err(nbt_bad("component list element kind"));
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
                        return Err(nbt_bad("invalid NBT compound tag"));
                    }
                    let name = self.mutf()?;
                    if !names.insert(name) {
                        return Err(nbt_bad("duplicate NBT name"));
                    }
                    self.payload(kind, depth + 1, false)?;
                }
                if component_root && names.is_empty() {
                    return Err(nbt_bad("empty component map"));
                }
            }
            _ => return Err(nbt_bad("invalid NBT payload tag")),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestInstanceData {
    pub test_key: Option<Identifier>,
    pub size: [i32; 3],
    pub rotation: TestInstanceRotation,
    pub ignore_entities: bool,
    pub status: TestInstanceStatus,
    pub error_message: Option<ComponentNbt>,
}
impl TestInstanceData {
    // Data.<clinit>: ResourceKey.streamCodec @14 optional @17, Vec3i
    // @25 signed VarInt×3, Rotation @33, BOOL @41, Status @49,
    // ComponentSerialization.STREAM_CODEC @57 optional @60.
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let test_key = if boolean(r)? { Some(read_id(r)?) } else { None };
        let size = [varint(r)?, varint(r)?, varint(r)?];
        let rotation = TestInstanceRotation::read(r)?;
        let ignore_entities = boolean(r)?;
        let status = TestInstanceStatus::read(r)?;
        let error_message = if boolean(r)? {
            Some(ComponentNbt::read(r)?)
        } else {
            None
        };
        Ok(Self {
            test_key,
            size,
            rotation,
            ignore_entities,
            status,
            error_message,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_bool(self.test_key.is_some());
        if let Some(key) = &self.test_key {
            put_id(w, key)?;
        }
        for n in self.size {
            w.write_varint(n);
        }
        w.write_varint(self.rotation as i32);
        w.write_bool(self.ignore_entities);
        w.write_varint(self.status as i32);
        w.write_bool(self.error_message.is_some());
        if let Some(c) = &self.error_message {
            w.write_slice(c.bytes());
        }
        Ok(())
    }
}

// Existing caller compatibility; the five exact codecs never trust an
// arbitrary caller's implementation to accept bytes. Real production codec
// below validates the exact nested wire and can bind the active debug map.
pub trait VerifiedWorldVehicleCodecs {
    fn difficulty(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<DifficultyValue>;
    fn position_and_rotation(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<VehiclePose>;
    fn seen_advancement_action(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<SeenActionKind>;
    fn game_rule_entry(&self, r: &mut PacketReader<'_>, max_wire: usize) -> ProtocolResult<()>;
    fn test_block_fields(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
        max_message_utf16: usize,
    ) -> ProtocolResult<TestBlockFields>;
    fn test_instance_body(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<TestInstanceView>;
    fn debug_subscription(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<Identifier>;
}
#[derive(Clone, Debug, Default)]
pub struct Protocol263WorldVehicleCodecs {
    debug_subscriptions: BTreeMap<i32, Identifier>,
}
impl Protocol263WorldVehicleCodecs {
    /// Official MC 26.3 static `minecraft:debug_subscription` protocol registry (`0..=15`).
    pub fn official_26_3() -> ProtocolResult<Self> {
        let mut entries = BTreeMap::new();
        for (id, &key) in OFFICIAL_26_3_DEBUG_SUBSCRIPTIONS.iter().enumerate() {
            entries.insert(id as i32, Identifier::parse(key)?);
        }
        Self::with_debug_subscriptions(entries)
    }
    /// Caller supplies actual active generation-fenced registry IDs/keys.
    pub fn with_debug_subscriptions(
        debug_subscriptions: BTreeMap<i32, Identifier>,
    ) -> ProtocolResult<Self> {
        bounded(debug_subscriptions.len(), MAX_RULES)?;
        let mut keys = BTreeSet::new();
        for (id, key) in &debug_subscriptions {
            if *id < 0 || !keys.insert(key) {
                return Err(bad("invalid debug registry snapshot", *id));
            }
        }
        Ok(Self {
            debug_subscriptions,
        })
    }
}
fn read_bounded<T>(
    r: &mut PacketReader<'_>,
    max_wire: usize,
    read: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    let before = r.remaining();
    let value = read(r)?;
    bounded(before - r.remaining(), max_wire)?;
    Ok(value)
}
/// Official ServerboundSetGameRulePacket.Entry, retaining both actual
/// fields as well as the checked original wire for existing native callers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameRuleWireEntry {
    pub key: Identifier,
    pub value: String,
}
impl GameRuleWireEntry {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let key = read_id(r)?;
        if OFFICIAL_26_3_GAME_RULES
            .binary_search(&key.as_str())
            .is_err()
        {
            return Err(bad("unknown 26.3 game rule registry key", -1));
        }
        Ok(Self {
            key,
            value: read_utf(r, MAX_UTF)?,
        })
    }
}
fn read_rule_with_context(
    r: &mut PacketReader<'_>,
    max: usize,
    codec: &dyn VerifiedWorldVehicleCodecs,
) -> ProtocolResult<GameRuleWireEntry> {
    // A contextual codec can further restrict the actual typed entry, not
    // replace the authoritative wire parser or approve arbitrary bytes.
    let before = r.remaining_slice();
    let entry = read_bounded(r, max, GameRuleWireEntry::read)?;
    let n = before.len() - r.remaining();
    let mut exact = PacketReader::new(&before[..n]);
    codec.game_rule_entry(&mut exact, n)?;
    end(&exact, play::serverbound::SET_GAME_RULE)?;
    Ok(entry)
}
impl VerifiedWorldVehicleCodecs for Protocol263WorldVehicleCodecs {
    fn difficulty(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<DifficultyValue> {
        read_bounded(r, max_wire, DifficultyValue::read)
    }
    fn position_and_rotation(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<VehiclePose> {
        read_bounded(r, max_wire, VehiclePose::read)
    }
    fn seen_advancement_action(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<SeenActionKind> {
        read_bounded(r, max_wire, SeenActionKind::read)
    }
    fn game_rule_entry(&self, r: &mut PacketReader<'_>, max_wire: usize) -> ProtocolResult<()> {
        read_bounded(r, max_wire, GameRuleWireEntry::read).map(drop)
    }
    fn test_block_fields(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
        max_message_utf16: usize,
    ) -> ProtocolResult<TestBlockFields> {
        read_bounded(r, max_wire, |r| {
            let mode = TestBlockMode::read(r)?.name().to_owned();
            let message = read_utf(r, max_message_utf16.min(MAX_UTF))?;
            Ok(TestBlockFields { mode, message })
        })
    }
    fn test_instance_body(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<TestInstanceView> {
        read_bounded(r, max_wire, |r| {
            Ok(ServerboundTestInstanceBlockAction::decode(r)?.view)
        })
    }
    fn debug_subscription(
        &self,
        r: &mut PacketReader<'_>,
        max_wire: usize,
    ) -> ProtocolResult<Identifier> {
        let id = read_bounded(r, max_wire, varint)?;
        self.debug_subscriptions
            .get(&id)
            .cloned()
            .ok_or_else(|| bad("unknown debug subscription registry id", id))
    }
}
fn read_debug_with_context(
    r: &mut PacketReader<'_>,
    max: usize,
    codec: &dyn VerifiedWorldVehicleCodecs,
) -> ProtocolResult<Identifier> {
    let before = r.remaining_slice();
    let id = varint(r)?;
    if id < 0 {
        return Err(bad("negative debug subscription registry id", id));
    }
    let n = before.len() - r.remaining();
    bounded(n, max)?;
    let mut exact = PacketReader::new(&before[..n]);
    let key = codec.debug_subscription(&mut exact, n)?;
    end(&exact, play::serverbound::DEBUG_SUBSCRIPTION_REQUEST)?;
    Ok(key)
}
// Verified exact raw prefix for fields with unavailable nested wire schemas.
// Private members prevent construction without a checked native codec. Keep
// bytes rather than reconstructing opaque registry/enum/component payloads.
pub struct CheckedWire<T> {
    value: T,
    wire: Vec<u8>,
}
impl<T> CheckedWire<T> {
    pub fn value(&self) -> &T {
        &self.value
    }
    pub fn bytes(&self) -> &[u8] {
        &self.wire
    }
    fn read(
        r: &mut PacketReader<'_>,
        max: usize,
        f: impl FnOnce(&mut PacketReader<'_>, usize) -> ProtocolResult<T>,
    ) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        let value = f(r, max)?;
        let n = before
            .len()
            .checked_sub(r.remaining())
            .ok_or_else(|| bad("nested codec cursor", -1))?;
        if n == 0 {
            return Err(bad("nested codec made no progress", -1));
        }
        bounded(n, max)?;
        Ok(Self {
            value,
            wire: before[..n].to_vec(),
        })
    }
    fn exact(
        wire: &[u8],
        max: usize,
        id: i32,
        f: impl FnOnce(&mut PacketReader<'_>, usize) -> ProtocolResult<T>,
    ) -> ProtocolResult<Self> {
        bounded(wire.len(), max)?;
        let mut r = PacketReader::new(wire);
        let x = Self::read(&mut r, max, f)?;
        end(&r, id)?;
        Ok(x)
    }
    fn write(&self, w: &mut PacketWriter<'_>, max: usize) -> ProtocolResult<()> {
        bounded(self.wire.len(), max)?;
        w.write_slice(&self.wire);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerboundChangeDifficulty {
    difficulty: DifficultyValue,
}
impl ServerboundChangeDifficulty {
    pub fn new(difficulty: DifficultyValue) -> Self {
        Self { difficulty }
    }
    pub fn new_checked(
        wire: &[u8],
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(&mut PacketReader::new(wire))
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn difficulty(&self) -> DifficultyValue {
        self.difficulty
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(self.difficulty as i32);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundChangeDifficulty {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHANGE_DIFFICULTY;
    // Difficulty.<clinit> @106 idMapper -> ByteBufCodecs$31 VarInt.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let difficulty = Protocol263WorldVehicleCodecs::default().difficulty(r, 5)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self { difficulty })
    }
}
pub struct ServerboundLockDifficulty {
    pub locked: bool,
}
impl ServerboundLockDifficulty {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_bool(self.locked);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundLockDifficulty {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::LOCK_DIFFICULTY;
    // Constructor @6 readBoolean; write @5 writeBoolean.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let locked = boolean(r)?;
        end(r, play::serverbound::LOCK_DIFFICULTY)?;
        Ok(Self { locked })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerboundMoveVehicle {
    moving_to: VehiclePose,
    pub on_ground: bool,
}
impl ServerboundMoveVehicle {
    pub fn new(moving_to: VehiclePose, on_ground: bool) -> ProtocolResult<Self> {
        moving_to.finite()?;
        Ok(Self {
            moving_to,
            on_ground,
        })
    }
    pub fn new_checked(
        pose_wire: &[u8],
        on_ground: bool,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        let mut r = PacketReader::new(pose_wire);
        let pose = VehiclePose::read(&mut r)?;
        end(&r, play::serverbound::MOVE_VEHICLE)?;
        Self::new(pose, on_ground)
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn moving_to(&self) -> &VehiclePose {
        &self.moving_to
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            self.moving_to.write(w)?;
            w.write_bool(self.on_ground);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundMoveVehicle {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::MOVE_VEHICLE;
    // packet <clinit> @0 PositionAndRotation, @8 BOOL.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let moving_to = Protocol263WorldVehicleCodecs::default().position_and_rotation(r, 32)?;
        let on_ground = boolean(r)?;
        end(r, Self::PACKET_ID)?;
        Self::new(moving_to, on_ground)
    }
}
pub struct ServerboundPaddleBoat {
    pub left: bool,
    pub right: bool,
}
impl ServerboundPaddleBoat {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_bool(self.left);
            w.write_bool(self.right);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundPaddleBoat {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PADDLE_BOAT;
    // Constructor @6,@14 and write @5,@14: two booleans in this order, not bits.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let left = boolean(r)?;
        let right = boolean(r)?;
        end(r, play::serverbound::PADDLE_BOAT)?;
        Ok(Self { left, right })
    }
}
pub struct ServerboundPickItemFromBlock {
    pub pos: BlockPos,
    pub include_data: bool,
}
impl ServerboundPickItemFromBlock {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_pos(w, self.pos)?;
            w.write_bool(self.include_data);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundPickItemFromBlock {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PICK_ITEM_FROM_BLOCK;
    // <clinit> @0 BlockPos.STREAM_CODEC, @8 BOOL. Packed BE long helper,
    // not three VarInts; include_data is a flag, no NBT bytes follow here.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let pos = r.read_block_pos()?;
        let include_data = boolean(r)?;
        end(r, play::serverbound::PICK_ITEM_FROM_BLOCK)?;
        Ok(Self { pos, include_data })
    }
}
pub struct ServerboundPickItemFromEntity {
    pub id: i32,
    pub include_data: bool,
}
impl ServerboundPickItemFromEntity {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(self.id);
            w.write_bool(self.include_data);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundPickItemFromEntity {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PICK_ITEM_FROM_ENTITY;
    // <clinit> @0 VAR_INT, @8 BOOL. Native resolves real entity/incarnation,
    // reach, scope and permission to copy data; no action on a bare ID.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let id = varint(r)?;
        let include_data = boolean(r)?;
        end(r, play::serverbound::PICK_ITEM_FROM_ENTITY)?;
        Ok(Self { id, include_data })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerboundSeenAdvancements {
    action: SeenActionKind,
    tab: Option<Identifier>,
}
impl ServerboundSeenAdvancements {
    fn check(action: SeenActionKind, tab: &Option<Identifier>) -> ProtocolResult<()> {
        if (action == SeenActionKind::OpenedTab) != tab.is_some() {
            return Err(bad("advancement tab conditional field", -1));
        }
        if let Some(id) = tab {
            utf_bound(id.as_str(), MAX_UTF)?;
        }
        Ok(())
    }
    pub fn new(action: SeenActionKind, tab: Option<Identifier>) -> ProtocolResult<Self> {
        Self::check(action, &tab)?;
        Ok(Self { action, tab })
    }
    pub fn new_checked(
        action_wire: &[u8],
        tab: Option<Identifier>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        let mut r = PacketReader::new(action_wire);
        let action = SeenActionKind::read(&mut r)?;
        end(&r, play::serverbound::SEEN_ADVANCEMENTS)?;
        Self::new(action, tab)
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn action(&self) -> SeenActionKind {
        self.action
    }
    pub fn tab(&self) -> Option<&Identifier> {
        self.tab.as_ref()
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        Self::check(self.action, &self.tab)?;
        atomic(b, |w| {
            w.write_varint(self.action as i32);
            if let Some(tab) = &self.tab {
                put_id(w, tab)?;
            }
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundSeenAdvancements {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SEEN_ADVANCEMENTS;
    // constructor readEnum @8 (ordinal VarInt) then readIdentifier @29
    // only when OPENED_TAB. No additional presence flag.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let action = Protocol263WorldVehicleCodecs::default().seen_advancement_action(r, 5)?;
        let tab = if action == SeenActionKind::OpenedTab {
            Some(read_id(r)?)
        } else {
            None
        };
        end(r, Self::PACKET_ID)?;
        Self::new(action, tab)
    }
}
pub struct ServerboundSetGameRule {
    entries: Vec<CheckedWire<GameRuleWireEntry>>,
}
impl ServerboundSetGameRule {
    fn check_unique(entries: &[CheckedWire<GameRuleWireEntry>]) -> ProtocolResult<()> {
        let mut keys = BTreeSet::new();
        for entry in entries {
            if !keys.insert(entry.value().key.as_str()) {
                return Err(bad("duplicate game rule registry key", -1));
            }
        }
        Ok(())
    }
    // Entry.STREAM_CODEC @3 ResourceKey.streamCodec(GAME_RULE), @11 STRING_UTF8.
    // List is VarInt-prefixed. Explicit context-bound API verifies syntax;
    // actual rule existence, value and authorization remain native.
    pub fn new_checked(
        entries: &[Vec<u8>],
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        bounded(entries.len(), MAX_RULES)?;
        let mut out = Vec::with_capacity(entries.len());
        let mut total = varint_len(entries.len() as i32);
        for e in entries {
            total = total
                .checked_add(e.len())
                .ok_or_else(|| bad("game rule bytes", -1))?;
            bounded(total, MAX_BODY)?;
            out.push(CheckedWire::exact(
                e,
                MAX_ENTRY,
                play::serverbound::SET_GAME_RULE,
                |r, n| read_rule_with_context(r, n, codec),
            )?);
        }
        Self::check_unique(&out)?;
        Ok(Self { entries: out })
    }
    fn decode_inner(
        r: &mut PacketReader<'_>,
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        start(r)?;
        let n = count(r, MAX_RULES)?;
        let mut entries = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            entries.push(CheckedWire::read(r, MAX_ENTRY, |r, n| {
                read_rule_with_context(r, n, codec)
            })?);
        }
        end(r, play::serverbound::SET_GAME_RULE)?;
        Self::check_unique(&entries)?;
        Ok(Self { entries })
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode_inner(r, codec)
    }
    pub fn entries(&self) -> &[CheckedWire<GameRuleWireEntry>] {
        &self.entries
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_count(w, self.entries.len(), MAX_RULES)?;
            for e in &self.entries {
                e.write(w, MAX_ENTRY)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundSetGameRule {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_GAME_RULE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let codec = Protocol263WorldVehicleCodecs::default();
        Self::decode_inner(r, &codec)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerboundSetTestBlock {
    pub position: BlockPos,
    mode: TestBlockMode,
    fields: TestBlockFields,
}
impl ServerboundSetTestBlock {
    pub fn new(position: BlockPos, mode: TestBlockMode, message: String) -> ProtocolResult<Self> {
        utf_bound(&message, MAX_UTF)?;
        if BlockPos::unpack(position.pack()) != position {
            return Err(bad("packed block position", -1));
        }
        Ok(Self {
            position,
            mode,
            fields: TestBlockFields {
                mode: mode.name().to_owned(),
                message,
            },
        })
    }
    pub fn new_checked(
        position: BlockPos,
        fields_wire: &[u8],
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        let mut r = PacketReader::new(fields_wire);
        let fields = Protocol263WorldVehicleCodecs::default().test_block_fields(
            &mut r,
            MAX_TEST_BODY,
            MAX_UTF,
        )?;
        end(&r, play::serverbound::SET_TEST_BLOCK)?;
        Self::new(
            position,
            TestBlockMode::from_name(&fields.mode)?,
            fields.message,
        )
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn fields(&self) -> &TestBlockFields {
        &self.fields
    }
    pub fn mode(&self) -> TestBlockMode {
        self.mode
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        utf_bound(&self.fields.message, MAX_UTF)?;
        atomic(b, |w| {
            put_pos(w, self.position)?;
            w.write_varint(self.mode as i32);
            w.write_string(&self.fields.message, MAX_UTF)
        })
    }
}
impl ServerboundPacket for ServerboundSetTestBlock {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_TEST_BLOCK;
    // <clinit> BlockPos @0, TestBlockMode(idMapper) @8, STRING_UTF8 @16.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let position = r.read_block_pos()?;
        let fields = Protocol263WorldVehicleCodecs::default().test_block_fields(
            r,
            MAX_TEST_BODY,
            MAX_UTF,
        )?;
        end(r, Self::PACKET_ID)?;
        Self::new(
            position,
            TestBlockMode::from_name(&fields.mode)?,
            fields.message,
        )
    }
}
// SpectatorAction.<clinit> @0 OPTIONAL_VAR_INT. Use the supplied matching
// PacketReader/Writer helper, not Optional(bool)+VarInt. Preflight one canonical
// VarInt marker so a malformed negative/overflow marker can't underflow helper.
fn read_optional_entity(r: &mut PacketReader<'_>) -> ProtocolResult<Option<i32>> {
    let before = r.remaining_slice();
    let marker = varint(r)?;
    if marker < 0 {
        return Err(bad("negative optional entity marker", marker));
    }
    let n = before
        .len()
        .checked_sub(r.remaining())
        .ok_or_else(|| bad("optional entity cursor", -1))?;
    let mut inner = PacketReader::new(&before[..n]);
    let v = inner.read_optional_varint()?;
    end(&inner, play::serverbound::SPECTATOR_ACTION)?;
    optional_entity_ok(v)?;
    // Verify provided helper agrees with the OptionalVarInt marker convention;
    // if actual current helper diverges, fail rather than silently reinterpret.
    let expected = if marker == 0 { None } else { Some(marker - 1) };
    if v != expected {
        return Err(bad("OptionalVarInt helper mismatch", marker));
    }
    Ok(v)
}
fn optional_entity_ok(v: Option<i32>) -> ProtocolResult<()> {
    if let Some(n) = v.filter(|n| *n < 0 || *n == i32::MAX) {
        return Err(bad("optional entity ID", n));
    }
    Ok(())
}
pub struct ServerboundSpectatorAction {
    pub spectate_entity_id: Option<i32>,
}
impl ServerboundSpectatorAction {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        optional_entity_ok(self.spectate_entity_id)?;
        atomic(b, |w| {
            w.write_optional_varint(self.spectate_entity_id);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundSpectatorAction {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SPECTATOR_ACTION;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let spectate_entity_id = read_optional_entity(r)?;
        end(r, play::serverbound::SPECTATOR_ACTION)?;
        Ok(Self { spectate_entity_id })
    }
}
pub struct ServerboundTeleportToEntity {
    pub uuid: Uuid,
}
impl ServerboundTeleportToEntity {
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_uuid(&self.uuid);
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundTeleportToEntity {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::TELEPORT_TO_ENTITY;
    // readUUID @6 / writeUUID @5; 16-byte UUID helper, not entity VarInt.
    // Native must authenticate spectator state, current session/instance and
    // UUID/entity binding before any game teleport.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let uuid = r.read_uuid()?;
        end(r, play::serverbound::TELEPORT_TO_ENTITY)?;
        Ok(Self { uuid })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerboundTestInstanceBlockAction {
    view: TestInstanceView,
    action: TestInstanceAction,
    data: TestInstanceData,
    wire: Vec<u8>,
}
impl ServerboundTestInstanceBlockAction {
    pub fn new(
        pos: BlockPos,
        action: TestInstanceAction,
        data: TestInstanceData,
    ) -> ProtocolResult<Self> {
        let view = TestInstanceView {
            pos,
            action: action.name().to_owned(),
        };
        let mut wire = BytesMut::new();
        atomic(&mut wire, |w| {
            put_pos(w, pos)?;
            w.write_varint(action as i32);
            data.write(w)
        })?;
        Ok(Self {
            view,
            action,
            data,
            wire: wire.to_vec(),
        })
    }
    // Compatibility API still requires the complete real body.
    pub fn new_checked(
        body: &[u8],
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(&mut PacketReader::new(body))
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        _codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn view(&self) -> &TestInstanceView {
        &self.view
    }
    pub fn action(&self) -> TestInstanceAction {
        self.action
    }
    pub fn data(&self) -> &TestInstanceData {
        &self.data
    }
    pub fn encoded_body(&self) -> &[u8] {
        &self.wire
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_pos(w, self.view.pos)?;
            w.write_varint(self.action as i32);
            self.data.write(w)
        })
    }
}
impl ServerboundPacket for ServerboundTestInstanceBlockAction {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::TEST_INSTANCE_BLOCK_ACTION;
    // packet <clinit> BlockPos @0, Action @8, Data @16.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let pos = r.read_block_pos()?;
        let action = TestInstanceAction::read(r)?;
        let data = TestInstanceData::read(r)?;
        end(r, Self::PACKET_ID)?;
        Self::new(pos, action, data)
    }
}
pub struct ServerboundDebugSubscriptionRequest {
    subscriptions: Vec<CheckedWire<Identifier>>,
}
impl ServerboundDebugSubscriptionRequest {
    // <clinit> @0 Registries.DEBUG_SUBSCRIPTION @3 ByteBufCodecs.registry,
    // @11 32 @13 collection. Preserve incoming sequence of unique registry
    // entries; ByteBufCodecs$32 VarInt -> byIdOrThrow. Active registry mapping is explicit.
    fn check_unique(v: &[CheckedWire<Identifier>]) -> ProtocolResult<()> {
        bounded(v.len(), MAX_DEBUG_SUBSCRIPTIONS)?;
        let mut keys = BTreeSet::new();
        for x in v {
            utf_bound(x.value().as_str(), MAX_UTF)?;
            if !keys.insert(x.value().as_str()) {
                return Err(bad("duplicate debug subscription", -1));
            }
        }
        Ok(())
    }
    pub fn new_checked(
        entries: &[Vec<u8>],
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        bounded(entries.len(), MAX_DEBUG_SUBSCRIPTIONS)?;
        let mut out = Vec::with_capacity(entries.len());
        let mut total = varint_len(entries.len() as i32);
        for e in entries {
            total = total
                .checked_add(e.len())
                .ok_or_else(|| bad("debug bytes", -1))?;
            bounded(total, MAX_BODY)?;
            out.push(CheckedWire::exact(
                e,
                MAX_ENTRY,
                play::serverbound::DEBUG_SUBSCRIPTION_REQUEST,
                |r, n| read_debug_with_context(r, n, codec),
            )?);
        }
        Self::check_unique(&out)?;
        Ok(Self { subscriptions: out })
    }
    fn decode_inner(
        r: &mut PacketReader<'_>,
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        start(r)?;
        let n = count(r, MAX_DEBUG_SUBSCRIPTIONS)?;
        let mut subscriptions = Vec::with_capacity(n);
        for _ in 0..n {
            subscriptions.push(CheckedWire::read(r, MAX_ENTRY, |r, n| {
                read_debug_with_context(r, n, codec)
            })?);
        }
        end(r, play::serverbound::DEBUG_SUBSCRIPTION_REQUEST)?;
        Self::check_unique(&subscriptions)?;
        Ok(Self { subscriptions })
    }
    pub fn decode_with_codecs(
        r: &mut PacketReader<'_>,
        codec: &dyn VerifiedWorldVehicleCodecs,
    ) -> ProtocolResult<Self> {
        Self::decode_inner(r, codec)
    }
    pub fn subscriptions(&self) -> &[CheckedWire<Identifier>] {
        &self.subscriptions
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        Self::check_unique(&self.subscriptions)?;
        atomic(b, |w| {
            put_count(w, self.subscriptions.len(), MAX_DEBUG_SUBSCRIPTIONS)?;
            for x in &self.subscriptions {
                x.write(w, MAX_ENTRY)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}
impl ServerboundPacket for ServerboundDebugSubscriptionRequest {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::DEBUG_SUBSCRIPTION_REQUEST;
    // Decodes against the official MC 26.3 `minecraft:debug_subscription`
    // static registry (`0..=15`); privilege/visibility/rate authorization remains native.
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let codec = Protocol263WorldVehicleCodecs::official_26_3()?;
        Self::decode_inner(r, &codec)
    }
}
// No LP Vec3, Angle, or BIT_SET fields in these five layouts. Rich component
// semantic resolution and active nonempty debug registry binding remain native.

#[cfg(test)]
mod tests {
    use super::*;
    fn assert_exact<T: ServerboundPacket>(wire: &[u8]) -> T {
        let mut r = PacketReader::new(wire);
        let p = T::decode(&mut r).unwrap();
        assert!(r.is_empty());
        for cut in 0..wire.len() {
            assert!(
                T::decode(&mut PacketReader::new(&wire[..cut])).is_err(),
                "prefix {cut}"
            );
        }
        let mut trailing = wire.to_vec();
        trailing.push(0xa5);
        assert!(T::decode(&mut PacketReader::new(&trailing)).is_err());
        p
    }
    macro_rules! rt {
        ($p:expr,$t:ty) => {{
            let mut b = BytesMut::new();
            $p.encode_body(&mut b).unwrap();
            let q = assert_exact::<$t>(&b);
            let mut z = BytesMut::new();
            q.encode_body(&mut z).unwrap();
            assert_eq!(b, z);
            b
        }};
    }
    #[test]
    fn change_difficulty_binding() {
        for (id, difficulty) in [
            (0, DifficultyValue::Peaceful),
            (1, DifficultyValue::Easy),
            (2, DifficultyValue::Normal),
            (3, DifficultyValue::Hard),
        ] {
            let p = assert_exact::<ServerboundChangeDifficulty>(&[id]);
            assert_eq!(p.difficulty(), difficulty);
            assert_eq!(
                &rt!(
                    ServerboundChangeDifficulty::new(difficulty),
                    ServerboundChangeDifficulty
                )[..],
                &[id]
            );
        }
        for invalid in [
            &[4][..],
            &[0xff, 0xff, 0xff, 0xff, 0x0f],
            &[0x83, 0],
            &[0x80, 0x80, 0x80, 0x80, 0x10],
        ] {
            assert!(ServerboundChangeDifficulty::decode(&mut PacketReader::new(invalid)).is_err());
        }
    }
    #[test]
    fn lock_difficulty() {
        assert_eq!(
            &rt!(
                ServerboundLockDifficulty { locked: true },
                ServerboundLockDifficulty
            )[..],
            &[1]
        );
    }
    fn vehicle_wire() -> Vec<u8> {
        let mut b = Vec::new();
        for n in [1.5_f64, 64.25, -3.75] {
            b.extend_from_slice(&n.to_be_bytes());
        }
        for n in [90.0_f32, -12.5] {
            b.extend_from_slice(&n.to_be_bytes());
        }
        b.push(1);
        b
    }
    #[test]
    fn move_vehicle_binding() {
        let wire = vehicle_wire();
        assert_eq!(wire.len(), 33);
        let p = assert_exact::<ServerboundMoveVehicle>(&wire);
        assert_eq!(
            *p.moving_to(),
            VehiclePose {
                x: 1.5,
                y: 64.25,
                z: -3.75,
                yaw: 90.0,
                pitch: -12.5
            }
        );
        assert!(p.on_ground);
        assert_eq!(&rt!(p, ServerboundMoveVehicle)[..], wire.as_slice());
        let mut bad = wire.clone();
        bad[32] = 2;
        assert!(ServerboundMoveVehicle::decode(&mut PacketReader::new(&bad)).is_err());
        for offset in [0, 8, 16] {
            let mut bad = wire.clone();
            bad[offset..offset + 8].copy_from_slice(&f64::NAN.to_be_bytes());
            assert!(ServerboundMoveVehicle::decode(&mut PacketReader::new(&bad)).is_err());
        }
        for offset in [24, 28] {
            let mut bad = wire.clone();
            bad[offset..offset + 4].copy_from_slice(&f32::INFINITY.to_be_bytes());
            assert!(ServerboundMoveVehicle::decode(&mut PacketReader::new(&bad)).is_err());
        }
    }
    #[test]
    fn paddle_boat() {
        assert_eq!(
            &rt!(
                ServerboundPaddleBoat {
                    left: true,
                    right: false
                },
                ServerboundPaddleBoat
            )[..],
            &[1, 0]
        );
    }
    #[test]
    fn pick_block() {
        assert_eq!(
            &rt!(
                ServerboundPickItemFromBlock {
                    pos: BlockPos::new(0, 0, 0),
                    include_data: true
                },
                ServerboundPickItemFromBlock
            )[..],
            &[0, 0, 0, 0, 0, 0, 0, 0, 1]
        );
        drop(rt!(
            ServerboundPickItemFromBlock {
                pos: BlockPos::new(-1, 64, 2),
                include_data: false
            },
            ServerboundPickItemFromBlock
        ));
    }
    #[test]
    fn pick_entity() {
        assert_eq!(
            &rt!(
                ServerboundPickItemFromEntity {
                    id: 300,
                    include_data: true
                },
                ServerboundPickItemFromEntity
            )[..],
            &[0xac, 2, 1]
        );
    }
    #[test]
    fn seen_advancements_binding() {
        let wire = b"\x00\x14minecraft:story/root";
        let p = assert_exact::<ServerboundSeenAdvancements>(wire);
        assert_eq!(p.action(), SeenActionKind::OpenedTab);
        assert_eq!(p.tab().unwrap().as_str(), "minecraft:story/root");
        assert_eq!(&rt!(p, ServerboundSeenAdvancements)[..], wire);
        let p = assert_exact::<ServerboundSeenAdvancements>(&[1]);
        assert_eq!(p.action(), SeenActionKind::ClosedScreen);
        assert!(p.tab().is_none());
        assert_eq!(&rt!(p, ServerboundSeenAdvancements)[..], &[1]);
        for invalid in [
            &[2][..],
            &[0],
            &[1, 0],
            &[0, 1, 0xff],
            &[0, 0x80, 0],
            &[0, 3, b'X', b':', b't'],
        ] {
            assert!(ServerboundSeenAdvancements::decode(&mut PacketReader::new(invalid)).is_err());
        }
    }
    #[test]
    fn set_game_rule_binding() {
        let codec = Protocol263WorldVehicleCodecs::default();
        let entry = b"\x18minecraft:keep_inventory\x04true".to_vec();
        let p = ServerboundSetGameRule::new_checked(std::slice::from_ref(&entry), &codec).unwrap();
        let mut wire = BytesMut::new();
        p.encode_body(&mut wire).unwrap();
        assert_eq!(&wire[..], [vec![1], entry].concat().as_slice());
        assert_eq!(
            assert_exact::<ServerboundSetGameRule>(&wire)
                .entries()
                .len(),
            1
        );
        assert_eq!(
            ServerboundSetGameRule::decode_with_codecs(&mut PacketReader::new(&wire), &codec)
                .unwrap()
                .entries()
                .len(),
            1
        );
        assert_eq!(
            assert_exact::<ServerboundSetGameRule>(&[0]).entries().len(),
            0
        );
        // Reject unregistered game rule keys and invalid UTF-8.
        let unknown = b"\x01\x16minecraft:unknown_rule\x04true";
        assert!(ServerboundSetGameRule::decode(&mut PacketReader::new(unknown)).is_err());
        assert!(ServerboundSetGameRule::new_checked(&[unknown[1..].to_vec()], &codec).is_err());
    }
    #[test]
    fn set_test_block_binding() {
        // Packed BlockPos (12,70,-8), explicit mode and UTF8 message.
        let pos = [0x00, 0x00, 0x03, 0x3f, 0xff, 0xff, 0x80, 0x46];
        for (n, mode) in [
            (0, TestBlockMode::Start),
            (1, TestBlockMode::Log),
            (2, TestBlockMode::Fail),
            (3, TestBlockMode::Accept),
        ] {
            let wire = [pos.as_slice(), &[n, 11], b"assert_fail"].concat();
            let p = assert_exact::<ServerboundSetTestBlock>(&wire);
            assert_eq!(p.position, BlockPos::new(12, 70, -8));
            assert_eq!(p.mode(), mode);
            assert_eq!(p.fields().message, "assert_fail");
            assert_eq!(&rt!(p, ServerboundSetTestBlock)[..], wire.as_slice());
        }
        for fields in [
            &[4, 0][..],
            &[2, 0x80, 0],
            &[2, 1, 0xff],
            &[2, 0xff, 0xff, 0xff, 0xff, 0x0f],
        ] {
            let wire = [pos.as_slice(), fields].concat();
            assert!(ServerboundSetTestBlock::decode(&mut PacketReader::new(&wire)).is_err());
        }
        let message = "😀".repeat(16_384);
        assert!(
            ServerboundSetTestBlock::new(BlockPos::new(0, 0, 0), TestBlockMode::Start, message)
                .is_err()
        );
    }
    #[test]
    fn spectator_action() {
        assert_eq!(
            &rt!(
                ServerboundSpectatorAction {
                    spectate_entity_id: None
                },
                ServerboundSpectatorAction
            )[..],
            &[0]
        );
        assert_eq!(
            &rt!(
                ServerboundSpectatorAction {
                    spectate_entity_id: Some(127)
                },
                ServerboundSpectatorAction
            )[..],
            &[0x80, 1]
        );
    }
    #[test]
    fn teleport_to_entity() {
        let uuid = Uuid::from_u128(0x00112233445566778899aabbccddeeff);
        assert_eq!(
            &rt!(
                ServerboundTeleportToEntity { uuid },
                ServerboundTeleportToEntity
            )[..],
            uuid.as_bytes()
        );
    }
    fn test_instance_wire() -> Vec<u8> {
        // (-4,65,9), RUN, test key, signed VarInt size, rotation90,
        // ignore=true, RUNNING, nameless TAG_String "ok".
        [
            vec![0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x90, 0x41, 6, 1, 21],
            b"minecraft:always_pass".to_vec(),
            vec![5, 4, 5, 1, 1, 1, 1, 8, 0, 2, b'o', b'k'],
        ]
        .concat()
    }
    #[test]
    fn test_instance_binding() {
        let wire = test_instance_wire();
        let p = assert_exact::<ServerboundTestInstanceBlockAction>(&wire);
        assert_eq!(p.view().pos, BlockPos::new(-4, 65, 9));
        assert_eq!(p.action(), TestInstanceAction::Run);
        assert_eq!(
            p.data().test_key.as_ref().unwrap().as_str(),
            "minecraft:always_pass"
        );
        assert_eq!(p.data().size, [5, 4, 5]);
        assert_eq!(p.data().rotation, TestInstanceRotation::Clockwise90);
        assert!(p.data().ignore_entities);
        assert_eq!(p.data().status, TestInstanceStatus::Running);
        let c = p.data().error_message.as_ref().unwrap();
        assert_eq!(c.bytes(), &[8, 0, 2, b'o', b'k']);
        assert!(!c.requires_registry_component_resolution());
        assert_eq!(
            &rt!(p, ServerboundTestInstanceBlockAction)[..],
            wire.as_slice()
        );
        for action in 0..7 {
            for rotation in 0..4 {
                for status in 0..3 {
                    let wire = [
                        vec![0; 8],
                        vec![
                            action, 0, 0xff, 0xff, 0xff, 0xff, 0x0f, 0, 1, rotation, 0, status, 0,
                        ],
                    ]
                    .concat();
                    let p = assert_exact::<ServerboundTestInstanceBlockAction>(&wire);
                    assert_eq!(p.action() as u8, action);
                    assert_eq!(p.data().size, [-1, 0, 1]);
                    assert_eq!(p.data().rotation as u8, rotation);
                    assert_eq!(p.data().status as u8, status);
                    assert!(p.data().test_key.is_none() && p.data().error_message.is_none());
                    assert_eq!(
                        &rt!(p, ServerboundTestInstanceBlockAction)[..],
                        wire.as_slice()
                    );
                }
            }
        }
    }
    #[test]
    fn test_instance_optional_and_malformed_component() {
        let prefix = [vec![0; 8], vec![6, 0, 1, 2, 3, 0, 0, 0, 1]].concat();
        // Literal, Java MUTF-8 NUL and UTF-16 surrogate pair, plus a
        // structurally valid rich component with explicit semantic hold.
        for nbt in [
            vec![8, 0, 2, 0xc0, 0x80],
            vec![8, 0, 6, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80],
            vec![10, 8, 0, 4, b't', b'e', b'x', b't', 0, 1, b'x', 0],
        ] {
            let wire = [prefix.clone(), nbt.clone()].concat();
            let p = assert_exact::<ServerboundTestInstanceBlockAction>(&wire);
            assert_eq!(
                p.data().error_message.as_ref().unwrap().bytes(),
                nbt.as_slice()
            );
            assert_eq!(
                p.data()
                    .error_message
                    .as_ref()
                    .unwrap()
                    .requires_registry_component_resolution(),
                nbt[0] != 8
            );
            assert_eq!(
                &rt!(p, ServerboundTestInstanceBlockAction)[..],
                wire.as_slice()
            );
        }
        for bad_nbt in [
            vec![0],
            vec![3, 0, 0, 0, 0],
            vec![8, 0, 1, 0],
            vec![8, 0, 2, 0xc0, 0x81],
            vec![9, 8, 0, 0, 0, 0],
            vec![9, 8, 0xff, 0xff, 0xff, 0xff],
            vec![10, 7, 0, 1, b'x', 0x7f, 0xff, 0xff, 0xff, 0],
            vec![10, 8, 0, 1, b'x', 0, 1, b'a', 8, 0, 1, b'x', 0, 1, b'b', 0],
        ] {
            assert!(
                ServerboundTestInstanceBlockAction::decode(&mut PacketReader::new(
                    &[prefix.clone(), bad_nbt].concat()
                ))
                .is_err()
            );
        }
        for (offset, value) in [(8, 7), (9, 2), (13, 4), (14, 2), (15, 3), (16, 2)] {
            let mut bad = [vec![0; 8], vec![6, 0, 1, 2, 3, 0, 0, 0, 0]].concat();
            bad[offset] = value;
            assert!(
                ServerboundTestInstanceBlockAction::decode(&mut PacketReader::new(&bad)).is_err()
            );
        }
    }
    #[test]
    fn debug_subscription_binding() {
        // Official 26.3 decode accepts all 16 static registry IDs (0..=15) and rejects >= 16 / duplicates / negative.
        let p = assert_exact::<ServerboundDebugSubscriptionRequest>(&[2, 0, 14]);
        assert_eq!(
            p.subscriptions()[0].value().as_str(),
            "minecraft:dedicated_server_tick_time"
        );
        assert_eq!(
            p.subscriptions()[1].value().as_str(),
            "minecraft:neighbor_updates"
        );
        assert_eq!(
            &rt!(p, ServerboundDebugSubscriptionRequest)[..],
            &[2, 0, 14]
        );
        for bad in [
            &[33][..],
            &[2, 0, 0],
            &[1, 16],
            &[1, 0xff, 0xff, 0xff, 0xff, 0x0f],
            &[1, 0x80, 0],
        ] {
            assert!(
                ServerboundDebugSubscriptionRequest::decode(&mut PacketReader::new(bad)).is_err()
            );
        }
        // Custom context-fenced decode still restricts to caller-supplied subset.
        let codecs = Protocol263WorldVehicleCodecs::with_debug_subscriptions(BTreeMap::from([
            (
                0,
                Identifier::parse("minecraft:dedicated_server_tick_time").unwrap(),
            ),
            (1, Identifier::parse("minecraft:bees").unwrap()),
        ]))
        .unwrap();
        let p =
            ServerboundDebugSubscriptionRequest::new_checked(&[vec![0], vec![1]], &codecs).unwrap();
        let mut b = BytesMut::new();
        p.encode_body(&mut b).unwrap();
        assert_eq!(&b[..], &[2, 0, 1]);
        let p = ServerboundDebugSubscriptionRequest::decode_with_codecs(
            &mut PacketReader::new(&b),
            &codecs,
        )
        .unwrap();
        assert_eq!(p.subscriptions()[1].value().as_str(), "minecraft:bees");
        for bad in [&[33][..], &[2, 0, 0], &[1, 2], &[1, 0x80, 0]] {
            assert!(
                ServerboundDebugSubscriptionRequest::decode_with_codecs(
                    &mut PacketReader::new(bad),
                    &codecs
                )
                .is_err()
            );
        }
    }
    #[test]
    fn official_26_3_debug_and_game_rule_registries() {
        assert!(
            crate::generated::registries::registry_id("minecraft:debug_subscription").is_some()
        );
        assert!(crate::generated::registries::registry_id("minecraft:game_rule").is_some());
        assert_eq!(OFFICIAL_26_3_DEBUG_SUBSCRIPTIONS.len(), 16);
        assert_eq!(OFFICIAL_26_3_GAME_RULES.len(), 59);
        assert!(
            OFFICIAL_26_3_GAME_RULES.windows(2).all(|w| w[0] < w[1]),
            "OFFICIAL_26_3_GAME_RULES must be strictly sorted"
        );
        let codecs = Protocol263WorldVehicleCodecs::official_26_3().unwrap();
        for id in 0..16i32 {
            let wire = [1u8, id as u8];
            let p = ServerboundDebugSubscriptionRequest::decode_with_codecs(
                &mut PacketReader::new(&wire),
                &codecs,
            )
            .unwrap();
            assert_eq!(
                p.subscriptions()[0].value().as_str(),
                OFFICIAL_26_3_DEBUG_SUBSCRIPTIONS[id as usize]
            );
        }
        for &rule in &OFFICIAL_26_3_GAME_RULES {
            let mut body = BytesMut::new();
            let mut w = PacketWriter::new(&mut body);
            w.write_varint(1);
            w.write_string(rule, MAX_UTF).unwrap();
            w.write_string("true", MAX_UTF).unwrap();
            assert_eq!(
                ServerboundSetGameRule::decode(&mut PacketReader::new(&body))
                    .unwrap()
                    .entries()
                    .len(),
                1
            );
        }
    }
    #[test]
    fn local_finite_gate() {
        assert!(
            ServerboundMoveVehicle::new(
                VehiclePose {
                    x: f64::NAN,
                    y: 0.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0
                },
                false
            )
            .is_err()
        );
    }
    #[test]
    fn malformed_inputs() {
        assert!(ServerboundPaddleBoat::decode(&mut PacketReader::new(&[2, 0])).is_err());
        assert!(ServerboundLockDifficulty::decode(&mut PacketReader::new(&[1, 0])).is_err());
        assert!(
            ServerboundPickItemFromEntity::decode(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x10, 1
            ]))
            .is_err()
        );
        assert!(
            ServerboundSpectatorAction::decode(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x0f
            ]))
            .is_err()
        );
    }
    #[test]
    fn debug_and_rule_bounds() {
        let codecs = Protocol263WorldVehicleCodecs::default();
        assert!(
            ServerboundDebugSubscriptionRequest::decode_with_codecs(
                &mut PacketReader::new(&[33]),
                &codecs
            )
            .is_err()
        );
        assert!(
            ServerboundSetGameRule::decode_with_codecs(
                &mut PacketReader::new(&[0xff, 0x7f]),
                &codecs
            )
            .is_err()
        );
        assert!(
            ServerboundSetGameRule::decode_with_codecs(
                &mut PacketReader::new(&[1, 1, 0xff, 0]),
                &codecs
            )
            .is_err()
        );
    }

    #[test]
    fn s11k_play_c2s_world_vehicles_263_roundtrip() {
        assert_eq!(
            [
                ServerboundChangeDifficulty::PACKET_ID,
                ServerboundDebugSubscriptionRequest::PACKET_ID,
                ServerboundLockDifficulty::PACKET_ID,
                ServerboundMoveVehicle::PACKET_ID,
                ServerboundPaddleBoat::PACKET_ID,
                ServerboundPickItemFromBlock::PACKET_ID,
                ServerboundPickItemFromEntity::PACKET_ID,
                ServerboundSeenAdvancements::PACKET_ID,
                ServerboundSetGameRule::PACKET_ID,
                ServerboundSetTestBlock::PACKET_ID,
                ServerboundSpectatorAction::PACKET_ID,
                ServerboundTeleportToEntity::PACKET_ID,
                ServerboundTestInstanceBlockAction::PACKET_ID
            ],
            [4, 23, 29, 34, 35, 36, 37, 51, 58, 61, 63, 64, 65]
        );
        let codec = Protocol263WorldVehicleCodecs::default();
        let key = Identifier::minecraft("random_tick_speed").unwrap();
        let value = "ࠀ".repeat(25_000); // valid STRING_UTF8 > old 64 KiB per-entry cap; no rule value authority.
        let mut entry = BytesMut::new();
        {
            let mut w = PacketWriter::new(&mut entry);
            w.write_identifier(&key).unwrap();
            w.write_string(&value, MAX_UTF).unwrap();
        }
        assert!(entry.len() > 64 * 1024);
        let packet = ServerboundSetGameRule::new_checked(&[entry.to_vec()], &codec).unwrap();
        assert_eq!(
            packet.entries()[0].value(),
            &GameRuleWireEntry {
                key: key.clone(),
                value: value.clone()
            }
        );
        let wire = rt!(packet, ServerboundSetGameRule);
        let decoded = ServerboundSetGameRule::decode(&mut PacketReader::new(&wire)).unwrap();
        assert_eq!(decoded.entries()[0].bytes(), entry.as_ref());
        assert_eq!(decoded.entries()[0].value().value, value);
        assert!(
            ServerboundSetGameRule::new_checked(&[entry.to_vec(), entry.to_vec()], &codec).is_err()
        );
        // Real packet layouts independently witnessed in the pinned bytecode.
        let mut expected = vec![0; 8];
        expected.extend_from_slice(&[2, 1, b'x']);
        let test =
            ServerboundSetTestBlock::new(BlockPos::new(0, 0, 0), TestBlockMode::Fail, "x".into())
                .unwrap();
        assert_eq!(
            rt!(test, ServerboundSetTestBlock).as_ref(),
            expected.as_slice()
        );
        let data = TestInstanceData {
            test_key: None,
            size: [1, 2, 3],
            rotation: TestInstanceRotation::Clockwise90,
            ignore_entities: false,
            status: TestInstanceStatus::Running,
            error_message: Some(ComponentNbt::new_checked(&[8, 0, 1, b'x']).unwrap()),
        };
        let packet = ServerboundTestInstanceBlockAction::new(
            BlockPos::new(0, 0, 0),
            TestInstanceAction::Run,
            data,
        )
        .unwrap();
        let mut expected = vec![0; 8];
        expected.extend_from_slice(&[6, 0, 1, 2, 3, 1, 0, 1, 1, 8, 0, 1, b'x']);
        assert_eq!(
            rt!(packet, ServerboundTestInstanceBlockAction).as_ref(),
            expected.as_slice()
        );
        let debug = assert_exact::<ServerboundDebugSubscriptionRequest>(&[2, 0, 15]);
        assert_eq!(
            debug.subscriptions()[0].value().as_str(),
            "minecraft:dedicated_server_tick_time"
        );
        assert_eq!(
            debug.subscriptions()[1].value().as_str(),
            "minecraft:game_events"
        );
        assert_eq!(
            rt!(debug, ServerboundDebugSubscriptionRequest).as_ref(),
            &[2, 0, 15]
        );
        let pose = assert_exact::<ServerboundMoveVehicle>(&vehicle_wire());
        assert_eq!(
            rt!(pose, ServerboundMoveVehicle).as_ref(),
            vehicle_wire().as_slice()
        );
    }
}
