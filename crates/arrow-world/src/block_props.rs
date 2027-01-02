//! Block-state classification table for Minecraft Java Edition 26.3.
//!
//! Precomputes compact per-state metadata (flags, light emission, light opacity,
//! fluid level, and exact collision geometry) into an O(1)-indexed table so
//! heightmap calculation, offline light baking, AABB collision sweeps, and
//! raycast LOS queries never perform string matching on hot paths.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use arrow_protocol::generated::blocks as proto_blocks;

/// Build-time generated Minecraft 26.3 official per-block-state lighting & occlusion table.
pub mod official_26_3 {
    include!(concat!(env!("OUT_DIR"), "/generated_block_light_26_3.rs"));
}

use official_26_3::{OfficialBlockProps263, official_block_props_26_3};

/// Exact pinned registry-derived 26.3 per-state physics, separate from the
/// existing geometric classifier. Uncached Java support shapes can depend
/// on an actual BlockGetter/position; the captured EmptyBlockGetter mask
/// is available separately, not silently promoted to a universal answer.
const OFFICIAL_PHYSICS_26_3: &[u8; 179254] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/generated_block_physics_26_3.bin"
));
const PHYSICS_STATE_COUNT: usize = 35723;
/// `BlockState.isSolid()` per state id, one bit each, low bit first.
const OFFICIAL_SOLID_26_3: &[u8; PHYSICS_STATE_COUNT.div_ceil(8)] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/data/block_solid_26_3.bin"
));
const PHYSICS_MATERIAL_COUNT: usize = 71;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfficialBlockPhysics263 {
    flags: u32,
    material: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SturdyFace263 {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SturdySupport263 {
    Full,
    Center,
    Rigid,
}
impl OfficialBlockPhysics263 {
    #[inline]
    const fn flag(self, n: u32) -> bool {
        self.flags & (1 << n) != 0
    }
    #[inline]
    pub const fn is_air(self) -> bool {
        self.flag(0)
    }
    /// Vanilla's deprecated but actual BlockState.liquid() property, not
    /// whether any FluidState is present.
    #[inline]
    pub const fn is_liquid(self) -> bool {
        self.flag(1)
    }
    #[inline]
    pub const fn is_waterlogged(self) -> bool {
        self.flag(2)
    }
    #[inline]
    pub const fn is_leaves(self) -> bool {
        self.flag(3)
    }
    /// Intrinsic no-argument canBeReplaced, not item/face-dependent placement permission.
    #[inline]
    pub const fn is_replaceable(self) -> bool {
        self.flag(4)
    }
    /// Official BLOCKS_MOTION_IN_HEIGHTMAP tag, not collision solidity.
    #[inline]
    pub const fn blocks_motion(self) -> bool {
        self.flag(5)
    }
    #[inline]
    pub const fn has_fluid(self) -> bool {
        self.flag(6)
    }
    #[inline]
    pub const fn has_water(self) -> bool {
        self.flag(7)
    }
    #[inline]
    pub const fn has_lava(self) -> bool {
        self.flag(8)
    }
    #[inline]
    pub const fn blocks_motion_no_leaves(self) -> bool {
        self.flag(9)
    }
    #[inline]
    pub const fn is_world_surface(self) -> bool {
        !self.is_air()
    }
    #[inline]
    pub const fn is_ocean_floor(self) -> bool {
        self.blocks_motion()
    }
    #[inline]
    pub const fn is_motion_blocking(self) -> bool {
        self.blocks_motion() || self.has_fluid()
    }
    /// Actual 26.3 tag OR nonempty fluid (waterlogged leaves match).
    #[inline]
    pub const fn is_motion_blocking_no_leaves(self) -> bool {
        self.blocks_motion_no_leaves() || self.has_fluid()
    }
    #[inline]
    pub const fn has_cached_support(self) -> bool {
        self.flag(10)
    }
    #[inline]
    pub const fn full_collision_in_empty_context(self) -> bool {
        self.flag(11)
    }
    /// The three actual support masks evaluated in EmptyBlockGetter at BlockPos.ZERO.
    #[inline]
    pub const fn sturdy_mask_in_empty_context(self, support: SturdySupport263) -> u8 {
        let shift = match support {
            SturdySupport263::Full => 12,
            SturdySupport263::Center => 18,
            SturdySupport263::Rigid => 24,
        };
        ((self.flags >> shift) & 63) as u8
    }
    /// Only a state with Java's support cache has world-independent evidence.
    #[inline]
    pub const fn sturdy_face(self, face: SturdyFace263, support: SturdySupport263) -> Option<bool> {
        if self.has_cached_support() {
            Some(self.sturdy_mask_in_empty_context(support) & (1 << (face as u8)) != 0)
        } else {
            None
        }
    }
    #[inline]
    pub const fn is_full_sturdy_cube(self) -> Option<bool> {
        if self.has_cached_support() {
            Some(self.sturdy_mask_in_empty_context(SturdySupport263::Full) == 63)
        } else {
            None
        }
    }
    #[inline]
    fn material_offset(self) -> usize {
        PHYSICS_STATE_COUNT * 5 + usize::from(self.material) * 9
    }
    #[inline]
    pub fn hardness(self) -> f32 {
        let off = self.material_offset();
        f32::from_bits(u32::from_le_bytes([
            OFFICIAL_PHYSICS_26_3[off],
            OFFICIAL_PHYSICS_26_3[off + 1],
            OFFICIAL_PHYSICS_26_3[off + 2],
            OFFICIAL_PHYSICS_26_3[off + 3],
        ]))
    }
    #[inline]
    pub fn explosion_resistance(self) -> f32 {
        let off = self.material_offset() + 4;
        f32::from_bits(u32::from_le_bytes([
            OFFICIAL_PHYSICS_26_3[off],
            OFFICIAL_PHYSICS_26_3[off + 1],
            OFFICIAL_PHYSICS_26_3[off + 2],
            OFFICIAL_PHYSICS_26_3[off + 3],
        ]))
    }
    #[inline]
    pub fn requires_correct_tool(self) -> bool {
        OFFICIAL_PHYSICS_26_3[self.material_offset() + 8] == 1
    }
}
/// Vanilla's `BlockState.isSolid()`. It is neither the heightmap tag nor the
/// sturdy-face answer. `None` for an unknown state id.
#[inline]
pub fn is_solid(state_id: u32) -> Option<bool> {
    let i = state_id as usize;
    (i < PHYSICS_STATE_COUNT).then(|| OFFICIAL_SOLID_26_3[i >> 3] & (1 << (i & 7)) != 0)
}
/// No unknown ID defaults to air or solid. World-independent flags and
/// material tuples are exact for the 35,723 pinned vanilla states.
#[inline]
pub fn official_block_physics_26_3(state_id: u32) -> Option<OfficialBlockPhysics263> {
    let i = state_id as usize;
    if i >= PHYSICS_STATE_COUNT {
        return None;
    }
    let off = i * 4;
    let flags = u32::from_le_bytes([
        OFFICIAL_PHYSICS_26_3[off],
        OFFICIAL_PHYSICS_26_3[off + 1],
        OFFICIAL_PHYSICS_26_3[off + 2],
        OFFICIAL_PHYSICS_26_3[off + 3],
    ]);
    let material = OFFICIAL_PHYSICS_26_3[PHYSICS_STATE_COUNT * 4 + i];
    if usize::from(material) >= PHYSICS_MATERIAL_COUNT {
        return None;
    }
    Some(OfficialBlockPhysics263 { flags, material })
}
macro_rules! physics_accessor {
    ($name:ident,$kind:ty) => {
        #[inline]
        pub fn $name(state_id: u32) -> Option<$kind> {
            official_block_physics_26_3(state_id).map(OfficialBlockPhysics263::$name)
        }
    };
}
physics_accessor!(is_air, bool);
physics_accessor!(is_liquid, bool);
physics_accessor!(is_waterlogged, bool);
physics_accessor!(is_leaves, bool);
physics_accessor!(is_replaceable, bool);
physics_accessor!(blocks_motion, bool);
physics_accessor!(has_fluid, bool);
physics_accessor!(is_world_surface, bool);
physics_accessor!(is_ocean_floor, bool);
physics_accessor!(is_motion_blocking, bool);
physics_accessor!(is_motion_blocking_no_leaves, bool);
physics_accessor!(hardness, f32);
physics_accessor!(explosion_resistance, f32);
physics_accessor!(requires_correct_tool, bool);
/// Unknown state or uncached/dynamic support returns None. This is not
/// equivalent to a full collision shape or a full opaque rendered cube.
#[inline]
pub fn is_full_sturdy_cube(state_id: u32) -> Option<bool> {
    official_block_physics_26_3(state_id)?.is_full_sturdy_cube()
}
#[inline]
pub fn is_face_sturdy(
    state_id: u32,
    face: SturdyFace263,
    support: SturdySupport263,
) -> Option<bool> {
    official_block_physics_26_3(state_id)?.sturdy_face(face, support)
}
#[inline]
pub fn sturdy_mask_in_empty_context(state_id: u32, support: SturdySupport263) -> Option<u8> {
    official_block_physics_26_3(state_id).map(|p| p.sturdy_mask_in_empty_context(support))
}

/// Cardinal horizontal direction used by stairs, doors, trapdoors, and fence gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CardinalDir {
    North = 0,
    South = 1,
    West = 2,
    East = 3,
}

impl CardinalDir {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "south" => Self::South,
            "west" => Self::West,
            "east" => Self::East,
            _ => Self::North,
        }
    }

    #[must_use]
    pub const fn clockwise(self) -> Self {
        match self {
            Self::North => Self::East,
            Self::East => Self::South,
            Self::South => Self::West,
            Self::West => Self::North,
        }
    }

    #[must_use]
    pub const fn counter_clockwise(self) -> Self {
        match self {
            Self::North => Self::West,
            Self::West => Self::South,
            Self::South => Self::East,
            Self::East => Self::North,
        }
    }

    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }
}

/// 3D axis used by chains (`iron_chain`, `*copper_chain`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BlockAxis {
    X = 0,
    Y = 1,
    Z = 2,
}

impl BlockAxis {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "x" => Self::X,
            "z" => Self::Z,
            _ => Self::Y,
        }
    }
}

/// Slab vertical placement (`type` block state property).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SlabKind {
    Bottom = 0,
    Top = 1,
    Double = 2,
}

/// Stair corner shape (`shape` block state property).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StairShape {
    Straight = 0,
    InnerLeft = 1,
    InnerRight = 2,
    OuterLeft = 3,
    OuterRight = 4,
}

impl StairShape {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "inner_left" => Self::InnerLeft,
            "inner_right" => Self::InnerRight,
            "outer_left" => Self::OuterLeft,
            "outer_right" => Self::OuterRight,
            _ => Self::Straight,
        }
    }
}

/// Exact collision geometry descriptor for a single block state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockCollisionShape {
    /// Non-solid / passable block (air, flowers, grass, torches, water, lava, etc.).
    Empty,
    /// Full `[0, 0, 0]..[1, 1, 1]` cube (including `minecraft:barrier`).
    FullCube,
    /// Half or double slab (`bottom`, `top`, `double`).
    Slab(SlabKind),
    /// Oriented staircase (base half + facing/shape-oriented step).
    Stairs {
        facing: CardinalDir,
        top: bool,
        shape: StairShape,
    },
    /// Masonry wall (`*_wall`): 1.5-tall center post (8px) + directional arms (6px).
    Wall {
        up: bool,
        north: bool,
        south: bool,
        east: bool,
        west: bool,
    },
    /// Fence (`*_fence`): 1.5-tall center post (4px) + directional bars (4px).
    Fence {
        north: bool,
        south: bool,
        east: bool,
        west: bool,
    },
    /// Fence gate (`*_fence_gate`): 1.5-tall bar when closed, empty when open.
    FenceGate { facing: CardinalDir, open: bool },
    /// Door (`*_door`): 3/16-thick full-height slab oriented by facing, open, and hinge.
    Door {
        facing: CardinalDir,
        open: bool,
        hinge_right: bool,
    },
    /// Trapdoor (`*_trapdoor`): 3/16-thick slab on bottom, top, or side when open.
    Trapdoor {
        facing: CardinalDir,
        top: bool,
        open: bool,
    },
    /// Layered snow (`minecraft:snow`): `layers=1` passable, `layers=2..=8` height `(layers - 1) * 2 / 16`.
    Snow { layers: u8 },
    /// Full X/Z footprint column with height `height_sixteenths / 16.0` (e.g. mud `14`, campfire `7`).
    PartialColumn { height_sixteenths: u8 },
    /// Standing or hanging lantern (`lantern`, `soul_lantern`, `*copper_lantern`).
    Lantern { hanging: bool },
    /// Axis-aligned 3x3x16 chain rod (`iron_chain`, `*copper_chain`).
    Chain { axis: BlockAxis },
    /// Thin 2px-wide cross shape (glass panes, iron/copper bars).
    ThinCross {
        north: bool,
        south: bool,
        east: bool,
        west: bool,
    },
}

impl BlockCollisionShape {
    /// Returns true if this shape generates at least one solid AABB.
    #[inline]
    #[must_use]
    pub const fn is_solid(self) -> bool {
        match self {
            Self::Empty => false,
            Self::Snow { layers } => layers > 1,
            Self::FenceGate { open, .. } => !open,
            _ => true,
        }
    }

    /// Returns true if this shape can extend above `y + 1.0` (fences, walls, closed fence gates).
    #[inline]
    #[must_use]
    pub const fn is_tall_over_one_block(self) -> bool {
        matches!(
            self,
            Self::Wall { .. } | Self::Fence { .. } | Self::FenceGate { open: false, .. }
        )
    }
}

/// Compact precomputed block-state metadata stored in the O(1) state lookup table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockMeta {
    flags: u16,
    /// Light emission level (`0..=15`).
    pub light_emission: u8,
    /// Light attenuation / opacity (`0` = transparent sky pass-through, `1` = translucent, `15` = opaque).
    pub light_opacity: u8,
    /// Fluid level (`0..=15`, meaningful when water/lava/waterlogged).
    pub fluid_level: u8,
    /// Exact collision shape for this block state.
    pub shape: BlockCollisionShape,
}

const FLAG_AIR: u16 = 1 << 0;
const FLAG_WATER: u16 = 1 << 1;
const FLAG_LAVA: u16 = 1 << 2;
const FLAG_WATERLOGGED: u16 = 1 << 3;
const FLAG_LEAVES: u16 = 1 << 4;
const FLAG_BLOCKS_MOTION: u16 = 1 << 5;
const FLAG_OPAQUE_CUBE: u16 = 1 << 6;
const FLAG_MOTION_BLOCKING_NO_LEAVES: u16 = 1 << 7;

impl BlockMeta {
    pub const AIR: Self = Self {
        flags: FLAG_AIR,
        light_emission: 0,
        light_opacity: 0,
        fluid_level: 0,
        shape: BlockCollisionShape::Empty,
    };

    pub const SOLID_DEFAULT: Self = Self {
        flags: FLAG_BLOCKS_MOTION | FLAG_OPAQUE_CUBE | FLAG_MOTION_BLOCKING_NO_LEAVES,
        light_emission: 0,
        light_opacity: 15,
        fluid_level: 0,
        shape: BlockCollisionShape::FullCube,
    };

    #[inline]
    #[must_use]
    pub const fn is_air(self) -> bool {
        (self.flags & FLAG_AIR) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_water(self) -> bool {
        (self.flags & FLAG_WATER) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_lava(self) -> bool {
        (self.flags & FLAG_LAVA) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_waterlogged(self) -> bool {
        (self.flags & FLAG_WATERLOGGED) != 0
    }

    /// True if this block contains water (either a water block, waterlogged block, or aquatic plant).
    #[inline]
    #[must_use]
    pub const fn has_water(self) -> bool {
        (self.flags & (FLAG_WATER | FLAG_WATERLOGGED)) != 0
    }

    /// True if this block contains any fluid (water, waterlogged, or lava).
    #[inline]
    #[must_use]
    pub const fn has_fluid(self) -> bool {
        (self.flags & (FLAG_WATER | FLAG_LAVA | FLAG_WATERLOGGED)) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_leaves(self) -> bool {
        (self.flags & FLAG_LEAVES) != 0
    }

    #[inline]
    #[must_use]
    pub const fn blocks_motion(self) -> bool {
        (self.flags & FLAG_BLOCKS_MOTION) != 0
    }

    /// Exact 26.3 combined heightmap predicate on official block_meta rows.
    /// Use this instead of (motion || fluid) && !leaves.
    #[inline]
    #[must_use]
    pub const fn is_motion_blocking_no_leaves(self) -> bool {
        (self.flags & FLAG_MOTION_BLOCKING_NO_LEAVES) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_opaque_cube(self) -> bool {
        (self.flags & FLAG_OPAQUE_CUBE) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_solid(self) -> bool {
        self.shape.is_solid()
    }
}

/// Normalizes a block name by applying legacy 1.21 -> 26.3 aliases and ensuring `minecraft:` prefix.
#[must_use]
pub fn normalize_block_name(raw: &str) -> String {
    let stripped = raw.strip_prefix("minecraft:").unwrap_or(raw);
    let mapped = match stripped {
        // Renamed in 1.21.9+ / 26.3 Copper Update:
        "chain" => "iron_chain",
        // Renamed in 1.20.3+:
        "grass" => "short_grass",
        other => other,
    };
    if raw.contains(':') && !raw.starts_with("minecraft:") {
        raw.to_owned()
    } else {
        format!("minecraft:{mapped}")
    }
}

/// Resolves a block name and optional property pairs to its exact Minecraft 26.3 numeric state ID.
///
/// Accepts names with or without `"minecraft:"`, handles legacy aliases (`chain` -> `iron_chain`),
/// and falls back to the block's default state if properties are empty or unrecognized.
#[must_use]
pub fn resolve_block_state_id(block_name: &str, properties: &[(&str, &str)]) -> Option<u32> {
    let normalized = normalize_block_name(block_name);
    protocol_resolve_block_state(&normalized, properties)
        .or_else(|| protocol_resolve_block_state(&normalized, &[]))
        .and_then(|id| u32::try_from(id).ok())
}

/// Exact MC 26.3 block-state rotation/mirror operators, in vanilla order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum BlockRotation {
    None,
    Clockwise90,
    Clockwise180,
    Counterclockwise90,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum BlockMirror {
    None,
    LeftRight,
    FrontBack,
}

/// Complete block name and property map, not a lossy default-state alias.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExactBlockState {
    pub name: String,
    pub properties: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum BlockTransformError {
    #[error("invalid official block report: {0}")]
    Invalid(String),
    #[error("state {state_id} ({state:?}) has no exact transformed state for op {operation}")]
    Missing {
        state_id: u32,
        state: ExactBlockState,
        operation: usize,
    },
}

/// Retains exact state descriptions, reverse lookup and seven O(1) operator
/// results. The transforms are computed from property maps, not a baked
/// Java oracle: the independent Java registry witness is used only in tests.
#[derive(Debug)]
pub struct BlockStateTransforms {
    states: Vec<ExactBlockState>,
    ids: std::collections::BTreeMap<ExactBlockState, u32>,
    table: Vec<[u32; 7]>,
}
const OFFICIAL_STATE_COUNT: usize = 35_723;

impl BlockStateTransforms {
    /// Build from the authorized blocks.json report. Unknown/missing/duplicate
    /// IDs or incomplete property maps fail closed instead of defaulting air.
    pub fn from_report(bytes: &[u8]) -> Result<Self, BlockTransformError> {
        use serde::Deserialize;
        use std::collections::{BTreeMap, BTreeSet};
        #[derive(Deserialize)]
        struct Row {
            id: u32,
            #[serde(default)]
            properties: BTreeMap<String, String>,
            #[serde(default)]
            default: bool,
        }
        #[derive(Deserialize)]
        struct Block {
            #[serde(default)]
            properties: BTreeMap<String, Vec<String>>,
            states: Vec<Row>,
        }
        let report: BTreeMap<String, Block> = serde_json::from_slice(bytes)
            .map_err(|e| BlockTransformError::Invalid(e.to_string()))?;
        let mut slots = vec![None; OFFICIAL_STATE_COUNT];
        for (name, block) in report {
            if block.states.is_empty() || block.states.iter().filter(|r| r.default).count() != 1 {
                return Err(BlockTransformError::Invalid(format!(
                    "{name} missing default/state"
                )));
            }
            if !name.starts_with("minecraft:")
                || block
                    .properties
                    .values()
                    .any(|v| v.is_empty() || v.iter().collect::<BTreeSet<_>>().len() != v.len())
            {
                return Err(BlockTransformError::Invalid(format!(
                    "{name} invalid registry properties"
                )));
            }
            for row in block.states {
                if row.properties.len() != block.properties.len()
                    || row.properties.iter().any(|(key, value)| {
                        block
                            .properties
                            .get(key)
                            .is_none_or(|values| !values.contains(value))
                    })
                {
                    return Err(BlockTransformError::Invalid(format!(
                        "{name} state {} property mismatch",
                        row.id
                    )));
                }
                let target = slots
                    .get_mut(row.id as usize)
                    .ok_or_else(|| BlockTransformError::Invalid(format!("state ID {}", row.id)))?;
                if target.is_some() {
                    return Err(BlockTransformError::Invalid(format!(
                        "duplicate state {}",
                        row.id
                    )));
                }
                *target = Some(ExactBlockState {
                    name: name.clone(),
                    properties: row.properties,
                });
            }
        }
        let states = slots
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                s.ok_or_else(|| BlockTransformError::Invalid(format!("missing state {i}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::build(states)
    }

    /// The compile-time generated protocol state table comes from the same
    /// official blocks.json report. Require a contiguous full 26.3 registry.
    pub fn from_generated() -> Result<Self, BlockTransformError> {
        if proto_blocks::BLOCK_STATE_COUNT != OFFICIAL_STATE_COUNT {
            return Err(BlockTransformError::Invalid(format!(
                "generated state count {}",
                proto_blocks::BLOCK_STATE_COUNT
            )));
        }
        let states = (0..OFFICIAL_STATE_COUNT)
            .map(|i| {
                let (name, props) = proto_blocks::block_state_info(i as i32).ok_or_else(|| {
                    BlockTransformError::Invalid(format!("generated state {i} missing"))
                })?;
                Ok(ExactBlockState {
                    name: name.to_owned(),
                    properties: props
                        .iter()
                        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::build(states)
    }

    fn build(states: Vec<ExactBlockState>) -> Result<Self, BlockTransformError> {
        use std::collections::BTreeMap;
        if states.len() != OFFICIAL_STATE_COUNT {
            return Err(BlockTransformError::Invalid("state count".into()));
        }
        let mut ids = BTreeMap::new();
        for (id, state) in states.iter().enumerate() {
            if ids.insert(state.clone(), id as u32).is_some() {
                return Err(BlockTransformError::Invalid(format!(
                    "duplicate descriptor {state:?}"
                )));
            }
        }
        let mut table = Vec::with_capacity(states.len());
        for (id, state) in states.iter().enumerate() {
            let mut row = [0; 7];
            for (operation, dst) in row.iter_mut().enumerate() {
                let mapped = transform_properties(state, operation);
                *dst = *ids.get(&mapped).ok_or(BlockTransformError::Missing {
                    state_id: id as u32,
                    state: mapped,
                    operation,
                })?;
            }
            table.push(row);
        }
        Ok(Self { states, ids, table })
    }
    pub fn len(&self) -> usize {
        self.states.len()
    }
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }
    pub fn describe(&self, id: u32) -> Option<&ExactBlockState> {
        self.states.get(id as usize)
    }
    /// Exact key equality; no partial/default-state resolution.
    pub fn resolve_exact(&self, state: &ExactBlockState) -> Option<u32> {
        self.ids.get(state).copied()
    }
    pub fn rotate(&self, id: u32, rotation: BlockRotation) -> Option<u32> {
        self.table.get(id as usize).map(|v| v[rotation as usize])
    }
    pub fn mirror(&self, id: u32, mirror: BlockMirror) -> Option<u32> {
        self.table.get(id as usize).map(|v| v[4 + mirror as usize])
    }
}

fn transformed_direction(d: &str, op: usize) -> &str {
    const D: [&str; 4] = ["north", "east", "south", "west"];
    if let Some(i) = D.iter().position(|&v| v == d) {
        return match op {
            1..=3 => D[(i + op) % 4],
            5 => D[(2 + 4 - i) % 4], // LR reflects Z, north <-> south.
            6 => D[(4 - i) % 4],     // FB reflects X, east <-> west.
            _ => d,
        };
    }
    d // vertical directions are unchanged by horizontal operations.
}
fn left_right(s: &str) -> &str {
    match s {
        "left" => "right",
        "right" => "left",
        _ => s,
    }
}
fn transform_properties(state: &ExactBlockState, op: usize) -> ExactBlockState {
    let mut mapped = state.clone();
    if matches!(op, 0 | 4) {
        return mapped;
    }
    let name = state.name.as_str();
    // Vanilla FireBlock and ChorusPlantBlock do not rotate their transient
    // neighboring connectivity properties; both override semantics are
    // independently checked against the actual 26.3 BlockState oracle.
    if matches!(name, "minecraft:fire" | "minecraft:chorus_plant") {
        return mapped;
    }
    // Vanilla anvils rotate facing but retain it under either mirror.
    if matches!(op, 5 | 6)
        && matches!(
            name,
            "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil"
        )
    {
        return mapped;
    }
    let old = &state.properties;
    let new = &mut mapped.properties;
    for prop in ["facing", "vertical_direction"] {
        if let Some(value) = old.get(prop) {
            new.insert(prop.into(), transformed_direction(value, op).to_owned());
        }
    }
    if matches!(op, 1 | 3)
        && let Some(axis) = old.get("axis")
    {
        new.insert(
            "axis".into(),
            match axis.as_str() {
                "x" => "z",
                "z" => "x",
                v => v,
            }
            .to_owned(),
        );
    }
    if let Some(value) = old.get("rotation")
        && let Ok(x) = value.parse::<i32>()
    {
        let r = match op {
            1..=3 => (x + 4 * op as i32).rem_euclid(16),
            5 => (8 - x).rem_euclid(16),
            6 => (-x).rem_euclid(16),
            _ => x,
        };
        new.insert("rotation".into(), r.to_string());
    }
    // Fence/pane/vine booleans, wall low/tall/none, wire side/up/none:
    // carry the unchanged property value to the transformed direction key.
    for d in ["north", "east", "south", "west"] {
        if let Some(value) = old.get(d) {
            new.insert(transformed_direction(d, op).to_owned(), value.clone());
        }
    }
    if let Some(value) = old.get("orientation") {
        new.insert(
            "orientation".into(),
            value
                .split('_')
                .map(|d| transformed_direction(d, op))
                .collect::<Vec<_>>()
                .join("_"),
        );
    }
    if matches!(op, 5 | 6)
        && let Some(value) = old.get("hinge")
    {
        new.insert("hinge".into(), left_right(value).to_owned());
        // ChestBlock's type (single/left/right) is preserved on mirror.
    }
    if let Some(shape) = old.get("shape") {
        const RAILS: [&str; 6] = [
            "north_south",
            "east_west",
            "south_east",
            "south_west",
            "north_west",
            "north_east",
        ];
        let replacement = if let Some(d) = shape.strip_prefix("ascending_") {
            format!("ascending_{}", transformed_direction(d, op))
        } else if RAILS.contains(&shape.as_str()) {
            let pair: std::collections::BTreeSet<_> = shape
                .split('_')
                .map(|d| transformed_direction(d, op))
                .collect();
            RAILS
                .iter()
                .find(|s| s.split('_').collect::<std::collections::BTreeSet<_>>() == pair)
                .map_or_else(|| shape.clone(), |s| (*s).to_owned())
        } else if let Some((kind, side)) = shape.rsplit_once('_') {
            let facing = old.get("facing").map(String::as_str);
            // StairBlock.mirror in actual 26.3 Java special-cases axis Z
            // (LeftRight swaps both inner and outer), axis X (FrontBack
            // swaps outer only), otherwise leaves the shape unchanged.
            let swap = matches!(kind, "inner" | "outer")
                && (op == 5 && matches!(facing, Some("north" | "south"))
                    || op == 6 && matches!(facing, Some("east" | "west")) && kind == "outer");
            if swap {
                format!("{kind}_{}", left_right(side))
            } else {
                shape.clone()
            }
        } else {
            shape.clone()
        };
        new.insert("shape".into(), replacement);
    }
    mapped
}

/// Convenience for callers using the compiled official registry. Failure to
/// build or unknown raw ID returns None rather than identity.
static GENERATED_TRANSFORMS: OnceLock<Result<BlockStateTransforms, BlockTransformError>> =
    OnceLock::new();
pub fn rotate_block_state(id: u32, rotation: BlockRotation) -> Option<u32> {
    GENERATED_TRANSFORMS
        .get_or_init(BlockStateTransforms::from_generated)
        .as_ref()
        .ok()?
        .rotate(id, rotation)
}
pub fn mirror_block_state(id: u32, mirror: BlockMirror) -> Option<u32> {
    GENERATED_TRANSFORMS
        .get_or_init(BlockStateTransforms::from_generated)
        .as_ref()
        .ok()?
        .mirror(id, mirror)
}

/// Looks up precomputed [`BlockMeta`] for a Minecraft 26.3 numeric block state ID in O(1) time.
#[inline]
#[must_use]
pub fn block_meta(state_id: u32) -> &'static BlockMeta {
    // Compatibility for existing callers. New code that accepts untrusted
    // IDs must use try_block_meta or the strict official physics accessors.
    try_block_meta(state_id).unwrap_or(&BlockMeta::SOLID_DEFAULT)
}

#[inline]
#[must_use]
pub fn try_block_meta(state_id: u32) -> Option<&'static BlockMeta> {
    if state_id == 0 {
        return Some(&BlockMeta::AIR);
    }
    if state_id as usize >= PHYSICS_STATE_COUNT {
        return None;
    }
    BLOCK_META_TABLE
        .get_or_init(build_block_meta_table)
        .get(state_id as usize)
}

static BLOCK_META_TABLE: OnceLock<Vec<BlockMeta>> = OnceLock::new();

fn build_block_meta_table() -> Vec<BlockMeta> {
    assert_eq!(
        proto_blocks::BLOCK_STATE_COUNT,
        PHYSICS_STATE_COUNT,
        "official block/physics registry mismatch"
    );
    (0..PHYSICS_STATE_COUNT)
        .map(|state_id| {
            let (name, props) =
                protocol_block_state_info(state_id as i32).expect("missing official block state");
            let mut meta = classify_block_state_shape(name, props);
            let official =
                official_block_props_26_3(state_id).expect("missing official block lighting");
            let physics = official_block_physics_26_3(state_id as u32)
                .expect("missing official block physics");
            apply_official_26_3(&mut meta, official, physics);
            meta
        })
        .collect()
}

fn apply_official_26_3(
    meta: &mut BlockMeta,
    official: OfficialBlockProps263,
    physics: OfficialBlockPhysics263,
) {
    meta.light_opacity = official.light_opacity();
    meta.light_emission = official.light_emission();
    // The actual state-specific heightmap tags and nonempty fluid facts
    // replace the heuristic shape/name flags. Collision remains independent.
    meta.flags &= !(FLAG_AIR
        | FLAG_WATER
        | FLAG_LAVA
        | FLAG_WATERLOGGED
        | FLAG_LEAVES
        | FLAG_BLOCKS_MOTION
        | FLAG_MOTION_BLOCKING_NO_LEAVES);
    for (flag, enabled) in [
        (FLAG_AIR, physics.is_air()),
        (FLAG_WATER, physics.has_water() && !physics.is_waterlogged()),
        (FLAG_LAVA, physics.has_lava()),
        (FLAG_WATERLOGGED, physics.is_waterlogged()),
        (FLAG_LEAVES, physics.is_leaves()),
        (FLAG_BLOCKS_MOTION, physics.blocks_motion()),
        (
            FLAG_MOTION_BLOCKING_NO_LEAVES,
            physics.is_motion_blocking_no_leaves(),
        ),
    ] {
        if enabled {
            meta.flags |= flag;
        }
    }
    if official.is_solid_render() && official.can_occlude() {
        meta.flags |= FLAG_OPAQUE_CUBE;
    } else {
        meta.flags &= !FLAG_OPAQUE_CUBE;
    }
    if !official.has_collision() && matches!(meta.shape, BlockCollisionShape::FullCube) {
        meta.shape = BlockCollisionShape::Empty;
    }
}

// ---------------------------------------------------------------------------
// Direct wiring into `arrow_protocol::generated::blocks` (26.3 official reports)
// ---------------------------------------------------------------------------

fn protocol_resolve_block_state(block_name: &str, properties: &[(&str, &str)]) -> Option<i32> {
    proto_blocks::resolve_block_state(block_name, properties)
}

fn protocol_block_state_info(
    state_id: i32,
) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
    proto_blocks::block_state_info(state_id)
}

// ---------------------------------------------------------------------------
// Pure 26.3 Block State Classifier
// ---------------------------------------------------------------------------

#[inline]
fn prop<'a>(properties: &'a [(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    properties
        .iter()
        .find_map(|&(k, v)| (k == key).then_some(v))
}

#[inline]
fn prop_bool(properties: &[(&str, &str)], key: &str, default: bool) -> bool {
    match prop(properties, key) {
        Some("true") => true,
        Some("false") => false,
        _ => default,
    }
}

#[inline]
fn prop_u8(properties: &[(&str, &str)], key: &str, default: u8) -> u8 {
    prop(properties, key)
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(default)
}

/// Classifies a Minecraft 26.3 block name + state property list into exact collision,
/// heightmap, fluid, and official 26.3 lighting/occlusion metadata.
#[must_use]
pub fn classify_block_state(block_name: &str, properties: &[(&str, &str)]) -> BlockMeta {
    let mut meta = classify_block_state_shape(block_name, properties);
    if let Some(state_id) = resolve_block_state_id(block_name, properties)
        && let Some(official) = official_block_props_26_3(state_id as usize)
        && let Some(physics) = official_block_physics_26_3(state_id)
    {
        apply_official_26_3(&mut meta, official, physics);
    }
    meta
}

fn classify_block_state_shape(block_name: &str, properties: &[(&str, &str)]) -> BlockMeta {
    let name = block_name.strip_prefix("minecraft:").unwrap_or(block_name);

    // 1. Air variants
    if matches!(name, "air" | "cave_air" | "void_air") {
        return BlockMeta::AIR;
    }

    let mut flags = 0u16;
    let waterlogged = prop_bool(properties, "waterlogged", false);
    if waterlogged {
        flags |= FLAG_WATERLOGGED;
    }

    let mut fluid_level = 0u8;

    // 2. Water & aquatic submerged plants
    if name == "water" {
        flags |= FLAG_WATER;
        fluid_level = prop_u8(properties, "level", 0).min(15);
        return BlockMeta {
            flags,
            light_emission: 0,
            light_opacity: 1,
            fluid_level,
            shape: BlockCollisionShape::Empty,
        };
    }
    if matches!(
        name,
        "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant" | "bubble_column"
    ) {
        flags |= FLAG_WATER;
        return BlockMeta {
            flags,
            light_emission: 0,
            light_opacity: 1,
            fluid_level: 0,
            shape: BlockCollisionShape::Empty,
        };
    }

    // 3. Lava
    if name == "lava" {
        flags |= FLAG_LAVA;
        fluid_level = prop_u8(properties, "level", 0).min(15);
        return BlockMeta {
            flags,
            light_emission: 15,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Empty,
        };
    }

    // 4. Light emission table (Minecraft 26.3)
    let light_emission = compute_light_emission(name, properties);

    // 5. Leaves
    let is_leaves = name.ends_with("_leaves");
    if is_leaves {
        flags |= FLAG_LEAVES | FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 1,
            fluid_level,
            shape: BlockCollisionShape::FullCube,
        };
    }

    // 6. Barrier (invisible but full solid 1x1x1 cube, transparent to light!)
    if name == "barrier" {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission: 0,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::FullCube,
        };
    }

    // Carpets (0..1/16 solid, transparent to light — verified against 26.3 CarpetBlock)
    if name == "moss_carpet" || name == "pale_moss_carpet" || name.ends_with("_carpet") {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 1,
            },
        };
    }

    // 7. Passable blocks (no collision, transparent to light unless noted)
    if is_passable_block(name) {
        let opacity = if matches!(name, "cobweb" | "powder_snow") {
            1
        } else {
            0
        };
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: opacity,
            fluid_level,
            shape: BlockCollisionShape::Empty,
        };
    }

    // 8. Specialized Stage 2 partial / shaped solid blocks
    if name == "snow" {
        let layers = prop_u8(properties, "layers", 1).clamp(1, 8);
        let solid = layers > 1;
        if solid {
            flags |= FLAG_BLOCKS_MOTION;
        }
        let opaque = layers == 8;
        if opaque {
            flags |= FLAG_OPAQUE_CUBE;
        }
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: if opaque { 15 } else { 0 },
            fluid_level,
            shape: BlockCollisionShape::Snow { layers },
        };
    }

    if name == "mud" || name == "soul_sand" {
        flags |= FLAG_BLOCKS_MOTION | FLAG_OPAQUE_CUBE;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 15,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 14,
            },
        };
    }

    if matches!(name, "campfire" | "soul_campfire") {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 7,
            },
        };
    }

    if matches!(name, "dirt_path" | "farmland") {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 15,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 15,
            },
        };
    }

    if name == "enchanting_table" {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 12,
            },
        };
    }

    if name == "end_portal_frame" {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 13,
            },
        };
    }

    if name == "daylight_detector" || name == "flower_pot" || name.starts_with("potted_") {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 6,
            },
        };
    }

    if name == "stonecutter" || name.ends_with("_bed") {
        flags |= FLAG_BLOCKS_MOTION;
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::PartialColumn {
                height_sixteenths: 9,
            },
        };
    }

    // Lanterns (floor vs hanging) — exclude jack_o_lantern and sea_lantern which are full cubes!
    if is_lantern_shape(name) {
        flags |= FLAG_BLOCKS_MOTION;
        let hanging = prop_bool(properties, "hanging", false);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Lantern { hanging },
        };
    }

    // Chains (iron_chain, *copper_chain, legacy chain) — exclude chain_command_block!
    if is_chain_shape(name) {
        flags |= FLAG_BLOCKS_MOTION;
        let axis = prop(properties, "axis").map_or(BlockAxis::Y, BlockAxis::parse);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Chain { axis },
        };
    }

    // Slabs
    if name.ends_with("_slab") {
        flags |= FLAG_BLOCKS_MOTION;
        let kind = match prop(properties, "type") {
            Some("top") => SlabKind::Top,
            Some("double") => SlabKind::Double,
            _ => SlabKind::Bottom,
        };
        let opaque = kind == SlabKind::Double;
        if opaque {
            flags |= FLAG_OPAQUE_CUBE;
        }
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: if opaque { 15 } else { 1 },
            fluid_level,
            shape: BlockCollisionShape::Slab(kind),
        };
    }

    // Stairs
    if name.ends_with("_stairs") {
        flags |= FLAG_BLOCKS_MOTION;
        let facing = prop(properties, "facing").map_or(CardinalDir::North, CardinalDir::parse);
        let top = prop(properties, "half") == Some("top");
        let shape = prop(properties, "shape").map_or(StairShape::Straight, StairShape::parse);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 1,
            fluid_level,
            shape: BlockCollisionShape::Stairs { facing, top, shape },
        };
    }

    // Masonry walls (excluding wall signs, wall torches, wall banners, wall fans, wall skulls/heads)
    if is_masonry_wall(name) {
        flags |= FLAG_BLOCKS_MOTION;
        let up = prop_bool(properties, "up", true);
        let north = prop(properties, "north").is_some_and(|v| v != "none");
        let south = prop(properties, "south").is_some_and(|v| v != "none");
        let east = prop(properties, "east").is_some_and(|v| v != "none");
        let west = prop(properties, "west").is_some_and(|v| v != "none");
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Wall {
                up,
                north,
                south,
                east,
                west,
            },
        };
    }

    // Fence gates
    if name.ends_with("_fence_gate") {
        let facing = prop(properties, "facing").map_or(CardinalDir::North, CardinalDir::parse);
        let open = prop_bool(properties, "open", false);
        if !open {
            flags |= FLAG_BLOCKS_MOTION;
        }
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::FenceGate { facing, open },
        };
    }

    // Fences
    if name.ends_with("_fence") {
        flags |= FLAG_BLOCKS_MOTION;
        let north = prop_bool(properties, "north", false);
        let south = prop_bool(properties, "south", false);
        let east = prop_bool(properties, "east", false);
        let west = prop_bool(properties, "west", false);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Fence {
                north,
                south,
                east,
                west,
            },
        };
    }

    // Trapdoors
    if name.ends_with("_trapdoor") {
        flags |= FLAG_BLOCKS_MOTION;
        let facing = prop(properties, "facing").map_or(CardinalDir::North, CardinalDir::parse);
        let top = prop(properties, "half") == Some("top");
        let open = prop_bool(properties, "open", false);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Trapdoor { facing, top, open },
        };
    }

    // Doors
    if name.ends_with("_door") {
        flags |= FLAG_BLOCKS_MOTION;
        let facing = prop(properties, "facing").map_or(CardinalDir::North, CardinalDir::parse);
        let open = prop_bool(properties, "open", false);
        let hinge_right = prop(properties, "hinge") == Some("right");
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::Door {
                facing,
                open,
                hinge_right,
            },
        };
    }

    // Glass panes & iron/copper bars
    if name.ends_with("_pane")
        || name == "iron_bars"
        || name.ends_with("_copper_bars")
        || name == "copper_bars"
    {
        flags |= FLAG_BLOCKS_MOTION;
        let north = prop_bool(properties, "north", false);
        let south = prop_bool(properties, "south", false);
        let east = prop_bool(properties, "east", false);
        let west = prop_bool(properties, "west", false);
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: 0,
            fluid_level,
            shape: BlockCollisionShape::ThinCross {
                north,
                south,
                east,
                west,
            },
        };
    }

    // Transparent full cubes (glass, ice, spawner, etc.)
    if is_transparent_full_cube(name) {
        flags |= FLAG_BLOCKS_MOTION;
        let opacity = if matches!(name, "ice" | "frosted_ice" | "tinted_glass") {
            if name == "tinted_glass" { 15 } else { 1 }
        } else {
            0
        };
        return BlockMeta {
            flags,
            light_emission,
            light_opacity: opacity,
            fluid_level,
            shape: BlockCollisionShape::FullCube,
        };
    }

    // Default: standard full opaque solid cube
    flags |= FLAG_BLOCKS_MOTION | FLAG_OPAQUE_CUBE;
    BlockMeta {
        flags,
        light_emission,
        light_opacity: 15,
        fluid_level,
        shape: BlockCollisionShape::FullCube,
    }
}

fn is_lantern_shape(name: &str) -> bool {
    name == "lantern"
        || name == "soul_lantern"
        || (name.ends_with("_lantern") && name != "jack_o_lantern" && name != "sea_lantern")
}

fn is_chain_shape(name: &str) -> bool {
    name == "chain" || name == "iron_chain" || name.ends_with("_chain")
}

fn is_masonry_wall(name: &str) -> bool {
    name.ends_with("_wall")
        && !name.ends_with("_wall_sign")
        && !name.ends_with("_wall_hanging_sign")
        && !name.ends_with("_wall_torch")
        && !name.ends_with("_wall_banner")
        && !name.ends_with("_wall_fan")
        && !name.ends_with("_wall_head")
        && !name.ends_with("_wall_skull")
}

fn is_transparent_full_cube(name: &str) -> bool {
    name == "glass"
        || name.ends_with("_stained_glass")
        || name == "tinted_glass"
        || name == "ice"
        || name == "frosted_ice"
        || name == "slime_block"
        || name == "honey_block"
        || name == "spawner"
        || name == "trial_spawner"
        || name == "vault"
        || name == "beacon"
        || name == "glowstone"
        || name == "sea_lantern"
        || name == "mangrove_roots"
        || name == "copper_grate"
        || name.ends_with("_copper_grate")
}

fn is_passable_block(name: &str) -> bool {
    if matches!(
        name,
        "air"
            | "cave_air"
            | "void_air"
            | "light"
            | "structure_void"
            | "short_grass"
            | "tall_grass"
            | "short_dry_grass"
            | "tall_dry_grass"
            | "fern"
            | "large_fern"
            | "bush"
            | "dead_bush"
            | "firefly_bush"
            | "sweet_berry_bush"
            | "pink_petals"
            | "leaf_litter"
            | "wildflowers"
            | "dandelion"
            | "poppy"
            | "blue_orchid"
            | "allium"
            | "azure_bluet"
            | "oxeye_daisy"
            | "cornflower"
            | "lily_of_the_valley"
            | "wither_rose"
            | "torchflower"
            | "closed_eyeblossom"
            | "open_eyeblossom"
            | "sunflower"
            | "lilac"
            | "rose_bush"
            | "peony"
            | "pitcher_plant"
            | "cactus_flower"
            | "spore_blossom"
            | "fire"
            | "soul_fire"
            | "torch"
            | "wall_torch"
            | "soul_torch"
            | "soul_wall_torch"
            | "redstone_torch"
            | "redstone_wall_torch"
            | "copper_torch"
            | "copper_wall_torch"
            | "vine"
            | "cave_vines"
            | "cave_vines_plant"
            | "twisting_vines"
            | "twisting_vines_plant"
            | "weeping_vines"
            | "weeping_vines_plant"
            | "glow_lichen"
            | "sculk_vein"
            | "resin_clump"
            | "cobweb"
            | "powder_snow"
            | "lever"
            | "tripwire"
            | "tripwire_hook"
            | "redstone_wire"
            | "sugar_cane"
            | "bamboo_sapling"
            | "nether_sprouts"
            | "crimson_roots"
            | "warped_roots"
            | "hanging_roots"
            | "pale_hanging_moss"
            | "crimson_fungus"
            | "warped_fungus"
            | "brown_mushroom"
            | "red_mushroom"
            | "small_dripleaf"
            | "big_dripleaf_stem"
            | "frogspawn"
            | "nether_portal"
            | "end_portal"
            | "end_gateway"
            | "wheat"
            | "carrots"
            | "potatoes"
            | "beetroots"
            | "nether_wart"
            | "torchflower_crop"
            | "pitcher_crop"
            | "ladder"
            | "scaffolding"
            | "string"
            | "rail"
            | "powered_rail"
            | "detector_rail"
            | "activator_rail"
    ) {
        return true;
    }

    name.ends_with("_tulip")
        || name.ends_with("_button")
        || name.ends_with("_sign")
        || name.ends_with("_hanging_sign")
        || name.ends_with("_banner")
        || name.ends_with("_pressure_plate")
        || name.ends_with("_sapling")
        || name.ends_with("_stem")
        || name.ends_with("_coral")
        || name.ends_with("_coral_fan")
        || name.ends_with("_coral_wall_fan")
        || name.ends_with("_torch")
        || name.ends_with("_wall_torch")
}

fn compute_light_emission(name: &str, properties: &[(&str, &str)]) -> u8 {
    match name {
        // Dynamic level block
        "light" => prop_u8(properties, "level", 15).min(15),

        // 15-level full light sources
        "lantern"
        | "copper_lantern"
        | "exposed_copper_lantern"
        | "weathered_copper_lantern"
        | "oxidized_copper_lantern"
        | "waxed_copper_lantern"
        | "waxed_exposed_copper_lantern"
        | "waxed_weathered_copper_lantern"
        | "waxed_oxidized_copper_lantern"
        | "lava"
        | "lava_cauldron"
        | "glowstone"
        | "sea_lantern"
        | "shroomlight"
        | "ochre_froglight"
        | "pearlescent_froglight"
        | "verdant_froglight"
        | "fire"
        | "jack_o_lantern"
        | "beacon"
        | "conduit"
        | "end_gateway"
        | "end_portal" => 15,

        "campfire" => {
            if prop_bool(properties, "lit", true) {
                15
            } else {
                0
            }
        }
        "soul_campfire" => {
            if prop_bool(properties, "lit", true) {
                10
            } else {
                0
            }
        }
        "redstone_lamp" => {
            if prop_bool(properties, "lit", false) {
                15
            } else {
                0
            }
        }

        // Copper bulbs (15 / 12 / 8 / 4 when lit)
        "copper_bulb" | "waxed_copper_bulb" => {
            if prop_bool(properties, "lit", false) {
                15
            } else {
                0
            }
        }
        "exposed_copper_bulb" | "waxed_exposed_copper_bulb" => {
            if prop_bool(properties, "lit", false) {
                12
            } else {
                0
            }
        }
        "weathered_copper_bulb" | "waxed_weathered_copper_bulb" => {
            if prop_bool(properties, "lit", false) {
                8
            } else {
                0
            }
        }
        "oxidized_copper_bulb" | "waxed_oxidized_copper_bulb" => {
            if prop_bool(properties, "lit", false) {
                4
            } else {
                0
            }
        }

        // 14-level light sources
        "torch" | "wall_torch" | "copper_torch" | "copper_wall_torch" | "end_rod" => 14,
        "cave_vines" | "cave_vines_plant" => {
            if prop_bool(properties, "berries", false) {
                14
            } else {
                0
            }
        }

        // 13-level furnaces
        "furnace" | "blast_furnace" | "smoker" => {
            if prop_bool(properties, "lit", false) {
                13
            } else {
                0
            }
        }

        // 11-level
        "nether_portal" => 11,

        // 10-level soul & crying obsidian
        "soul_lantern" | "soul_torch" | "soul_wall_torch" | "soul_fire" | "crying_obsidian" => 10,

        // 9-level lit redstone ore
        "redstone_ore" | "deepslate_redstone_ore" => {
            if prop_bool(properties, "lit", false) {
                9
            } else {
                0
            }
        }

        // 7-level
        "redstone_torch" | "redstone_wall_torch" => {
            if prop_bool(properties, "lit", true) {
                7
            } else {
                0
            }
        }
        "enchanting_table" | "ender_chest" | "glow_lichen" => 7,

        // 6-level
        "sculk_catalyst" => 6,
        "sea_pickle" => {
            if prop_bool(properties, "waterlogged", true) {
                let count = prop_u8(properties, "pickles", 1).clamp(1, 4);
                3 + 3 * count
            } else {
                0
            }
        }

        // Amethyst & respawns
        "respawn_anchor" => match prop_u8(properties, "charges", 0) {
            1 => 3,
            2 => 7,
            3 => 11,
            4 => 15,
            _ => 0,
        },
        "amethyst_cluster" => 5,
        "large_amethyst_bud" => 4,
        "magma_block" => 3,
        "medium_amethyst_bud" => 2,
        "firefly_bush" => 2,
        "small_amethyst_bud"
        | "brown_mushroom"
        | "brewing_stand"
        | "dragon_egg"
        | "end_portal_frame"
        | "sculk_sensor"
        | "calibrated_sculk_sensor" => 1,

        other if other == "candle" || other.ends_with("_candle") => {
            if prop_bool(properties, "lit", false) {
                let count = prop_u8(properties, "candles", 1).clamp(1, 4);
                3 * count
            } else {
                0
            }
        }
        other if other == "candle_cake" || other.ends_with("_candle_cake") => {
            if prop_bool(properties, "lit", false) {
                3
            } else {
                0
            }
        }
        other if other.ends_with("_froglight") => 15,
        _ => 0,
    }
}

#[cfg(test)]
mod transform_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn state_id(transforms: &BlockStateTransforms, name: &str, props: &[(&str, &str)]) -> u32 {
        let desc = ExactBlockState {
            name: name.to_owned(),
            properties: props
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect::<BTreeMap<_, _>>(),
        };
        transforms
            .resolve_exact(&desc)
            .unwrap_or_else(|| panic!("missing state {desc:?}"))
    }

    #[test]
    fn block_state_transforms_mc263_exceptions_negative_and_250061_oracle_diff() {
        let transforms =
            BlockStateTransforms::from_generated().expect("compiled 26.3 block states");
        assert_eq!(transforms.len(), 35_723);

        // 1. Out-of-range IDs & corrupt reports fail closed (None / Err, never identity).
        assert_eq!(transforms.rotate(35_723, BlockRotation::Clockwise90), None);
        assert_eq!(
            transforms.rotate(u32::MAX, BlockRotation::Clockwise180),
            None
        );
        assert_eq!(transforms.mirror(35_723, BlockMirror::LeftRight), None);
        assert!(BlockStateTransforms::from_report(b"{}").is_err());

        // 2. Oak stairs: rotation + StairBlock.mirror LeftRight (Z-axis swaps inner/outer) & FrontBack (X-axis swaps outer only).
        let stair_n_inner_l = state_id(
            &transforms,
            "minecraft:oak_stairs",
            &[
                ("facing", "north"),
                ("half", "top"),
                ("shape", "inner_left"),
                ("waterlogged", "false"),
            ],
        );
        let stair_e_inner_l = state_id(
            &transforms,
            "minecraft:oak_stairs",
            &[
                ("facing", "east"),
                ("half", "top"),
                ("shape", "inner_left"),
                ("waterlogged", "false"),
            ],
        );
        let stair_s_inner_r = state_id(
            &transforms,
            "minecraft:oak_stairs",
            &[
                ("facing", "south"),
                ("half", "top"),
                ("shape", "inner_right"),
                ("waterlogged", "false"),
            ],
        );
        assert_ne!(stair_n_inner_l, stair_e_inner_l);
        assert_eq!(
            transforms.rotate(stair_n_inner_l, BlockRotation::Clockwise90),
            Some(stair_e_inner_l)
        );
        assert_eq!(
            transforms.mirror(stair_n_inner_l, BlockMirror::LeftRight),
            Some(stair_s_inner_r)
        );
        assert_eq!(
            transforms.mirror(stair_n_inner_l, BlockMirror::FrontBack),
            Some(stair_n_inner_l)
        );
        let stair_e_outer_l = state_id(
            &transforms,
            "minecraft:oak_stairs",
            &[
                ("facing", "east"),
                ("half", "bottom"),
                ("shape", "outer_left"),
                ("waterlogged", "false"),
            ],
        );
        let stair_w_outer_r = state_id(
            &transforms,
            "minecraft:oak_stairs",
            &[
                ("facing", "west"),
                ("half", "bottom"),
                ("shape", "outer_right"),
                ("waterlogged", "false"),
            ],
        );
        assert_eq!(
            transforms.mirror(stair_e_outer_l, BlockMirror::FrontBack),
            Some(stair_w_outer_r)
        );

        // 3. ChestBlock.mirror preserves `type` (left/right) while flipping facing.
        let chest_n_left = state_id(
            &transforms,
            "minecraft:chest",
            &[
                ("facing", "north"),
                ("type", "left"),
                ("waterlogged", "false"),
            ],
        );
        let chest_s_left = state_id(
            &transforms,
            "minecraft:chest",
            &[
                ("facing", "south"),
                ("type", "left"),
                ("waterlogged", "false"),
            ],
        );
        assert_eq!(
            transforms.mirror(chest_n_left, BlockMirror::LeftRight),
            Some(chest_s_left)
        );

        // 4. AnvilBlock rotation vs mirror exception (AnvilBlock rotates facing, does NOT mirror).
        let anvil_n = state_id(&transforms, "minecraft:anvil", &[("facing", "north")]);
        let anvil_e = state_id(&transforms, "minecraft:anvil", &[("facing", "east")]);
        assert_eq!(
            transforms.rotate(anvil_n, BlockRotation::Clockwise90),
            Some(anvil_e)
        );
        assert_eq!(
            transforms.mirror(anvil_n, BlockMirror::LeftRight),
            Some(anvil_n)
        );

        // 5. Door facing + hinge swap on mirror; sign 0..15 rotation; ascending rail rotation; fire/chorus cardinal masks.
        let door_n_l = state_id(
            &transforms,
            "minecraft:oak_door",
            &[
                ("facing", "north"),
                ("half", "lower"),
                ("hinge", "left"),
                ("open", "false"),
                ("powered", "false"),
            ],
        );
        let door_s_r = state_id(
            &transforms,
            "minecraft:oak_door",
            &[
                ("facing", "south"),
                ("half", "lower"),
                ("hinge", "right"),
                ("open", "false"),
                ("powered", "false"),
            ],
        );
        assert_eq!(
            transforms.mirror(door_n_l, BlockMirror::LeftRight),
            Some(door_s_r)
        );

        let sign_0 = state_id(
            &transforms,
            "minecraft:oak_sign",
            &[("rotation", "0"), ("waterlogged", "false")],
        );
        let sign_4 = state_id(
            &transforms,
            "minecraft:oak_sign",
            &[("rotation", "4"), ("waterlogged", "false")],
        );
        assert_eq!(
            transforms.rotate(sign_0, BlockRotation::Clockwise90),
            Some(sign_4)
        );

        let rail_asc_n = state_id(
            &transforms,
            "minecraft:rail",
            &[("shape", "ascending_north"), ("waterlogged", "false")],
        );
        let rail_asc_e = state_id(
            &transforms,
            "minecraft:rail",
            &[("shape", "ascending_east"), ("waterlogged", "false")],
        );
        assert_eq!(
            transforms.rotate(rail_asc_n, BlockRotation::Clockwise90),
            Some(rail_asc_e)
        );

        // 6. Full 35,723 x 7 = 250,061-entry Java registry witness diff (when local witness TSV is present).
        let oracle_tsv = Path::new(r"E:\projects\PDP-scratch-slot4-wg1-oracle\rotation-oracle.tsv");
        if oracle_tsv.is_file() {
            let text = std::fs::read_to_string(oracle_tsv).expect("read rotation-oracle.tsv");
            let mut rows = 0usize;
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let cols: Vec<&str> = line.split('\t').collect();
                assert!(cols.len() >= 8, "malformed oracle row: {line}");
                let id: u32 = cols[0].parse().unwrap();
                let exp: Vec<u32> = cols[1..8].iter().map(|s| s.parse().unwrap()).collect();
                let got = [
                    transforms.rotate(id, BlockRotation::None).unwrap(),
                    transforms.rotate(id, BlockRotation::Clockwise90).unwrap(),
                    transforms.rotate(id, BlockRotation::Clockwise180).unwrap(),
                    transforms
                        .rotate(id, BlockRotation::Counterclockwise90)
                        .unwrap(),
                    transforms.mirror(id, BlockMirror::None).unwrap(),
                    transforms.mirror(id, BlockMirror::LeftRight).unwrap(),
                    transforms.mirror(id, BlockMirror::FrontBack).unwrap(),
                ];
                assert_eq!(
                    got.as_slice(),
                    exp.as_slice(),
                    "mismatch at state {id} ({})",
                    cols[8]
                );
                rows += 1;
            }
            assert_eq!(
                rows, 35_723,
                "must verify all 35,723 MC 26.3 block states x 7 = 250,061 transitions"
            );
        }
    }
}

#[cfg(test)]
mod physics_tests {
    use super::*;

    fn state(name: &str, props: &[(&str, &str)]) -> u32 {
        resolve_block_state_id(name, props)
            .unwrap_or_else(|| panic!("expected valid 26.3 state for {name} {props:?}"))
    }

    #[test]
    fn official_physics_26_3_waterlogged_vs_dry_leaves_and_global_counts() {
        let dry_leaves = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        );
        let wet_leaves = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "true"),
            ],
        );

        let dry = official_block_physics_26_3(dry_leaves).expect("dry oak_leaves physics");
        assert!(dry.is_leaves());
        assert!(!dry.is_waterlogged());
        assert!(!dry.has_fluid());
        assert!(dry.blocks_motion());
        assert!(!dry.blocks_motion_no_leaves());
        assert!(dry.is_motion_blocking());
        assert!(!dry.is_motion_blocking_no_leaves());
        assert_eq!(is_motion_blocking_no_leaves(dry_leaves), Some(false));
        assert!(!block_meta(dry_leaves).is_motion_blocking_no_leaves());
        assert_eq!(hardness(dry_leaves), Some(0.2));
        assert_eq!(explosion_resistance(dry_leaves), Some(0.2));
        assert_eq!(requires_correct_tool(dry_leaves), Some(false));

        let wet = official_block_physics_26_3(wet_leaves).expect("waterlogged oak_leaves physics");
        assert!(wet.is_leaves());
        assert!(wet.is_waterlogged());
        assert!(wet.has_fluid());
        assert!(wet.has_water());
        assert!(!wet.is_liquid());
        assert!(wet.blocks_motion());
        assert!(!wet.blocks_motion_no_leaves());
        assert!(wet.is_motion_blocking());
        assert!(wet.is_motion_blocking_no_leaves());
        assert_eq!(is_motion_blocking_no_leaves(wet_leaves), Some(true));
        assert!(block_meta(wet_leaves).is_motion_blocking_no_leaves());

        // Verify exact MC 26.3 global state counts across all 35,723 states.
        let mut waterlogged_leaves = 0usize;
        let mut dry_leaves_count = 0usize;
        let mut liquid_vs_fluid_diff = 0usize;
        let mut uncached_support = 0usize;
        for id in 0..PHYSICS_STATE_COUNT as u32 {
            let p = official_block_physics_26_3(id).expect("valid state in 0..35723");
            if p.is_leaves() {
                if p.is_waterlogged() {
                    waterlogged_leaves += 1;
                    assert!(p.is_motion_blocking_no_leaves());
                    assert!(block_meta(id).is_motion_blocking_no_leaves());
                } else {
                    dry_leaves_count += 1;
                    assert!(!p.is_motion_blocking_no_leaves());
                    assert!(!block_meta(id).is_motion_blocking_no_leaves());
                }
            }
            if p.is_liquid() != p.has_fluid() {
                liquid_vs_fluid_diff += 1;
            }
            if !p.has_cached_support() {
                uncached_support += 1;
                assert_eq!(is_full_sturdy_cube(id), None);
                assert_eq!(
                    is_face_sturdy(id, SturdyFace263::Up, SturdySupport263::Full),
                    None
                );
            }
        }
        assert_eq!(waterlogged_leaves, 196);
        assert_eq!(dry_leaves_count, 196);
        assert_eq!(liquid_vs_fluid_diff, 13_355);
        assert_eq!(uncached_support, 199);
    }

    #[test]
    fn official_physics_26_3_kelp_water_lava_cobweb_flower_pot_scaffolding_bedrock_obsidian() {
        // Water & lava: liquid() == true && has_fluid() == true
        let water = state("minecraft:water", &[("level", "0")]);
        let wp = official_block_physics_26_3(water).expect("water physics");
        assert!(wp.is_liquid());
        assert!(wp.has_fluid());
        assert!(wp.has_water());
        assert!(!wp.has_lava());
        assert!(!wp.blocks_motion());
        assert!(wp.is_motion_blocking());
        assert!(wp.is_motion_blocking_no_leaves());
        assert!(!wp.is_ocean_floor());
        assert!(wp.is_replaceable());
        assert_eq!(hardness(water), Some(100.0));
        assert_eq!(explosion_resistance(water), Some(100.0));
        assert_eq!(requires_correct_tool(water), Some(false));

        let lava = state("minecraft:lava", &[("level", "0")]);
        let lp = official_block_physics_26_3(lava).expect("lava physics");
        assert!(lp.is_liquid());
        assert!(lp.has_fluid());
        assert!(!lp.has_water());
        assert!(lp.has_lava());
        assert!(!lp.blocks_motion());
        assert!(lp.is_motion_blocking());
        assert!(lp.is_motion_blocking_no_leaves());
        assert!(!lp.is_ocean_floor());
        assert_eq!(hardness(lava), Some(100.0));
        assert_eq!(explosion_resistance(lava), Some(100.0));

        // Kelp: is_liquid() == false, has_fluid() == true (nonempty water FluidState!)
        let kelp = state("minecraft:kelp", &[("age", "0")]);
        let kp = official_block_physics_26_3(kelp).expect("kelp physics");
        assert!(!kp.is_liquid());
        assert!(kp.has_fluid());
        assert!(kp.has_water());
        assert!(!kp.blocks_motion());
        assert!(kp.is_motion_blocking());
        assert!(kp.is_motion_blocking_no_leaves());
        assert_eq!(is_motion_blocking_no_leaves(kelp), Some(true));
        assert_eq!(hardness(kelp), Some(0.0));
        assert_eq!(explosion_resistance(kelp), Some(0.0));
        assert_eq!(requires_correct_tool(kelp), Some(false));

        // Cobweb: blocks_motion == false, has_fluid == false, requires_correct_tool == true
        let cobweb = state("minecraft:cobweb", &[]);
        let cp = official_block_physics_26_3(cobweb).expect("cobweb physics");
        assert!(!cp.is_air());
        assert!(cp.is_world_surface());
        assert!(!cp.blocks_motion());
        assert!(!cp.has_fluid());
        assert!(!cp.is_motion_blocking());
        assert!(!cp.is_motion_blocking_no_leaves());
        assert_eq!(is_motion_blocking_no_leaves(cobweb), Some(false));
        assert_eq!(hardness(cobweb), Some(4.0));
        assert_eq!(explosion_resistance(cobweb), Some(4.0));
        assert_eq!(requires_correct_tool(cobweb), Some(true));
        assert_eq!(is_full_sturdy_cube(cobweb), Some(false));

        // Flower pot: Center-sturdy on DOWN only, not Full-sturdy
        let pot = state("minecraft:flower_pot", &[]);
        assert_eq!(
            is_face_sturdy(pot, SturdyFace263::Down, SturdySupport263::Center),
            Some(true)
        );
        assert_eq!(
            is_face_sturdy(pot, SturdyFace263::Up, SturdySupport263::Center),
            Some(false)
        );
        assert_eq!(
            is_face_sturdy(pot, SturdyFace263::North, SturdySupport263::Center),
            Some(false)
        );
        assert_eq!(
            is_face_sturdy(pot, SturdyFace263::Down, SturdySupport263::Full),
            Some(false)
        );
        assert_eq!(is_full_sturdy_cube(pot), Some(false));
        assert_eq!(hardness(pot), Some(0.0));
        assert_eq!(explosion_resistance(pot), Some(0.0));
        assert_eq!(requires_correct_tool(pot), Some(false));

        // Scaffolding: dynamic shape without support cache -> None (honest unknown)
        let scaff = state(
            "minecraft:scaffolding",
            &[
                ("bottom", "false"),
                ("distance", "0"),
                ("waterlogged", "false"),
            ],
        );
        let sp = official_block_physics_26_3(scaff).expect("scaffolding physics");
        assert!(!sp.has_cached_support());
        assert_eq!(
            is_face_sturdy(scaff, SturdyFace263::Up, SturdySupport263::Full),
            None
        );
        assert_eq!(
            is_face_sturdy(scaff, SturdyFace263::Down, SturdySupport263::Center),
            None
        );
        assert_eq!(
            is_face_sturdy(scaff, SturdyFace263::North, SturdySupport263::Rigid),
            None
        );
        assert_eq!(is_full_sturdy_cube(scaff), None);

        // Oak slab bottom vs top sturdy faces
        let slab_bot = state(
            "minecraft:oak_slab",
            &[("type", "bottom"), ("waterlogged", "false")],
        );
        let slab_top = state(
            "minecraft:oak_slab",
            &[("type", "top"), ("waterlogged", "false")],
        );
        assert_eq!(
            is_face_sturdy(slab_bot, SturdyFace263::Down, SturdySupport263::Full),
            Some(true)
        );
        assert_eq!(
            is_face_sturdy(slab_bot, SturdyFace263::Up, SturdySupport263::Full),
            Some(false)
        );
        assert_eq!(
            is_face_sturdy(slab_top, SturdyFace263::Up, SturdySupport263::Full),
            Some(true)
        );
        assert_eq!(
            is_face_sturdy(slab_top, SturdyFace263::Down, SturdySupport263::Full),
            Some(false)
        );

        // Bedrock, Obsidian, Reinforced Deepslate, Stone material tuples
        let bedrock = state("minecraft:bedrock", &[]);
        assert_eq!(hardness(bedrock), Some(-1.0));
        assert_eq!(explosion_resistance(bedrock), Some(3_600_000.0));
        assert_eq!(requires_correct_tool(bedrock), Some(false));
        assert_eq!(is_full_sturdy_cube(bedrock), Some(true));
        assert_eq!(
            is_face_sturdy(bedrock, SturdyFace263::Up, SturdySupport263::Full),
            Some(true)
        );

        let obsidian = state("minecraft:obsidian", &[]);
        assert_eq!(hardness(obsidian), Some(50.0));
        assert_eq!(explosion_resistance(obsidian), Some(1_200.0));
        assert_eq!(requires_correct_tool(obsidian), Some(true));
        assert_eq!(is_full_sturdy_cube(obsidian), Some(true));

        let deepslate = state("minecraft:reinforced_deepslate", &[]);
        assert_eq!(hardness(deepslate), Some(55.0));
        assert_eq!(explosion_resistance(deepslate), Some(1_200.0));
        assert_eq!(requires_correct_tool(deepslate), Some(false));
    }

    #[test]
    fn official_physics_26_3_out_of_range_state_ids_fail_closed_none() {
        for invalid_id in [
            PHYSICS_STATE_COUNT as u32,
            PHYSICS_STATE_COUNT as u32 + 1,
            100_000,
            u32::MAX,
        ] {
            assert_eq!(official_block_physics_26_3(invalid_id), None);
            assert_eq!(try_block_meta(invalid_id), None);
            assert_eq!(is_air(invalid_id), None);
            assert_eq!(is_liquid(invalid_id), None);
            assert_eq!(is_waterlogged(invalid_id), None);
            assert_eq!(is_leaves(invalid_id), None);
            assert_eq!(blocks_motion(invalid_id), None);
            assert_eq!(has_fluid(invalid_id), None);
            assert_eq!(is_motion_blocking(invalid_id), None);
            assert_eq!(is_motion_blocking_no_leaves(invalid_id), None);
            assert_eq!(
                is_face_sturdy(invalid_id, SturdyFace263::Up, SturdySupport263::Full),
                None
            );
            assert_eq!(is_full_sturdy_cube(invalid_id), None);
            assert_eq!(
                sturdy_mask_in_empty_context(invalid_id, SturdySupport263::Full),
                None
            );
            assert_eq!(hardness(invalid_id), None);
            assert_eq!(explosion_resistance(invalid_id), None);
            assert_eq!(requires_correct_tool(invalid_id), None);
        }
    }
}
