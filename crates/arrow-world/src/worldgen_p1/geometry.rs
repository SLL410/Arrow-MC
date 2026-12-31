use super::*;
use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms, block_meta};
use crate::worldgen::{AssetError, AssetResult, WorldgenAssets, WorldgenRandom};
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn fail(s: impl Into<String>) -> AssetError {
    AssetError::Invalid(s.into())
}
pub(super) fn require(ok: bool, msg: &str) -> AssetResult<()> {
    if ok { Ok(()) } else { Err(fail(msg)) }
}
pub(super) fn narrow(v: i64) -> AssetResult<i32> {
    i32::try_from(v).map_err(|_| fail("structure coordinate overflow"))
}
pub(super) fn add_pos(a: [i32; 3], b: [i32; 3]) -> AssetResult<[i32; 3]> {
    Ok([
        narrow(i64::from(a[0]) + i64::from(b[0]))?,
        narrow(i64::from(a[1]) + i64::from(b[1]))?,
        narrow(i64::from(a[2]) + i64::from(b[2]))?,
    ])
}
/// Integer half-open block volume. Vanilla BoundingBox is inclusive, which
/// corresponds to [min, max+1) in AABB/voxel-shape space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct P1Box {
    pub(super) min: [i32; 3],
    pub(super) max_exclusive: [i32; 3],
}
impl P1Box {
    pub fn half_open(min: [i32; 3], max_exclusive: [i32; 3]) -> AssetResult<Self> {
        require(
            (0..3).all(|i| min[i] < max_exclusive[i]),
            "empty or reversed structure bounding box",
        )?;
        Ok(Self { min, max_exclusive })
    }
    pub fn from_inclusive(min: [i32; 3], max: [i32; 3]) -> AssetResult<Self> {
        Self::half_open(min, add_pos(max, [1, 1, 1])?)
    }
    pub fn min(&self) -> [i32; 3] {
        self.min
    }
    pub fn max_inclusive(&self) -> [i32; 3] {
        self.max_exclusive.map(|v| v - 1)
    }
    pub fn max_exclusive(&self) -> [i32; 3] {
        self.max_exclusive
    }
    pub fn contains(&self, p: [i32; 3]) -> bool {
        (0..3).all(|i| p[i] >= self.min[i] && p[i] < self.max_exclusive[i])
    }
    pub fn intersection(&self, b: Self) -> Option<Self> {
        let min = std::array::from_fn(|i| self.min[i].max(b.min[i]));
        let max_exclusive = std::array::from_fn(|i| self.max_exclusive[i].min(b.max_exclusive[i]));
        (0..3)
            .all(|i| min[i] < max_exclusive[i])
            .then_some(Self { min, max_exclusive })
    }
    pub fn chunk_clip(
        &self,
        cx: i32,
        cz: i32,
        min_y: i32,
        height: i32,
    ) -> AssetResult<Option<Self>> {
        require(height > 0, "invalid generation height")?;
        let start = [
            narrow(i64::from(cx) * 16)?,
            min_y,
            narrow(i64::from(cz) * 16)?,
        ];
        Ok(self.intersection(Self::half_open(start, add_pos(start, [16, height, 16])?)?))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct QuarterBox {
    lo: [i64; 3],
    hi: [i64; 3],
}
impl QuarterBox {
    pub(super) fn from_block(b: P1Box, deflate: bool) -> Self {
        let d = i64::from(deflate);
        Self {
            lo: b.min.map(|v| 4 * i64::from(v) + d),
            hi: b.max_exclusive.map(|v| 4 * i64::from(v) - d),
        }
    }
    fn intersection(self, b: Self) -> Option<Self> {
        let lo = std::array::from_fn(|i| self.lo[i].max(b.lo[i]));
        let hi = std::array::from_fn(|i| self.hi[i].min(b.hi[i]));
        (0..3).all(|i| lo[i] < hi[i]).then_some(Self { lo, hi })
    }
    pub(super) fn subtract(self, cut: Self, out: &mut Vec<Self>) {
        let Some(i) = self.intersection(cut) else {
            out.push(self);
            return;
        };
        // Six disjoint slabs for A minus its intersection with B.
        let mut middle = self;
        for axis in 0..3 {
            if middle.lo[axis] < i.lo[axis] {
                let mut slab = middle;
                slab.hi[axis] = i.lo[axis];
                out.push(slab);
                middle.lo[axis] = i.lo[axis];
            }
            if i.hi[axis] < middle.hi[axis] {
                let mut slab = middle;
                slab.lo[axis] = i.hi[axis];
                out.push(slab);
                middle.hi[axis] = i.hi[axis];
            }
        }
    }
}
/// Exact disjoint box representation of BooleanOp.ONLY_FIRST free space.
#[derive(Debug, Clone)]
pub struct JigsawFreeSpace {
    pub(super) free: Vec<QuarterBox>,
}
impl JigsawFreeSpace {
    pub fn new(volume: P1Box) -> Self {
        Self {
            free: vec![QuarterBox::from_block(volume, false)],
        }
    }
    /// Vanilla tests ONLY_SECOND(free, candidate.deflate(0.25)) for emptiness.
    /// Coordinates are scaled by four, so that deflation is exact.
    pub fn can_reserve(&self, candidate: P1Box) -> bool {
        let mut remains = vec![QuarterBox::from_block(candidate, true)];
        for space in &self.free {
            let mut next = Vec::new();
            for r in remains {
                r.subtract(*space, &mut next);
            }
            remains = next;
            if remains.is_empty() {
                return true;
            }
        }
        false
    }
    /// A successful reservation subtracts the full non-deflated candidate.
    pub fn reserve(&mut self, candidate: P1Box) -> bool {
        if !self.can_reserve(candidate) {
            return false;
        }
        let cut = QuarterBox::from_block(candidate, false);
        let mut result = Vec::new();
        for box_ in self.free.drain(..) {
            box_.subtract(cut, &mut result);
        }
        self.free = result;
        true
    }
}
#[derive(Debug, Clone)]
pub(super) struct JigsawSpacePiece {
    pub(super) bounds: P1Box,
    pub(super) scope: usize,
    pub(super) internal: Option<usize>,
}
/// Collision state for real selected jigsaw pieces. Interior targets use a
/// separate lazily initialized free-space volume of their immediate parent;
/// exterior targets use the parent's inherited region. Siblings share the
/// same subtraction state, including nested/exterior descendants.
#[derive(Debug)]
pub struct JigsawCollisionForest {
    pub(super) free: Vec<JigsawFreeSpace>,
    pub(super) pieces: Vec<JigsawSpacePiece>,
}
impl JigsawCollisionForest {
    pub fn new(outer: P1Box, root: P1Box) -> AssetResult<Self> {
        let mut free = JigsawFreeSpace::new(outer);
        require(
            free.reserve(root),
            "root piece outside authorized jigsaw bounds",
        )?;
        Ok(Self {
            free: vec![free],
            pieces: vec![JigsawSpacePiece {
                bounds: root,
                scope: 0,
                internal: None,
            }],
        })
    }
    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }
    pub fn reserve_child(
        &mut self,
        parent: usize,
        connector_target: [i32; 3],
        candidate: P1Box,
    ) -> AssetResult<Option<usize>> {
        let p = self
            .pieces
            .get(parent)
            .ok_or_else(|| fail("unknown jigsaw parent"))?;
        let inherited = p.scope;
        let scope = if p.bounds.contains(connector_target) {
            if let Some(i) = p.internal {
                i
            } else {
                let bounds = p.bounds;
                let id = self.free.len();
                self.free.push(JigsawFreeSpace::new(bounds));
                self.pieces[parent].internal = Some(id);
                id
            }
        } else {
            inherited
        };
        if !self.free[scope].reserve(candidate) {
            return Ok(None);
        }
        let i = self.pieces.len();
        self.pieces.push(JigsawSpacePiece {
            bounds: candidate,
            scope,
            internal: None,
        });
        Ok(Some(i))
    }
}
/// Pinned StructureTemplate block-position and Vec3 transform, mirror first,
/// then rotation about the supplied integer pivot, then translation. The
/// Vec3 path uses block-center offsets (1.0 for reflections).
#[derive(Debug, Clone, Copy)]
pub struct TemplateTransform {
    pub origin: [i32; 3],
    pub pivot: [i32; 3],
    pub rotation: BlockRotation,
    pub mirror: BlockMirror,
}
impl TemplateTransform {
    pub fn block(self, p: [i32; 3]) -> AssetResult<[i32; 3]> {
        let (mut x, y, mut z) = (i64::from(p[0]), i64::from(p[1]), i64::from(p[2]));
        match self.mirror {
            BlockMirror::None => {}
            BlockMirror::LeftRight => z = -z,
            BlockMirror::FrontBack => x = -x,
        }
        let px = i64::from(self.pivot[0]);
        let pz = i64::from(self.pivot[2]);
        (x, z) = match self.rotation {
            BlockRotation::None => (x, z),
            BlockRotation::Clockwise90 => (px + pz - z, pz - px + x),
            BlockRotation::Clockwise180 => (2 * px - x, 2 * pz - z),
            BlockRotation::Counterclockwise90 => (px - pz + z, px + pz - x),
        };
        Ok([
            narrow(x + i64::from(self.origin[0]))?,
            narrow(y + i64::from(self.origin[1]))?,
            narrow(z + i64::from(self.origin[2]))?,
        ])
    }
    pub fn entity(self, p: [f64; 3]) -> AssetResult<[f64; 3]> {
        require(
            p.iter().all(|v| v.is_finite()),
            "nonfinite template entity position",
        )?;
        let [mut x, y, mut z] = p;
        match self.mirror {
            BlockMirror::None => {}
            BlockMirror::LeftRight => z = 1.0 - z,
            BlockMirror::FrontBack => x = 1.0 - x,
        }
        let px = f64::from(self.pivot[0]);
        let pz = f64::from(self.pivot[2]);
        (x, z) = match self.rotation {
            BlockRotation::None => (x, z),
            BlockRotation::Clockwise90 => (px + pz + 1.0 - z, pz - px + x),
            BlockRotation::Clockwise180 => (2.0 * px + 1.0 - x, 2.0 * pz + 1.0 - z),
            BlockRotation::Counterclockwise90 => (px - pz + z, px + pz + 1.0 - x),
        };
        let out = [
            x + f64::from(self.origin[0]),
            y + f64::from(self.origin[1]),
            z + f64::from(self.origin[2]),
        ];
        require(
            out.iter().all(|v| v.is_finite()),
            "nonfinite transformed entity",
        )?;
        Ok(out)
    }
    pub fn state(self, transforms: &BlockStateTransforms, state: u32) -> AssetResult<u32> {
        let mirrored = transforms
            .mirror(state, self.mirror)
            .ok_or_else(|| fail(format!("unknown block mirror state {state}")))?;
        transforms
            .rotate(mirrored, self.rotation)
            .ok_or_else(|| fail(format!("unknown block rotate state {mirrored}")))
    }
    pub fn bounds(self, size: [i32; 3]) -> AssetResult<P1Box> {
        require(
            size.iter().all(|v| *v > 0),
            "empty template has no bounding box",
        )?;
        let a = self.block([0, 0, 0])?;
        let b = self.block(size.map(|v| v - 1))?;
        P1Box::from_inclusive(
            std::array::from_fn(|i| a[i].min(b[i])),
            std::array::from_fn(|i| a[i].max(b[i])),
        )
    }
    /// Java Entity.rotate/mirror return yaw without mutating the base yaw
    /// for the actual 15 entity types found in pinned structure NBT.
    fn ordinary_yaw(self, yaw: f32) -> f32 {
        let mut a = yaw % 360.0;
        if a >= 180.0 {
            a -= 360.0;
        }
        if a < -180.0 {
            a += 360.0;
        }
        let rotated = a + match self.rotation {
            BlockRotation::None => 0.0,
            BlockRotation::Clockwise90 => 90.0,
            BlockRotation::Clockwise180 => 180.0,
            BlockRotation::Counterclockwise90 => 270.0,
        };
        let reflected = match self.mirror {
            BlockMirror::None => a,
            BlockMirror::LeftRight => 180.0 - a,
            BlockMirror::FrontBack => -a,
        };
        rotated + (reflected - yaw)
    }
}
/// All 72 distinct pinned jigsaw final_state strings are block literals with
/// optional partial property lists. Start from the true official default
/// state and overlay properties, then resolve the complete descriptor.
pub fn resolve_jigsaw_final_state(
    states: &BlockStateTransforms,
    literal: &str,
) -> AssetResult<u32> {
    require(!literal.is_empty(), "empty jigsaw final_state")?;
    let (raw, props) = if let Some((a, b)) = literal.split_once('[') {
        let b = b
            .strip_suffix(']')
            .ok_or_else(|| fail("unterminated jigsaw final_state property list"))?;
        require(
            !b.is_empty() && !b.contains(['[', ']', '{', '}']),
            "invalid jigsaw final_state property list",
        )?;
        (a, Some(b))
    } else {
        (literal, None)
    };
    require(
        raw.bytes()
            .all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || b"_:./-".contains(&x)),
        "invalid jigsaw block identifier",
    )?;
    let name = if raw.contains(':') {
        raw.to_owned()
    } else {
        format!("minecraft:{raw}")
    };
    let default = arrow_protocol::generated::blocks::default_state_id(&name)
        .ok_or_else(|| fail(format!("unknown final_state block {name}")))?;
    let mut desc = states
        .describe(u32::try_from(default).map_err(|_| fail("negative block default"))?)
        .ok_or_else(|| fail("default block state absent"))?
        .clone();
    require(desc.name == name, "default block registry mismatch")?;
    if let Some(props) = props {
        let mut seen = BTreeSet::new();
        for item in props.split(',') {
            let (k, v) = item
                .split_once('=')
                .ok_or_else(|| fail("malformed jigsaw property"))?;
            require(
                !k.is_empty() && !v.is_empty() && seen.insert(k),
                "duplicate or empty jigsaw property",
            )?;
            let previous = desc
                .properties
                .get_mut(k)
                .ok_or_else(|| fail(format!("unknown final_state property {k}")))?;
            *previous = v.to_owned();
        }
    }
    states
        .resolve_exact(&desc)
        .ok_or_else(|| fail(format!("invalid final_state {literal}")))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateGeometryMode {
    Single,
    LegacySingle,
    Raw,
}
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedTemplateBlock {
    pub position: [i32; 3],
    pub state: u32,
    pub nbt: Option<NbtCompound>,
    pub original_index: usize,
}
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedTemplateEntity {
    pub position: [f64; 3],
    pub block_position: [i32; 3],
    pub nbt: NbtCompound,
    pub original_index: usize,
    /// StructureTemplate performs subclass-specific finalization and
    /// passenger spawning through the native entity owner after NBT load.
    pub source_id: String,
}
#[derive(Debug, Clone)]
pub struct TemplateGeometry {
    pub template: String,
    pub palette: usize,
    pub bounds: Option<P1Box>,
    pub transform: TemplateTransform,
    pub blocks: Vec<PreparedTemplateBlock>,
    pub entities: Vec<PreparedTemplateEntity>,
    pub data_markers: Vec<PreparedTemplateBlock>,
}
#[derive(Debug, Clone)]
pub struct ClippedTemplateGeometry {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub min_y: i32,
    pub height: i32,
    pub blocks: Vec<PreparedTemplateBlock>,
    pub entities: Vec<PreparedTemplateEntity>,
    pub data_markers: Vec<PreparedTemplateBlock>,
}
pub(super) fn without_uuid(c: &NbtCompound) -> NbtCompound {
    let mut out = NbtCompound::with_capacity(c.entries().len());
    for (k, v) in c.entries() {
        if k != "UUID" {
            out.push_unchecked(k.clone(), v.clone());
        }
    }
    out
}
pub(super) fn read_f32_list2(n: &NbtCompound) -> AssetResult<[f32; 2]> {
    match n.get("Rotation") {
        None => Ok([0.0, 0.0]),
        Some(NbtTag::List(v)) if v.len() == 2 => {
            let NbtTag::Float(a) = v[0] else {
                return Err(fail(format!("invalid entity yaw {:?}", v[0])));
            };
            let NbtTag::Float(b) = v[1] else {
                return Err(fail(format!("invalid entity pitch {:?}", v[1])));
            };
            require(
                a.is_finite() && b.is_finite(),
                "nonfinite entity orientation",
            )?;
            Ok([a, b])
        }
        Some(other) => Err(fail(format!("invalid entity rotation list {other:?}"))),
    }
}
pub(super) fn known_ordinary_entity(id: &str) -> bool {
    // All these actual pinned NBT entity classes and their bases inherit the
    // ordinary Entity.rotate/mirror. Do not silently use this path for an
    // arbitrary modded/hanging/shulker type with side-effectful orientation.
    matches!(
        id,
        "minecraft:cushion"
            | "minecraft:piglin"
            | "minecraft:hoglin"
            | "minecraft:piglin_brute"
            | "minecraft:villager"
            | "minecraft:zombie_villager"
            | "minecraft:iron_golem"
            | "minecraft:allay"
            | "minecraft:cat"
            | "minecraft:cow"
            | "minecraft:horse"
            | "minecraft:pig"
            | "minecraft:sheep"
            | "minecraft:camel"
            | "minecraft:armor_stand"
    )
}
/// Prepare the actual pinned template geometry and payload in template order.
/// This stage performs the built-in single/legacy-single ignore and jigsaw
/// replacement behavior only. User/world-dependent processors and projection
/// must be applied with the real world context; no processor is silently
/// declared complete by this function.
pub fn prepare_template_geometry(
    assets: &WorldgenAssets,
    name: &str,
    palette: usize,
    transform: TemplateTransform,
    mode: TemplateGeometryMode,
    keep_jigsaws: bool,
) -> AssetResult<TemplateGeometry> {
    let t = assets.templates.get(name)?;
    let states = t
        .palettes
        .get(palette)
        .ok_or_else(|| fail("template palette index out of bounds"))?;
    let bounds = if t.size.contains(&0) {
        None
    } else {
        Some(transform.bounds(t.size)?)
    };
    let mut blocks = Vec::with_capacity(t.blocks.len());
    let mut occupied = BTreeSet::new();
    let mut data_markers = Vec::new();
    for (index, b) in t.blocks.iter().enumerate() {
        let raw = *states
            .get(b.palette_index)
            .ok_or_else(|| fail("invalid template palette index"))?;
        let original = assets
            .transforms
            .describe(raw)
            .ok_or_else(|| fail("invalid template state"))?;
        if original.name == "minecraft:structure_void" {
            continue;
        }
        if mode != TemplateGeometryMode::Raw && original.name == "minecraft:structure_block" {
            if let Some(nbt) = &b.block_entity
                && nbt.get_str("mode") == Some("DATA")
            {
                data_markers.push(PreparedTemplateBlock {
                    position: transform.block(b.position)?,
                    state: transform.state(&assets.transforms, raw)?,
                    nbt: Some(nbt.clone()),
                    original_index: index,
                });
            }
            continue;
        }
        let (pre, nbt) = if !keep_jigsaws && original.name == "minecraft:jigsaw" {
            if let Some(nbt) = &b.block_entity {
                let literal = nbt.get_str("final_state").unwrap_or("minecraft:air");
                let id = resolve_jigsaw_final_state(&assets.transforms, literal)?;
                let d = assets
                    .transforms
                    .describe(id)
                    .ok_or_else(|| fail("invalid final_state descriptor"))?;
                if d.name == "minecraft:structure_void" {
                    continue;
                }
                (id, None)
            } else {
                (raw, None)
            }
        } else {
            (raw, b.block_entity.clone())
        };
        let transformed = transform.state(&assets.transforms, pre)?;
        let state = assets
            .transforms
            .describe(transformed)
            .ok_or_else(|| fail("invalid transformed state"))?;
        if mode == TemplateGeometryMode::LegacySingle && state.name == "minecraft:air" {
            continue;
        }
        let position = transform.block(b.position)?;
        require(
            occupied.insert(position),
            "duplicate transformed template position",
        )?;
        blocks.push(PreparedTemplateBlock {
            position,
            state: transformed,
            nbt,
            original_index: index,
        });
    }
    let mut entities = Vec::with_capacity(t.entities.len());
    for (index, e) in t.entities.iter().enumerate() {
        let source_id = e
            .nbt
            .get_str("id")
            .ok_or_else(|| fail("template entity id missing"))?
            .to_owned();
        require(
            known_ordinary_entity(&source_id),
            "entity type requires native subclass orientation handling",
        )?;
        let position = transform.entity(e.position)?;
        let block_position = transform.block(e.block_position)?;
        let [yaw, pitch] = read_f32_list2(&e.nbt)?;
        let mut nbt = without_uuid(&e.nbt);
        nbt.insert(
            "Pos",
            NbtTag::List(position.iter().copied().map(NbtTag::Double).collect()),
        );
        nbt.insert(
            "Rotation",
            NbtTag::List(vec![
                NbtTag::Float(transform.ordinary_yaw(yaw)),
                NbtTag::Float(pitch),
            ]),
        );
        if e.nbt.get("block_pos").is_some() {
            nbt.insert("block_pos", NbtTag::IntArray(block_position.to_vec()));
        }
        entities.push(PreparedTemplateEntity {
            position,
            block_position,
            nbt,
            original_index: index,
            source_id,
        });
    }
    Ok(TemplateGeometry {
        template: name.to_owned(),
        palette,
        bounds,
        transform,
        blocks,
        entities,
        data_markers,
    })
}
/// PlaceCommand's raw template path uses the selected palette's native
/// full-block / remaining-block / NBT-block order (each sorted Y,X,Z).
/// Integrity below one installs BlockRotProcessor and a shared legacy Java
/// random stream; the palette draw is taken first, then one float per block.
/// Full-integrity settings instead use the origin's Mth.getSeed for palette
/// choice. The caller supplies a genuine nonzero time seed for seed=0.
/// Only return block writes when all admitted payloads can be committed by the
/// current live owner; never discard retained NBT or explicit entities.
pub fn prepare_command_template_blocks(
    assets: &WorldgenAssets,
    name: &str,
    transform: TemplateTransform,
    integrity: f32,
    random_seed: i64,
) -> AssetResult<(usize, Vec<PreparedTemplateBlock>)> {
    require(
        integrity.is_finite() && (0.0..=1.0).contains(&integrity),
        "template integrity outside [0,1]",
    )?;
    let t = assets.templates.get(name)?;
    require(
        !t.size.contains(&0) && !t.blocks.is_empty(),
        "empty template",
    )?;
    require(
        t.entities.is_empty(),
        "template needs native entity publication",
    )?;
    let mut rng = LegacyStructureRandom::seeded(if integrity < 1.0 {
        random_seed
    } else {
        block_position_seed(transform.origin)
    });
    let palette = rng.int(narrow(t.palettes.len() as i64)?)? as usize;
    let states = &t.palettes[palette];
    let mut order = Vec::with_capacity(t.blocks.len());
    for (index, block) in t.blocks.iter().enumerate() {
        let raw = *states
            .get(block.palette_index)
            .ok_or_else(|| fail("invalid template palette index"))?;
        let facts = crate::block_props::official_block_physics_26_3(raw)
            .ok_or_else(|| fail("missing official template block physics"))?;
        // initCache only creates Java's BlockStateBase cache for blocks
        // without dynamic shapes. The pinned cached support and empty-context
        // collision facts therefore implement StructureTemplate.addToLists.
        let category = if block.block_entity.is_some() {
            2
        } else if facts.has_cached_support() && facts.full_collision_in_empty_context() {
            0
        } else {
            1
        };
        let [x, y, z] = block.position;
        order.push(((category, y, x, z), index, raw));
    }
    order.sort_unstable_by_key(|entry| entry.0);
    let mut blocks = Vec::with_capacity(order.len());
    for (_, index, raw) in order {
        if integrity < 1.0 && rng.float() > integrity {
            continue;
        }
        let original = &t.blocks[index];
        require(
            original.block_entity.is_none(),
            "retained template block requires native NBT publication",
        )?;
        let state = transform.state(&assets.transforms, raw)?;
        require(
            !assets.templates.has_observed_native_payload(state)?,
            "selected state has an observed native block-entity owner",
        )?;
        let position = transform.block(original.position)?;
        blocks.push(PreparedTemplateBlock {
            position,
            state,
            nbt: None,
            original_index: index,
        });
    }
    Ok((palette, blocks))
}

impl TemplateGeometry {
    pub fn clip(
        &self,
        cx: i32,
        cz: i32,
        min_y: i32,
        height: i32,
    ) -> AssetResult<ClippedTemplateGeometry> {
        require(height > 0, "invalid chunk clip height")?;
        let start = [
            narrow(i64::from(cx) * 16)?,
            min_y,
            narrow(i64::from(cz) * 16)?,
        ];
        let box_ = P1Box::half_open(start, add_pos(start, [16, height, 16])?)?;
        // Entity ownership uses transformed blockPos just like Java's
        // StructureTemplate.placeEntities bounds test; no duplicate spawns at seams.
        Ok(ClippedTemplateGeometry {
            chunk_x: cx,
            chunk_z: cz,
            min_y,
            height,
            blocks: self
                .blocks
                .iter()
                .filter(|b| box_.contains(b.position))
                .cloned()
                .collect(),
            entities: self
                .entities
                .iter()
                .filter(|e| box_.contains(e.block_position))
                .cloned()
                .collect(),
            data_markers: self
                .data_markers
                .iter()
                .filter(|b| box_.contains(b.position))
                .cloned()
                .collect(),
        })
    }
}
/// Native loot stamping consumes the *supplied* placement RNG in clipped
/// template order; no per-position fixture hash or synthesized loot table.
#[derive(Debug, Clone)]
pub enum TemplatePlacementRandom {
    Xoroshiro(WorldgenRandom),
    Legacy { state: u64 },
}
impl TemplatePlacementRandom {
    pub fn legacy(seed: i64) -> Self {
        Self::Legacy {
            state: (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1),
        }
    }
    pub fn next_long(&mut self) -> i64 {
        match self {
            Self::Xoroshiro(r) => r.next_long() as i64,
            Self::Legacy { state } => (i64::from(legacy_next_bits(state, 32) as i32) << 32)
                .wrapping_add(i64::from(legacy_next_bits(state, 32) as i32)),
        }
    }
}
impl ClippedTemplateGeometry {
    /// Java stamps LootTableSeed on RandomizableContainer instances with
    /// block NBT at placement; this covers the actual pinned container types
    /// (including decorated pots). Native owner must pass its exact RNG and
    /// ensure prior processors and successful actual placement ordering.
    pub fn stamp_container_seeds(&mut self, random: &mut TemplatePlacementRandom) {
        for b in &mut self.blocks {
            if let Some(nbt) = &mut b.nbt {
                let id = nbt.get_str("id");
                if matches!(
                    id,
                    Some(
                        "minecraft:chest"
                            | "minecraft:trapped_chest"
                            | "minecraft:barrel"
                            | "minecraft:dispenser"
                            | "minecraft:dropper"
                            | "minecraft:hopper"
                            | "minecraft:decorated_pot"
                    )
                ) {
                    nbt.insert("LootTableSeed", NbtTag::Long(random.next_long()));
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct GeometryOverlay {
    pub chunk: crate::anvil::DecodedChunk,
    /// Exact selected writes after liquid retention, keyed by coordinates;
    /// ordered positions retain the native template traversal for replay.
    pub block_writes: BTreeMap<[i32; 3], u32>,
    pub ordered_block_positions: Vec<[i32; 3]>,
    pub removed_block_entities: BTreeSet<[i32; 3]>,
    pub new_block_entities: BTreeMap<[i32; 3], NbtCompound>,
    pub new_entities: Vec<PreparedTemplateEntity>,
    pub data_markers: Vec<PreparedTemplateBlock>,
    /// Positions needing the native post-placement connection/shape pass,
    /// including positions in neighbouring chunks. Not a completed receipt.
    pub shape_updates: BTreeSet<[i32; 3]>,
    pub fluid_updates: BTreeSet<[i32; 3]>,
}
impl ClippedTemplateGeometry {
    /// Apply only this geometry's prepared blocks to a supplied *generated
    /// value* (not an existing world's live chunk). New NBT stays in the
    /// explicit sidecar until the registry-aware owner publishes it atomically.
    /// This function cannot execute arbitrary structure processors or features.
    pub fn overlay_geometry_only(
        self,
        assets: &WorldgenAssets,
        mut chunk: crate::anvil::DecodedChunk,
        keep_liquids: bool,
    ) -> AssetResult<GeometryOverlay> {
        require(
            chunk.chunk_x == self.chunk_x && chunk.chunk_z == self.chunk_z,
            "template clip targets a different chunk",
        )?;
        require(
            self.min_y == crate::types::MIN_Y
                && self.height == crate::types::MAX_Y_EXCLUSIVE - crate::types::MIN_Y,
            "template clip incompatible with DecodedChunk",
        )?;
        let base = [
            narrow(i64::from(self.chunk_x) * 16)?,
            self.min_y,
            narrow(i64::from(self.chunk_z) * 16)?,
        ];
        let bounds = P1Box::half_open(base, add_pos(base, [16, self.height, 16])?)?;
        let mut new_block_entities = BTreeMap::new();
        let mut block_writes = BTreeMap::new();
        let mut ordered_block_positions = Vec::new();
        let mut removed_block_entities = BTreeSet::new();
        let mut replaced = BTreeSet::new();
        let mut shape_updates = BTreeSet::new();
        let mut fluid_updates = BTreeSet::new();
        for block in self.blocks {
            let p = block.position;
            require(bounds.contains(p), "clipped template block outside target")?;
            let x = (p[0] - base[0]) as usize;
            let z = (p[2] - base[2]) as usize;
            let old = chunk.get_block(x, p[1], z);
            let mut state = block.state;
            let mut desc = assets
                .transforms
                .describe(state)
                .ok_or_else(|| fail("invalid prepared block state"))?
                .clone();
            if keep_liquids {
                let previous = assets
                    .transforms
                    .describe(old)
                    .ok_or_else(|| fail("invalid source block state"))?;
                let water = previous.name == "minecraft:water"
                    || previous
                        .properties
                        .get("waterlogged")
                        .is_some_and(|v| v == "true");
                if water && let Some(v) = desc.properties.get_mut("waterlogged") {
                    *v = "true".to_owned();
                    state = assets
                        .transforms
                        .resolve_exact(&desc)
                        .ok_or_else(|| fail("waterlogged block state not in official registry"))?;
                    fluid_updates.insert(p);
                }
            }
            chunk.set_block(x, p[1], z, state);
            block_writes.insert(p, state);
            ordered_block_positions.push(p);
            replaced.insert(p);
            if let Some(nbt) = block.nbt {
                new_block_entities.insert(p, nbt);
            }
            shape_updates.insert(p);
            for delta in [
                [1, 0, 0],
                [-1, 0, 0],
                [0, 1, 0],
                [0, -1, 0],
                [0, 0, 1],
                [0, 0, -1],
            ] {
                shape_updates.insert(add_pos(p, delta)?);
            }
            if block_meta(state).has_fluid() {
                fluid_updates.insert(p);
            }
        }
        // Remove overwritten prior block entity records (registry-aware new
        // records are held separately, never fabricated numeric BE IDs).
        chunk.block_entities.retain(|be| {
            let position = [
                base[0] + i32::from(be.local_x),
                i32::from(be.y),
                base[2] + i32::from(be.local_z),
            ];
            if replaced.contains(&position) {
                removed_block_entities.insert(position);
                false
            } else {
                true
            }
        });
        chunk.compact_sections();
        Ok(GeometryOverlay {
            chunk,
            block_writes,
            ordered_block_positions,
            removed_block_entities,
            new_block_entities,
            new_entities: self.entities,
            data_markers: self.data_markers,
            shape_updates,
            fluid_updates,
        })
    }
}
