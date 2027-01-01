#![forbid(unsafe_code)]

use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    state::ProtocolState,
    types::{Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult},
};
use bytes::BytesMut;

// Limits are local resource policy, not asserted as Java codec constants.
pub const MAX_MINECART_STEPS: usize = 4096;
pub const MAX_NESTED_BODY_BYTES: usize = 1_048_576;

// Named 26.3 JAR a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
// Exact motion/waypoint STREAM_CODEC field order including BootstrapMethods.
// Local strict enum/boolean/finite and length checks intentionally reject malformed aliases.
pub const ENTITY_POSITION_SYNC_WIRE_VERIFIED: bool = true;
pub const MOVE_MINECART_WIRE_VERIFIED: bool = true;
pub const MOVE_VEHICLE_WIRE_VERIFIED: bool = true;
pub const PLAYER_LOOK_AT_WIRE_VERIFIED: bool = true;
pub const PLAYER_ROTATION_WIRE_VERIFIED: bool = true;
pub const WAYPOINT_WIRE_VERIFIED: bool = true;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn unavailable(kind: &'static str) -> ProtocolError {
    // Existing ProtocolError has no UnsupportedCodec variant in supplied
    // declarations. -1 here is a local diagnostic, not a wire enum value.
    bad(kind, -1)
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
                return Err(bad("noncanonical VarInt", value as i32));
            }
            return Ok(value as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn read_len(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = read_vi(r)?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    if n > max {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    Ok(n)
}
fn bound_len(n: usize, max: usize) -> ProtocolResult<i32> {
    if n > max || n > i32::MAX as usize {
        return Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: max.min(i32::MAX as usize),
        });
    }
    Ok(n as i32)
}
fn strict_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(bad("noncanonical boolean", n as i32)),
    }
}
fn finite32(v: f32, name: &'static str) -> ProtocolResult<f32> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(bad(name, 0))
    }
}
fn finite64(v: f64, name: &'static str) -> ProtocolResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(bad(name, 0))
    }
}
fn trailing(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: r.remaining(),
        })
    }
}
fn exact<T>(
    data: &[u8],
    packet_id: i32,
    f: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    bound_len(data.len(), MAX_NESTED_BODY_BYTES)?;
    let mut r = PacketReader::new(data);
    let value = f(&mut r)?;
    trailing(&r, packet_id)?;
    Ok(value)
}
fn atomic(
    out: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    bound_len(tmp.len(), MAX_NESTED_BODY_BYTES)?;
    out.extend_from_slice(&tmp);
    Ok(())
}

// ===== id 102: exact member constructor + write (fixed BE ints) =====
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetEntityLink {
    pub source_id: i32,
    pub dest_id: i32,
}
impl SetEntityLink {
    #[must_use]
    pub fn detached(source_id: i32) -> Self {
        Self {
            source_id,
            dest_id: 0,
        }
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let value = Self {
            source_id: r.read_i32()?,
            dest_id: r.read_i32()?,
        };
        trailing(r, Self::PACKET_ID)?;
        Ok(value)
    }
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, Self::decode_body)
    }
}
impl ClientboundPacket for SetEntityLink {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_ENTITY_LINK;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_i32(self.source_id);
            w.write_i32(self.dest_id);
            Ok(())
        })
    }
}

// ===== id 138: exact member constructor + write =====
// Minecraft virtual-entity acceleration property only, not native physics.
// Finite validation is an intentionally stricter local policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectilePower {
    pub id: i32,
    pub acceleration_power: f64,
}
impl ProjectilePower {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = read_vi(r)?;
        let acceleration_power = finite64(r.read_f64()?, "acceleration power")?;
        trailing(r, Self::PACKET_ID)?;
        Ok(Self {
            id,
            acceleration_power,
        })
    }
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, Self::decode_body)
    }
}
impl ClientboundPacket for ProjectilePower {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PROJECTILE_POWER;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_varint(self.id);
            w.write_f64(finite64(self.acceleration_power, "acceleration power")?);
            Ok(())
        })
    }
}

// ===== id 74: FLOAT, BOOL, FLOAT, BOOL (javap BootstrapMethods 1..4) =====
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerRotation {
    pub y_rot: f32,
    pub relative_y: bool,
    pub x_rot: f32,
    pub relative_x: bool,
}
impl PlayerRotation {
    // Compatibility names now delegate to the exact same Java wire layout.
    pub fn encode_candidate(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_f32(finite32(self.y_rot, "rotation yaw")?);
            w.write_bool(self.relative_y);
            w.write_f32(finite32(self.x_rot, "rotation pitch")?);
            w.write_bool(self.relative_x);
            Ok(())
        })
    }
    pub fn decode_candidate(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, |r| {
            Ok(Self {
                y_rot: finite32(r.read_f32()?, "rotation yaw")?,
                relative_y: strict_bool(r)?,
                x_rot: finite32(r.read_f32()?, "rotation pitch")?,
                relative_x: strict_bool(r)?,
            })
        })
    }
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        Self::decode_candidate(bytes)
    }
}
impl ClientboundPacket for PlayerRotation {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_ROTATION;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_candidate(out)
    }
}

/// Obsolete catalog compatibility name: the actual concrete MinecartStep;
/// no uninhabited types or arbitrary nested codec adapters in production.
pub type UnverifiedNested = MinecartStep;
#[derive(Debug, Clone, PartialEq)]
pub struct MinecartStep {
    pub position: [f64; 3],
    pub movement: [f64; 3],
    pub y_rot: i8,
    pub x_rot: i8,
    pub weight: f32,
}
impl MinecartStep {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            position: read_position_vec(r)?,
            movement: read_position_vec(r)?,
            y_rot: r.read_i8()?,
            x_rot: r.read_i8()?,
            weight: finite32(r.read_f32()?, "minecart weight")?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_position_vec(w, self.position)?;
        write_position_vec(w, self.movement)?;
        w.write_i8(self.y_rot);
        w.write_i8(self.x_rot);
        w.write_f32(finite32(self.weight, "minecart weight")?);
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionAndRotation {
    pub position: [f64; 3],
    pub y_rot: f32,
    pub x_rot: f32,
}
impl PositionAndRotation {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            position: read_position_vec(r)?,
            y_rot: finite32(r.read_f32()?, "vehicle yaw")?,
            x_rot: finite32(r.read_f32()?, "vehicle pitch")?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_position_vec(w, self.position)?;
        w.write_f32(finite32(self.y_rot, "vehicle yaw")?);
        w.write_f32(finite32(self.x_rot, "vehicle pitch")?);
        Ok(())
    }
}
// MC 26.3 PositionPath.Type LINEAR=0 / STEPPED=1. Nested JAR
// a362163eec5d1612...ee8ae6: Linear Vec3, Stepped list(PositionStep(Vec3,VAR_INT tickOffset)).
#[derive(Debug, Clone, PartialEq)]
pub struct PositionStep {
    pub position: [f64; 3],
    pub tick_offset: i32,
}
#[derive(Debug, Clone, PartialEq)]
pub enum PositionPath {
    Linear([f64; 3]),
    Stepped(Vec<PositionStep>),
}
const MAX_POSITION_STEPS: usize = 256; // local bound, not the Java list() limit
fn read_position_vec(r: &mut PacketReader<'_>) -> ProtocolResult<[f64; 3]> {
    Ok([
        finite64(r.read_f64()?, "position x")?,
        finite64(r.read_f64()?, "position y")?,
        finite64(r.read_f64()?, "position z")?,
    ])
}
fn write_position_vec(w: &mut PacketWriter<'_>, p: [f64; 3]) -> ProtocolResult<()> {
    for v in p {
        w.write_f64(finite64(v, "position vector")?);
    }
    Ok(())
}
impl PositionPath {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_vi(r)? {
            0 => Ok(Self::Linear(read_position_vec(r)?)),
            1 => {
                let n = read_len(r, MAX_POSITION_STEPS)?;
                if n == 0 {
                    return Err(bad("empty stepped position path", 0));
                }
                let min = n * 25;
                if r.remaining() < min {
                    return Err(ProtocolError::UnexpectedEof {
                        needed: min,
                        remaining: r.remaining(),
                    });
                }
                let mut steps = Vec::with_capacity(n);
                for _ in 0..n {
                    steps.push(PositionStep {
                        position: read_position_vec(r)?,
                        tick_offset: read_vi(r)?,
                    });
                }
                Ok(Self::Stepped(steps))
            }
            v => Err(bad("PositionPath.Type", v)),
        }
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Linear(p) => {
                w.write_varint(0);
                write_position_vec(w, *p)
            }
            Self::Stepped(steps) => {
                if steps.is_empty() {
                    return Err(bad("empty stepped position path", 0));
                }
                w.write_varint(1);
                w.write_varint(bound_len(steps.len(), MAX_POSITION_STEPS)?);
                for step in steps {
                    write_position_vec(w, step.position)?;
                    w.write_varint(step.tick_offset);
                }
                Ok(())
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct EntityPositionSync {
    pub id: i32,
    pub position: PositionPath,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
}
impl EntityPositionSync {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self {
            id: read_vi(r)?,
            position: PositionPath::read(r)?,
            y_rot: finite32(r.read_f32()?, "position yaw")?,
            x_rot: finite32(r.read_f32()?, "position pitch")?,
            on_ground: strict_bool(r)?,
        };
        trailing(r, Self::PACKET_ID)?;
        Ok(p)
    }
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        Self::decode_body(&mut PacketReader::new(bytes))
    }
    pub fn encode_strict(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_varint(self.id);
            self.position.write(w)?;
            w.write_f32(finite32(self.y_rot, "position yaw")?);
            w.write_f32(finite32(self.x_rot, "position pitch")?);
            w.write_bool(self.on_ground);
            Ok(())
        })
    }
}
impl ClientboundPacket for EntityPositionSync {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ENTITY_POSITION_SYNC;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_strict(out)
    }
}

// ===== id 56: VAR_INT entity/list count, MinecartStep Vec3 x2,
// ROTATION_BYTE yaw/pitch, FLOAT weight.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveMinecartAlongTrack<S = MinecartStep> {
    pub entity_id: i32,
    pub lerp_steps: Vec<S>,
}
impl MoveMinecartAlongTrack<MinecartStep> {
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        bound_len(bytes.len(), MAX_NESTED_BODY_BYTES)?;
        exact(bytes, Self::PACKET_ID, |r| {
            let entity_id = read_vi(r)?;
            let count = read_len(r, MAX_MINECART_STEPS)?;
            let needed = count * 54;
            if r.remaining() < needed {
                return Err(ProtocolError::UnexpectedEof {
                    needed,
                    remaining: r.remaining(),
                });
            }
            let mut lerp_steps = Vec::with_capacity(count);
            for _ in 0..count {
                lerp_steps.push(MinecartStep::read(r)?);
            }
            Ok(Self {
                entity_id,
                lerp_steps,
            })
        })
    }
    pub fn encode_strict(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_varint(self.entity_id);
            w.write_varint(bound_len(self.lerp_steps.len(), MAX_MINECART_STEPS)?);
            for step in &self.lerp_steps {
                step.write(w)?;
            }
            Ok(())
        })
    }
}
impl ClientboundPacket for MoveMinecartAlongTrack {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOVE_MINECART_ALONG_TRACK;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_strict(out)
    }
}
// ===== id 58: PositionAndRotation.STREAM_CODEC (Vec3, FLOAT yaw, FLOAT pitch).
#[derive(Debug, Clone, PartialEq)]
pub struct MoveVehicle<P = PositionAndRotation> {
    pub moving_to: P,
}
impl MoveVehicle<PositionAndRotation> {
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, |r| {
            Ok(Self {
                moving_to: PositionAndRotation::read(r)?,
            })
        })
    }
    pub fn encode_strict(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| self.moving_to.write(w))
    }
}
// Legacy catalog explicitly constructs an empty generic payload. It has
// no real position and must remain rejected until its caller migrates.
impl MoveVehicle<()> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy unit vehicle has no position"))
    }
    pub fn encode_strict(&self, _: &mut BytesMut) -> ProtocolResult<()> {
        Err(unavailable("legacy unit vehicle has no position"))
    }
}
impl ClientboundPacket for MoveVehicle {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOVE_VEHICLE;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_strict(out)
    }
}

// ===== id 72: Anchor readEnum/writeEnum VarInt, optional entity/to-anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityAnchor {
    Feet,
    Eyes,
}
impl EntityAnchor {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_vi(r)? {
            0 => Ok(Self::Feet),
            1 => Ok(Self::Eyes),
            n => Err(bad("entity anchor", n)),
        }
    }
    fn id(self) -> i32 {
        match self {
            Self::Feet => 0,
            Self::Eyes => 1,
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerLookAt<A = EntityAnchor> {
    pub from_anchor: A,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub target: Option<(i32, A)>,
}
impl PlayerLookAt<EntityAnchor> {
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, |r| {
            let from_anchor = EntityAnchor::read(r)?;
            let [x, y, z] = read_position_vec(r)?;
            let target = if strict_bool(r)? {
                Some((read_vi(r)?, EntityAnchor::read(r)?))
            } else {
                None
            };
            Ok(Self {
                from_anchor,
                x,
                y,
                z,
                target,
            })
        })
    }
    pub fn encode_strict(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_varint(self.from_anchor.id());
            write_position_vec(w, [self.x, self.y, self.z])?;
            w.write_bool(self.target.is_some());
            if let Some((id, a)) = self.target {
                w.write_varint(id);
                w.write_varint(a.id());
            }
            Ok(())
        })
    }
}
impl PlayerLookAt<()> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy unit look-at has no anchor"))
    }
    pub fn encode_strict(&self, _: &mut BytesMut) -> ProtocolResult<()> {
        Err(unavailable("legacy unit look-at has no anchor"))
    }
}
impl ClientboundPacket for PlayerLookAt {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_LOOK_AT;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_strict(out)
    }
}

// ===== id 141: Operation idMapper(VarInt), TrackedWaypoint either(UUID,
// String), icon Identifier + optional RGB_COLOR (three bytes), then
// EMPTY=0/VEC3I=1/CHUNK=2/AZIMUTH=3 per actual enum and constructors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaypointOperation {
    Track,
    Untrack,
    Update,
}
impl WaypointOperation {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_vi(r)? {
            0 => Ok(Self::Track),
            1 => Ok(Self::Untrack),
            2 => Ok(Self::Update),
            n => Err(bad("waypoint operation", n)),
        }
    }
    fn id(self) -> i32 {
        match self {
            Self::Track => 0,
            Self::Untrack => 1,
            Self::Update => 2,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaypointIdentifier {
    Uuid(uuid::Uuid),
    Name(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaypointIcon {
    pub style: Identifier,
    pub color: Option<[u8; 3]>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum WaypointPayload {
    Empty,
    Vec3i([i32; 3]),
    Chunk { x: i32, z: i32 },
    Azimuth(f32),
}
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedWaypoint {
    pub identifier: WaypointIdentifier,
    pub icon: WaypointIcon,
    pub payload: WaypointPayload,
}
fn read_waypoint_string(r: &mut PacketReader<'_>) -> ProtocolResult<String> {
    let n = read_len(r, 32767 * 3)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    let chars = s.encode_utf16().count();
    if chars > 32767 {
        return Err(ProtocolError::StringTooLong {
            len: chars,
            max: 32767,
            max_chars: 32767,
        });
    }
    Ok(s.to_owned())
}
impl TrackedWaypoint {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let identifier = if strict_bool(r)? {
            WaypointIdentifier::Uuid(r.read_uuid()?)
        } else {
            WaypointIdentifier::Name(read_waypoint_string(r)?)
        };
        let style = Identifier::parse(&read_waypoint_string(r)?)?;
        let color = if strict_bool(r)? {
            Some([r.read_u8()?, r.read_u8()?, r.read_u8()?])
        } else {
            None
        };
        let payload = match read_vi(r)? {
            0 => WaypointPayload::Empty,
            1 => WaypointPayload::Vec3i([read_vi(r)?, read_vi(r)?, read_vi(r)?]),
            2 => WaypointPayload::Chunk {
                x: read_vi(r)?,
                z: read_vi(r)?,
            },
            3 => WaypointPayload::Azimuth(finite32(r.read_f32()?, "waypoint azimuth")?),
            n => return Err(bad("waypoint type", n)),
        };
        Ok(Self {
            identifier,
            icon: WaypointIcon { style, color },
            payload,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match &self.identifier {
            WaypointIdentifier::Uuid(id) => {
                w.write_bool(true);
                w.write_uuid(id);
            }
            WaypointIdentifier::Name(name) => {
                w.write_bool(false);
                w.write_string(name, 32767)?;
            }
        }
        w.write_identifier(&self.icon.style)?;
        w.write_bool(self.icon.color.is_some());
        if let Some(color) = self.icon.color {
            w.write_slice(&color);
        }
        match &self.payload {
            WaypointPayload::Empty => w.write_varint(0),
            WaypointPayload::Vec3i(v) => {
                w.write_varint(1);
                for &i in v {
                    w.write_varint(i);
                }
            }
            WaypointPayload::Chunk { x, z } => {
                w.write_varint(2);
                w.write_varint(*x);
                w.write_varint(*z);
            }
            WaypointPayload::Azimuth(a) => {
                w.write_varint(3);
                w.write_f32(finite32(*a, "waypoint azimuth")?);
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Waypoint<O = WaypointOperation, W = TrackedWaypoint> {
    pub operation: O,
    pub waypoint: W,
}
impl Waypoint<WaypointOperation, TrackedWaypoint> {
    pub fn decode_exact(bytes: &[u8]) -> ProtocolResult<Self> {
        exact(bytes, Self::PACKET_ID, |r| {
            Ok(Self {
                operation: WaypointOperation::read(r)?,
                waypoint: TrackedWaypoint::read(r)?,
            })
        })
    }
    pub fn encode_strict(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |w| {
            w.write_varint(self.operation.id());
            self.waypoint.write(w)
        })
    }
}
impl Waypoint<(), ()> {
    pub fn decode_exact(_: &[u8]) -> ProtocolResult<Self> {
        Err(unavailable("legacy unit waypoint has no identifier"))
    }
    pub fn encode_strict(&self, _: &mut BytesMut) -> ProtocolResult<()> {
        Err(unavailable("legacy unit waypoint has no identifier"))
    }
}
impl ClientboundPacket for Waypoint {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::WAYPOINT;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_strict(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn encoded(p: &impl ClientboundPacket) -> BytesMut {
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        b
    }
    fn blocked(p: &impl ClientboundPacket) {
        let mut b = BytesMut::from(&[0xAB][..]);
        assert!(p.encode(&mut b).is_err());
        assert_eq!(&b[..], &[0xAB]);
    }
    fn blocked_res(res: ProtocolResult<()>, b: &BytesMut) {
        assert!(res.is_err());
        assert_eq!(&b[..], &[0xAB]);
    }

    #[test]
    fn generated_ids() {
        assert_eq!(EntityPositionSync::PACKET_ID, 35);
        assert_eq!(MoveMinecartAlongTrack::PACKET_ID, 56);
        assert_eq!(MoveVehicle::PACKET_ID, 58);
        assert_eq!(PlayerLookAt::PACKET_ID, 72);
        assert_eq!(PlayerRotation::PACKET_ID, 74);
        assert_eq!(SetEntityLink::PACKET_ID, 102);
        assert_eq!(ProjectilePower::PACKET_ID, 138);
        assert_eq!(Waypoint::PACKET_ID, 141);
    }
    #[test]
    fn entity_link_fixed_int_roundtrip() {
        let p = SetEntityLink {
            source_id: 300,
            dest_id: 0x1234_5678,
        };
        let b = encoded(&p);
        assert_eq!(&b[..], &[0, 0, 1, 44, 0x12, 0x34, 0x56, 0x78]);
        assert_eq!(SetEntityLink::decode_exact(&b).unwrap(), p);
        let p = SetEntityLink::detached(300);
        let b = encoded(&p);
        assert_eq!(&b[4..], &[0, 0, 0, 0]);
        assert_eq!(SetEntityLink::decode_exact(&b).unwrap(), p);
    }
    #[test]
    fn projectile_power_roundtrip() {
        let p = ProjectilePower {
            id: 300,
            acceleration_power: 1.5,
        };
        let b = encoded(&p);
        assert_eq!(&b[..], &[0xac, 0x02, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]);
        assert_eq!(ProjectilePower::decode_exact(&b).unwrap(), p);
    }
    #[test]
    fn exact_payload_failures() {
        assert!(SetEntityLink::decode_exact(&[0; 7]).is_err());
        assert!(SetEntityLink::decode_exact(&[0; 9]).is_err());
        assert!(ProjectilePower::decode_exact(&[0xff, 0xff, 0xff, 0xff, 0x10]).is_err());
        assert!(ProjectilePower::decode_exact(&[0; 10]).is_err());
        blocked(&ProjectilePower {
            id: 1,
            acceleration_power: f64::NAN,
        });
    }
    #[test]
    fn player_rotation_26_3_roundtrip() {
        let p = PlayerRotation {
            y_rot: 90.0,
            relative_y: true,
            x_rot: -45.0,
            relative_x: false,
        };
        let b = encoded(&p);
        assert_eq!(&b[..], &[0x42, 0xb4, 0, 0, 1, 0xc2, 0x34, 0, 0, 0]);
        assert_eq!(PlayerRotation::decode_exact(&b).unwrap(), p);
        let mut bad = b.clone();
        bad[4] = 2;
        assert!(PlayerRotation::decode_exact(&bad).is_err());
        blocked(&PlayerRotation {
            y_rot: f32::NAN,
            ..p
        });
    }

    #[test]
    fn minecart_concrete_steps_roundtrip_and_bounds() {
        let step = MinecartStep {
            position: [1.5, 64.0, -2.25],
            movement: [0.25, 0.0, -0.5],
            y_rot: 64,
            x_rot: -12,
            weight: 0.75,
        };
        let p = MoveMinecartAlongTrack {
            entity_id: 300,
            lerp_steps: vec![step.clone()],
        };
        let b = encoded(&p);
        assert_eq!(b.len(), 2 + 1 + 54);
        assert_eq!(
            MoveMinecartAlongTrack::<MinecartStep>::decode_exact(&b).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(MoveMinecartAlongTrack::<MinecartStep>::decode_exact(&b[..cut]).is_err());
        }
        assert!(MoveMinecartAlongTrack::<MinecartStep>::decode_exact(&[1, 0x81, 0x20]).is_err()); // 4097
        let over = MoveMinecartAlongTrack {
            entity_id: 1,
            lerp_steps: vec![step; 4097],
        };
        blocked(&over);
    }

    #[test]
    fn vehicle_concrete_roundtrip_and_legacy_rejected() {
        let p = MoveVehicle {
            moving_to: PositionAndRotation {
                position: [10.0, 70.5, -3.25],
                y_rot: 180.0,
                x_rot: -15.0,
            },
        };
        let b = encoded(&p);
        assert_eq!(b.len(), 32);
        assert_eq!(
            MoveVehicle::<PositionAndRotation>::decode_exact(&b).unwrap(),
            p
        );
        let mut trailing = b.clone();
        trailing.extend_from_slice(&[0]);
        assert!(MoveVehicle::<PositionAndRotation>::decode_exact(&trailing).is_err());
        let legacy = MoveVehicle { moving_to: () };
        {
            let mut out = BytesMut::from(&[0xAB][..]);
            blocked_res(legacy.encode_strict(&mut out), &out);
        }
        assert!(MoveVehicle::<()>::decode_exact(&[]).is_err());
    }

    #[test]
    fn position_sync_both_real_paths_and_strict_rejection() {
        let linear = EntityPositionSync {
            id: 91,
            position: PositionPath::Linear([10.5, 64., -22.25]),
            y_rot: 45.,
            x_rot: -10.,
            on_ground: true,
        };
        let b = encoded(&linear);
        assert_eq!(&b[..2], &[91, 0]);
        assert_eq!(b.len(), 35);
        assert_eq!(&b[2..10], &10.5f64.to_be_bytes());
        assert_eq!(EntityPositionSync::decode_exact(&b).unwrap(), linear);
        let stepped = EntityPositionSync {
            id: 92,
            position: PositionPath::Stepped(vec![
                PositionStep {
                    position: [1., 2., 3.],
                    tick_offset: 2,
                },
                PositionStep {
                    position: [1.5, 2., 3.5],
                    tick_offset: 4,
                },
            ]),
            y_rot: 180.,
            x_rot: 0.,
            on_ground: false,
        };
        let b = encoded(&stepped);
        assert_eq!(&b[..3], &[92, 1, 2]);
        assert_eq!(b.len(), 62);
        assert_eq!(EntityPositionSync::decode_exact(&b).unwrap(), stepped);
        for n in 0..b.len() {
            assert!(EntityPositionSync::decode_exact(&b[..n]).is_err());
        }
        let mut trailing = b.clone();
        trailing.extend_from_slice(&[0]);
        assert!(EntityPositionSync::decode_exact(&trailing).is_err());
        assert!(EntityPositionSync::decode_exact(&[92, 2]).is_err());
        assert!(EntityPositionSync::decode_exact(&[92, 1, 0]).is_err());
        let mut bad = linear;
        bad.position = PositionPath::Stepped(vec![]);
        blocked(&bad);
        bad.position = PositionPath::Linear([f64::NAN, 0., 0.]);
        blocked(&bad);
    }

    #[test]
    fn look_at_concrete_roundtrip_and_legacy_rejected() {
        let with_target = PlayerLookAt {
            from_anchor: EntityAnchor::Eyes,
            x: 1.0,
            y: 2.0,
            z: 3.0,
            target: Some((9, EntityAnchor::Feet)),
        };
        let b = encoded(&with_target);
        assert_eq!(
            PlayerLookAt::<EntityAnchor>::decode_exact(&b).unwrap(),
            with_target
        );
        let no_target = PlayerLookAt {
            from_anchor: EntityAnchor::Feet,
            x: -4.5,
            y: 64.0,
            z: 2.25,
            target: None,
        };
        let b2 = encoded(&no_target);
        assert_eq!(
            PlayerLookAt::<EntityAnchor>::decode_exact(&b2).unwrap(),
            no_target
        );
        assert!(PlayerLookAt::<EntityAnchor>::decode_exact(&[2, 0]).is_err());
        let legacy = PlayerLookAt {
            from_anchor: (),
            x: 1.0,
            y: 2.0,
            z: 3.0,
            target: Some((9, ())),
        };
        {
            let mut out = BytesMut::from(&[0xAB][..]);
            blocked_res(legacy.encode_strict(&mut out), &out);
        }
        assert!(PlayerLookAt::<()>::decode_exact(&[]).is_err());
    }

    #[test]
    fn waypoint_all_variants_roundtrip_and_legacy_rejected() {
        let style = Identifier::minecraft("default").unwrap();
        let samples = [
            Waypoint {
                operation: WaypointOperation::Track,
                waypoint: TrackedWaypoint {
                    identifier: WaypointIdentifier::Uuid(uuid::Uuid::from_u128(7)),
                    icon: WaypointIcon {
                        style: style.clone(),
                        color: Some([10, 20, 30]),
                    },
                    payload: WaypointPayload::Vec3i([1, 64, -5]),
                },
            },
            Waypoint {
                operation: WaypointOperation::Update,
                waypoint: TrackedWaypoint {
                    identifier: WaypointIdentifier::Name("spawn".into()),
                    icon: WaypointIcon {
                        style: style.clone(),
                        color: None,
                    },
                    payload: WaypointPayload::Chunk { x: -3, z: 9 },
                },
            },
            Waypoint {
                operation: WaypointOperation::Update,
                waypoint: TrackedWaypoint {
                    identifier: WaypointIdentifier::Name("north".into()),
                    icon: WaypointIcon {
                        style: style.clone(),
                        color: Some([255, 0, 128]),
                    },
                    payload: WaypointPayload::Azimuth(1.5),
                },
            },
            Waypoint {
                operation: WaypointOperation::Untrack,
                waypoint: TrackedWaypoint {
                    identifier: WaypointIdentifier::Uuid(uuid::Uuid::from_u128(9)),
                    icon: WaypointIcon { style, color: None },
                    payload: WaypointPayload::Empty,
                },
            },
        ];
        for sample in samples {
            let b = encoded(&sample);
            assert_eq!(
                Waypoint::<WaypointOperation, TrackedWaypoint>::decode_exact(&b).unwrap(),
                sample
            );
            for cut in 0..b.len() {
                assert!(
                    Waypoint::<WaypointOperation, TrackedWaypoint>::decode_exact(&b[..cut])
                        .is_err()
                );
            }
        }
        assert!(Waypoint::<WaypointOperation, TrackedWaypoint>::decode_exact(&[3]).is_err());
        let legacy = Waypoint {
            operation: (),
            waypoint: (),
        };
        {
            let mut out = BytesMut::from(&[0xAB][..]);
            blocked_res(legacy.encode_strict(&mut out), &out);
        }
        assert!(Waypoint::<(), ()>::decode_exact(&[]).is_err());
    }
}
