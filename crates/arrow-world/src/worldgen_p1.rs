#![forbid(unsafe_code)]

//! Fresh worldgen P1 geometry and immutable template placement payloads.
//! The production APIs in this module deliberately separate confirmed geometry
//! from still-required owner integration: a compiled WG-2 density graph needs
//! a beardifier context, and native structure processors, features, entity
//! creation, block-entity registry binding and cross-chunk shape updates must
//! run in their original stage order. A geometry plan is not a StructureStart
//! or a native placement receipt.

use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms, block_meta};
use crate::worldgen::{AssetError, AssetResult, WorldgenAssets, WorldgenRandom};
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use std::collections::{BTreeMap, BTreeSet};

fn fail(s: impl Into<String>) -> AssetError {
    AssetError::Invalid(s.into())
}
fn require(ok: bool, msg: &str) -> AssetResult<()> {
    if ok { Ok(()) } else { Err(fail(msg)) }
}
fn narrow(v: i64) -> AssetResult<i32> {
    i32::try_from(v).map_err(|_| fail("structure coordinate overflow"))
}
fn add_pos(a: [i32; 3], b: [i32; 3]) -> AssetResult<[i32; 3]> {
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
    min: [i32; 3],
    max_exclusive: [i32; 3],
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
struct QuarterBox {
    lo: [i64; 3],
    hi: [i64; 3],
}
impl QuarterBox {
    fn from_block(b: P1Box, deflate: bool) -> Self {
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
    fn subtract(self, cut: Self, out: &mut Vec<Self>) {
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
    free: Vec<QuarterBox>,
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
struct JigsawSpacePiece {
    bounds: P1Box,
    scope: usize,
    internal: Option<usize>,
}
/// Collision state for real selected jigsaw pieces. Interior targets use a
/// separate lazily initialized free-space volume of their immediate parent;
/// exterior targets use the parent's inherited region. Siblings share the
/// same subtraction state, including nested/exterior descendants.
#[derive(Debug)]
pub struct JigsawCollisionForest {
    free: Vec<JigsawFreeSpace>,
    pieces: Vec<JigsawSpacePiece>,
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
fn without_uuid(c: &NbtCompound) -> NbtCompound {
    let mut out = NbtCompound::with_capacity(c.entries().len());
    for (k, v) in c.entries() {
        if k != "UUID" {
            out.push_unchecked(k.clone(), v.clone());
        }
    }
    out
}
fn read_f32_list2(n: &NbtCompound) -> AssetResult<[f32; 2]> {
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
fn known_ordinary_entity(id: &str) -> bool {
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
    let t = assets
        .templates
        .get(name)?;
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
    require(integrity.is_finite() && (0.0..=1.0).contains(&integrity),
        "template integrity outside [0,1]")?;
    let t = assets.templates.get(name)?;
    require(!t.size.contains(&0) && !t.blocks.is_empty(), "empty template")?;
    require(t.entities.is_empty(), "template needs native entity publication")?;
    let mut rng = LegacyStructureRandom::seeded(if integrity < 1.0 {
        random_seed
    } else {
        block_position_seed(transform.origin)
    });
    let palette = rng.int(narrow(t.palettes.len() as i64)?)? as usize;
    let states = &t.palettes[palette];
    let mut order = Vec::with_capacity(t.blocks.len());
    for (index, block) in t.blocks.iter().enumerate() {
        let raw = *states.get(block.palette_index).ok_or_else(|| fail("invalid template palette index"))?;
        let facts = crate::block_props::official_block_physics_26_3(raw)
            .ok_or_else(|| fail("missing official template block physics"))?;
        // initCache only creates Java's BlockStateBase cache for blocks
        // without dynamic shapes. The pinned cached support and empty-context
        // collision facts therefore implement StructureTemplate.addToLists.
        let category = if block.block_entity.is_some() { 2 }
            else if facts.has_cached_support() && facts.full_collision_in_empty_context() { 0 }
            else { 1 };
        let [x,y,z] = block.position;
        order.push(((category,y,x,z),index,raw));
    }
    order.sort_unstable_by_key(|entry| entry.0);
    let mut blocks = Vec::with_capacity(order.len());
    for (_, index, raw) in order {
        if integrity < 1.0 && rng.float() > integrity { continue; }
        let original = &t.blocks[index];
        require(original.block_entity.is_none(), "retained template block requires native NBT publication")?;
        let state = transform.state(&assets.transforms, raw)?;
        require(!assets.templates.has_observed_native_payload(state)?,"selected state has an observed native block-entity owner")?;
        let position = transform.block(original.position)?;
        blocks.push(PreparedTemplateBlock { position, state, nbt: None, original_index: index });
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
                    state = assets.transforms.resolve_exact(&desc).ok_or_else(|| {
                        fail("waterlogged block state not in official registry")
                    })?;
                    fluid_updates.insert(p);
                }
            }
            chunk.set_block(x, p[1], z, state);
            block_writes.insert(p,state);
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
            let position=[base[0]+i32::from(be.local_x),i32::from(be.y),base[2]+i32::from(be.local_z)];
            if replaced.contains(&position){removed_block_entities.insert(position);false}else{true}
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
/// Actual 26.3 TerrainAdjustment enum serializations. "beard_thick" is
/// not a registered 26.3 identifier: the current form is beard_box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainAdaptation {
    None,
    Bury,
    BeardThin,
    BeardBox,
    Encapsulate,
}
impl TerrainAdaptation {
    pub fn from_id(s: &str) -> AssetResult<Self> {
        match s {
            "none" => Ok(Self::None),
            "bury" => Ok(Self::Bury),
            "beard_thin" => Ok(Self::BeardThin),
            "beard_box" => Ok(Self::BeardBox),
            "encapsulate" => Ok(Self::Encapsulate),
            other => Err(fail(format!("unknown terrain adaptation {other}"))),
        }
    }
    pub fn for_structure(assets: &WorldgenAssets, structure: &str) -> AssetResult<Self> {
        let s = assets
            .structures
            .get(structure)
            .ok_or_else(|| fail(format!("unknown structure {structure}")))?;
        match s.parameters.get("terrain_adaptation") {
            None => Ok(Self::None),
            Some(serde_json::Value::String(s)) => Self::from_id(s),
            Some(other) => Err(fail(format!(
                "invalid structure terrain adaptation {other}"
            ))),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardPiece {
    pub bounds: P1Box,
    pub ground_level_delta: i32,
    pub adaptation: TerrainAdaptation,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardJunction {
    pub source_x: i32,
    pub source_ground_y: i32,
    pub source_z: i32,
}
/// Exact structure-density delta in the pre-noise context. The owner must
/// supply actual starts/references (rigid pieces and their junctions) in
/// traversal order, before chunk density evaluation. WG-2 currently has no
/// public integration point to inject this result into its beardifier node.
#[derive(Debug, Clone)]
pub struct BeardifierDensity {
    pieces: Vec<BeardPiece>,
    junctions: Vec<BeardJunction>,
}
fn bury(x: f32, y: f32, z: f32) -> f32 {
    let len = x * x + y * y + z * z;
    if len >= 36.0 {
        0.0
    } else {
        1.0 - len.sqrt() / 6.0
    }
}
fn fast_inverse_sqrt(x: f64) -> f64 {
    let half = 0.5 * x;
    let bits = 6910469410427058090i64.wrapping_sub((x.to_bits() as i64) >> 1);
    let t = f64::from_bits(bits as u64);
    t * (1.5 - half * t * t)
}
fn beard(x: i64, y: i64, z: i64, vertical: i64) -> f32 {
    if !(-12..12).contains(&x) || !(-12..12).contains(&y) || !(-12..12).contains(&z) {
        return 0.0;
    }
    let v = vertical as f32 + 0.5;
    let xf = x as f32;
    let zf = z as f32;
    let len = xf * xf + v * v + zf * zf;
    let factor = -v * (fast_inverse_sqrt(f64::from(len / 2.0)) as f32) / 2.0;
    let kx = x as f64;
    let ky = y as f64 + 0.5;
    let kz = z as f64;
    let kernel = std::f64::consts::E.powf(-(kx * kx + ky * ky + kz * kz) / 16.0) as f32;
    factor * kernel
}
impl BeardifierDensity {
    pub fn from_actual_pieces(pieces: Vec<BeardPiece>, junctions: Vec<BeardJunction>) -> Self {
        Self { pieces, junctions }
    }
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        let [x, y, z] = [i64::from(x), i64::from(y), i64::from(z)];
        let mut result = 0.0f32;
        for p in &self.pieces {
            let min = p.bounds.min.map(i64::from);
            let max = p.bounds.max_inclusive().map(i64::from);
            let away_x = 0.max(min[0] - x).max(x - max[0]);
            let away_z = 0.max(min[2] - z).max(z - max[2]);
            let ground = min[1] + i64::from(p.ground_level_delta);
            let vertical = y - ground;
            result += match p.adaptation {
                TerrainAdaptation::None => 0.0,
                TerrainAdaptation::Bury => {
                    bury(away_x as f32, vertical as f32 / 2.0, away_z as f32)
                }
                TerrainAdaptation::BeardThin => beard(away_x, vertical, away_z, vertical) * 0.8,
                TerrainAdaptation::BeardBox => {
                    beard(away_x, 0.max(ground - y).max(y - max[1]), away_z, vertical) * 0.8
                }
                TerrainAdaptation::Encapsulate => {
                    bury(
                        away_x as f32 / 2.0,
                        0.max(min[1] - y).max(y - max[1]) as f32 / 2.0,
                        away_z as f32 / 2.0,
                    ) * 0.8
                }
            };
        }
        for j in &self.junctions {
            let dy = y - i64::from(j.source_ground_y);
            result += beard(x - i64::from(j.source_x), dy, z - i64::from(j.source_z), dy) * 0.4;
        }
        result
    }
}
/// Column-major mask layout from official 26.3 CarvingMask, not the
/// pre-26.3 y-major mask. It is an intermediate carve geometry, not an
/// applied carver or an aquifer/replaceability receipt.
#[derive(Debug, Clone)]
pub struct P1CarvingMask {
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    max_y: i32,
    height: usize,
    bits: Vec<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarvingSegment {
    pub x: u8,
    pub z: u8,
    pub min_y: i32,
    pub max_y: i32,
}
#[derive(Debug, Clone, Copy)]
pub enum EllipsoidShape<'a> {
    Cave {
        floor: f64,
    },
    Canyon {
        generation_min_y: i32,
        width_factors: &'a [f32],
    },
}
impl P1CarvingMask {
    pub fn new(cx: i32, cz: i32, min_y: i32, max_y: i32) -> AssetResult<Self> {
        let height = usize::try_from(i64::from(max_y) - i64::from(min_y) + 1)
            .map_err(|_| fail("invalid carving Y range"))?;
        require(
            height > 0 && height <= 4064 && min_y >= -2032 && max_y <= 2031,
            "carving height outside official 26.3 dimension codec",
        )?;
        narrow(i64::from(cx) * 16 + 15)?;
        narrow(i64::from(cz) * 16 + 15)?;
        let size = height
            .checked_mul(256)
            .ok_or_else(|| fail("carving mask size overflow"))?;
        Ok(Self {
            chunk_x: cx,
            chunk_z: cz,
            min_y,
            max_y,
            height,
            bits: vec![0; size.div_ceil(64)],
        })
    }
    fn index(&self, x: usize, y: i32, z: usize) -> AssetResult<usize> {
        require(
            x < 16 && z < 16 && y >= self.min_y && y <= self.max_y,
            "carving mask position outside target",
        )?;
        Ok((z + x * 16) * self.height + (y - self.min_y) as usize)
    }
    pub fn mark(&mut self, x: usize, y: i32, z: usize) -> AssetResult<()> {
        let i = self.index(x, y, z)?;
        self.bits[i / 64] |= 1u64 << (i % 64);
        Ok(())
    }
    pub fn contains(&self, x: usize, y: i32, z: usize) -> AssetResult<bool> {
        let i = self.index(x, y, z)?;
        Ok(self.bits[i / 64] & (1u64 << (i % 64)) != 0)
    }
    pub fn count(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }
    /// Exact per-column maximal set runs. CarvingMask.applyCarvingMask
    /// traverses each run top-down for grass/mycelium restoration.
    pub fn segments(&self) -> Vec<CarvingSegment> {
        let mut out = Vec::new();
        for x in 0..16usize {
            for z in 0..16usize {
                let mut y = self.min_y;
                let has = |y: i32| {
                    let i = (z + x * 16) * self.height + (y - self.min_y) as usize;
                    self.bits[i / 64] & (1u64 << (i % 64)) != 0
                };
                while y <= self.max_y {
                    if !has(y) {
                        y += 1;
                        continue;
                    }
                    let start = y;
                    while y < self.max_y && has(y + 1) {
                        y += 1;
                    }
                    out.push(CarvingSegment {
                        x: x as u8,
                        z: z as u8,
                        min_y: start,
                        max_y: y,
                    });
                    if y == self.max_y {
                        break;
                    }
                    y += 1;
                }
            }
        }
        out
    }
    /// Official WorldCarver.carveEllipsoid clipping and skip predicates.
    /// The input center/radii must come from the actual carver tunnel/room
    /// generation, not a substitute fixed-height or synthetic cave model.
    pub fn carve_ellipsoid(
        &mut self,
        center: [f64; 3],
        horizontal: f64,
        vertical: f64,
        shape: EllipsoidShape<'_>,
    ) -> AssetResult<()> {
        require(
            center.iter().all(|n| n.is_finite())
                && horizontal.is_finite()
                && vertical.is_finite()
                && horizontal > 0.0
                && vertical > 0.0,
            "invalid carver ellipsoid",
        )?;
        if let EllipsoidShape::Cave { floor } = shape {
            require(floor.is_finite(), "nonfinite cave floor")?;
        }
        let bx = f64::from(self.chunk_x) * 16.0;
        let bz = f64::from(self.chunk_z) * 16.0;
        let [cx, cy, cz] = center;
        let reach = 16.0 + horizontal * 2.0;
        if (cx - (bx + 8.0)).abs() > reach || (cz - (bz + 8.0)).abs() > reach {
            return Ok(());
        }
        let min_x = ((cx - horizontal).floor() - bx - 1.0).max(0.0) as i32;
        let max_x = ((cx + horizontal).floor() - bx).min(15.0) as i32;
        let min_z = ((cz - horizontal).floor() - bz - 1.0).max(0.0) as i32;
        let max_z = ((cz + horizontal).floor() - bz).min(15.0) as i32;
        let min_y = ((cy - vertical).floor() - 1.0).max(f64::from(self.min_y)) as i32;
        let max_y = ((cy + vertical).floor() + 1.0).min(f64::from(self.max_y)) as i32;
        // The reference loop uses y > lower, not >=.
        for x in min_x..=max_x {
            let dx = (bx + f64::from(x) + 0.5 - cx) / horizontal;
            for z in min_z..=max_z {
                let dz = (bz + f64::from(z) + 0.5 - cz) / horizontal;
                if dx * dx + dz * dz >= 1.0 {
                    continue;
                }
                for y in (min_y.saturating_add(1)..=max_y).rev() {
                    let dy = (f64::from(y) - 0.5 - cy) / vertical;
                    let skip = match shape {
                        EllipsoidShape::Cave { floor } => {
                            dy <= floor || dx * dx + dy * dy + dz * dz >= 1.0
                        }
                        EllipsoidShape::Canyon {
                            generation_min_y,
                            width_factors,
                        } => {
                            let row =
                                usize::try_from(i64::from(y) - i64::from(generation_min_y) - 1)
                                    .map_err(|_| fail("canyon width index negative"))?;
                            let w = f64::from(*width_factors.get(row).ok_or_else(|| {
                                fail("canyon width profile shorter than generation range")
                            })?);
                            (dx * dx + dz * dz) * w + dy * dy / 6.0 >= 1.0
                        }
                    };
                    if !skip {
                        self.mark(x as usize, y, z as usize)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn legacy_next_bits(state: &mut u64, bits: u32) -> u32 {
    *state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1u64 << 48) - 1);
    (*state >> (48 - bits)) as u32
}
#[derive(Debug, Clone)]
struct LegacyStructureRandom {
    state: u64,
}
impl LegacyStructureRandom {
    fn seeded(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1),
        }
    }
    fn bits(&mut self, bits: u32) -> u32 {
        legacy_next_bits(&mut self.state, bits)
    }
    fn int(&mut self, bound: i32) -> AssetResult<i32> {
        require(bound > 0, "nonpositive Java random bound")?;
        if bound & (bound - 1) == 0 {
            return Ok(((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32);
        }
        loop {
            let r = self.bits(31) as i32;
            let value = r % bound;
            if r.wrapping_sub(value).wrapping_add(bound - 1) >= 0 {
                return Ok(value);
            }
        }
    }
    fn long(&mut self) -> i64 {
        (i64::from(self.bits(32) as i32) << 32).wrapping_add(i64::from(self.bits(32) as i32))
    }
    fn float(&mut self) -> f32 {
        self.bits(24) as f32 / (1u32 << 24) as f32
    }
    fn double(&mut self) -> f64 {
        let hi = u64::from(self.bits(26));
        let lo = u64::from(self.bits(27));
        ((hi << 27) | lo) as f64 / (1u64 << 53) as f64
    }
    fn salted(seed: i64, x: i32, z: i32, salt: i32) -> Self {
        Self::seeded(
            i64::from(x)
                .wrapping_mul(341873128712)
                .wrapping_add(i64::from(z).wrapping_mul(132897987541))
                .wrapping_add(seed)
                .wrapping_add(i64::from(salt)),
        )
    }
    fn feature(seed: i64, x: i32, z: i32) -> Self {
        let mut r = Self::seeded(seed);
        let a = r.long();
        let b = r.long();
        Self::seeded(i64::from(x).wrapping_mul(a) ^ i64::from(z).wrapping_mul(b) ^ seed)
    }
}
fn random_spread_parameters(
    placement: &crate::worldgen::StructurePlacement,
) -> AssetResult<(i32, i32, i32, &BTreeMap<String, serde_json::Value>)> {
    match placement {
        crate::worldgen::StructurePlacement::RandomSpread {
            spacing,
            separation,
            salt,
            extras,
        } => {
            require(
                *spacing > *separation && *spacing <= 4096 && *separation >= 0 && *salt >= 0,
                "invalid random spread codec parameters",
            )?;
            Ok((*spacing, *separation, *salt, extras))
        }
        crate::worldgen::StructurePlacement::ConcentricRings { .. } => Err(fail(
            "concentric rings need native preferred-biome search and ring state",
        )),
    }
}
fn optional_str<'a>(
    extras: &'a BTreeMap<String, serde_json::Value>,
    key: &str,
    default: &'a str,
) -> AssetResult<&'a str> {
    match extras.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().ok_or_else(|| fail(format!("invalid {key}"))),
    }
}
/// RandomSpreadStructurePlacement.getPotentialStructureChunk. This is a
/// spacing-grid candidate, not an accepted structure start. The pinned set
/// asset controls spacing, separation, salt and spread type; no fixture
/// coordinates or hardcoded structure names enter the calculation.
pub fn random_spread_candidate(
    placement: &crate::worldgen::StructurePlacement,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<[i32; 2]> {
    let (spacing, separation, salt, extras) = random_spread_parameters(placement)?;
    let (rx, rz) = (cx.div_euclid(spacing), cz.div_euclid(spacing));
    let mut r = LegacyStructureRandom::salted(seed, rx, rz, salt);
    let width = spacing - separation;
    let kind = optional_str(extras, "spread_type", "linear")?;
    let mut offset = || -> AssetResult<i32> {
        match kind {
            "linear" => r.int(width),
            "triangular" => Ok((r.int(width)? + r.int(width)?) / 2),
            other => Err(fail(format!("unknown random spread {other}"))),
        }
    };
    Ok([
        rx.wrapping_mul(spacing).wrapping_add(offset()?),
        rz.wrapping_mul(spacing).wrapping_add(offset()?),
    ])
}
fn passes_frequency(
    seed: i64,
    cx: i32,
    cz: i32,
    salt: i32,
    extras: &BTreeMap<String, serde_json::Value>,
) -> AssetResult<bool> {
    let frequency = match extras.get("frequency") {
        None => 1.0,
        Some(v) => v
            .as_f64()
            .ok_or_else(|| fail("invalid placement frequency"))? as f32,
    };
    require(
        (0.0..=1.0).contains(&frequency),
        "placement frequency outside codec",
    )?;
    let method = optional_str(extras, "frequency_reduction_method", "default")?;
    if frequency >= 1.0 {
        return Ok(true);
    }
    match method {
        // The bytecode supplies (salt, chunkX, chunkZ) to setLargeFeatureWithSalt
        // in this reducer, unlike the legacy reducer's explicit coordinates.
        "default" => Ok(LegacyStructureRandom::salted(seed, salt, cx, cz).float() < frequency),
        "legacy_type_1" => {
            let x = cx >> 4;
            let z = cz >> 4;
            let mut r = LegacyStructureRandom::seeded(i64::from(x ^ z.wrapping_shl(4)) ^ seed);
            r.bits(32);
            Ok(r.int((1.0 / frequency) as i32)? == 0)
        }
        "legacy_type_2" => {
            Ok(LegacyStructureRandom::salted(seed, cx, cz, 10387320).float() < frequency)
        }
        "legacy_type_3" => {
            Ok(LegacyStructureRandom::feature(seed, cx, cz).double() < f64::from(frequency))
        }
        other => Err(fail(format!("unknown frequency reducer {other}"))),
    }
}
/// Concrete isStructureChunk stage for official random-spread sets, including
/// frequency reduction and exclusion-zone checks of other sets. This
/// deliberately stops before weighted structure choice, generation-point
/// validation, biome tags, piece generation and publication. Concentric
/// rings require the separate native biome search, so they return an error
/// rather than a fabricated unadjusted stronghold location.
pub fn is_random_spread_structure_chunk(
    assets: &WorldgenAssets,
    set: &str,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<bool> {
    fn recurse(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        require(
            visiting.insert(set.to_owned()),
            "cyclic structure placement exclusion",
        )?;
        let result = check(assets, set, seed, cx, cz, visiting);
        visiting.remove(set);
        result
    }
    fn check(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        let placement = &assets
            .structure_sets
            .get(set)
            .ok_or_else(|| fail(format!("missing structure set {set}")))?
            .placement;
        let (_, _, salt, extras) = random_spread_parameters(placement)?;
        if random_spread_candidate(placement, seed, cx, cz)? != [cx, cz]
            || !passes_frequency(seed, cx, cz, salt, extras)?
        {
            return Ok(false);
        }
        if let Some(v) = extras.get("exclusion_zone") {
            let zone = v
                .as_object()
                .ok_or_else(|| fail("invalid exclusion zone"))?;
            let other = zone
                .get("other_set")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| fail("missing exclusion other_set"))?;
            let n = zone
                .get("chunk_count")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| fail("missing exclusion chunk_count"))?;
            require((1..=16).contains(&n), "exclusion radius outside codec")?;
            let (x, z) = (i64::from(cx), i64::from(cz));
            let (lo_x, hi_x, lo_z, hi_z) = (x - n, x + n, z - n, z + n);
            let other_placement = &assets.structure_sets.get(other)
                .ok_or_else(|| fail(format!("missing structure set {other}")))?.placement;
            let spacing = i64::from(random_spread_parameters(other_placement)?.0);
            // ChunkGeneratorStructureState.hasStructureChunkInRange tests an
            // inclusive square. A RandomSpread placement has exactly one
            // potential chunk in each grid cell, so all other chunks in
            // that cell cannot satisfy isPlacementChunk. Visit only these
            // exact candidates, including cells intersecting negative edges.
            // Preserve the original checked traversal at integer overflow.
            if [lo_x, hi_x, lo_z, hi_z].iter().all(|&v| i32::try_from(v).is_ok()) {
                for rx in lo_x.div_euclid(spacing)..=hi_x.div_euclid(spacing) {
                    for rz in lo_z.div_euclid(spacing)..=hi_z.div_euclid(spacing) {
                        let [px,pz] = random_spread_candidate(other_placement, seed,
                            narrow((rx*spacing).max(lo_x))?, narrow((rz*spacing).max(lo_z))?)?;
                        if (lo_x..=hi_x).contains(&i64::from(px)) && (lo_z..=hi_z).contains(&i64::from(pz))
                            && i64::from(px).div_euclid(spacing)==rx && i64::from(pz).div_euclid(spacing)==rz
                            && recurse(assets, other, seed, px, pz, visiting)? {
                            return Ok(false);
                        }
                    }
                }
            } else {
                for nx in lo_x..=hi_x {
                    for nz in lo_z..=hi_z {
                        if recurse(assets, other, seed, narrow(nx)?, narrow(nz)?, visiting)? {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    }
    recurse(assets, set, seed, cx, cz, &mut BTreeSet::new())
}

type JsonValue = serde_json::Value;
fn field<'a>(m: &'a BTreeMap<String, JsonValue>, key: &str) -> AssetResult<&'a JsonValue> {
    m.get(key)
        .ok_or_else(|| fail(format!("missing carver parameter {key}")))
}
fn json_field<'a>(v: &'a JsonValue, key: &str) -> AssetResult<&'a JsonValue> {
    v.get(key)
        .ok_or_else(|| fail(format!("missing carver/provider field {key}")))
}
fn int_json(v: &JsonValue) -> AssetResult<i32> {
    narrow(v.as_i64().ok_or_else(|| fail("expected carver integer"))?)
}
fn float_json(v: &JsonValue) -> AssetResult<f32> {
    let n = v.as_f64().ok_or_else(|| fail("expected carver float"))? as f32;
    require(n.is_finite(), "nonfinite carver parameter")?;
    Ok(n)
}
fn provider_type(v: &JsonValue) -> AssetResult<&str> {
    json_field(v, "type")?
        .as_str()
        .ok_or_else(|| fail("invalid provider type"))
}
#[derive(Debug, Clone, Copy)]
enum CarverFloat {
    Constant(f32),
    Uniform { min: f32, max: f32 },
    Trapezoid { min: f32, max: f32, plateau: f32 },
}
impl CarverFloat {
    fn parse(v: &JsonValue) -> AssetResult<Self> {
        if v.is_number() {
            return Ok(Self::Constant(float_json(v)?));
        }
        match provider_type(v)? {
            "minecraft:uniform" => {
                let min = float_json(json_field(v, "min_inclusive")?)?;
                let max = float_json(json_field(v, "max_exclusive")?)?;
                require(min <= max, "inverted uniform float provider")?;
                Ok(Self::Uniform { min, max })
            }
            "minecraft:trapezoid" => {
                let min = float_json(json_field(v, "min")?)?;
                let max = float_json(json_field(v, "max")?)?;
                let plateau = float_json(json_field(v, "plateau")?)?;
                require(
                    max >= min && plateau >= 0.0 && plateau <= max - min,
                    "invalid trapezoid provider",
                )?;
                Ok(Self::Trapezoid { min, max, plateau })
            }
            other => Err(fail(format!(
                "unsupported official carver float provider {other}"
            ))),
        }
    }
    fn sample(self, r: &mut LegacyStructureRandom) -> f32 {
        match self {
            Self::Constant(v) => v,
            Self::Uniform { min, max } => r.float() * (max - min) + min,
            Self::Trapezoid { min, max, plateau } => {
                let span = max - min;
                let a = (span - plateau) / 2.0;
                let b = span - a;
                min + r.float() * b + r.float() * a
            }
        }
    }
}
#[derive(Debug, Clone, Copy)]
enum CarverCount {
    Constant(i32),
    VeryBiasedToBottom { min: i32, max: i32 },
}
impl CarverCount {
    fn parse(v: &JsonValue) -> AssetResult<Self> {
        if v.is_number() {
            let n = int_json(v)?;
            require(n >= 0, "negative carver count")?;
            return Ok(Self::Constant(n));
        }
        match provider_type(v)? {
            "minecraft:very_biased_to_bottom" => {
                let min = int_json(json_field(v, "min_inclusive")?)?;
                let max = int_json(json_field(v, "max_inclusive")?)?;
                require(
                    min >= 0 && max >= min && max - min < i32::MAX,
                    "invalid cave count interval",
                )?;
                Ok(Self::VeryBiasedToBottom { min, max })
            }
            other => Err(fail(format!("unsupported carver count provider {other}"))),
        }
    }
    fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
        match self {
            Self::Constant(n) => Ok(n),
            Self::VeryBiasedToBottom { min, max } => {
                let i = r.int(max - min + 1)?;
                let j = r.int(i + 1)?;
                Ok(min + r.int(j + 1)?)
            }
        }
    }
}
fn height_anchor(v: &JsonValue, min_y: i32, height: i32) -> AssetResult<i32> {
    let m = v.as_object().ok_or_else(|| fail("invalid height anchor"))?;
    require(m.len() == 1, "height anchor must contain one key")?;
    if let Some(v) = m.get("absolute") {
        return int_json(v);
    }
    if let Some(v) = m.get("above_bottom") {
        return narrow(i64::from(min_y) + i64::from(int_json(v)?));
    }
    if let Some(v) = m.get("below_top") {
        return narrow(i64::from(min_y) + i64::from(height) - 1 - i64::from(int_json(v)?));
    }
    Err(fail("unknown height anchor"))
}
#[derive(Debug, Clone, Copy)]
struct CarverHeight {
    min: i32,
    max: i32,
}
impl CarverHeight {
    fn parse(v: &JsonValue, min_y: i32, height: i32) -> AssetResult<Self> {
        require(
            provider_type(v)? == "minecraft:uniform",
            "unsupported carver height provider",
        )?;
        let min = height_anchor(json_field(v, "min_inclusive")?, min_y, height)?;
        let max = height_anchor(json_field(v, "max_inclusive")?, min_y, height)?;
        require(
            max >= min && i64::from(max) - i64::from(min) < i64::from(i32::MAX),
            "invalid carver height range",
        )?;
        Ok(Self { min, max })
    }
    fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
        Ok(self.min + r.int(self.max - self.min + 1)?)
    }
}
#[derive(Debug, Clone)]
struct CaveConfig {
    height: CarverHeight,
    count: CarverCount,
    thickness: CarverFloat,
    weird: bool,
    room_vertical: CarverFloat,
    horizontal: CarverFloat,
    vertical: CarverFloat,
    start_vertical: CarverFloat,
    floor: CarverFloat,
}
impl CaveConfig {
    fn parse(c: &crate::worldgen::CarverDefinition, min_y: i32, height: i32) -> AssetResult<Self> {
        let p = &c.parameters;
        let float = |key| CarverFloat::parse(field(p, key)?);
        Ok(Self {
            height: CarverHeight::parse(field(p, "y")?, min_y, height)?,
            count: CarverCount::parse(field(p, "count")?)?,
            thickness: float("thickness")?,
            weird: p
                .get("weird_thickness_bias")
                .map(|v| v.as_bool().ok_or_else(|| fail("invalid thickness bias")))
                .transpose()?
                .unwrap_or(false),
            room_vertical: float("room_vertical_radius_multiplier")?,
            horizontal: float("horizontal_radius_multiplier")?,
            vertical: float("vertical_radius_multiplier")?,
            start_vertical: p
                .get("start_vertical_radius_multiplier")
                .map(CarverFloat::parse)
                .transpose()?
                .unwrap_or(CarverFloat::Constant(1.0)),
            floor: float("floor_level")?,
        })
    }
    fn thickness(&self, r: &mut LegacyStructureRandom) -> AssetResult<f32> {
        let mut t = self.thickness.sample(r);
        if self.weird && r.int(10)? == 0 {
            t *= r.float() * r.float() * 3.0 + 1.0;
        }
        Ok(t)
    }
    fn carve(
        &self,
        mask: &mut P1CarvingMask,
        r: &mut LegacyStructureRandom,
        source: [i32; 2],
    ) -> AssetResult<()> {
        let range = (CARVER_RANGE * 2 - 1) * 16;
        let count = self.count.sample(r)?;
        for _ in 0..count {
            let center = [
                f64::from(narrow(i64::from(source[0]) * 16 + i64::from(r.int(16)?))?),
                f64::from(self.height.sample(r)?),
                f64::from(narrow(i64::from(source[1]) * 16 + i64::from(r.int(16)?))?),
            ];
            let horizontal = f64::from(self.horizontal.sample(r));
            let vertical = f64::from(self.vertical.sample(r));
            let start_vertical = f64::from(self.start_vertical.sample(r));
            let floor = f64::from(self.floor.sample(r));
            let mut tunnels = 1;
            if r.int(4)? == 0 {
                let scale = f64::from(self.room_vertical.sample(r));
                let thickness = 1.0 + r.float() * 6.0;
                let radius =
                    1.5 + f64::from(mc_sin(f64::from(std::f32::consts::FRAC_PI_2)) * thickness);
                mask.carve_ellipsoid(
                    [center[0] + 1.0, center[1], center[2]],
                    radius,
                    radius * scale,
                    EllipsoidShape::Cave { floor },
                )?;
                tunnels += r.int(4)?;
            }
            for _ in 0..tunnels {
                let yaw = r.float() * std::f32::consts::TAU;
                let pitch = (r.float() - 0.5) / 4.0;
                let thickness = self.thickness(r)?;
                let steps = range - r.int(range / 4)?;
                CaveTunnel {
                    center,
                    horizontal,
                    vertical,
                    thickness,
                    yaw,
                    pitch,
                    step: 0,
                    end: steps,
                    vertical_scale: start_vertical,
                    floor,
                }
                .carve(mask, r.long())?;
            }
        }
        Ok(())
    }
}
const CARVER_RANGE: i32 = 4;
/// Mth uses double-coordinate 65536-element trig lookup: quantize to the
/// actual table index before evaluating its float sample.
fn mc_trig(radians: f64, cosine: bool) -> f32 {
    let phase = if cosine { 16384.0 } else { 0.0 };
    let index = ((radians * 10430.378350470453 + phase) as i64) & 65535;
    (index as f64 / 10430.378350470453).sin() as f32
}
fn mc_cos(v: f64) -> f32 {
    mc_trig(v, true)
}
fn mc_sin(v: f64) -> f32 {
    mc_trig(v, false)
}
fn can_reach(mask: &P1CarvingMask, center: [f64; 3], step: i32, end: i32, thickness: f32) -> bool {
    let x = center[0] - f64::from(mask.chunk_x * 16 + 8);
    let z = center[2] - f64::from(mask.chunk_z * 16 + 8);
    let remaining = f64::from(end - step);
    let reach = f64::from(thickness + 2.0 + 16.0);
    x * x + z * z - remaining * remaining <= reach * reach
}
#[derive(Debug, Clone, Copy)]
struct CaveTunnel {
    center: [f64; 3],
    horizontal: f64,
    vertical: f64,
    thickness: f32,
    yaw: f32,
    pitch: f32,
    step: i32,
    end: i32,
    vertical_scale: f64,
    floor: f64,
}
impl CaveTunnel {
    fn carve(mut self, mask: &mut P1CarvingMask, seed: i64) -> AssetResult<()> {
        let mut r = LegacyStructureRandom::seeded(seed);
        let branch = r.int(self.end / 2)? + self.end / 4;
        let gentle = r.int(6)? == 0;
        let (mut yaw_delta, mut pitch_delta) = (0.0f32, 0.0f32);
        for step in self.step..self.end {
            let radius = 1.5
                + f64::from(
                    mc_sin(f64::from(
                        std::f32::consts::PI * step as f32 / self.end as f32,
                    )) * self.thickness,
                );
            let vertical = radius * self.vertical_scale;
            let cos_pitch = mc_cos(f64::from(self.pitch));
            self.center[0] += f64::from(mc_cos(f64::from(self.yaw)) * cos_pitch);
            self.center[1] += f64::from(mc_sin(f64::from(self.pitch)));
            self.center[2] += f64::from(mc_sin(f64::from(self.yaw)) * cos_pitch);
            self.pitch *= if gentle { 0.92 } else { 0.7 };
            self.pitch += pitch_delta * 0.1;
            self.yaw += yaw_delta * 0.1;
            pitch_delta *= 0.9;
            yaw_delta *= 0.75;
            pitch_delta += (r.float() - r.float()) * r.float() * 2.0;
            yaw_delta += (r.float() - r.float()) * r.float() * 4.0;
            if step == branch && self.thickness > 1.0 {
                let left_seed = r.long();
                let left_thickness = r.float() * 0.5 + 0.5;
                Self {
                    thickness: left_thickness,
                    yaw: self.yaw - std::f32::consts::FRAC_PI_2,
                    pitch: self.pitch / 3.0,
                    step,
                    vertical_scale: 1.0,
                    ..self
                }
                .carve(mask, left_seed)?;
                let right_seed = r.long();
                let right_thickness = r.float() * 0.5 + 0.5;
                Self {
                    thickness: right_thickness,
                    yaw: self.yaw + std::f32::consts::FRAC_PI_2,
                    pitch: self.pitch / 3.0,
                    step,
                    vertical_scale: 1.0,
                    ..self
                }
                .carve(mask, right_seed)?;
                return Ok(());
            }
            if r.int(4)? == 0 {
                continue;
            }
            if !can_reach(mask, self.center, step, self.end, self.thickness) {
                return Ok(());
            }
            mask.carve_ellipsoid(
                self.center,
                radius * self.horizontal,
                vertical * self.vertical,
                EllipsoidShape::Cave { floor: self.floor },
            )?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
struct CanyonConfig {
    height: CarverHeight,
    rotation: CarverFloat,
    y_scale: CarverFloat,
    thickness: CarverFloat,
    distance: CarverFloat,
    horizontal: CarverFloat,
    width_smoothness: i32,
    vertical_default: f32,
    vertical_center: f32,
}
impl CanyonConfig {
    fn parse(c: &crate::worldgen::CarverDefinition, min_y: i32, height: i32) -> AssetResult<Self> {
        let p = &c.parameters;
        let shape = field(p, "shape")?;
        let float = |key| CarverFloat::parse(json_field(shape, key)?);
        let smooth = int_json(json_field(shape, "width_smoothness")?)?;
        require(smooth > 0, "invalid canyon width smoothness")?;
        Ok(Self {
            height: CarverHeight::parse(field(p, "y")?, min_y, height)?,
            rotation: CarverFloat::parse(field(p, "vertical_rotation")?)?,
            y_scale: float("y_scale")?,
            thickness: float("thickness")?,
            distance: float("distance_factor")?,
            horizontal: float("horizontal_radius_factor")?,
            width_smoothness: smooth,
            vertical_default: float_json(json_field(shape, "vertical_radius_default_factor")?)?,
            vertical_center: float_json(json_field(shape, "vertical_radius_center_factor")?)?,
        })
    }
    fn carve(
        &self,
        mask: &mut P1CarvingMask,
        r: &mut LegacyStructureRandom,
        source: [i32; 2],
        min_y: i32,
        height: i32,
    ) -> AssetResult<()> {
        let mut center = [
            f64::from(narrow(i64::from(source[0]) * 16 + i64::from(r.int(16)?))?),
            f64::from(self.height.sample(r)?),
            f64::from(narrow(i64::from(source[1]) * 16 + i64::from(r.int(16)?))?),
        ];
        let mut yaw = r.float() * std::f32::consts::TAU;
        let mut pitch = self.rotation.sample(r);
        let scale = f64::from(self.y_scale.sample(r));
        let thickness = self.thickness.sample(r);
        let end = (((CARVER_RANGE * 2 - 1) * 16) as f32 * self.distance.sample(r)) as i32;
        let mut r = LegacyStructureRandom::seeded(r.long());
        let mut factors = Vec::with_capacity(height as usize);
        let mut width = 1.0f32;
        for y in 0..height {
            if y == 0 || r.int(self.width_smoothness)? == 0 {
                width = 1.0 + r.float() * r.float();
            }
            factors.push(width * width);
        }
        let (mut yaw_delta, mut pitch_delta) = (0.0f32, 0.0f32);
        for step in 0..end {
            let base = 1.5
                + f64::from(
                    mc_sin(f64::from(step as f32 * std::f32::consts::PI / end as f32)) * thickness,
                );
            let horizontal = base * f64::from(self.horizontal.sample(&mut r));
            let ratio = 1.0 - (0.5 - step as f32 / end as f32).abs() * 2.0;
            let vfactor = self.vertical_default + self.vertical_center * ratio;
            let vertical = f64::from(vfactor) * (base * scale) * f64::from(r.float() * 0.25 + 0.75);
            let cos_pitch = mc_cos(f64::from(pitch));
            center[0] += f64::from(mc_cos(f64::from(yaw)) * cos_pitch);
            center[1] += f64::from(mc_sin(f64::from(pitch)));
            center[2] += f64::from(mc_sin(f64::from(yaw)) * cos_pitch);
            pitch *= 0.7;
            pitch += pitch_delta * 0.05;
            yaw += yaw_delta * 0.05;
            pitch_delta *= 0.8;
            yaw_delta *= 0.5;
            pitch_delta += (r.float() - r.float()) * r.float() * 2.0;
            yaw_delta += (r.float() - r.float()) * r.float() * 4.0;
            if r.int(4)? == 0 {
                continue;
            }
            if !can_reach(mask, center, step, end, thickness) {
                return Ok(());
            }
            mask.carve_ellipsoid(
                center,
                horizontal,
                vertical,
                EllipsoidShape::Canyon {
                    generation_min_y: min_y,
                    width_factors: &factors,
                },
            )?;
        }
        Ok(())
    }
}
/// Actual carver shape geometries are common to Overworld and Nether.
/// The source seed follows generateCarvers: world seed plus ordered
/// biome carver ordinal, followed by setLargeFeatureSeed(source chunk).
#[derive(Debug, Clone, Copy)]
pub struct CarverSourceInput {
    pub world_seed: i64,
    pub ordinal: usize,
    pub source: [i32; 2],
    pub generation_min_y: i32,
    pub generation_height: i32,
}

pub fn carve_configured_source(
    assets: &WorldgenAssets,
    name: &str,
    input: CarverSourceInput,
    mask: &mut P1CarvingMask,
) -> AssetResult<bool> {
    let CarverSourceInput { world_seed, ordinal, source, generation_min_y, generation_height } = input;
    require(
        generation_height > 0 && generation_height <= 4064,
        "invalid worldgen carver height",
    )?;
    let definition = assets
        .carvers
        .get(name)
        .ok_or_else(|| fail(format!("unknown configured carver {name}")))?;
    let mut r = LegacyStructureRandom::feature(
        world_seed.wrapping_add(ordinal as i64),
        source[0],
        source[1],
    );
    if r.float() > definition.probability as f32 {
        return Ok(false);
    }
    match definition.kind.as_str() {
        "minecraft:cave" => CaveConfig::parse(definition, generation_min_y, generation_height)?
            .carve(mask, &mut r, source)?,
        "minecraft:canyon" => CanyonConfig::parse(definition, generation_min_y, generation_height)?
            .carve(mask, &mut r, source, generation_min_y, generation_height)?,
        other => return Err(fail(format!("unsupported configured carver {other}"))),
    }
    Ok(true)
}
/// Fresh Overworld generation visits the 17x17 source chunks, using each
/// source chunk's actual biome-selected carver list in registry order.
pub(crate) fn generate_overworld_carving_mask(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    cx: i32,
    cz: i32,
) -> AssetResult<P1CarvingMask> {
    let assets = generator.assets();
    let settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .ok_or_else(|| fail("missing Overworld settings"))?;
    // Fresh non-retrogen mask: minGenY+1, maxGenY-7.
    let min = settings.min_y + 1;
    let max = settings.min_y + settings.height - 1 - 7;
    let mut mask = P1CarvingMask::new(cx, cz, min, max)?;
    for dx in -8..=8 {
        for dz in -8..=8 {
            let source = [
                cx.checked_add(dx)
                    .ok_or_else(|| fail("source chunk X overflow"))?,
                cz.checked_add(dz)
                    .ok_or_else(|| fail("source chunk Z overflow"))?,
            ];
            let biome = generator.sample_biome(
                narrow(i64::from(source[0]) * 4)?,
                0,
                narrow(i64::from(source[1]) * 4)?,
            )?;
            let config = &assets
                .biomes
                .get(biome)
                .ok_or_else(|| fail("missing actual source biome"))?
                .carvers;
            match config {
                crate::worldgen::HolderSet::Ids(names) => {
                    for (ordinal, name) in names.iter().enumerate() {
                        carve_configured_source(
                            assets,
                            name,
                            CarverSourceInput {
                                world_seed: generator.seed(),
                                ordinal,
                                source,
                                generation_min_y: settings.min_y,
                                generation_height: settings.height,
                            },
                            &mut mask,
                        )?;
                    }
                }
                crate::worldgen::HolderSet::Tag(tag) => {
                    return Err(fail(format!("unresolved carver holder tag {tag}")));
                }
            }
        }
    }
    Ok(mask)
}

fn resolved_biome_ids(
    assets: &WorldgenAssets,
    set: &crate::worldgen::HolderSet,
) -> AssetResult<BTreeSet<String>> {
    match set {
        crate::worldgen::HolderSet::Ids(ids) => {
            for id in ids {
                require(
                    assets.biomes.contains_key(id),
                    "unknown biome in holder set",
                )?;
            }
            Ok(ids.iter().cloned().collect())
        }
        crate::worldgen::HolderSet::Tag(tag) => assets
            .biome_tags
            .get(tag.strip_prefix('#').unwrap_or(tag))
            .cloned()
            .ok_or_else(|| fail(format!("unresolved biome tag {tag}"))),
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingPlacement {
    pub initial_chunk: [i32; 2],
    pub chosen_chunk: [i32; 2],
    pub preferred_biome_found: bool,
}
/// ConcentricRingsStructurePlacement in the normal (not flat) generator.
/// The ring RNG is forked once per candidate just as Java's asynchronous
/// biome tasks are; the preferred-biome search uses actual resolved tags
/// and samples the complete quart square in Z-then-X reservoir order.
/// Fallback to initial position only when no eligible biome exists.
pub fn concentric_ring_placements(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    set: &str,
) -> AssetResult<Vec<RingPlacement>> {
    concentric_ring_placements_near(generator,set,None)
}
/// Search only initial positions that can move into the requested chunk
/// region. The official 112-block quart search centered at initial*16+8
/// can move a start at most seven chunks on either axis; retain the full
/// ring RNG draw sequence even when an independent biome task is skipped.
fn concentric_ring_placements_near(
    generator:&crate::worldgen::OverworldGenerator<'_>,set:&str,
    wanted:Option<([i32;2],[i32;2])>,
)->AssetResult<Vec<RingPlacement>>{
    let (candidates,preferred)=concentric_ring_candidates(generator,set)?;
    candidates.into_iter().filter(|(initial,_)|wanted.is_none_or(|(lo,hi)|(0..2).all(|i|i64::from(initial[i])+7>=i64::from(lo[i])
        &&i64::from(initial[i])-7<=i64::from(hi[i]))))
        .map(|(initial,search_seed)|resolve_concentric_ring_candidate(generator,initial,search_seed,&preferred)).collect()
}

type ConcentricRingCandidates = (Vec<([i32;2],i64)>, BTreeSet<String>);

/// Independent candidate tasks receive a forked RNG seed before biome
/// sampling. Keep their original slot order and every original RNG draw.
fn concentric_ring_candidates(
    generator:&crate::worldgen::OverworldGenerator<'_>,set:&str,
)->AssetResult<ConcentricRingCandidates>{
    let assets = generator.assets();
    let p = &assets
        .structure_sets
        .get(set)
        .ok_or_else(|| fail("unknown concentric ring set"))?
        .placement;
    let crate::worldgen::StructurePlacement::ConcentricRings {
        distance,
        spread,
        count,
        preferred_biomes,
        ..
    } = p
    else {
        return Err(fail("set does not use concentric rings"));
    };
    let (distance, mut spread, count) = (*distance, *spread, *count);
    require(
        distance > 0 && spread > 0 && count > 0,
        "invalid ring placement parameters",
    )?;
    let preferred = resolved_biome_ids(assets, preferred_biomes)?;
    let mut r = LegacyStructureRandom::seeded(generator.seed());
    let mut angle = r.double() * std::f64::consts::PI * 2.0;
    let mut ring = 0i32;
    let mut ring_slot = 0i32;
    let mut result = Vec::with_capacity(count as usize);
    for slot in 0..count {
        let radius = f64::from(4 * distance + distance * ring * 6)
            + (r.double() - 0.5) * (f64::from(distance) * 2.5);
        let initial = [
            (angle.cos() * radius + 0.5).floor() as i32,
            (angle.sin() * radius + 0.5).floor() as i32,
        ];
        result.push((initial,r.long()));
        angle += std::f64::consts::TAU / f64::from(spread);
        ring_slot += 1;
        if ring_slot == spread {
            ring += 1;
            ring_slot = 0;
            spread = (spread + 2 * spread / (ring + 1)).min(count - slot);
            angle += r.double() * std::f64::consts::PI * 2.0;
        }
    }
    Ok((result,preferred))
}
fn resolve_concentric_ring_candidate(
    generator:&crate::worldgen::OverworldGenerator<'_>,initial:[i32;2],search_seed:i64,
    preferred:&BTreeSet<String>,
)->AssetResult<RingPlacement>{
    let mut search=LegacyStructureRandom::seeded(search_seed);
    let origin=[narrow(i64::from(initial[0])*16+8)?,0,narrow(i64::from(initial[1])*16+8)?];
    let matching=generator.preferred_biome_quart_square(origin,112,preferred)?;
    let mut selected=None;
    for (index,block) in matching.into_iter().enumerate(){
        if selected.is_none()||search.int(narrow(index as i64+1)?)?==0{selected=Some(block);}
    }
    let chosen=selected.map_or(initial,|p|[p[0].div_euclid(16),p[2].div_euclid(16)]);
    Ok(RingPlacement{initial_chunk:initial,chosen_chunk:chosen,preferred_biome_found:selected.is_some()})
}
/// In official createStructures the selection entries are attempted in
/// weighted-without-replacement order per chunk. This result is only the
/// attempt order; a real structure-generation result must determine which
/// candidate succeeds before a start can be recorded.
pub fn weighted_structure_attempt_order(
    assets: &WorldgenAssets,
    set: &str,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<Vec<String>> {
    let mut entries = assets
        .structure_sets
        .get(set)
        .ok_or_else(|| fail(format!("unknown structure set {set}")))?
        .structures
        .clone();
    let mut total = entries.iter().try_fold(0i32, |sum, (_, w)| {
        sum.checked_add(*w)
            .ok_or_else(|| fail("structure weight overflow"))
    })?;
    let mut r = LegacyStructureRandom::feature(seed, cx, cz);
    let mut out = Vec::with_capacity(entries.len());
    while !entries.is_empty() {
        let mut index = r.int(total)?;
        let i = entries
            .iter()
            .position(|(_, w)| {
                index -= *w;
                index < 0
            })
            .ok_or_else(|| fail("invalid structure weight"))?;
        let (id, w) = entries.remove(i);
        total -= w;
        out.push(id);
    }
    Ok(out)
}

fn block_position_seed(p: [i32; 3]) -> i64 {
    let n = i64::from(p[0].wrapping_mul(3129871))
        ^ i64::from(p[2]).wrapping_mul(116129781)
        ^ i64::from(p[1]);
    n.wrapping_mul(n)
        .wrapping_mul(42317861)
        .wrapping_add(n.wrapping_mul(11))
        >> 16
}
fn positional_legacy(seed: i64, p: [i32; 3]) -> LegacyStructureRandom {
    LegacyStructureRandom::seeded(
        LegacyStructureRandom::seeded(seed).long() ^ block_position_seed(p),
    )
}
fn json_string<'a>(v: &'a JsonValue, key: &str) -> AssetResult<&'a str> {
    json_field(v, key)?
        .as_str()
        .ok_or_else(|| fail(format!("invalid {key} string")))
}
fn weighted_json_choice<'a>(
    v: &'a JsonValue,
    r: &mut LegacyStructureRandom,
) -> AssetResult<&'a JsonValue> {
    let list = v.as_array().ok_or_else(|| fail("invalid weighted list"))?;
    let total = list.iter().try_fold(0i32, |sum, e| {
        let w = int_json(json_field(e, "weight")?)?;
        require(w > 0, "nonpositive alias weight")?;
        sum.checked_add(w)
            .ok_or_else(|| fail("alias weight overflow"))
    })?;
    let mut index = r.int(total)?;
    for e in list {
        index -= int_json(json_field(e, "weight")?)?;
        if index < 0 {
            return json_field(e, "data");
        }
    }
    Err(fail("weighted alias selection failed"))
}
/// Official per-start PoolAliasLookup using the world's legacy positional
/// random fork. The group binding consumes one weighted RNG choice and then
/// resolves the selected child bindings in order.
pub fn resolve_pool_aliases(
    assets: &WorldgenAssets,
    structure: &str,
    seed: i64,
    start: [i32; 3],
) -> AssetResult<BTreeMap<String, String>> {
    let def = assets
        .structures
        .get(structure)
        .ok_or_else(|| fail("unknown structure for aliases"))?;
    let Some(bindings) = def.parameters.get("pool_aliases") else {
        return Ok(BTreeMap::new());
    };
    let list = bindings
        .as_array()
        .ok_or_else(|| fail("invalid pool_aliases"))?;
    let mut r = positional_legacy(seed, start);
    let mut out = BTreeMap::new();
    fn bind(
        assets: &WorldgenAssets,
        b: &JsonValue,
        r: &mut LegacyStructureRandom,
        out: &mut BTreeMap<String, String>,
    ) -> AssetResult<()> {
        let (alias, target) = match json_string(b, "type")? {
            "minecraft:direct" => (json_string(b, "alias")?, json_string(b, "target")?),
            "minecraft:random" => (
                json_string(b, "alias")?,
                weighted_json_choice(json_field(b, "targets")?, r)?
                    .as_str()
                    .ok_or_else(|| fail("invalid random alias target"))?,
            ),
            "minecraft:random_group" => {
                let group = weighted_json_choice(json_field(b, "groups")?, r)?
                    .as_array()
                    .ok_or_else(|| fail("invalid weighted alias group"))?;
                for child in group {
                    bind(assets, child, r, out)?;
                }
                return Ok(());
            }
            other => return Err(fail(format!("unknown pool alias binding {other}"))),
        };
        require(
            assets.pools.contains_key(target),
            "pool alias target missing from pinned registry",
        )?;
        require(
            out.insert(alias.to_owned(), target.to_owned()).is_none(),
            "duplicate pool alias",
        )?;
        Ok(())
    }
    for b in list {
        bind(assets, b, &mut r, &mut out)?;
    }
    Ok(out)
}
fn template_random_int(random: &mut TemplatePlacementRandom, bound: i32) -> AssetResult<i32> {
    require(bound > 0, "nonpositive template RNG bound")?;
    match random {
        TemplatePlacementRandom::Xoroshiro(r) => Ok(r.next_bounded(bound as u32)? as i32),
        TemplatePlacementRandom::Legacy { state } => {
            let mut r = LegacyStructureRandom { state: *state };
            let v = r.int(bound)?;
            *state = r.state;
            Ok(v)
        }
    }
}
/// Weighted flattened pool, as StructureTemplatePool.getRandomTemplate uses.
/// The actual pool alias lookup is single-hop. An empty pool yields the
/// registered empty element, not a substitute template.
pub fn choose_pool_element(
    assets: &WorldgenAssets,
    pool: &str,
    aliases: &BTreeMap<String, String>,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<crate::worldgen::PoolElement> {
    let id = aliases.get(pool).map_or(pool, String::as_str);
    let elements = &assets
        .pools
        .get(id)
        .ok_or_else(|| fail(format!("missing template pool {id}")))?
        .elements;
    if elements.is_empty() {
        return Ok(crate::worldgen::PoolElement::Empty);
    }
    let total = elements.iter().try_fold(0i32, |sum, (w, _)| {
        sum.checked_add(*w)
            .ok_or_else(|| fail("pool weight overflow"))
    })?;
    let mut n = template_random_int(random, total)?;
    for (weight, e) in elements {
        n -= *weight;
        if n < 0 {
            return Ok(e.clone());
        }
    }
    Err(fail("weighted pool choice failed"))
}
/// Actual weighted expansion and Java Fisher-Yates order for child/fallback
/// candidates. Duplicates are important: do not deduplicate the pool.
pub fn shuffled_pool_elements(
    assets: &WorldgenAssets,
    pool: &str,
    aliases: &BTreeMap<String, String>,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<Vec<crate::worldgen::PoolElement>> {
    let id = aliases.get(pool).map_or(pool, String::as_str);
    let src = &assets
        .pools
        .get(id)
        .ok_or_else(|| fail(format!("missing template pool {id}")))?
        .elements;
    let mut indices = Vec::new();
    for (i, (weight, _)) in src.iter().enumerate() {
        require(*weight > 0, "invalid pool weight")?;
        indices.extend(std::iter::repeat_n(i, *weight as usize));
    }
    for n in (2..=indices.len()).rev() {
        let j = template_random_int(random, narrow(n as i64)?)? as usize;
        indices.swap(n - 1, j);
    }
    Ok(indices.into_iter().map(|i| src[i].1.clone()).collect())
}
#[derive(Debug, Clone)]
pub struct DeferredPoolFeature {
    pub feature: String,
    pub position: [i32; 3],
    pub target_chunk: [i32; 2],
    pub random_at_deferred: TemplatePlacementRandom,
}
/// Owned, already-generated chunk values used by a structure-piece stage.
/// All processor world reads use these actual values. Missing adjacent
/// chunks fail closed instead of inventing AIR or a flat height. Generic
/// entities, block-entity payloads and neighbour updates remain explicit
/// sidecars for the later publication owner.
#[derive(Debug, Default)]
pub struct GeneratedStructureRegion {
    pub chunks: BTreeMap<[i32; 2], crate::anvil::DecodedChunk>,
    /// Actual accumulated writes, not a receipt. Keep last state per
    /// coordinate plus order for ordered native publication/reconciliation.
    pub block_writes:BTreeMap<[i32;3],u32>,
    pub ordered_block_positions:Vec<[i32;3]>,
    pub removed_block_entities:BTreeSet<[i32;3]>,
    pub block_entities: BTreeMap<[i32; 3], NbtCompound>,
    pub entities: Vec<PreparedTemplateEntity>,
    pub data_markers: Vec<PreparedTemplateBlock>,
    pub shape_updates: BTreeSet<[i32; 3]>,
    pub fluid_updates: BTreeSet<[i32; 3]>,
    pub deferred_features: Vec<DeferredPoolFeature>,
}
impl GeneratedStructureRegion {
    fn chunk_at(&self, x: i32, z: i32) -> AssetResult<&crate::anvil::DecodedChunk> {
        let key = [x.div_euclid(16), z.div_euclid(16)];
        let chunk = self
            .chunks
            .get(&key)
            .ok_or_else(|| fail(format!("processor requires generated chunk {key:?}")))?;
        require(
            [chunk.chunk_x, chunk.chunk_z] == key,
            "processor chunk key mismatch",
        )?;
        Ok(chunk)
    }
    fn state_at(&self, p: [i32; 3]) -> AssetResult<u32> {
        let [x, y, z] = p;
        let chunk = self.chunk_at(x, z)?;
        // Outside the dimension is AIR in the official chunk access, not a
        // substitute for a missing horizontal chunk.
        Ok(chunk.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }
    fn heightmap(&self, kind: &str, x: i32, z: i32) -> AssetResult<i32> {
        let chunk = self.chunk_at(x, z)?;
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        let predicate:fn(crate::block_props::OfficialBlockPhysics263)->bool=match kind{
            "WORLD_SURFACE"|"WORLD_SURFACE_WG"=>crate::block_props::OfficialBlockPhysics263::is_world_surface,
            "OCEAN_FLOOR"|"OCEAN_FLOOR_WG"=>crate::block_props::OfficialBlockPhysics263::is_ocean_floor,
            "MOTION_BLOCKING"=>crate::block_props::OfficialBlockPhysics263::is_motion_blocking,
            "MOTION_BLOCKING_NO_LEAVES"=>crate::block_props::OfficialBlockPhysics263::is_motion_blocking_no_leaves,
            _=>return Err(fail(format!("unsupported native heightmap {kind}"))),
        };
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev() {
            let state=chunk.get_block(lx,y,lz);
            let facts=crate::block_props::official_block_physics_26_3(state).ok_or_else(||fail("unknown block state in processor heightmap"))?;
            if predicate(facts){return Ok(y+1);}
        }
        Ok(crate::types::MIN_Y)
    }
}
fn processor_block_state(assets: &WorldgenAssets, v: &JsonValue) -> AssetResult<u32> {
    if let Some(name) = v.as_str() {
        return resolve_jigsaw_final_state(&assets.transforms, name);
    }
    let name = json_string(v, "id")?;
    let raw = resolve_jigsaw_final_state(&assets.transforms, name)?;
    let mut state = assets
        .transforms
        .describe(raw)
        .ok_or_else(|| fail("unknown processor state"))?
        .clone();
    if let Some(props) = v.get("properties") {
        let o = props
            .as_object()
            .ok_or_else(|| fail("invalid processor output properties"))?;
        for (k, v) in o {
            require(
                state.properties.contains_key(k),
                "unknown processor block property",
            )?;
            state.properties.insert(
                k.clone(),
                v.as_str()
                    .ok_or_else(|| fail("invalid processor property value"))?
                    .to_owned(),
            );
        }
    }
    assets
        .transforms
        .resolve_exact(&state)
        .ok_or_else(|| fail("processor state absent from pinned block registry"))
}
fn block_tag_contains(assets: &WorldgenAssets, tag: &str, name: &str) -> AssetResult<bool> {
    let id = tag.strip_prefix('#').unwrap_or(tag);
    Ok(assets
        .block_tags
        .get(id)
        .ok_or_else(|| fail(format!("unknown resolved block tag {id}")))?
        .contains(name))
}
fn block_holder_matches(
    assets: &WorldgenAssets,
    holder: &JsonValue,
    state: u32,
) -> AssetResult<bool> {
    let s = assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("unknown block for processor holder"))?;
    if let Some(id) = holder.as_str() {
        if id.starts_with('#') {
            return block_tag_contains(assets, id, &s.name);
        }
        return Ok(s.name == id);
    }
    let values = holder
        .as_array()
        .ok_or_else(|| fail("invalid processor block holder"))?;
    for id in values {
        if block_holder_matches(assets, id, state)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rule_predicate(
    assets: &WorldgenAssets,
    v: &JsonValue,
    state: u32,
    r: &mut LegacyStructureRandom,
) -> AssetResult<bool> {
    let name = &assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("unknown rule input state"))?
        .name;
    match json_string(v, "predicate_type")? {
        "minecraft:always_true" => Ok(true),
        "minecraft:block_match" => Ok(name == json_string(v, "block")?),
        "minecraft:random_block_match" => Ok(name == json_string(v, "block")?
            && r.float() < float_json(json_field(v, "probability")?)?),
        "minecraft:tag_match" => block_tag_contains(assets, json_string(v, "tag")?, name),
        "minecraft:blockstate_match" => {
            Ok(state == processor_block_state(assets, json_field(v, "block_state")?)?)
        }
        other => Err(fail(format!("unknown pinned RuleTest {other}"))),
    }
}
fn position_rule(
    v: &JsonValue,
    p: [i32; 3],
    reference: [i32; 3],
    r: &mut LegacyStructureRandom,
) -> AssetResult<bool> {
    match json_string(v, "predicate_type")? {
        "minecraft:always_true" => Ok(true),
        "minecraft:axis_aligned_linear_pos" => {
            // Exact defaults from AxisAlignedLinearPosTest.CODEC.
            let axis = match v.get("axis").and_then(JsonValue::as_str).unwrap_or("y") {
                "x" => 0,
                "y" => 1,
                "z" => 2,
                other => return Err(fail(format!("unknown position-rule axis {other}"))),
            };
            let min = v.get("min_dist").map(int_json).transpose()?.unwrap_or(0);
            let max = v.get("max_dist").map(int_json).transpose()?.unwrap_or(0);
            require(max > min, "invalid position-rule range")?;
            let min_chance = v
                .get("min_chance")
                .map(float_json)
                .transpose()?
                .unwrap_or(0.0);
            let max_chance = v
                .get("max_chance")
                .map(float_json)
                .transpose()?
                .unwrap_or(0.0);
            let dist = (p[axis].wrapping_sub(reference[axis])).wrapping_abs() as f32;
            let t = (dist - min as f32) / (max as f32 - min as f32);
            let u = r.float();
            let chance = if t < 0.0 {
                min_chance
            } else if t > 1.0 {
                max_chance
            } else {
                min_chance + t * (max_chance - min_chance)
            };
            Ok(u <= chance)
        }
        other => Err(fail(format!("unknown pinned PosRuleTest {other}"))),
    }
}
fn apply_rule_list(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    rules: &JsonValue,
    reference: [i32; 3],
    mut block: PreparedTemplateBlock,
) -> AssetResult<PreparedTemplateBlock> {
    let list = rules
        .as_array()
        .ok_or_else(|| fail("invalid RuleProcessor rule list"))?;
    let mut r = LegacyStructureRandom::seeded(block_position_seed(block.position));
    for rule in list {
        if !rule_predicate(
            assets,
            json_field(rule, "input_predicate")?,
            block.state,
            &mut r,
        )? {
            continue;
        }
        let loc = json_field(rule, "location_predicate")?;
        if json_string(loc, "predicate_type")? != "minecraft:always_true"
            && !rule_predicate(assets, loc, region.state_at(block.position)?, &mut r)?
        {
            continue;
        }
        if let Some(pos) = rule.get("position_predicate")
            && !position_rule(pos, block.position, reference, &mut r)?
        {
            continue;
        }
        block.state = processor_block_state(assets, json_field(rule, "output_state")?)?;
        if let Some(modifier) = rule.get("block_entity_modifier") {
            match json_string(modifier, "type")? {
                "minecraft:passthrough" => {}
                "minecraft:append_loot" => {
                    let mut nbt = block
                        .nbt
                        .take()
                        .unwrap_or_else(|| NbtCompound::with_capacity(2));
                    nbt.insert(
                        "LootTable",
                        NbtTag::String(json_string(modifier, "loot_table")?.to_owned()),
                    );
                    nbt.insert("LootTableSeed", NbtTag::Long(r.long()));
                    block.nbt = Some(nbt);
                }
                other => return Err(fail(format!("unsupported RuleBlockEntityModifier {other}"))),
            }
        }
        return Ok(block);
    }
    Ok(block)
}
fn process_each_block(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    processor: &crate::worldgen::ProcessorNode,
    reference: [i32; 3],
    block: PreparedTemplateBlock,
) -> AssetResult<Option<PreparedTemplateBlock>> {
    let p = &processor.parameters;
    match processor.kind.as_str() {
        "minecraft:block_ignore"=>{
            let state=assets.transforms.describe(block.state).ok_or_else(||fail("unknown ignored block state"))?;
            let list=field(p,"blocks")?.as_array().ok_or_else(||fail("invalid BlockIgnoreProcessor blocks"))?;
            for value in list{
                let id=processor_block_state(assets,value)?;
                let ignored=assets.transforms.describe(id).ok_or_else(||fail("unknown ignore processor block"))?;
                if ignored.name==state.name{return Ok(None);}
            }
            Ok(Some(block))
        }
        "minecraft:block_age"=>{
            let mossiness=float_json(field(p,"mossiness")?)?;
            require((0.0..=1.0).contains(&mossiness),"block age mossiness outside codec")?;
            let mut output=block;
            output.state=crate::worldgen_dims_structures::portal_age(assets,output.state,output.position,mossiness)
                .map_err(|e|fail(e.to_string()))?;
            Ok(Some(output))
        }
        "minecraft:blackstone_replace"=>{
            let mut output=block;
            output.state=crate::worldgen_dims_structures::portal_blackstone(&assets.transforms,output.state)
                .map_err(|e|fail(e.to_string()))?;
            Ok(Some(output))
        }
        "minecraft:rule" => Ok(Some(apply_rule_list(
            assets,
            region,
            field(p, "rules")?,
            reference,
            block,
        )?)),
        "minecraft:block_rot" => {
            if let Some(holder) = p.get("rottable_blocks")
                && !block_holder_matches(assets, holder, block.state)?
            {
                return Ok(Some(block));
            }
            let integrity = float_json(field(p, "integrity")?)?;
            require((0.0..=1.0).contains(&integrity),"block rot integrity outside codec")?;
            let r = LegacyStructureRandom::seeded(block_position_seed(block.position)).float();
            Ok((r <= integrity).then_some(block))
        }
        "minecraft:protected_blocks" => {
            let protected =
                block_holder_matches(assets, field(p, "value")?, region.state_at(block.position)?)?;
            Ok((!protected).then_some(block))
        }
        // The actual capped processor is a whole-piece finalizer and does
        // not change blocks during the ordinary per-block stage.
        "minecraft:capped" => Ok(Some(block)),
        "minecraft:nop" => Ok(Some(block)),
        other => Err(fail(format!("unsupported structure processor {other}"))),
    }
}
fn finalize_capped(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    processor: &crate::worldgen::ProcessorNode,
    origin: [i32; 3],
    reference: [i32; 3],
    seed: i64,
    blocks: &mut [PreparedTemplateBlock],
) -> AssetResult<()> {
    let p = &processor.parameters;
    let mut r = positional_legacy(seed, origin);
    let limit = CarverCount::parse(field(p, "limit")?)?.sample(&mut r)? as usize;
    let limit = limit.min(blocks.len());
    if limit == 0 {
        return Ok(());
    }
    let d = field(p, "delegate")?
        .as_object()
        .ok_or_else(|| fail("invalid capped processor delegate"))?;
    let kind = d
        .get("processor_type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| fail("missing capped delegate type"))?;
    require(
        kind == "minecraft:rule",
        "unsupported capped processor delegate",
    )?;
    let rules = d
        .get("rules")
        .ok_or_else(|| fail("capped rule delegate missing rules"))?;
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    for n in (2..=order.len()).rev() {
        let i = r.int(narrow(n as i64)?)? as usize;
        order.swap(n - 1, i);
    }
    let mut changed = 0usize;
    for i in order {
        let out = apply_rule_list(assets, region, rules, reference, blocks[i].clone())?;
        if out != blocks[i] {
            blocks[i] = out;
            changed += 1;
            if changed >= limit {
                break;
            }
        }
    }
    Ok(())
}
fn project_gravity(region:&GeneratedStructureRegion,block:&mut PreparedTemplateBlock,original_y:i32,kind:&str,offset:i32)->AssetResult<()> {
    // GravityProcessor uses original template local Y, not the transformed
    // block's absolute Y; WORLD_SURFACE_WG/OCEAN_FLOOR_WG use live heightmaps
    // for an actual ServerLevel reader. Our supplied preimage is authoritative.
    block.position[1]=narrow(i64::from(region.heightmap(kind,block.position[0],block.position[2])?)+i64::from(offset)+i64::from(original_y))?;
    Ok(())
}
type FullShapeRead<'a> = &'a dyn Fn([i32;3],u32)->AssetResult<bool>;

struct RawTemplateInput<'a> {
    location: &'a str,
    legacy: bool,
    processors: &'a crate::worldgen::ProcessorBinding,
    projection: crate::worldgen::PoolProjection,
    transform: TemplateTransform,
    reference: [i32; 3],
    cx: i32,
    cz: i32,
    seed: i64,
    keep_jigsaws: bool,
    command_clip: bool,
    full_shape: Option<FullShapeRead<'a>>,
}

fn raw_processed_template(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    input: RawTemplateInput<'_>,
) -> AssetResult<ClippedTemplateGeometry> {
    let RawTemplateInput { location, legacy, processors, projection, transform, reference, cx, cz, seed, keep_jigsaws, command_clip, full_shape } = input;
    let t = assets
        .templates
        .get(location)?;
    let palette = LegacyStructureRandom::seeded(block_position_seed(transform.origin))
        .int(narrow(t.palettes.len() as i64)?)? as usize;
    let states = &t.palettes[palette];
    let mut geometry = prepare_template_geometry(
        assets,
        location,
        palette,
        transform,
        if legacy {
            TemplateGeometryMode::Raw
        } else {
            TemplateGeometryMode::Single
        },
        keep_jigsaws,
    )?;
    // Processor input state is the unrotated template state, while its
    // position has already been transformed; rotation/mirror happens at the
    // final StructureTemplate placement after all processor finalizers.
    let list = match processors {
        crate::worldgen::ProcessorBinding::Reference(id) => assets
            .processors
            .get(id)
            .ok_or_else(|| fail(format!("missing processor list {id}")))?,
        crate::worldgen::ProcessorBinding::Inline(v) => v,
    };
    let full_piece = list.processors.iter().any(|p| p.kind == "minecraft:capped");
    let clip = P1Box::half_open(
        [
            narrow(i64::from(cx) * 16)?,
            crate::types::MIN_Y + i32::from(!command_clip),
            narrow(i64::from(cz) * 16)?,
        ],
        [
            narrow(i64::from(cx) * 16 + 16)?,
            crate::types::MAX_Y_EXCLUSIVE,
            narrow(i64::from(cz) * 16 + 16)?,
        ],
    )?;
    let mut processed = Vec::with_capacity(geometry.blocks.len());
    for mut b in std::mem::take(&mut geometry.blocks) {
        if !full_piece && !clip.contains(b.position) {
            continue;
        }
        let original = &t.blocks[b.original_index];
        let raw = *states
            .get(original.palette_index)
            .ok_or_else(|| fail("invalid template palette index"))?;
        let name = &assets
            .transforms
            .describe(raw)
            .ok_or_else(|| fail("unknown original state"))?
            .name;
        if name == "minecraft:structure_block" && legacy
            && let Some(nbt) = &original.block_entity
            && nbt.get_str("mode") == Some("DATA")
        {
            geometry.data_markers.push(b.clone());
        }
        b.state = if name == "minecraft:jigsaw" && !keep_jigsaws {
            if let Some(nbt) = &original.block_entity {
                resolve_jigsaw_final_state(
                    &assets.transforms,
                    nbt.get_str("final_state").unwrap_or("minecraft:air"),
                )?
            } else {
                raw
            }
        } else {
            raw
        };
        let mut next = Some(b);
        for proc in &list.processors {
            let Some(mut current) = next else {break;};
            next=match proc.kind.as_str(){
                "minecraft:gravity"=>{
                    let kind=proc.parameters.get("heightmap").map(|v|v.as_str().ok_or_else(||fail("invalid gravity heightmap"))).transpose()?.unwrap_or("WORLD_SURFACE_WG");
                    let offset=proc.parameters.get("offset").map(int_json).transpose()?.unwrap_or(0);
                    project_gravity(region,&mut current,original.position[1],kind,offset)?;
                    Some(current)
                }
                "minecraft:lava_submerged_block"=>{
                    let old=region.state_at(current.position)?;
                    current.state=crate::worldgen_dims_structures::lava_submerged_state(assets,old,current.state,||{
                        let read=full_shape.ok_or(crate::worldgen_dims_structures::DimensionStructureError::Invalid("native outline-shape owner required for lava-submerged processor"))?;
                        read(current.position,current.state).map_err(crate::worldgen_dims_structures::DimensionStructureError::from)
                    }).map_err(|e|fail(e.to_string()))?;
                    Some(current)
                }
                _=>process_each_block(assets,region,proc,reference,current)?,
            };
        }
        let Some(mut b) = next else {
            continue;
        };
        if projection == crate::worldgen::PoolProjection::TerrainMatching {
            project_gravity(region,&mut b,original.position[1],"WORLD_SURFACE_WG",-1)?;
        }
        if legacy {
            let name = &assets
                .transforms
                .describe(b.state)
                .ok_or_else(|| fail("unknown processed state"))?
                .name;
            if matches!(name.as_str(), "minecraft:structure_block" | "minecraft:air") {
                continue;
            }
        }
        processed.push(b);
    }
    for p in &list.processors {
        if p.kind == "minecraft:capped" {
            finalize_capped(
                assets,
                region,
                p,
                transform.origin,
                reference,
                seed,
                &mut processed,
            )?;
        }
    }
    for b in &mut processed {
        b.state = transform.state(&assets.transforms, b.state)?;
    }
    geometry.blocks = processed;
    let mut result = geometry.clip(
        cx,
        cz,
        crate::types::MIN_Y,
        crate::types::WORLD_HEIGHT as i32,
    )?;
    // ChunkGenerator.getWritableArea excludes the dimension bottom layer.
    result.blocks.retain(|b| clip.contains(b.position));
    result.entities.retain(|e| clip.contains(e.block_position));
    result.data_markers.retain(|b| clip.contains(b.position));
    Ok(result)
}
#[derive(Debug, Clone, Copy)]
pub struct PoolElementPlacement {
    pub transform: TemplateTransform,
    pub reference: [i32; 3],
    pub cx: i32,
    pub cz: i32,
    pub seed: i64,
    pub keep_jigsaws: bool,
    pub keep_liquids: bool,
}

/// Execute actual selected pool elements against owned generated chunk
/// values, including four pinned list processor types and injected terrain
/// projection. Each list child observes prior placed block values. Features
/// are explicitly deferred, not silently reported as placed. Native BE,
/// entity/shape/marker/liquid publish and feature effects are outside this
/// local stage; this is not a full JigsawStart/Reference owner.
pub fn place_pool_element_in_generated_region(
    mut region: GeneratedStructureRegion,
    assets: &WorldgenAssets,
    element: &crate::worldgen::PoolElement,
    placement: PoolElementPlacement,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<GeneratedStructureRegion> {
    let PoolElementPlacement { transform, reference, cx, cz, seed, keep_jigsaws, keep_liquids } = placement;
    struct Context<'a> {
        assets: &'a WorldgenAssets,
        transform: TemplateTransform,
        reference: [i32; 3],
        cx: i32,
        cz: i32,
        seed: i64,
        keep_jigsaws: bool,
        keep_liquids: bool,
    }
    fn place(
        region: &mut GeneratedStructureRegion,
        e: &crate::worldgen::PoolElement,
        c: &Context<'_>,
        inherited: Option<crate::worldgen::PoolProjection>,
        r: &mut TemplatePlacementRandom,
    ) -> AssetResult<()> {
        match e {
            crate::worldgen::PoolElement::Empty => Ok(()),
            crate::worldgen::PoolElement::Feature { feature, .. } => {
                require(
                    c.assets
                        .registries
                        .get("placed_feature")
                        .is_some_and(|v| v.contains_key(feature)),
                    "unknown placed feature",
                )?;
                region.deferred_features.push(DeferredPoolFeature {
                    feature: feature.clone(),
                    position: c.transform.origin,
                    target_chunk: [c.cx, c.cz],
                    random_at_deferred: r.clone(),
                });
                Ok(())
            }
            crate::worldgen::PoolElement::List {
                elements,
                projection,
            } => {
                let projection = inherited.unwrap_or(*projection);
                for child in elements {
                    place(region, child, c, Some(projection), r)?;
                }
                Ok(())
            }
            crate::worldgen::PoolElement::Single {
                legacy,
                location,
                processors,
                projection,
            } => {
                let mut clipped = raw_processed_template(
                    c.assets,
                    region,
                    RawTemplateInput {
                        location,
                        legacy: *legacy,
                        processors,
                        projection: inherited.unwrap_or(*projection),
                        transform: c.transform,
                        reference: c.reference,
                        cx: c.cx,
                        cz: c.cz,
                        seed: c.seed,
                        keep_jigsaws: c.keep_jigsaws,
                        command_clip: false,
                        full_shape: None,
                    },
                )?;
                clipped.stamp_container_seeds(r);
                for b in &clipped.blocks {
                    region.block_entities.remove(&b.position);
                    region.fluid_updates.remove(&b.position);
                }
                let key = [c.cx, c.cz];
                let chunk = region
                    .chunks
                    .remove(&key)
                    .ok_or_else(|| fail("missing generated target chunk"))?;
                let overlay = clipped.overlay_geometry_only(c.assets, chunk, c.keep_liquids)?;
                region.chunks.insert(key, overlay.chunk);
                region.block_writes.extend(overlay.block_writes);
                region.ordered_block_positions.extend(overlay.ordered_block_positions);
                region.removed_block_entities.extend(overlay.removed_block_entities);
                region.block_entities.extend(overlay.new_block_entities);
                region.entities.extend(overlay.new_entities);
                region.data_markers.extend(overlay.data_markers);
                region.shape_updates.extend(overlay.shape_updates);
                region.fluid_updates.extend(overlay.fluid_updates);
                Ok(())
            }
        }
    }
    let ctx = Context {
        assets,
        transform,
        reference,
        cx,
        cz,
        seed,
        keep_jigsaws,
        keep_liquids,
    };
    place(&mut region, element, &ctx, None, random)?;
    Ok(region)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectorDirection {
    Down,
    Up,
    North,
    South,
    West,
    East,
}
impl ConnectorDirection {
    fn parse(s: &str) -> AssetResult<Self> {
        match s {
            "down" => Ok(Self::Down),
            "up" => Ok(Self::Up),
            "north" => Ok(Self::North),
            "south" => Ok(Self::South),
            "west" => Ok(Self::West),
            "east" => Ok(Self::East),
            other => Err(fail(format!("invalid jigsaw direction {other}"))),
        }
    }
    fn delta(self) -> [i32; 3] {
        match self {
            Self::Down => [0, -1, 0],
            Self::Up => [0, 1, 0],
            Self::North => [0, 0, -1],
            Self::South => [0, 0, 1],
            Self::West => [-1, 0, 0],
            Self::East => [1, 0, 0],
        }
    }
    fn opposite(self) -> Self {
        match self {
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }
}
#[derive(Debug, Clone)]
struct JigsawConnector {
    pos: [i32; 3],
    front: ConnectorDirection,
    top: ConnectorDirection,
    rollable: bool,
    name: Option<String>,
    target: String,
    pool: String,
    placement_priority: i32,
    selection_priority: i32,
}
impl JigsawConnector {
    fn can_attach(&self, child: &Self) -> bool {
        self.front == child.front.opposite()
            && (self.rollable || self.top == child.top)
            && child.name.as_ref().is_none_or(|id| id == &self.target)
    }
}
fn normalize_identifier(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}
fn jigsaw_orientation(
    assets: &WorldgenAssets,
    state: u32,
) -> AssetResult<(ConnectorDirection, ConnectorDirection)> {
    let desc = assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("invalid jigsaw state"))?;
    require(
        desc.name == "minecraft:jigsaw",
        "connector not a jigsaw block",
    )?;
    let v = desc
        .properties
        .get("orientation")
        .ok_or_else(|| fail("jigsaw orientation missing"))?;
    let (a, b) = v
        .split_once('_')
        .ok_or_else(|| fail("invalid FrontAndTop orientation"))?;
    Ok((ConnectorDirection::parse(a)?, ConnectorDirection::parse(b)?))
}
fn shuffled<T>(items: &mut [T], random: &mut TemplatePlacementRandom) -> AssetResult<()> {
    for n in (2..=items.len()).rev() {
        let i = template_random_int(random, narrow(n as i64)?)? as usize;
        items.swap(n - 1, i);
    }
    Ok(())
}
const ROTATIONS: [BlockRotation; 4] = [
    BlockRotation::None,
    BlockRotation::Clockwise90,
    BlockRotation::Clockwise180,
    BlockRotation::Counterclockwise90,
];
fn jigsaw_transform(origin: [i32; 3], rotation: BlockRotation) -> TemplateTransform {
    TemplateTransform {
        origin,
        pivot: [0; 3],
        rotation,
        mirror: BlockMirror::None,
    }
}
/// Exact StructureTemplate.getJigsaws + SinglePoolElement priority shuffle.
/// Jigsaw block palette choice is coordinate-seeded by the placement origin;
/// the template loader's block-entity list is sorted Y, X, Z before shuffle.
fn shuffled_connectors(
    assets: &WorldgenAssets,
    element: &crate::worldgen::PoolElement,
    origin: [i32; 3],
    rotation: BlockRotation,
    r: &mut TemplatePlacementRandom,
) -> AssetResult<Vec<JigsawConnector>> {
    match element {
        crate::worldgen::PoolElement::Empty => Ok(Vec::new()),
        crate::worldgen::PoolElement::Feature { .. } => Ok(vec![JigsawConnector {
            pos: origin,
            front: ConnectorDirection::Down,
            top: ConnectorDirection::South,
            rollable: true,
            name: None,
            target: "minecraft:empty".to_owned(),
            pool: "minecraft:empty".to_owned(),
            placement_priority: 0,
            selection_priority: 0,
        }]),
        crate::worldgen::PoolElement::List { elements, .. } => {
            let first = elements
                .first()
                .ok_or_else(|| fail("empty list pool element"))?;
            shuffled_connectors(assets, first, origin, rotation, r)
        }
        crate::worldgen::PoolElement::Single { location, .. } => {
            let t=assets.templates.planning(location)?;
            if t.connector_palettes.is_empty(){return Ok(Vec::new());}
            let index=LegacyStructureRandom::seeded(block_position_seed(origin))
                .int(narrow(t.connector_palettes.len() as i64)?)? as usize;
            let transform=jigsaw_transform(origin,rotation);
            let mut entries=Vec::new();
            for b in &t.connector_palettes[index]{
                let raw=b.state;
                let nbt=b.nbt.as_ref().ok_or_else(||fail("jigsaw connector NBT missing"))?;
                let (raw_front, _) = jigsaw_orientation(assets, raw)?;
                let state = transform.state(&assets.transforms, raw)?;
                let (front, top) = jigsaw_orientation(assets, state)?;
                let rollable = match nbt.get_str("joint") {
                    Some("rollable") => true,
                    Some("aligned") => false,
                    _ => matches!(raw_front, ConnectorDirection::Up | ConnectorDirection::Down),
                };
                let c = JigsawConnector {
                    pos: transform.block(b.position)?,
                    front,
                    top,
                    rollable,
                    name: Some(normalize_identifier(
                        nbt.get_str("name").unwrap_or("minecraft:empty"),
                    )),
                    target: normalize_identifier(
                        nbt.get_str("target").unwrap_or("minecraft:empty"),
                    ),
                    pool: normalize_identifier(nbt.get_str("pool").unwrap_or("minecraft:empty")),
                    placement_priority: nbt.get_int("placement_priority").unwrap_or(0),
                    selection_priority: nbt.get_int("selection_priority").unwrap_or(0),
                };
                entries.push(([b.position[1], b.position[0], b.position[2]], c));
            }
            entries.sort_by_key(|(k, _)| *k);
            let mut out: Vec<_> = entries.into_iter().map(|(_, v)| v).collect();
            shuffled(&mut out, r)?;
            out.sort_by_key(|c| std::cmp::Reverse(c.selection_priority));
            Ok(out)
        }
    }
}
fn projection_of(e: &crate::worldgen::PoolElement) -> AssetResult<crate::worldgen::PoolProjection> {
    match e {
        crate::worldgen::PoolElement::Single { projection, .. }
        | crate::worldgen::PoolElement::List { projection, .. }
        | crate::worldgen::PoolElement::Feature { projection, .. } => Ok(*projection),
        crate::worldgen::PoolElement::Empty => Err(fail("empty element has no placed projection")),
    }
}
fn union_box(a: P1Box, b: P1Box) -> P1Box {
    P1Box {
        min: std::array::from_fn(|i| a.min[i].min(b.min[i])),
        max_exclusive: std::array::from_fn(|i| a.max_exclusive[i].max(b.max_exclusive[i])),
    }
}
fn move_box(b: P1Box, delta: [i32; 3]) -> AssetResult<P1Box> {
    P1Box::half_open(add_pos(b.min, delta)?, add_pos(b.max_exclusive, delta)?)
}
fn subtract_pos(a: [i32; 3], b: [i32; 3]) -> AssetResult<[i32; 3]> {
    Ok([
        narrow(i64::from(a[0]) - i64::from(b[0]))?,
        narrow(i64::from(a[1]) - i64::from(b[1]))?,
        narrow(i64::from(a[2]) - i64::from(b[2]))?,
    ])
}
fn element_box(
    assets: &WorldgenAssets,
    e: &crate::worldgen::PoolElement,
    origin: [i32; 3],
    rotation: BlockRotation,
) -> AssetResult<P1Box> {
    match e {
        crate::worldgen::PoolElement::Single { location, .. } => {
            let t=assets.templates.planning(location)?;
            jigsaw_transform(origin,rotation).bounds(t.size)
        }
        crate::worldgen::PoolElement::Feature { .. } => P1Box::from_inclusive(origin, origin),
        crate::worldgen::PoolElement::List { elements, .. } => {
            let mut acc = None;
            for child in elements {
                if matches!(child, crate::worldgen::PoolElement::Empty) {
                    continue;
                }
                let b = element_box(assets, child, origin, rotation)?;
                acc = Some(acc.map_or(b, |a| union_box(a, b)));
            }
            acc.ok_or_else(|| fail("empty list pool bounding box"))
        }
        crate::worldgen::PoolElement::Empty => Err(fail("empty pool element has no bounding box")),
    }
}
fn alias_id<'a>(aliases: &'a BTreeMap<String, String>, pool: &'a str) -> &'a str {
    aliases.get(pool).map_or(pool, String::as_str)
}
fn pool_max_y(assets: &WorldgenAssets, id: &str) -> AssetResult<i32> {
    let Some(pool) = assets.pools.get(id) else {
        return Ok(0);
    };
    let mut max = 0i32;
    for (_, element) in &pool.elements {
        if matches!(element, crate::worldgen::PoolElement::Empty) {
            continue;
        }
        let b = element_box(assets, element, [0; 3], BlockRotation::None)?;
        max = max.max(b.max_exclusive[1] - b.min[1]);
    }
    Ok(max)
}
fn expansion_span(
    assets: &WorldgenAssets,
    aliases: &BTreeMap<String, String>,
    bounds: P1Box,
    connectors: &[JigsawConnector],
    enabled: bool,
) -> AssetResult<i32> {
    if !enabled || bounds.max_exclusive[1] - bounds.min[1] > 16 {
        return Ok(0);
    }
    let mut max = 0;
    for c in connectors {
        if !bounds.contains(add_pos(c.pos, c.front.delta())?) {
            continue;
        }
        let id = alias_id(aliases, &c.pool);
        max = max.max(pool_max_y(assets, id)?);
        if let Some(p) = assets.pools.get(id) {
            max = max.max(pool_max_y(assets, &p.fallback)?);
        }
    }
    Ok(max)
}
#[derive(Debug, Clone, Copy)]
pub struct PlannedJigsawJunction {
    pub beard: BeardJunction,
    pub delta_y: i32,
    pub destination_projection: crate::worldgen::PoolProjection,
}
#[derive(Debug, Clone)]
pub struct PlannedJigsawPiece {
    pub element: crate::worldgen::PoolElement,
    pub transform: TemplateTransform,
    pub bounds: P1Box,
    pub ground_level_delta: i32,
    pub depth: i32,
    pub junctions: Vec<PlannedJigsawJunction>,
}
#[derive(Debug, Clone)]
pub struct PlannedJigsawStart {
    pub structure: String,
    pub source_chunk: [i32; 2],
    pub generation_point: [i32; 3],
    pub pieces: Vec<PlannedJigsawPiece>,
    pub actual_bounds: P1Box,
    pub reference_bounds: P1Box,
    pub adaptation: TerrainAdaptation,
    pub keep_liquids: bool,
}
fn has_xz_overlap(b: P1Box, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
    b.min[0] <= max_x
        && b.max_exclusive[0] > min_x
        && b.min[2] <= max_z
        && b.max_exclusive[2] > min_z
}
fn inflated_box(b: P1Box, r: i32) -> AssetResult<P1Box> {
    P1Box::half_open(add_pos(b.min, [-r; 3])?, add_pos(b.max_exclusive, [r; 3])?)
}
fn start_height(
    v: &JsonValue,
    r: &mut LegacyStructureRandom,
    min_y: i32,
    height: i32,
) -> AssetResult<i32> {
    if v.get("type").is_none() {
        height_anchor(v, min_y, height)
    } else {
        CarverHeight::parse(v, min_y, height)?.sample(r)
    }
}
fn distance_bounds(v: &JsonValue) -> AssetResult<(i32, i32)> {
    let (x, y) = if v.is_number() {
        let d = int_json(v)?;
        (d, d)
    } else {
        (
            int_json(json_field(v, "horizontal")?)?,
            int_json(json_field(v, "vertical")?)?,
        )
    };
    require(x > 0 && y > 0, "invalid max_distance_from_center")?;
    Ok((x, y))
}
fn dimension_padding(v: Option<&JsonValue>) -> AssetResult<(i32, i32)> {
    match v {
        None => Ok((0, 0)),
        Some(v) if v.is_number() => {
            let n = int_json(v)?;
            require(n >= 0, "negative dimension padding")?;
            Ok((n, n))
        }
        Some(v) => {
            let b = v.get("bottom").map(int_json).transpose()?.unwrap_or(0);
            let t = v.get("top").map(int_json).transpose()?.unwrap_or(0);
            require(b >= 0 && t >= 0, "negative dimension padding")?;
            Ok((b, t))
        }
    }
}
/// Official GenerationContext for a fresh Overworld jigsaw: actual weighted
/// start pool, seeded start-height provider, rotation, optional named
/// connector, exact world-surface height and real biome gate.
pub fn plan_overworld_jigsaw_start(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
) -> AssetResult<Option<PlannedJigsawStart>> {
    plan_overworld_jigsaw_start_with_gate(generator,structure,source,true,None)
}
fn plan_overworld_jigsaw_start_with_gate(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32;2],
    biome_gate: bool,
    piece_limit: Option<usize>,
) -> AssetResult<Option<PlannedJigsawStart>> {
    let Some((config,keep_liquids))=overworld_jigsaw_config(generator,structure,source,biome_gate,piece_limit)?else{return Ok(None);};
    let Some(planned)=plan_jigsaw_pieces(generator,config)?else{return Ok(None);};
    let adaptation=TerrainAdaptation::for_structure(generator.assets(),structure)?;
    let reference_bounds=if adaptation==TerrainAdaptation::None{planned.bounds}else{inflated_box(planned.bounds,12)?};
    Ok(Some(PlannedJigsawStart{structure:structure.to_owned(),source_chunk:source,generation_point:planned.generation_point,
        pieces:planned.pieces,actual_bounds:planned.bounds,reference_bounds,adaptation,keep_liquids}))
}
fn overworld_jigsaw_config<'a>(
    generator:&'a crate::worldgen::OverworldGenerator<'_>,structure:&str,source:[i32;2],
    biome_gate:bool,piece_limit:Option<usize>,
)->AssetResult<Option<(JigsawRootConfig<'a>,bool)>>{
    let assets=generator.assets();let seed=generator.seed();
    let def=assets.structures.get(structure).ok_or_else(||fail("unknown jigsaw structure"))?;
    require(def.kind == "minecraft:jigsaw", "not a jigsaw structure")?;
    let p = &def.parameters;
    let min_y = crate::types::MIN_Y;
    let height = crate::types::WORLD_HEIGHT as i32;
    let max_depth = int_json(field(p, "size")?)?;
    require(max_depth >= 0, "negative jigsaw size")?;
    // The GenStub does not add pieces at size zero in the pinned bytecode.
    if max_depth == 0 {
        return Ok(None);
    }
    let expansion = field(p, "use_expansion_hack")?
        .as_bool()
        .ok_or_else(|| fail("invalid use_expansion_hack"))?;
    let (distance_x, distance_y) = distance_bounds(field(p, "max_distance_from_center")?)?;
    let (padding_bottom, padding_top) = dimension_padding(p.get("dimension_padding"))?;
    let keep_liquids = match p.get("liquid_settings").and_then(JsonValue::as_str) {
        None | Some("apply_waterlogging") => true,
        Some("ignore_waterlogging") => false,
        Some(other) => return Err(fail(format!("unknown liquid settings {other}"))),
    };
    let valid = if biome_gate {Some(resolved_biome_ids(assets, &def.biomes)?)}else{None};
    let mut start_rng = LegacyStructureRandom::feature(seed, source[0], source[1]);
    let y = start_height(field(p, "start_height")?, &mut start_rng, min_y, height)?;
    let start = [narrow(i64::from(source[0])*16)?,y,narrow(i64::from(source[1])*16)?];
    let aliases = resolve_pool_aliases(assets, structure, seed, start)?;
    let pool=field(p,"start_pool")?.as_str().ok_or_else(||fail("invalid start_pool"))?;
    let anchor=p.get("start_jigsaw_name").map(|v|v.as_str().ok_or_else(||fail("invalid start jigsaw name"))).transpose()?;
    let project_surface=match p.get("project_start_to_heightmap").and_then(JsonValue::as_str){
        None=>false,Some("WORLD_SURFACE_WG")=>true,
        Some(other)=>return Err(fail(format!("unsupported jigsaw root heightmap {other}"))),
    };
    Ok(Some((JigsawRootConfig{
        start,pool,anchor,max_depth,expansion,distance_x,distance_y,padding_bottom,padding_top,
        project_surface,valid,aliases,piece_limit,block_only:piece_limit.is_some(),random:TemplatePlacementRandom::Legacy{state:start_rng.state},
    },keep_liquids)))
}
struct JigsawRootConfig<'a>{
    start:[i32;3],pool:&'a str,anchor:Option<&'a str>,max_depth:i32,expansion:bool,
    distance_x:i32,distance_y:i32,padding_bottom:i32,padding_top:i32,project_surface:bool,
    valid:Option<BTreeSet<String>>,aliases:BTreeMap<String,String>,
    piece_limit:Option<usize>,block_only:bool,random:TemplatePlacementRandom,
}
impl JigsawRootConfig<'_> {
    fn outer_bounds(&self, generation_point: [i32; 3]) -> AssetResult<P1Box> {
        let [center_x, center_y, center_z] = generation_point;
        let min_y = crate::types::MIN_Y;
        let height = crate::types::WORLD_HEIGHT as i32;
        P1Box::half_open(
            [
                center_x - self.distance_x,
                (center_y - self.distance_y).max(min_y + self.padding_bottom),
                center_z - self.distance_x,
            ],
            [
                center_x + self.distance_x + 1,
                (center_y + self.distance_y + 1).min(min_y + height - self.padding_top),
                center_z + self.distance_x + 1,
            ],
        )
    }
}
struct SelectedJigsawPieces{
    generation_point:[i32;3],bounds:P1Box,pieces:Vec<PlannedJigsawPiece>,
}
struct SelectedJigsawRoot{
    generation_point:[i32;3],piece:PlannedJigsawPiece,
}
/// Native JigsawPlacement.addPieces returns a GenerationStub after choosing
/// and validating the root. Its lazy pieces builder always includes the root
/// for depth>0; child expansion is not needed to decide whether the start
/// can exist. Keep this same root selector for locate and full planning.
fn select_jigsaw_root(
    generator:&crate::worldgen::OverworldGenerator<'_>,config:&mut JigsawRootConfig<'_>,
)->AssetResult<Option<SelectedJigsawRoot>>{
    let start=config.start;let pool=config.pool;let anchor=config.anchor;
    let (padding_bottom,padding_top)=(config.padding_bottom,config.padding_top);
    let project_surface=config.project_surface;let valid=config.valid.as_ref();let aliases=&config.aliases;
    let r=&mut config.random;
    let assets=generator.assets();let min_y=crate::types::MIN_Y;let height=crate::types::WORLD_HEIGHT as i32;
    let rotation=ROTATIONS[template_random_int(r,4)? as usize];
    let element=choose_pool_element(assets,pool,aliases,r)?;
    if matches!(element, crate::worldgen::PoolElement::Empty) {
        return Ok(None);
    }
    let anchor = if let Some(id) = anchor {
        let Some(c) = shuffled_connectors(assets, &element, start, rotation, r)?
            .into_iter()
            .find(|c| c.name.as_deref() == Some(id))
        else {
            return Ok(None);
        };
        c.pos
    } else {
        start
    };
    let anchor_offset = subtract_pos(anchor, start)?;
    let mut origin = subtract_pos(start, anchor_offset)?;
    let mut bounds = element_box(assets, &element, origin, rotation)?;
    let max = bounds.max_inclusive();
    let center_x = narrow((i64::from(max[0]) + i64::from(bounds.min[0])) / 2)?;
    let center_z = narrow((i64::from(max[2]) + i64::from(bounds.min[2])) / 2)?;
    let center_height = if project_surface{
        if let Some(valid)=valid{
            // JigsawPlacement.addPieces calls couldStructureExistInColumn
            // with the physical dimension's min/max Y, before adding the
            // configured start height and connector offset. In particular
            // trail_ruins has start_height=-15, not a shifted biome column.
            if !generator.biome_range_can_match(center_x,center_z,min_y,min_y+height-1,valid)?{return Ok(None);}
        }
        narrow(i64::from(start[1])+i64::from(generator.base_world_surface_y(center_x,center_z)?))?
    }else{origin[1]};
    let root_ground = 1i32;
    let shift = center_height - bounds.min[1] - root_ground;
    origin = add_pos(origin, [0, shift, 0])?;
    bounds = move_box(bounds, [0, shift, 0])?;
    if (padding_bottom != 0 || padding_top != 0)
        && (bounds.min[1] < min_y + padding_bottom
            || bounds.max_exclusive[1] > min_y + height - padding_top)
    {
        return Ok(None);
    }
    let generation_point = [center_x, center_height + anchor_offset[1], center_z];
    if let Some(valid)=valid{
        let biome=generator.sample_biome(generation_point[0].div_euclid(4),generation_point[1].div_euclid(4),generation_point[2].div_euclid(4))?;
        if !valid.contains(biome){return Ok(None);}
    }
    Ok(Some(SelectedJigsawRoot{generation_point,piece:PlannedJigsawPiece{
        element,transform:jigsaw_transform(origin,rotation),bounds,ground_level_delta:root_ground,depth:0,junctions:Vec::new(),
    }}))
}
fn plan_jigsaw_pieces(
    generator:&crate::worldgen::OverworldGenerator<'_>,
    mut config:JigsawRootConfig<'_>,
)->AssetResult<Option<SelectedJigsawPieces>>{
    let Some(root)=select_jigsaw_root(generator,&mut config)?else{return Ok(None);};
    let generation_point=root.generation_point;
    let assets=generator.assets();
    let bounds=root.piece.bounds;
    if let Some(budget)=config.piece_limit.filter(|_|config.block_only){
        // For the legacy block-only command, reject an actually selected root with unsupported
        // native side effects before spending work expanding its children.
        command_blocks_from_jigsaw(assets,std::slice::from_ref(&root.piece),bounds,true,budget)?;
    }
    let outer = config.outer_bounds(generation_point)?;
    let JigsawRootConfig{max_depth,expansion,
        aliases,piece_limit,block_only,random:mut r,..}=config;
    // Vanilla subtracts the root from the total volume immediately; only
    // candidates are checked against the deflated fit predicate.
    let mut outer_free = JigsawFreeSpace::new(outer);
    let cut = QuarterBox::from_block(bounds, false);
    let mut free = Vec::new();
    for b in outer_free.free.drain(..) {
        b.subtract(cut, &mut free);
    }
    outer_free.free = free;
    let mut forest = JigsawCollisionForest {
        free: vec![outer_free],
        pieces: vec![JigsawSpacePiece {
            bounds,
            scope: 0,
            internal: None,
        }],
    };
    let mut pieces=vec![root.piece];
    let mut queue: BTreeMap<i32, std::collections::VecDeque<usize>> = BTreeMap::new();
    queue.entry(0).or_default().push_back(0);
    let mut surface_cache = BTreeMap::<[i32; 2], i32>::new();
    let mut surface = |x: i32, z: i32| -> AssetResult<i32> {
        let key = [x, z];
        if let Some(&y) = surface_cache.get(&key) {
            return Ok(y);
        }
        let y = generator.base_world_surface_y(x, z)?;
        surface_cache.insert(key, y);
        Ok(y)
    };
    while let Some((&priority, _)) = queue.last_key_value() {
        let q = queue
            .get_mut(&priority)
            .ok_or_else(|| fail("invalid jigsaw priority queue"))?;
        let index = q
            .pop_front()
            .ok_or_else(|| fail("empty jigsaw priority queue"))?;
        if q.is_empty() {
            queue.remove(&priority);
        }
        let parent = pieces[index].clone();
        let parent_projection = projection_of(&parent.element)?;
        let rigid_parent = parent_projection == crate::worldgen::PoolProjection::Rigid;
        let parent_y = parent.bounds.min[1];
        let connectors = shuffled_connectors(
            assets,
            &parent.element,
            parent.transform.origin,
            parent.transform.rotation,
            &mut r,
        )?;
        for connector in connectors {
            let direction = connector.front.delta();
            let target = add_pos(connector.pos, direction)?;
            let parent_connector_y = connector.pos[1] - parent_y;
            let id = alias_id(&aliases, &connector.pool);
            let Some(pool) = assets.pools.get(id) else {
                continue;
            };
            if pool.elements.is_empty() && id != "minecraft:empty" {
                continue;
            }
            let Some(fallback) = assets.pools.get(&pool.fallback) else {
                continue;
            };
            if fallback.elements.is_empty() && pool.fallback != "minecraft:empty" {
                continue;
            }
            let mut candidates = if parent.depth == max_depth {
                Vec::new()
            } else {
                shuffled_pool_elements(assets, id, &BTreeMap::new(), &mut r)?
            };
            candidates.extend(shuffled_pool_elements(
                assets,
                &pool.fallback,
                &BTreeMap::new(),
                &mut r,
            )?);
            let mut first_height = None;
            'candidates: for candidate in candidates {
                if matches!(candidate, crate::worldgen::PoolElement::Empty) {
                    break;
                }
                let child_projection = projection_of(&candidate)?;
                let rigid_child = child_projection == crate::worldgen::PoolProjection::Rigid;
                let mut rotations = ROTATIONS;
                shuffled(&mut rotations, &mut r)?;
                for rotation in rotations {
                    let child_connectors =
                        shuffled_connectors(assets, &candidate, [0; 3], rotation, &mut r)?;
                    let zero_bounds = element_box(assets, &candidate, [0; 3], rotation)?;
                    let span = expansion_span(
                        assets,
                        &aliases,
                        zero_bounds,
                        &child_connectors,
                        expansion,
                    )?;
                    for child in child_connectors {
                        if !connector.can_attach(&child) {
                            continue;
                        }
                        let mut origin = subtract_pos(target, child.pos)?;
                        let mut child_bounds = element_box(assets, &candidate, origin, rotation)?;
                        let dy = parent_connector_y - child.pos[1] + direction[1];
                        let desired_y = if rigid_parent && rigid_child {
                            parent_y + dy
                        } else {
                            let y = match first_height {
                                Some(y) => y,
                                None => {
                                    let y = surface(connector.pos[0], connector.pos[2])?;
                                    first_height = Some(y);
                                    y
                                }
                            };
                            y - child.pos[1]
                        };
                        let shift = desired_y - child_bounds.min[1];
                        origin = add_pos(origin, [0, shift, 0])?;
                        child_bounds = move_box(child_bounds, [0, shift, 0])?;
                        if span > 0 {
                            let extent = (span + 1)
                                .max(child_bounds.max_exclusive[1] - 1 - child_bounds.min[1]);
                            child_bounds.max_exclusive[1] = child_bounds.min[1] + extent + 1;
                        }
                        let Some(child_index) =
                            forest.reserve_child(index, target, child_bounds)?
                        else {
                            continue;
                        };
                        require(
                            child_index == pieces.len(),
                            "jigsaw piece/collision order mismatch",
                        )?;
                        let child_ground = if rigid_child {
                            parent.ground_level_delta - dy
                        } else {
                            1
                        };
                        let junction_y = if rigid_parent {
                            parent_y + parent_connector_y
                        } else if rigid_child {
                            desired_y + child.pos[1]
                        } else {
                            let y = match first_height {
                                Some(y) => y,
                                None => surface(connector.pos[0], connector.pos[2])?,
                            };
                            y + dy / 2
                        };
                        pieces[index].junctions.push(PlannedJigsawJunction {
                            beard: BeardJunction {
                                source_x: target[0],
                                source_ground_y: junction_y - parent_connector_y
                                    + parent.ground_level_delta,
                                source_z: target[2],
                            },
                            delta_y: dy,
                            destination_projection: child_projection,
                        });
                        let child_junction = PlannedJigsawJunction {
                            beard: BeardJunction {
                                source_x: connector.pos[0],
                                source_ground_y: junction_y - child.pos[1] + child_ground,
                                source_z: connector.pos[2],
                            },
                            delta_y: -dy,
                            destination_projection: parent_projection,
                        };
                        let depth = parent.depth + 1;
                        if piece_limit.is_some_and(|limit|pieces.len()>=limit){
                            return Err(fail("Jigsaw piece count exceeds bounded live placement budget"));
                        }
                        let selected=PlannedJigsawPiece {
                            element: candidate,
                            transform: jigsaw_transform(origin, rotation),
                            bounds: child_bounds,
                            ground_level_delta: child_ground,
                            depth,
                            junctions: vec![child_junction],
                        };
                        if let Some(budget)=piece_limit.filter(|_|block_only){
                            command_blocks_from_jigsaw(assets,std::slice::from_ref(&selected),child_bounds,true,budget)?;
                        }
                        pieces.push(selected);
                        if depth <= max_depth {
                            queue
                                .entry(connector.placement_priority)
                                .or_default()
                                .push_back(child_index);
                        }
                        break 'candidates;
                    }
                }
            }
        }
    }
    let actual_bounds=pieces.iter().fold(bounds,|acc,p|union_box(acc,p.bounds));
    Ok(Some(SelectedJigsawPieces{generation_point,bounds:actual_bounds,pieces}))
}

/// Native command preparation deliberately supports only selected rigid
/// template pieces whose exact processor lists are empty/no-op and whose
/// outputs do not require BE/entity/feature/marker publication. This is an
/// actual planner-to-block route, not success for skipped sidecar behavior.
#[derive(Debug)]
pub struct CommandStructureBlocks{
    pub bounds:P1Box,
    pub keep_liquids:bool,
    pub blocks:Vec<PreparedTemplateBlock>,
}
fn command_blocks_from_jigsaw(
    assets:&WorldgenAssets,pieces:&[PlannedJigsawPiece],bounds:P1Box,keep_liquids:bool,budget:usize,
)->AssetResult<CommandStructureBlocks>{
    use crate::worldgen::{PoolElement,PoolProjection,ProcessorBinding};
    fn collect(assets:&WorldgenAssets,element:&PoolElement,transform:TemplateTransform,
        inherited:Option<PoolProjection>,out:&mut Vec<PreparedTemplateBlock>,seen:&mut BTreeSet<[i32;3]>,budget:usize)->AssetResult<()>{
        match element{
            PoolElement::Empty=>Ok(()),
            PoolElement::Feature{..}=>Err(fail("live jigsaw placed-feature resume owner unavailable")),
            PoolElement::List{elements,projection}=>{
                let proj=inherited.unwrap_or(*projection);
                for child in elements{collect(assets,child,transform,Some(proj),out,seen,budget)?;}
                Ok(())
            }
            PoolElement::Single{legacy,location,processors,projection}=>{
                require(inherited.unwrap_or(*projection)==PoolProjection::Rigid,
                    "live jigsaw terrain-matching projection requires a native processor owner")?;
                let list=match processors{
                    ProcessorBinding::Reference(key)=>assets.processors.get(key).ok_or_else(||fail("missing official processor list"))?,
                    ProcessorBinding::Inline(list)=>list,
                };
                require(list.processors.iter().all(|p|p.kind=="minecraft:nop"),
                    "live jigsaw processor list requires a native processed-region owner")?;
                let template=assets.templates.get(location)?;
                let palette=LegacyStructureRandom::seeded(block_position_seed(transform.origin))
                    .int(narrow(template.palettes.len() as i64)?)? as usize;
                let g=prepare_template_geometry(assets,location,palette,transform,
                    if *legacy{TemplateGeometryMode::LegacySingle}else{TemplateGeometryMode::Single},false)?;
                require(g.entities.is_empty() && g.data_markers.is_empty() && g.blocks.iter().all(|b|b.nbt.is_none()),
                    "jigsaw selected payload requires native BE/entity/marker owner")?;
                for b in g.blocks{
                    require(!assets.templates.has_observed_native_payload(b.state)?,"jigsaw final state has an observed native block-entity owner")?;
                    require(seen.insert(b.position),"overlapping live jigsaw writes require transactional ordered processing")?;
                    require(out.len()<budget,"jigsaw block writes exceed synchronous edit budget")?;
                    out.push(b);
                }
                Ok(())
            }
        }
    }
    require(!pieces.is_empty(),"empty jigsaw start")?;
    let mut blocks=Vec::new();let mut seen=BTreeSet::new();
    for p in pieces{collect(assets,&p.element,p.transform,None,&mut blocks,&mut seen,budget)?;}
    Ok(CommandStructureBlocks{bounds,keep_liquids,blocks})
}

/// PlaceCommand.placeStructure calls Structure.generate with an always-true
/// biome predicate, keeping the pinned selected structure's own start logic.
pub fn plan_overworld_command_structure(
    generator:&crate::worldgen::OverworldGenerator<'_>,structure:&str,source:[i32;2],budget:usize,
)->AssetResult<CommandStructureBlocks>{
    let def=generator.assets().structures.get(structure).ok_or_else(||fail("unknown official structure"))?;
    require(def.kind=="minecraft:jigsaw","specialized live structure placement needs native sidecar/processor owner")?;
    let p=plan_overworld_jigsaw_start_with_gate(generator,structure,source,false,Some(budget))?
        .ok_or_else(||fail("structure start generation failed"))?;
    command_blocks_from_jigsaw(generator.assets(),&p.pieces,p.actual_bounds,p.keep_liquids,budget)
}

/// JigsawPlacement.generateJigsaw's pinned command context: feature-seeded
/// generation context, supplied connector and position, no projection or
/// aliases, expansion disabled, distance 128, zero padding, default liquids.
/// MC 26.3 generateJigsaw constructs MaxDistance(128), setting both axes.
fn overworld_command_jigsaw_config<'a>(
    generator:&crate::worldgen::OverworldGenerator<'_>,pool:&'a str,target:&'a str,start:[i32;3],depth:i32,budget:usize,
)->AssetResult<JigsawRootConfig<'a>>{
    require((1..=20).contains(&depth),"jigsaw depth outside pinned command bounds")?;
    require(generator.assets().pools.contains_key(pool),"unknown official jigsaw pool")?;
    let source=[start[0].div_euclid(16),start[2].div_euclid(16)];
    let rng=LegacyStructureRandom::feature(generator.seed(),source[0],source[1]);
    Ok(JigsawRootConfig{
        start,pool,anchor:Some(target),max_depth:depth,expansion:false,distance_x:128,distance_y:128,
        padding_bottom:0,padding_top:0,project_surface:false,valid:None,aliases:BTreeMap::new(),
        piece_limit:Some(budget),block_only:true,random:TemplatePlacementRandom::Legacy{state:rng.state},
    })
}
pub fn plan_overworld_command_jigsaw(
    generator:&crate::worldgen::OverworldGenerator<'_>,pool:&str,target:&str,start:[i32;3],depth:i32,budget:usize,
)->AssetResult<CommandStructureBlocks>{
    let config=overworld_command_jigsaw_config(generator,pool,target,start,depth,budget)?;
    let p=plan_jigsaw_pieces(generator,config)?
        .ok_or_else(||fail("jigsaw selected start or connector unavailable"))?;
    command_blocks_from_jigsaw(generator.assets(),&p.pieces,p.bounds,true,budget)
}

/// A selected Overworld command start before native side effects are
/// committed. The old block-only adapter is intentionally not widened:
/// its runtime consumer cannot publish BE/entity/loot/feature sidecars.
/// A native caller must choose the appropriate prepared stage and reconcile
/// each real native result before asking for the next stage.
#[derive(Debug)]
pub enum NativeOverworldStart {
    Jigsaw { start: PlannedJigsawStart, seed: i64 },
    Large(crate::worldgen_large_structures::LargeStructurePlacementPlan),
    BuriedTreasure { source_chunk: [i32;2] },
    Template(NativeSpecializedTemplateStart),
    EndCity(crate::worldgen_dims_structures::EndCityStart),
}
/// Specialized starts sharing the same actual heightmap-adjusted template
/// preparation contract. Other native starts have different owner APIs and
/// cannot enter this typed projection stage.
#[derive(Debug)]
pub enum NativeSpecializedTemplateStart {
    Igloo(crate::worldgen_dims_structures::IglooStart),
    Shipwreck(crate::worldgen_dims_structures::ShipwreckStart),
}

/// Actual PlaceCommand structure.generate selection with the command's
/// always-true biome predicate. Generator terrain constraints still apply.
/// No calls to native publication are invented by selecting a start.
pub fn select_native_overworld_start(
    generator:&crate::worldgen::OverworldGenerator<'_>,structure:&str,source:[i32;2],max_pieces:usize,
)->AssetResult<NativeOverworldStart>{
    use crate::worldgen_dims_structures as dims;
    use crate::worldgen_large_structures as large;
    require(max_pieces>0,"native structure piece budget is zero")?;
    let assets=generator.assets();let seed=generator.seed();let [cx,cz]=source;
    let def=assets.structures.get(structure).ok_or_else(||fail("unknown official structure"))?;
    let settings=assets.noise_settings.get("minecraft:overworld").ok_or_else(||fail("missing Overworld generator settings"))?;
    let map_error=|e:dims::DimensionStructureError|fail(e.to_string());
    let selected=match def.kind.as_str(){
        "minecraft:jigsaw"=>{
            let Some((mut config,keep_liquids))=overworld_jigsaw_config(generator,structure,source,false,Some(max_pieces))? else{return Err(fail("selected native Jigsaw root unavailable"));};
            // Keep the actual piece cap; don't run the old block-only
            // gate on each selected leaf when the native consumer needs
            // full structured geometry instead of a bare state vector.
            config.block_only=false;
            let planned=plan_jigsaw_pieces(generator,config)?.ok_or_else(||fail("selected native Jigsaw start unavailable"))?;
            let adaptation=TerrainAdaptation::for_structure(assets,structure)?;
            let reference_bounds=if adaptation==TerrainAdaptation::None{planned.bounds}else{inflated_box(planned.bounds,12)?};
            NativeOverworldStart::Jigsaw{seed,start:PlannedJigsawStart{structure:structure.to_owned(),source_chunk:source,generation_point:planned.generation_point,
                pieces:planned.pieces,actual_bounds:planned.bounds,reference_bounds,adaptation,keep_liquids}}
        }
        "minecraft:buried_treasure"=>NativeOverworldStart::BuriedTreasure{source_chunk:source},
        "minecraft:igloo"=>NativeOverworldStart::Template(NativeSpecializedTemplateStart::Igloo(dims::IglooStart::selected_start(assets,seed,cx,cz).map_err(map_error)?)),
        "minecraft:shipwreck"=>{
            let beached=field(&def.parameters,"is_beached")?.as_bool().ok_or_else(||fail("invalid shipwreck beached selector"))?;
            NativeOverworldStart::Template(NativeSpecializedTemplateStart::Shipwreck(dims::ShipwreckStart::selected_start(assets,seed,cx,cz,beached).map_err(map_error)?))
        }
        "minecraft:end_city"=>NativeOverworldStart::EndCity(dims::EndCityStart::selected_start(assets,seed,cx,cz,true,
            |x,z|Ok(generator.base_world_surface_y(x,z)?-1), |_|Ok(true)).map_err(map_error)?.ok_or_else(||fail("End city terrain generation point unavailable"))?),
        "minecraft:fortress"=>NativeOverworldStart::Large(large::generate_nether_fortress(assets,seed,cx,cz)?),
        "minecraft:stronghold"=>NativeOverworldStart::Large(large::generate_stronghold_topology(seed,cx,cz,settings.sea_level,settings.min_y)?.into_placement_plan(assets)?),
        "minecraft:mineshaft"=>{
            let kind=match field(&def.parameters,"mineshaft_type")?.as_str(){Some("normal")=>large::MineshaftType::Normal,Some("mesa")=>large::MineshaftType::Mesa,_=>return Err(fail("unknown official mineshaft type"))};
            NativeOverworldStart::Large(large::generate_mineshaft_topology(seed,cx,cz,kind,settings.sea_level,settings.min_y,|x,z|generator.base_world_surface_y(x,z))?.into_placement_plan(assets)?)
        }
        "minecraft:ocean_monument"=>{
            let [x,z]=[narrow(i64::from(cx)*16+9)?,narrow(i64::from(cz)*16+9)?];
            let surrounding=assets.biome_tags.get("minecraft:required_ocean_monument_surrounding").ok_or_else(||fail("missing monument surrounding biome tag"))?;
            // Monument's required surrounding biomes are independent of the
            // command's final always-true structure-biome predicate.
            require(generator.biomes_within_all([x,settings.sea_level,z],29,surrounding)?,"monument surrounding biome requirement not met")?;
            NativeOverworldStart::Large(large::generate_ocean_monument_topology(seed,cx,cz)?.into_placement_plan(assets)?)
        }
        "minecraft:woodland_mansion"=>{
            let [x,z]=[narrow(i64::from(cx)*16+7)?,narrow(i64::from(cz)*16+7)?];
            let (dx,dz)=match ROTATIONS[LegacyStructureRandom::feature(seed,cx,cz).int(4)? as usize]{BlockRotation::None=>(5,5),BlockRotation::Clockwise90=>(-5,5),BlockRotation::Clockwise180=>(-5,-5),BlockRotation::Counterclockwise90=>(5,-5)};
            let mut y=i32::MAX;for (xx,zz) in [(x,z),(x+dx,z),(x,z+dz),(x+dx,z+dz)]{y=y.min(generator.base_world_surface_y(xx,zz)?-1);}
            require(y>=60,"mansion terrain generation point unavailable")?;
            NativeOverworldStart::Large(large::generate_woodland_mansion(assets,seed,cx,cz,y)?)
        }
        // More specialized starts still need their exact native terrain,
        // cold-biome, feature and ordered loot/entity-capable generation
        // owners. Selection must not manufacture a successful empty start.
        _=>return Err(fail(format!("native structured selection unavailable for {structure} ({})",def.kind))),
    };
    let count=match &selected{
        NativeOverworldStart::Jigsaw{start,..}=>start.pieces.len(),
        NativeOverworldStart::Large(p)=>p.pieces.len(),
        NativeOverworldStart::EndCity(p)=>p.pieces.len(),
        NativeOverworldStart::Template(NativeSpecializedTemplateStart::Igloo(p))=>p.basement_units().map_or(1,|n|n as usize+1),
        NativeOverworldStart::Template(NativeSpecializedTemplateStart::Shipwreck(_))=>1,
        NativeOverworldStart::BuriedTreasure{..}=>1,
    };
    require(count>0&&count<=max_pieces,"native selected structure exceeds piece budget")?;
    Ok(selected)
}

#[derive(Debug,Clone)]
enum NativeJigsawLeaf {
    Template { legacy:bool, location:String, processors:crate::worldgen::ProcessorBinding,
        projection:crate::worldgen::PoolProjection, transform:TemplateTransform },
    Feature { feature:String, transform:TemplateTransform },
}
fn append_native_jigsaw_leaves(out:&mut Vec<NativeJigsawLeaf>,element:&crate::worldgen::PoolElement,transform:TemplateTransform,inherited:Option<crate::worldgen::PoolProjection>){
    use crate::worldgen::PoolElement;
    match element {
        PoolElement::Empty=>{},
        PoolElement::List{elements,projection}=>{for child in elements{append_native_jigsaw_leaves(out,child,transform,Some(inherited.unwrap_or(*projection)));}},
        PoolElement::Single{legacy,location,processors,projection}=>out.push(NativeJigsawLeaf::Template{legacy:*legacy,location:location.clone(),processors:processors.clone(),projection:inherited.unwrap_or(*projection),transform}),
        PoolElement::Feature{feature,..}=>out.push(NativeJigsawLeaf::Feature{feature:feature.clone(),transform}),
    }
}
/// An ordered per-chunk sequence of exact selected Jigsaw leaves. Lists
/// preserve their inherited projection and order; a feature is a native
/// effect step, never replaced with a block. The caller supplies the real
/// refreshed preimage and decoration RNG at each next step.
#[derive(Debug)]
pub struct NativeJigsawChunkPlan {
    target:[i32;2],reference:[i32;3],seed:i64,keep_liquids:bool,
    leaves:Vec<NativeJigsawLeaf>,
}
#[derive(Debug)]
pub enum NativeJigsawChunkStep {
    /// Concrete processed, clipped postimage and native sidecars. The raw
    /// NBT is not stamped with a guessed loot seed: actual BE creation and
    /// RandomizableContainer acceptance determine that draw during native
    /// publication. Reconcile these writes/entities/markers in order first.
    Template { overlay:Box<GeometryOverlay>, next_step:usize },
    /// Caller runs the actual configured feature using the genuine RNG and
    /// updates the preimage/RNG before next_step; do not skip it.
    Feature { intent:DeferredPoolFeature, next_step:usize },
}
impl NativeOverworldStart {
    pub fn jigsaw_chunk_plan(&self,target:[i32;2])->AssetResult<NativeJigsawChunkPlan>{
        let Self::Jigsaw{start,seed}=self else{return Err(fail("selected start is not Jigsaw"));};
        let root=start.pieces.first().ok_or_else(||fail("empty selected Jigsaw"))?;
        let reference=[root.bounds.min[0]+(root.bounds.max_exclusive[0]-root.bounds.min[0])/2,root.bounds.min[1],root.bounds.min[2]+(root.bounds.max_exclusive[2]-root.bounds.min[2])/2];
        let x=narrow(i64::from(target[0])*16)?;let z=narrow(i64::from(target[1])*16)?;
        // PlaceCommand.lambda$placeStructure$1 uses the full live height
        // range, distinct from ChunkGenerator.getWritableArea's bottom exclusion.
        let clip=P1Box::half_open([x,crate::types::MIN_Y,z],[narrow(i64::from(x)+16)?,crate::types::MAX_Y_EXCLUSIVE,narrow(i64::from(z)+16)?])?;
        let mut leaves=Vec::new();
        for piece in &start.pieces{if clip.intersection(piece.bounds).is_some(){append_native_jigsaw_leaves(&mut leaves,&piece.element,piece.transform,None);}}
        Ok(NativeJigsawChunkPlan{target,reference,seed:*seed,keep_liquids:start.keep_liquids,leaves})
    }

}
impl NativeSpecializedTemplateStart {
    /// Prepare true specialized template/marker projection from the actual
    /// selected igloo/shipwreck start and caller's loaded region heightmap.
    /// The caller must consume loot/entity/snow intents in native order.
    /// This is not a successful native command receipt.
    pub fn specialized_template_chunk(&self,assets:&WorldgenAssets,region:&GeneratedStructureRegion,target:[i32;2],random:&mut TemplatePlacementRandom)->AssetResult<Vec<crate::worldgen_dims_structures::ProcessedTemplatePiece>>{
        use crate::worldgen_dims_structures as dims;
        let map_error=|e:dims::DimensionStructureError|fail(e.to_string());
        let clip=dims::ChunkClip::new(target[0],target[1],crate::types::MIN_Y,crate::types::MAX_Y_EXCLUSIVE).map_err(map_error)?;
        region.chunk_at(narrow(i64::from(target[0])*16)?,narrow(i64::from(target[1])*16)?)?;
        let height=|kind:dims::StructureHeightmap,x,z|->dims::GenerationResult<i32>{
            let map=match kind{dims::StructureHeightmap::WorldSurfaceWg=>"WORLD_SURFACE_WG",dims::StructureHeightmap::OceanFloorWg=>"OCEAN_FLOOR_WG",dims::StructureHeightmap::MotionBlockingNoLeaves=>"MOTION_BLOCKING_NO_LEAVES"};
            Ok(region.heightmap(map,x,z)?)
        };
        match self {
            Self::Igloo(start)=>start.adjust_pieces(assets,height).map_err(map_error)?.into_iter().map(|p|dims::plan_igloo_piece_chunk(assets,p,clip).map_err(map_error)).collect(),
            Self::Shipwreck(start)=>{
                let piece=start.adjust_piece(assets,height,||Ok(template_random_int(random,3)? as u32)).map_err(map_error)?;
                Ok(vec![dims::plan_shipwreck_piece_chunk(assets,piece,clip).map_err(map_error)?])
            }
        }
    }
}
impl NativeOverworldStart {
    /// Actual End-city selected piece projection, keeping the native
    /// spawnability decision external; never substitute a permissive test.
    pub fn end_city_piece_chunk(&self,assets:&WorldgenAssets,piece_index:usize,target:[i32;2],spawnable:impl FnMut([i32;3])->crate::worldgen_dims_structures::GenerationResult<bool>)->AssetResult<crate::worldgen_dims_structures::EndCityChunkProjection>{
        use crate::worldgen_dims_structures as dims;
        let Self::EndCity(start)=self else{return Err(fail("selected start is not End city"));};
        let p=start.pieces.get(piece_index).ok_or_else(||fail("End city selected piece index out of bounds"))?;
        let clip=dims::ChunkClip::new(target[0],target[1],crate::types::MIN_Y,crate::types::MAX_Y_EXCLUSIVE).map_err(|e|fail(e.to_string()))?;
        dims::plan_end_city_piece_chunk(assets,p,clip,spawnable).map_err(|e|fail(e.to_string()))
    }

    /// Exact buried treasure ground scan and chest intent. No fabricated
    /// BlockEntity or LootTableSeed: native creation must resolve the intent.
    pub fn buried_treasure_chunk(&self,assets:&WorldgenAssets,region:&GeneratedStructureRegion,target:[i32;2])->AssetResult<Option<crate::worldgen_dims_structures::BuriedTreasurePlan>>{
        use crate::worldgen_dims_structures as dims;
        let Self::BuriedTreasure{source_chunk}=self else{return Err(fail("selected start is not buried treasure"));};
        if &target!=source_chunk{return Ok(None);}
        let [x,z]=[narrow(i64::from(target[0])*16+9)?,narrow(i64::from(target[1])*16+9)?];
        let floor=region.heightmap("OCEAN_FLOOR_WG",x,z)?;
        let clip=dims::ChunkClip::new(target[0],target[1],crate::types::MIN_Y,crate::types::MAX_Y_EXCLUSIVE).map_err(|e|fail(e.to_string()))?;
        dims::plan_buried_treasure(assets,clip,floor,|p|{
            let state=region.state_at(p)?;
            let facts=crate::block_props::official_26_3::official_block_props_26_3(state as usize).ok_or_else(||fail("missing official solid render for buried treasure"))?;
            Ok(dims::StructureTerrainBlock{state,solid_render:facts.is_solid_render()})
        }).map_err(|e|fail(e.to_string()))
    }
}
impl NativeJigsawChunkPlan {
    pub fn step_count(&self)->usize{self.leaves.len()}
    /// Only prepare this ordered native step. The future live owner must
    /// actually publish it and then supply updated region/RNG for next_step.
    /// A missing chunk/shape or unsupported leaf fails closed. This never
    /// generates a fake placement receipt or drops conditional sidecars.
    pub fn prepare_step(&self,assets:&WorldgenAssets,region:&GeneratedStructureRegion,step:usize,random:&TemplatePlacementRandom,full_shape:Option<&dyn Fn([i32;3],u32)->AssetResult<bool>>)->AssetResult<Option<NativeJigsawChunkStep>>{
        if step==self.leaves.len(){return Ok(None);}
        let leaf=self.leaves.get(step).ok_or_else(||fail("native Jigsaw step outside ordered plan"))?;
        let [cx,cz]=self.target;let chunk=region.chunk_at(narrow(i64::from(cx)*16)?,narrow(i64::from(cz)*16)?)?;
        match leaf{
            NativeJigsawLeaf::Template{legacy,location,processors,projection,transform}=>{
                let clipped=raw_processed_template(assets,region,RawTemplateInput{
                    location,legacy:*legacy,processors,projection:*projection,transform:*transform,
                    reference:self.reference,cx,cz,seed:self.seed,keep_jigsaws:false,command_clip:true,full_shape,
                })?;
                let overlay=clipped.overlay_geometry_only(assets,chunk.clone(),self.keep_liquids)?;
                Ok(Some(NativeJigsawChunkStep::Template{overlay:Box::new(overlay),next_step:step+1}))
            }
            NativeJigsawLeaf::Feature{feature,transform}=>{
                require(assets.registries.get("placed_feature").is_some_and(|entries|entries.contains_key(feature)),"unknown native placed feature")?;
                Ok(Some(NativeJigsawChunkStep::Feature{intent:DeferredPoolFeature{feature:feature.clone(),position:transform.origin,target_chunk:self.target,random_at_deferred:random.clone()},next_step:step+1}))
            }
        }
    }
}

/// Run the actual MC 26.3 generation-point and selected-piece authority
/// for the supported Overworld specializations. This does not place their
/// blocks or claim worldgen publication. An unsupported native start is
/// an error, never a silently failed weighted member.
fn admits_overworld_structure_start(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    id: &str,
    source: [i32;2],
    valid: &BTreeSet<String>,
    portal_columns: &std::cell::RefCell<BTreeMap<[i32;2],Vec<u32>>>,
) -> AssetResult<bool> {
    use crate::worldgen_dims_structures as dims;
    use crate::worldgen_large_structures as large;
    let assets=generator.assets();
    let def=assets.structures.get(id).ok_or_else(||fail("unknown official structure"))?;
    let at_biome=|p:[i32;3]|->AssetResult<bool>{
        let [x,y,z]=p.map(|v|v.div_euclid(4));
        Ok(valid.contains(generator.sample_biome(x,y,z)?))
    };
    let seed=generator.seed();
    let [cx,cz]=source;
    let x=narrow(i64::from(cx)*16)?;
    let z=narrow(i64::from(cz)*16)?;
    let settings=assets.noise_settings.get("minecraft:overworld")
        .ok_or_else(||fail("missing Overworld generator settings"))?;
    let surface=|x:i32,z:i32|->AssetResult<i32>{Ok(generator.base_world_surface_y(x,z)?-1)};
    let dims_surface=|x,z|surface(x,z).map_err(dims::DimensionStructureError::from);
    let map_error=|e:dims::DimensionStructureError|fail(e.to_string());
    match def.kind.as_str(){
        "minecraft:jigsaw"=>{
            let Some((mut config,_))=overworld_jigsaw_config(generator,id,source,false,None)?else{return Ok(false);};
            config.valid=Some(valid.clone());
            return Ok(select_jigsaw_root(generator,&mut config)?.is_some());
        }
        "minecraft:stronghold"=>{
            // StrongholdStructure.GenerationStub is exactly ChunkPos.getWorldPosition,
            // not the relocated room's below-ground minimum corner.
            if !at_biome([x,0,z])?{return Ok(false);}
            return Ok(!large::generate_stronghold_topology(seed,cx,cz,settings.sea_level,settings.min_y)?.pieces.is_empty());
        }
        "minecraft:mineshaft"=>{
            let kind=match field(&def.parameters,"mineshaft_type")?.as_str(){
                Some("normal")=>large::MineshaftType::Normal,
                Some("mesa")=>large::MineshaftType::Mesa,
                _=>return Err(fail("unknown official mineshaft type")),
            };
            let topology=large::generate_mineshaft_topology(seed,cx,cz,kind,settings.sea_level,settings.min_y,
                |x,z|generator.base_world_surface_y(x,z))?;
            return Ok(!topology.pieces.is_empty()&&at_biome([x+8,50+topology.vertical_offset,z])?);
        }
        "minecraft:ruined_portal"=>{
            // Reuse native portal setup/template/rotation/height choice.
            // ColdEnoughToSnow affects postprocess properties, not whether
            // the selected generation point is a valid locate start.
            // All weighted portal variants use the same actual generator's
            // base noise columns; reuse them within this candidate chunk.
            // No cached biome admission or structure result is fabricated.
            let opaque=|map:dims::StructureHeightmap,state:u32|->AssetResult<bool>{
                let facts=crate::block_props::official_block_physics_26_3(state)
                    .ok_or_else(||fail("unknown base portal block physics"))?;
                Ok(match map{
                    dims::StructureHeightmap::WorldSurfaceWg=>facts.is_world_surface(),
                    dims::StructureHeightmap::OceanFloorWg=>facts.is_ocean_floor(),
                    dims::StructureHeightmap::MotionBlockingNoLeaves=>facts.is_motion_blocking_no_leaves(),
                })
            };
            let point=dims::RuinedPortalStart::selected_generation_point(
                assets,id,dims::RuinedPortalSelection{seed,chunk:[cx,cz],min_y:crate::types::MIN_Y,max_y_exclusive:crate::types::MAX_Y_EXCLUSIVE},
                |map,x,z|{
                    let mut cache=portal_columns.borrow_mut();
                    if let std::collections::btree_map::Entry::Vacant(e)=cache.entry([x,z]){
                        e.insert(generator.base_noise_column(x,z)?);
                    }
                    let row=cache.get(&[x,z]).ok_or_else(||fail("missing portal height column"))?;
                    for (i,state) in row.iter().enumerate().rev(){if opaque(map,*state)?{
                        return Ok(crate::types::MIN_Y+i as i32+1);
                    }}
                    Ok(crate::types::MIN_Y)
                },
                |map,[x,y,z]|{
                    if !(crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).contains(&y){return Ok(false);}
                    let mut cache=portal_columns.borrow_mut();
                    if let std::collections::btree_map::Entry::Vacant(e)=cache.entry([x,z]){
                        e.insert(generator.base_noise_column(x,z)?);
                    }
                    let row=cache.get(&[x,z]).ok_or_else(||fail("missing portal opacity column"))?;
                    Ok(opaque(map,row[(y-crate::types::MIN_Y)as usize])?)
                },
                |p|Ok(at_biome(p)?),
            ).map_err(map_error)?;
            return Ok(point.is_some());
        }
        "minecraft:woodland_mansion"=>{
            let (x7,z7)=(x+7,z+7);
            if !generator.biome_column_can_match(x7,z7,valid)?{return Ok(false);}
            let rotation=ROTATIONS[LegacyStructureRandom::feature(seed,cx,cz).int(4)? as usize];
            let (dx,dz)=match rotation{
                BlockRotation::None=>(5,5),BlockRotation::Clockwise90=>(-5,5),
                BlockRotation::Clockwise180=>(-5,-5),BlockRotation::Counterclockwise90=>(5,-5),
            };
            let mut y=i32::MAX;
            for (xx,zz) in [(x7,z7),(x7+dx,z7),(x7,z7+dz),(x7+dx,z7+dz)]{y=y.min(surface(xx,zz)?);}
            if y<60||!at_biome([x7,y,z7])?{return Ok(false);}
            return Ok(!large::generate_woodland_mansion(assets,seed,cx,cz,y)?.pieces.is_empty());
        }
        _=>{}
    }
    // Structure.onTopOfChunkCenter first checks the entire biome column,
    // then the actual first occupied generation point at the chunk middle.
    let kind=def.kind.as_str();
    let ocean_floor=match kind{
        "minecraft:buried_treasure"|"minecraft:ocean_ruin"|"minecraft:ocean_monument"=>true,
        "minecraft:shipwreck"=>!field(&def.parameters,"is_beached")?.as_bool()
            .ok_or_else(||fail("invalid shipwreck beached selector"))?,
        "minecraft:igloo"|"minecraft:swamp_hut"|"minecraft:desert_pyramid"|"minecraft:jungle_temple"=>false,
        _=>return Err(fail(format!("specialized structure start authority unavailable: {id}"))),
    };
    if !generator.biome_column_can_match(x+8,z+8,valid)?{return Ok(false);}
    let y=if ocean_floor{generator.base_ocean_floor_y(x+8,z+8)?-1}else{surface(x+8,z+8)?};
    if !at_biome([x+8,y,z+8])?{return Ok(false);}
    match kind{
        // The pinned BuriedTreasureStructure.generatePieces unconditionally
        // adds its single piece at chunk block (9,90,9); postProcess treasure
        // material/loot does not control start validity.
        "minecraft:buried_treasure"=>Ok(true),
        "minecraft:igloo"=>{dims::IglooStart::selected_start(assets,seed,cx,cz).map_err(map_error)?;Ok(true)}
        "minecraft:swamp_hut"=>{dims::SwampHutStart::selected_start(assets,seed,cx,cz).map_err(map_error)?;Ok(true)}
        "minecraft:shipwreck"=>{dims::ShipwreckStart::selected_start(assets,seed,cx,cz,!ocean_floor).map_err(map_error)?;Ok(true)}
        "minecraft:ocean_ruin"=>{
            let temp=match field(&def.parameters,"biome_temp")?.as_str(){
                Some("warm")=>dims::OceanRuinTemperature::Warm,Some("cold")=>dims::OceanRuinTemperature::Cold,
                _=>return Err(fail("invalid official ocean ruin temperature")),
            };
            Ok(!dims::OceanRuinStart::selected_start(assets,seed,cx,cz,temp).map_err(map_error)?.pieces.is_empty())
        }
        "minecraft:desert_pyramid"=>Ok(dims::DesertPyramidStart::selected_start(
            assets,seed,cx,cz,settings.sea_level,true,dims_surface).map_err(map_error)?.is_some()),
        "minecraft:jungle_temple"=>Ok(dims::JungleTempleStart::selected_start(
            assets,seed,cx,cz,settings.sea_level,true,dims_surface).map_err(map_error)?.is_some()),
        "minecraft:ocean_monument"=>{
            let surrounding=assets.biome_tags.get("minecraft:required_ocean_monument_surrounding")
                .ok_or_else(||fail("missing official monument surrounding biome tag"))?;
            if !generator.biomes_within_all([x+9,settings.sea_level,z+9],29,surrounding)?{return Ok(false);}
            Ok(!large::generate_ocean_monument_topology(seed,cx,cz)?.pieces.is_empty())
        }
        _=>Err(fail("unreachable unsupported locate specialization")),
    }
}

/// MC 26.3 ChunkGenerator.getNearestGeneratedStructure loops X outer,
/// Z inner, visits only this placement-grid ring boundary, and immediately
/// returns the first generated member. The caller compares those first hits
/// across placements in the same ring, not all starts by Euclidean distance.
fn search_structure_ring<T>(ring:i64,mut visit:impl FnMut(i64,i64)->AssetResult<Option<T>>)->AssetResult<Option<T>>{
    for dx in -ring..=ring{
        if dx.abs()==ring{
            for dz in -ring..=ring{if let Some(hit)=visit(dx,dz)?{return Ok(Some(hit));}}
        }else{
            if let Some(hit)=visit(dx,-ring)?{return Ok(Some(hit));}
            if let Some(hit)=visit(dx,ring)?{return Ok(Some(hit));}
        }
    }
    Ok(None)
}
fn placement_locate_offset(placement:&crate::worldgen::StructurePlacement)->AssetResult<[i32;3]>{
    if let crate::worldgen::StructurePlacement::RandomSpread{extras,..}=placement
        && let Some(v)=extras.get("locate_offset"){
        let a=v.as_array().ok_or_else(||fail("invalid structure locate offset"))?;
        require(a.len()==3,"invalid structure locate offset length")?;
        return Ok([int_json(&a[0])?,int_json(&a[1])?,int_json(&a[2])?]);
    }
    Ok([0;3])
}

type LocateOverworldMembers<'a> = (Vec<(&'a String,&'a crate::worldgen::StructureSet)>, BTreeMap<String,BTreeSet<String>>);

/// Resolve the requested official placement sets and their members eligible
/// for this generator's Overworld biome source, without compiling noise,
/// sampling terrain or attempting any structure start. Both the command's
/// synchronous preflight and the actual search use this same authority.
fn locate_overworld_members<'a>(
    assets:&'a WorldgenAssets,structure:&str,
)->AssetResult<LocateOverworldMembers<'a>>{
    require(assets.structures.contains_key(structure),&format!("There is no structure with type \"{structure}\""))?;
    let possible:BTreeSet<_>=assets.biome_parameters.iter().map(|p|p.biome.as_str()).collect();
    let mut valid_members=BTreeMap::new();
    let sets:Vec<_>=assets.structure_sets.iter().filter(|(_,set)|set.structures.iter().any(|(id,_)|id==structure)).collect();
    for (_,set) in &sets{
        for (id,_) in &set.structures{
            let def=assets.structures.get(id).ok_or_else(||fail("unknown member in official structure set"))?;
            let biomes=resolved_biome_ids(assets,&def.biomes)?;
            if biomes.iter().any(|b|possible.contains(b.as_str())){
                valid_members.insert(id.clone(),biomes);
            }
        }
    }
    Ok((sets,valid_members))
}

pub fn is_overworld_structure_locate_eligible(
    assets:&WorldgenAssets,structure:&str,
)->AssetResult<bool>{
    let (_,members)=locate_overworld_members(assets,structure)?;
    Ok(members.contains_key(structure))
}

/// Eligibility is checked against the actual pinned generator biome source
/// before deciding whether a native seeded placement owner is available.
pub fn is_structure_locate_eligible_in_dimension(
    assets:&WorldgenAssets,structure:&str,dimension:&str,
)->AssetResult<bool>{
    if dimension=="minecraft:overworld"{return is_overworld_structure_locate_eligible(assets,structure);}
    let def=assets.structures.get(structure).ok_or_else(||fail(format!("There is no structure with type \"{structure}\"")))?;
    let tag=match dimension{"minecraft:the_nether"=>"minecraft:is_nether","minecraft:the_end"=>"minecraft:is_end",
        _=>return Err(fail("Structure dimension biome-source eligibility unavailable")),};
    let possible=assets.biome_tags.get(tag).ok_or_else(||fail("missing official dimension biome source"))?;
    let members=resolved_biome_ids(assets,&def.biomes)?;
    Ok(assets.structure_sets.values().any(|set|set.structures.iter().any(|(id,_)|id==structure))
        && members.iter().any(|id|possible.contains(id)))
}

#[derive(Clone,Copy)]
enum LocateRange{ChunkRadius(u32),SpacingRings(u32)}

/// SDK API: explicit and bounded CHUNK radius, not placement-grid rings.
pub fn locate_overworld_structure_position(
    generator:&crate::worldgen::OverworldGenerator<'_>,structure:&str,origin:[i32;2],radius_chunks:u32,
)->AssetResult<Option<[i32;3]>>{
    require(radius_chunks<=1024,"locate chunk radius exceeds limit")?;
    locate_overworld_structure_position_in_range(generator,structure,origin,LocateRange::ChunkRadius(radius_chunks))
}

/// Native LocateCommand.MAX_STRUCTURE_SEARCH_RADIUS: inclusive 0..=100
/// random-spread spacing rings. Concentric placements search all candidates.
pub fn locate_overworld_command_structure_position(
    generator:&crate::worldgen::OverworldGenerator<'_>,structure:&str,origin:[i32;2],
)->AssetResult<Option<[i32;3]>>{
    locate_overworld_structure_position_in_range(generator,structure,origin,LocateRange::SpacingRings(100))
}

/// Lower bound for a ring candidate's final chunk-middle distance. Pinned
/// 112-block quart search can move the initial chunk by at most 7 per axis.
fn concentric_distance_lower_bound(initial:[i32;2],origin:[i32;2])->i128{
    (0..2).map(|axis|{
        let center=i128::from(initial[axis])*16+8;
        let q=i128::from(origin[axis]);
        let delta=(q-center).abs().saturating_sub(112).max(0);
        delta*delta
    }).sum()
}

fn locate_overworld_structure_position_in_range(
    generator:&crate::worldgen::OverworldGenerator<'_>,structure:&str,origin:[i32;2],range:LocateRange,
)->AssetResult<Option<[i32;3]>>{
    use crate::worldgen::StructurePlacement;
    require(origin.iter().all(|n|n.abs_diff(0)<=30_000_000),"locate origin outside world border")?;
    let assets=generator.assets();
    let (sets,valid_members)=locate_overworld_members(assets,structure)?;
    if !valid_members.contains_key(structure){return Ok(None);}
    let [ox,oz]=origin.map(|v|v.div_euclid(16));
    let chunk_radius=match range{LocateRange::ChunkRadius(radius)=>Some(radius),LocateRange::SpacingRings(_)=>None};
    let dist=|p:[i32;3]|->i128{
        let dx=i128::from(p[0])-i128::from(origin[0]);let dz=i128::from(p[2])-i128::from(origin[1]);
        dx*dx+dz*dz
    };
    let visit=|set_id:&str,set:&crate::worldgen::StructureSet,c:[i32;2]|->AssetResult<Option<[i32;3]>>{
        if chunk_radius.is_some_and(|radius|c[0].abs_diff(ox)>radius||c[1].abs_diff(oz)>radius){return Ok(None);}
        if matches!(set.placement,StructurePlacement::RandomSpread{..})
            && !is_random_spread_structure_chunk(assets,set_id,generator.seed(),c[0],c[1])?{return Ok(None);}
        let portal_columns=std::cell::RefCell::new(BTreeMap::new());
        for id in weighted_structure_attempt_order(assets,set_id,generator.seed(),c[0],c[1])?{
            let Some(valid)=valid_members.get(&id)else{continue;};
            if admits_overworld_structure_start(generator,&id,c,valid,&portal_columns)?{
                if id==structure{
                    let origin=[narrow(i64::from(c[0])*16)?,0,narrow(i64::from(c[1])*16)?];
                    return Ok(Some(add_pos(origin,placement_locate_offset(&set.placement)?)?));
                }
                return Ok(None);
            }
        }
        Ok(None)
    };
    let mut best:Option<[i32;3]>=None;
    let mut random_sets=Vec::new();
    let mut max_ring=0;
    for (set_id,set) in sets{
        match &set.placement{
            StructurePlacement::ConcentricRings{..}=>{
                // The ring placement's internal comparison is at chunk
                // middle block (8,32,8), but the returned position is the
                // placement's getLocatePos, not that ranking point.
                let mut ring_best=None;let mut ring_dist=i128::MAX;
                if let Some(radius)=chunk_radius{
                    let radius=i64::from(radius);
                    let wanted=([narrow(i64::from(ox)-radius)?,narrow(i64::from(oz)-radius)?],
                        [narrow(i64::from(ox)+radius)?,narrow(i64::from(oz)+radius)?]);
                    for r in concentric_ring_placements_near(generator,set_id,Some(wanted))?{
                        let p=[narrow(i64::from(r.chosen_chunk[0])*16+8)?,32,narrow(i64::from(r.chosen_chunk[1])*16+8)?];
                        let d=dist(p);
                        if d<ring_dist && let Some(hit)=visit(set_id,set,r.chosen_chunk)?{ring_best=Some(hit);ring_dist=d;}
                    }
                }else{
                    // No radius cutoff. Resolve every candidate that can
                    // beat the nearest actual generating member. The full
                    // official RNG stream is retained; independent biome
                    // samples are pruned only by rigorous distance bounds.
                    // Preserve the official original ring order on ties.
                    let (candidates,preferred)=concentric_ring_candidates(generator,set_id)?;
                    let mut ordered:Vec<_>=candidates.into_iter().enumerate().map(|(slot,(initial,seed))|
                        (concentric_distance_lower_bound(initial,origin),slot,initial,seed)).collect();
                    ordered.sort_unstable_by_key(|&(lower,slot,_,_)|(lower,slot));
                    let mut best_slot=usize::MAX;
                    for (lower,slot,initial,seed) in ordered{
                        if (lower,slot)>=(ring_dist,best_slot){break;}
                        let r=resolve_concentric_ring_candidate(generator,initial,seed,&preferred)?;
                        let p=[narrow(i64::from(r.chosen_chunk[0])*16+8)?,32,narrow(i64::from(r.chosen_chunk[1])*16+8)?];
                        let d=dist(p);
                        if (d,slot)<(ring_dist,best_slot) && let Some(hit)=visit(set_id,set,r.chosen_chunk)?{
                            ring_best=Some(hit);ring_dist=d;best_slot=slot;
                        }
                    }
                }
                if let Some(hit)=ring_best && best.is_none_or(|p|dist(hit)<dist(p)){best=Some(hit);}
            }
            StructurePlacement::RandomSpread{spacing,..}=>{
                let step=i64::from(*spacing);
                let last=match range{LocateRange::ChunkRadius(radius)=>(i64::from(radius)+step-1)/step+1,
                    LocateRange::SpacingRings(rings)=>i64::from(rings)};
                max_ring=max_ring.max(last);random_sets.push((set_id,set,step,last));
            }
        }
    }
    for ring in 0..=max_ring{
        let mut found_in_ring=false;
        for &(set_id,set,step,last) in &random_sets{
            if ring>last{continue;}
            let found=search_structure_ring(ring,|dx,dz|{
                let c=random_spread_candidate(&set.placement,generator.seed(),
                    narrow(i64::from(ox)+step*dx)?,narrow(i64::from(oz)+step*dz)?)?;
                visit(set_id,set,c)
            })?;
            if let Some(hit)=found{
                found_in_ring=true;
                if best.is_none_or(|p|dist(hit)<dist(p)){best=Some(hit);}
            }
        }
        if found_in_ring{break;}
    }
    Ok(best)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedStructureAttempt {
    pub source_chunk: [i32; 2],
    pub structure_set: String,
    pub candidate: String,
    pub structure_type: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JigsawPieceClip {
    pub start_index: usize,
    pub piece_index: usize,
    pub clip: P1Box,
    pub reference_point: [i32; 3],
}
/// Concrete Jigsaw starts found in the official 17x17 reference square.
/// Specialized non-Jigsaw candidates are reported separately. They are not
/// silently skipped: an eligible unknown predecessor in a weighted set may
/// win the set, and its actual bounds may contribute density/references.
#[derive(Debug, Clone)]
pub struct JigsawChunkPlan {
    pub seed: i64,
    pub target: [i32; 2],
    pub starts: Vec<PlannedJigsawStart>,
    pub references: BTreeMap<String, Vec<[i32; 2]>>,
    pub clips: Vec<JigsawPieceClip>,
    pub unresolved_non_jigsaw: Vec<UnresolvedStructureAttempt>,
}
/// A deferred feature must run with its genuine RNG before the next
/// piece; otherwise the later loot/template stream would be incorrect.
#[derive(Debug)]
pub struct JigsawPlacementProgress {
    pub region: GeneratedStructureRegion,
    pub next_piece_index: Option<usize>,
    pub paused_for_feature: bool,
}
impl JigsawChunkPlan {
    /// Density context for the actual resolved starts only, useful for
    /// inspection. The complete generator must call checked_beardifier().
    pub fn resolved_jigsaw_beardifier(&self) -> AssetResult<BeardifierDensity> {
        let bx = narrow(i64::from(self.target[0]) * 16)?;
        let bz = narrow(i64::from(self.target[1]) * 16)?;
        let mut pieces = Vec::new();
        let mut junctions = Vec::new();
        for start in &self.starts {
            if start.adaptation == TerrainAdaptation::None
                || !has_xz_overlap(start.reference_bounds, bx, bz, bx + 15, bz + 15)
            {
                continue;
            }
            for piece in &start.pieces {
                if !has_xz_overlap(piece.bounds, bx - 12, bz - 12, bx + 27, bz + 27) {
                    continue;
                }
                if projection_of(&piece.element)? == crate::worldgen::PoolProjection::Rigid {
                    pieces.push(BeardPiece {
                        bounds: piece.bounds,
                        ground_level_delta: piece.ground_level_delta,
                        adaptation: start.adaptation,
                    });
                }
                for j in &piece.junctions {
                    let b = j.beard;
                    if b.source_x > bx - 12
                        && b.source_z > bz - 12
                        && b.source_x < bx + 27
                        && b.source_z < bz + 27
                    {
                        junctions.push(b);
                    }
                }
            }
        }
        Ok(BeardifierDensity::from_actual_pieces(pieces, junctions))
    }
    /// Fail closed on unresolved native structure generation, rather than
    /// presenting a Jigsaw-only density as the complete 26.3 context.
    pub fn checked_beardifier(&self) -> AssetResult<BeardifierDensity> {
        if !self.unresolved_non_jigsaw.is_empty() {
            return Err(fail(format!(
                "{} unresolved specialized structure candidates in reference square",
                self.unresolved_non_jigsaw.len()
            )));
        }
        self.resolved_jigsaw_beardifier()
    }
    /// Apply a resolved referenced start in the actual writable chunk area,
    /// using the caller's genuine decoration RNG (not a fabricated seed).
    /// Feature work is deferred and native entity/BE/shape/liquid sidecars
    /// retain their explicit publication contract.
    pub fn place_resolved_start(
        &self,
        region: GeneratedStructureRegion,
        assets: &WorldgenAssets,
        start_index: usize,
        random: &mut TemplatePlacementRandom,
    ) -> AssetResult<JigsawPlacementProgress> {
        self.place_resolved_start_from(region, assets, start_index, 0, random)
    }
    pub fn place_resolved_start_from(
        &self,
        mut region: GeneratedStructureRegion,
        assets: &WorldgenAssets,
        start_index: usize,
        first_piece_index: usize,
        random: &mut TemplatePlacementRandom,
    ) -> AssetResult<JigsawPlacementProgress> {
        require(
            region.deferred_features.is_empty(),
            "native deferred feature must finish before resuming structure pieces",
        )?;
        let start = self
            .starts
            .get(start_index)
            .ok_or_else(|| fail("invalid planned start index"))?;
        for c in self
            .clips
            .iter()
            .filter(|c| c.start_index == start_index && c.piece_index >= first_piece_index)
        {
            let p = start
                .pieces
                .get(c.piece_index)
                .ok_or_else(|| fail("invalid planned piece index"))?;
            region = place_pool_element_in_generated_region(
                region,
                assets,
                &p.element,
                PoolElementPlacement {
                    transform: p.transform,
                    reference: c.reference_point,
                    cx: self.target[0],
                    cz: self.target[1],
                    seed: self.seed,
                    keep_jigsaws: false,
                    keep_liquids: start.keep_liquids,
                },
                random,
            )?;
            if !region.deferred_features.is_empty() {
                let next = self
                    .clips
                    .iter()
                    .find(|v| v.start_index == start_index && v.piece_index > c.piece_index)
                    .map(|v| v.piece_index);
                return Ok(JigsawPlacementProgress {
                    region,
                    next_piece_index: next,
                    paused_for_feature: true,
                });
            }
        }
        Ok(JigsawPlacementProgress {
            region,
            next_piece_index: None,
            paused_for_feature: false,
        })
    }
}
#[derive(Debug, Clone, Default)]
struct SourceJigsawStarts {
    starts: Vec<PlannedJigsawStart>,
    unresolved: Vec<UnresolvedStructureAttempt>,
}
/// Seed-bound fresh Overworld structure planner. Cache only deterministic
/// generated values, not a live world or guessed structure-presence flag.
pub struct StructurePlanner<'g, 'a> {
    generator: &'g crate::worldgen::OverworldGenerator<'a>,
    source_cache: BTreeMap<[i32; 2], SourceJigsawStarts>,
    rings: BTreeMap<String, Vec<RingPlacement>>,
    ring_target:Option<[i32;2]>,
    possible_biomes: BTreeSet<String>,
}
impl<'g, 'a> StructurePlanner<'g, 'a> {
    pub fn new(generator: &'g crate::worldgen::OverworldGenerator<'a>) -> Self {
        let possible_biomes = generator
            .assets()
            .biome_parameters
            .iter()
            .map(|p| p.biome.clone())
            .collect();
        Self {
            generator,
            source_cache: BTreeMap::new(),
            rings: BTreeMap::new(),
            ring_target:None,
            possible_biomes,
        }
    }
    fn source(&mut self, pos: [i32; 2]) -> AssetResult<SourceJigsawStarts> {
        if let Some(existing) = self.source_cache.get(&pos) {
            return Ok(existing.clone());
        }
        let mut result = SourceJigsawStarts::default();
        let assets = self.generator.assets();
        let seed = self.generator.seed();
        for (set_id, set) in &assets.structure_sets {
            // Actual ChunkGeneratorStructureState filters sets with no
            // possible valid biome at all for the dimension.
            let mut possible = BTreeSet::new();
            for (id, _) in &set.structures {
                let def = assets
                    .structures
                    .get(id)
                    .ok_or_else(|| fail("unknown structure set member"))?;
                let biomes = resolved_biome_ids(assets, &def.biomes)?;
                if biomes.iter().any(|b| self.possible_biomes.contains(b)) {
                    possible.insert(id.clone());
                }
            }
            if possible.is_empty() {
                continue;
            }
            let eligible = match &set.placement {
                crate::worldgen::StructurePlacement::RandomSpread { .. } => {
                    is_random_spread_structure_chunk(assets, set_id, seed, pos[0], pos[1])?
                }
                crate::worldgen::StructurePlacement::ConcentricRings { .. } => {
                    if !self.rings.contains_key(set_id) {
                        let wanted=self.ring_target.map(|[x,z]|([x-8,z-8],[x+8,z+8]));
                        self.rings.insert(
                            set_id.clone(),
                            concentric_ring_placements_near(self.generator,set_id,wanted)?,
                        );
                    }
                    self.rings
                        .get(set_id)
                        .ok_or_else(|| fail("ring positions missing"))?
                        .iter()
                        .any(|r| r.chosen_chunk == pos)
                }
            };
            if !eligible {
                continue;
            }
            for id in weighted_structure_attempt_order(assets, set_id, seed, pos[0], pos[1])? {
                if !possible.contains(&id) {
                    continue;
                }
                let def = assets
                    .structures
                    .get(&id)
                    .ok_or_else(|| fail("unknown weighted structure attempt"))?;
                if def.kind != "minecraft:jigsaw" {
                    result.unresolved.push(UnresolvedStructureAttempt {
                        source_chunk: pos,
                        structure_set: set_id.clone(),
                        candidate: id,
                        structure_type: def.kind.clone(),
                    });
                    // Cannot attempt a later Jigsaw as if this specialized
                    // generator had definitively failed.
                    break;
                }
                if let Some(start) = plan_overworld_jigsaw_start(self.generator, &id, pos)? {
                    result.starts.push(start);
                    break;
                }
            }
        }
        self.source_cache.insert(pos, result.clone());
        Ok(result)
    }
    /// Official createReferences scans the 8-chunk square and records starts
    /// whose adjusted bounding box intersects the target column.
    pub fn plan_chunk_structures(
        &mut self,
        seed: i64,
        cx: i32,
        cz: i32,
    ) -> AssetResult<JigsawChunkPlan> {
        require(
            seed == self.generator.seed(),
            "structure planner seed mismatch",
        )?;
        let bx = narrow(i64::from(cx) * 16)?;
        let bz = narrow(i64::from(cz) * 16)?;
        if self.ring_target!=Some([cx,cz]){self.rings.clear();self.ring_target=Some([cx,cz]);}
        let writable = P1Box::half_open(
            [bx, crate::types::MIN_Y + 1, bz],
            [bx + 16, crate::types::MAX_Y_EXCLUSIVE, bz + 16],
        )?;
        let mut plan = JigsawChunkPlan {
            seed,
            target: [cx, cz],
            starts: Vec::new(),
            references: BTreeMap::new(),
            clips: Vec::new(),
            unresolved_non_jigsaw: Vec::new(),
        };
        for dx in -8..=8 {
            for dz in -8..=8 {
                let source = [
                    cx.checked_add(dx)
                        .ok_or_else(|| fail("structure source X overflow"))?,
                    cz.checked_add(dz)
                        .ok_or_else(|| fail("structure source Z overflow"))?,
                ];
                let recorded = self.source(source)?;
                plan.unresolved_non_jigsaw.extend(recorded.unresolved);
                for start in recorded.starts {
                    // Preserve all real starts in this square even if there is
                    // no reference to this target chunk.
                    let index = plan.starts.len();
                    if has_xz_overlap(start.reference_bounds, bx, bz, bx + 15, bz + 15) {
                        plan.references
                            .entry(start.structure.clone())
                            .or_default()
                            .push(start.source_chunk);
                        let root = start
                            .pieces
                            .first()
                            .ok_or_else(|| fail("empty jigsaw start"))?;
                        let reference_point = [
                            root.bounds.min[0]
                                + (root.bounds.max_exclusive[0] - root.bounds.min[0]) / 2,
                            root.bounds.min[1],
                            root.bounds.min[2]
                                + (root.bounds.max_exclusive[2] - root.bounds.min[2]) / 2,
                        ];
                        for (piece_index, piece) in start.pieces.iter().enumerate() {
                            if let Some(clip) = piece.bounds.intersection(writable) {
                                plan.clips.push(JigsawPieceClip {
                                    start_index: index,
                                    piece_index,
                                    clip,
                                    reference_point,
                                });
                            }
                        }
                    }
                    plan.starts.push(start);
                }
            }
        }
        Ok(plan)
    }
    /// Feed the actual complete resolved density context into the existing
    /// carved generation entrypoint. When a native specialized start is
    /// not yet available, return its explicit blocker, never fake terrain.
    pub fn generate_terrain_for_plan(
        &self,
        plan: &JigsawChunkPlan,
    ) -> AssetResult<crate::worldgen::GeneratedOverworldChunk> {
        require(
            plan.seed == self.generator.seed(),
            "structure plan seed mismatch",
        )?;
        let beard = plan.checked_beardifier()?;
        self.generator
            .generate_chunk_with_structures(plan.target[0], plan.target[1], &beard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worldgen::{
        CompiledDensityGraph, DimensionMaterialPoint, DimensionMaterialProgram,
        OverworldGenerator, PoolElement, PoolProjection, ProcessorBinding, ProcessorList,
        ProcessorNode, StructurePlacement,
    };
    use sha2::{Digest, Sha256};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    fn resolve_generated_dir() -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("arrow-world crate must live two levels below workspace root")
            .to_path_buf();
        let direct = root.join("generated");
        if direct.join("server.jar").is_file() && direct.join("reports/blocks.json").is_file() {
            return direct;
        }
        let dot_git = root.join(".git");
        if dot_git.is_file() {
            if let Ok(text) = std::fs::read_to_string(&dot_git) {
                if let Some(raw) = text.trim().strip_prefix("gitdir:") {
                    let raw_path = PathBuf::from(raw.trim());
                    let gitdir = if raw_path.is_absolute() {
                        raw_path
                    } else {
                        root.join(raw_path)
                    };
                    if let Some(main_root) = gitdir
                        .parent()
                        .and_then(Path::parent)
                        .and_then(Path::parent)
                    {
                        let cand = main_root.join("generated");
                        if cand.join("server.jar").is_file()
                            && cand.join("reports/blocks.json").is_file()
                        {
                            return cand;
                        }
                    }
                }
            }
        }
        panic!(
            "pinned MC 26.3 generated/server.jar and generated/reports/blocks.json not found from {}",
            root.display()
        );
    }

    fn pinned_assets() -> &'static WorldgenAssets {
        static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
        ASSETS.get_or_init(|| {
            let gen_dir = resolve_generated_dir();
            WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
                .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
        })
    }

    fn overworld_seed_12345() -> &'static OverworldGenerator<'static> {
        static OVERWORLD: OnceLock<OverworldGenerator<'static>> = OnceLock::new();
        OVERWORLD.get_or_init(|| {
            OverworldGenerator::new(pinned_assets(), 12345)
                .expect("OverworldGenerator(12345) must initialize")
        })
    }

    fn canonical_biomes_sha256(chunk: &crate::anvil::DecodedChunk) -> String {
        let mut hasher = Sha256::new();
        for sec in &chunk.sections {
            for by in 0..4 {
                for bz in 0..4 {
                    for bx in 0..4 {
                        hasher.update(sec.biomes.get_biome(bx, by, bz).as_bytes());
                        hasher.update(b"\n");
                    }
                }
            }
        }
        format!("{:x}", hasher.finalize())
    }

    fn count_non_air_blocks(chunk: &crate::anvil::DecodedChunk) -> usize {
        let mut count = 0usize;
        for lx in 0..16 {
            for lz in 0..16 {
                for y in crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE {
                    if !block_meta(chunk.get_block(lx, y, lz)).is_air() {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    fn block_name_at<'a>(
        assets: &'a WorldgenAssets,
        chunk: &crate::anvil::DecodedChunk,
        lx: usize,
        y: i32,
        lz: usize,
    ) -> &'a str {
        let state = chunk.get_block(lx, y, lz);
        assets
            .transforms
            .describe(state)
            .expect("chunk block state must exist in official registry")
            .name
            .as_str()
    }

    fn golden_has_strata_run(
        golden_chunk: &serde_json::Value,
        col_key: &str,
        block: &str,
        y_from: i32,
        y_to: i32,
    ) -> bool {
        golden_chunk["sample_columns"][col_key]["rle_strata"]
            .as_array()
            .expect("golden sample column must contain rle_strata array")
            .iter()
            .any(|entry| {
                entry["block"].as_str() == Some(block)
                    && entry["y_from"].as_i64() == Some(i64::from(y_from))
                    && entry["y_to"].as_i64() == Some(i64::from(y_to))
            })
    }

    /// Independent vanilla Java `RandomSpreadStructurePlacement.getPotentialStructureChunk`
    /// using 48-bit Java `Random` (`LegacyRandomSource`) and `setLargeFeatureWithSalt`.
    fn vanilla_random_spread_chunk(
        spacing: i32,
        separation: i32,
        salt: i32,
        spread_type: &str,
        world_seed: i64,
        region_x: i32,
        region_z: i32,
    ) -> [i32; 2] {
        let salted = i64::from(region_x)
            .wrapping_mul(341_873_128_712)
            .wrapping_add(i64::from(region_z).wrapping_mul(132_897_987_541))
            .wrapping_add(world_seed)
            .wrapping_add(i64::from(salt));
        let mut lcg = ((salted as u64) ^ 0x5DEECE66D) & ((1u64 << 48) - 1);
        let mut next_int = |bound: i32| -> i32 {
            assert!(bound > 0);
            if bound & (bound - 1) == 0 {
                lcg = lcg.wrapping_mul(0x5DEECE66D).wrapping_add(11) & ((1u64 << 48) - 1);
                let bits = (lcg >> 17) as i64;
                return ((i64::from(bound) * bits) >> 31) as i32;
            }
            loop {
                lcg = lcg.wrapping_mul(0x5DEECE66D).wrapping_add(11) & ((1u64 << 48) - 1);
                let bits = (lcg >> 17) as i32;
                let val = bits % bound;
                if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                    return val;
                }
            }
        };
        let bound = spacing - separation;
        let (dx, dz) = match spread_type {
            "linear" => (next_int(bound), next_int(bound)),
            "triangular" => (
                (next_int(bound) + next_int(bound)) / 2,
                (next_int(bound) + next_int(bound)) / 2,
            ),
            other => panic!("unexpected spread type {other}"),
        };
        [
            region_x.wrapping_mul(spacing).wrapping_add(dx),
            region_z.wrapping_mul(spacing).wrapping_add(dz),
        ]
    }

    #[test]
    fn p1_carvers_seed_12345_matches_mc263_golden_oracle_and_column_ranges() {
        let assets = pinned_assets();
        let generator = overworld_seed_12345();
        let golden: serde_json::Value = serde_json::from_str(include_str!(
            "../../../verify/mc263-oracle/golden/server_oracle_golden.json"
        ))
        .expect("server_oracle_golden.json must parse");
        assert_eq!(golden["level_seed"].as_i64(), Some(12345));
        let golden_chunks = golden["chunks_r_0_0_mca"]
            .as_object()
            .expect("chunks_r_0_0_mca must be an object");

        let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;
        let mut carved_chunks = BTreeMap::new();

        for (cx, cz, key) in [(0, 0, "0,0"), (1, 0, "1,0"), (0, 1, "0,1")] {
            let g = &golden_chunks[key];
            let uncarved = generator
                .generate_chunk(cx, cz)
                .expect("uncarved generate_chunk must succeed");
            let carved = generator
                .generate_chunk_carved(cx, cz, None)
                .expect("generate_chunk_carved must succeed");
            let mask = generate_overworld_carving_mask(generator, cx, cz)
                .expect("overworld carving mask must succeed");
            assert!(
                mask.count() > 0,
                "chunk ({cx},{cz}) must have carved mask cells"
            );

            // 1. Exact canonical 3D biomes SHA-256 against MC 26.3 golden oracle.
            let expected_biomes_sha = g["canonical_biomes_sha256"]
                .as_str()
                .expect("golden canonical_biomes_sha256 string");
            assert_eq!(
                canonical_biomes_sha256(&carved.chunk),
                expected_biomes_sha,
                "carved chunk ({cx},{cz}) canonical_biomes_sha256 mismatch"
            );

            // 2. Exact bedrock_by_y distribution for y = -64..=-60 (uncarvable floor).
            for wy in -64..=-60 {
                let mut count = 0usize;
                for lx in 0..16 {
                    for lz in 0..16 {
                        if carved.chunk.get_block(lx, wy, lz) == bedrock_id {
                            count += 1;
                        }
                    }
                }
                let expected = g["bedrock_by_y"][wy.to_string()]
                    .as_u64()
                    .expect("golden bedrock_by_y entry") as usize;
                assert_eq!(
                    count, expected,
                    "carved chunk ({cx},{cz}) y={wy} bedrock count mismatch"
                );
            }

            // 3. Carved non-air count must be strictly closer to golden than uncarved.
            let golden_non_air = g["non_air_blocks"]
                .as_u64()
                .expect("golden non_air_blocks") as usize;
            let uncarved_non_air = count_non_air_blocks(&uncarved);
            let carved_non_air = count_non_air_blocks(&carved.chunk);
            assert!(
                carved_non_air < uncarved_non_air,
                "chunk ({cx},{cz}) carved non-air ({carved_non_air}) must be less than uncarved ({uncarved_non_air})"
            );
            assert!(
                carved_non_air.abs_diff(golden_non_air) < uncarved_non_air.abs_diff(golden_non_air),
                "chunk ({cx},{cz}) carved non-air ({carved_non_air}) must be strictly closer to golden ({golden_non_air}) than uncarved ({uncarved_non_air})"
            );

            carved_chunks.insert((cx, cz), carved.chunk);
        }

        // 4. Bit-exact carved cavity & flooded aquifer column ranges vs MC 26.3 golden oracle:
        // Chunk (0,0) col(8,8): carved air y=-29..=-27 and y=-15..=-14.
        let c00 = &carved_chunks[&(0, 0)];
        let g00 = &golden_chunks["0,0"];
        assert!(golden_has_strata_run(g00, "8,8", "minecraft:air", -29, -27));
        assert!(golden_has_strata_run(g00, "8,8", "minecraft:air", -15, -14));
        for y in -29..=-27 {
            assert_eq!(block_name_at(assets, c00, 8, y, 8), "minecraft:air", "(0,0) col(8,8) y={y}");
        }
        assert_ne!(block_name_at(assets, c00, 8, -30, 8), "minecraft:air");
        assert_ne!(block_name_at(assets, c00, 8, -26, 8), "minecraft:air");
        for y in -15..=-14 {
            assert_eq!(block_name_at(assets, c00, 8, y, 8), "minecraft:air", "(0,0) col(8,8) y={y}");
        }
        assert_ne!(block_name_at(assets, c00, 8, -16, 8), "minecraft:air");
        assert_ne!(block_name_at(assets, c00, 8, -13, 8), "minecraft:air");
        // Chunk (0,0) col(0,0): carved cave y=-10..=-6 (y=-10 receives P2 lush grass) and aquifer -2..=7.
        assert!(golden_has_strata_run(g00, "0,0", "minecraft:air", -9, -6));
        assert!(golden_has_strata_run(g00, "0,0", "minecraft:water", -2, 7));
        for y in -10..=-6 {
            assert_eq!(block_name_at(assets, c00, 0, y, 0), "minecraft:air", "(0,0) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c00, 0, -11, 0), "minecraft:air");
        assert_ne!(block_name_at(assets, c00, 0, -5, 0), "minecraft:air");
        for y in -2..=7 {
            assert_eq!(block_name_at(assets, c00, 0, y, 0), "minecraft:water", "(0,0) col(0,0) y={y}");
        }

        // Chunk (1,0) col(0,0): cave y=-28..=-26 and flooded aquifer y=-2..=23.
        let c10 = &carved_chunks[&(1, 0)];
        let g10 = &golden_chunks["1,0"];
        assert!(golden_has_strata_run(g10, "0,0", "minecraft:air", -28, -26));
        assert!(golden_has_strata_run(g10, "0,0", "minecraft:water", -2, 7));
        assert!(golden_has_strata_run(g10, "0,0", "minecraft:water", 13, 23));
        for y in -28..=-26 {
            assert_eq!(block_name_at(assets, c10, 0, y, 0), "minecraft:air", "(1,0) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c10, 0, -29, 0), "minecraft:air");
        assert_ne!(block_name_at(assets, c10, 0, -25, 0), "minecraft:air");
        for y in -2..=23 {
            assert_eq!(block_name_at(assets, c10, 0, y, 0), "minecraft:water", "(1,0) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c10, 0, -3, 0), "minecraft:water");
        assert_ne!(block_name_at(assets, c10, 0, 24, 0), "minecraft:water");

        // Chunk (0,1) col(0,0): caves y=-46..=-45 and y=-18..=-16, flooded aquifer y=15..=29.
        let c01 = &carved_chunks[&(0, 1)];
        let g01 = &golden_chunks["0,1"];
        assert!(golden_has_strata_run(g01, "0,0", "minecraft:air", -46, -45));
        assert!(golden_has_strata_run(g01, "0,0", "minecraft:air", -18, -16));
        assert!(golden_has_strata_run(g01, "0,0", "minecraft:water", 15, 29));
        for y in -46..=-45 {
            assert_eq!(block_name_at(assets, c01, 0, y, 0), "minecraft:air", "(0,1) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c01, 0, -47, 0), "minecraft:air");
        assert_ne!(block_name_at(assets, c01, 0, -44, 0), "minecraft:air");
        for y in -18..=-16 {
            assert_eq!(block_name_at(assets, c01, 0, y, 0), "minecraft:air", "(0,1) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c01, 0, -19, 0), "minecraft:air");
        assert_ne!(block_name_at(assets, c01, 0, -15, 0), "minecraft:air");
        for y in 15..=29 {
            assert_eq!(block_name_at(assets, c01, 0, y, 0), "minecraft:water", "(0,1) col(0,0) y={y}");
        }
        assert_ne!(block_name_at(assets, c01, 0, 14, 0), "minecraft:water");
        assert_ne!(block_name_at(assets, c01, 0, 30, 0), "minecraft:water");

        // Chunk (0,1) col(8,8): cave y=-51..=-48 (y=-51 receives P2 lush grass) and aquifer y=3..=6.
        assert!(golden_has_strata_run(g01, "8,8", "minecraft:air", -50, -48));
        assert!(golden_has_strata_run(g01, "8,8", "minecraft:water", 3, 6));
        for y in -51..=-48 {
            assert_eq!(block_name_at(assets, c01, 8, y, 8), "minecraft:air", "(0,1) col(8,8) y={y}");
        }
        assert_ne!(block_name_at(assets, c01, 8, -52, 8), "minecraft:air");
        assert_ne!(block_name_at(assets, c01, 8, -47, 8), "minecraft:air");
        for y in 3..=6 {
            assert_eq!(block_name_at(assets, c01, 8, y, 8), "minecraft:water", "(0,1) col(8,8) y={y}");
        }
        assert_ne!(block_name_at(assets, c01, 8, 2, 8), "minecraft:water");
        assert_ne!(block_name_at(assets, c01, 8, 7, 8), "minecraft:water");
    }

    #[test]
    fn p1_tags_carvers_structure_sets_and_128_stronghold_rings() {
        let assets = pinned_assets();
        let generator = overworld_seed_12345();

        assert_eq!(assets.block_tags.len(), 300);
        let uncarvable = assets
            .block_tags
            .get("minecraft:uncarvable")
            .expect("minecraft:uncarvable block tag must be resolved");
        assert_eq!(
            uncarvable,
            &BTreeSet::from(["minecraft:bedrock".to_owned()])
        );

        assert_eq!(assets.biome_tags.len(), 86);
        assert!(assets.biome_tags.contains_key("minecraft:stronghold_biased_to"));

        assert_eq!(assets.carvers.len(), 4);
        let carver_ids: BTreeSet<&str> = assets.carvers.keys().map(String::as_str).collect();
        assert_eq!(
            carver_ids,
            BTreeSet::from([
                "minecraft:canyon",
                "minecraft:cave",
                "minecraft:cave_extra_underground",
                "minecraft:nether_cave",
            ])
        );

        assert_eq!(assets.structure_sets.len(), 21);
        assert_eq!(assets.pools.len(), 245);
        assert_eq!(assets.processors.len(), 40);

        let rings = concentric_ring_placements(generator, "minecraft:strongholds")
            .expect("stronghold concentric rings must resolve");
        assert_eq!(rings.len(), 128);
        assert_eq!(rings[0].chosen_chunk, [-105, 124]);
        assert_eq!(rings[1].chosen_chunk, [-35, -103]);
        assert_eq!(rings[2].chosen_chunk, [110, 23]);

        // Fail closed on non-ring structure set and unknown structure set.
        assert!(concentric_ring_placements(generator, "minecraft:villages").is_err());
        assert!(concentric_ring_placements(generator, "minecraft:nonexistent_set").is_err());
    }

    #[test]
    fn worldgen_place_template_palette_and_integrity_pinned(){
        let assets=pinned_assets();
        let id="minecraft:shipwreck/sideways_backhalf";
        let source=assets.templates.get(id).expect("pinned shipwreck");
        assert_eq!(source.palettes.len(),8);
        assert_eq!(source.blocks.len(),381);
        let transform=TemplateTransform{origin:[0,0,0],pivot:[0;3],rotation:BlockRotation::None,mirror:BlockMirror::None};
        // Independent offline NBT decode of the pinned shipwreck, official
        // blocks.json + physics bits, and 48-bit Java stream / nextInt(8)
        // then nextFloat per native Y,X,Z category order (seed 12345).
        let expected=[
            (64,18,[5,2,10]),(91,18,[5,3,11]),(112,18,[1,4,12]),
            (125,18,[5,4,9]),(165,18,[4,5,5]),(174,18,[5,5,12]),
            (175,18,[5,5,13]),(201,18,[4,6,6]),(224,18,[3,7,8]),
            (243,21,[2,8,9]),(257,13948,[4,0,1]),(271,11669,[3,1,7]),
            (372,13958,[3,8,11]),(375,13958,[4,8,8]),
        ];
        let (palette,blocks)=prepare_command_template_blocks(assets,id,transform,0.03,12345).expect("selected NBT-free subset");
        assert_eq!(palette,2);
        assert_eq!(blocks.iter().map(|b|(b.original_index,b.state,b.position)).collect::<Vec<_>>(),expected);
        let again=prepare_command_template_blocks(assets,id,transform,0.03,12345).unwrap();
        assert_eq!(again,(palette,blocks));
        // The independent stream for seed 2 at the same integrity retains
        // one NBT block. Do not silently drop that block's native payload.
        assert!(prepare_command_template_blocks(assets,id,transform,0.03,2).unwrap_err().to_string().contains("NBT publication"));
        assert!(prepare_command_template_blocks(assets,id,transform,1.0,12345).is_err());
        assert!(prepare_command_template_blocks(assets,id,transform,f32::NAN,12345).is_err());
    }

    #[test]
    fn worldgen_specialized_locate_ring_order_first_hit(){
        let generator=overworld_seed_12345();
        let mut observed=Vec::new();
        let no_hit=search_structure_ring::<[i32;2]>(1,|x,z|{
            observed.push([x,z]);Ok(None)
        }).unwrap();
        assert_eq!(no_hit,None);
        assert_eq!(observed,vec![[-1,-1],[-1,0],[-1,1],[0,-1],[0,1],[1,-1],[1,0],[1,1]]);
        // Actual pinned Java 26.3 RCON golden for seed 12345, not an
        // arbitrary fabricated structure start or an estimated biome result.
        let oracle:serde_json::Value=serde_json::from_str(include_str!(
            "../../../verify/mc263-oracle/golden/server_oracle_golden.json"
        )).unwrap();
        assert!(oracle["rcon_probes"]["locate_structure_village_plains_from_origin"].as_str().unwrap().contains("[160, ~, 880]"));
        let hit_start=std::time::Instant::now();
        let hit=locate_overworld_structure_position(generator,"minecraft:village_plains",[0,0],128).unwrap();
        let hit_ms=hit_start.elapsed().as_millis();
        assert_eq!(hit,Some([160,0,880]));
        let miss_start=std::time::Instant::now();
        let miss=locate_overworld_structure_position(generator,"minecraft:village_plains",[0,0],0).unwrap();
        let miss_ms=miss_start.elapsed().as_millis();
        assert_eq!(miss,None);
        let absent_start=std::time::Instant::now();
        let absent=locate_overworld_structure_position(generator,"minecraft:end_city",[0,0],1024).unwrap();
        let absent_ms=absent_start.elapsed().as_millis();
        assert_eq!(absent,None);
        eprintln!("W8_LOCATE_HIT_MS={hit_ms} HIT={hit:?} LOCAL_MISS_MS={miss_ms} DIMENSION_MISS_MS={absent_ms}");
    }

    #[test]
    fn worldgen_place_jigsaw_command_real_pool_bounds(){
        let generator=overworld_seed_12345();
        // Actual pool trial_chambers/entrance: three rigid single/no-op
        // displays, seed12345 chunk(0,0) selects display_2 under Java
        // nextInt(4) rotation=clockwise90 then nextInt(3)=1.
        let pool="minecraft:trial_chambers/entrance";
        let target="minecraft:display";
        let origin=[0,64,0];
        let plan=plan_overworld_command_jigsaw(generator,pool,target,origin,1,2048).expect("pinned static display piece");
        assert_eq!(P1Box::min(&plan.bounds),[-5,63,0]);
        assert_eq!(plan.bounds.max_inclusive(),[0,70,5]);
        assert_eq!(plan.blocks.len(),288);
        assert!(plan.blocks.iter().all(|b|b.nbt.is_none()&&plan.bounds.contains(b.position)));
        assert!(plan.blocks.iter().any(|b|b.position==[0,63,0]&&b.state==31146));
        assert!(plan.keep_liquids);
        assert!(plan_overworld_command_jigsaw(generator,pool,target,origin,1,287).unwrap_err().to_string().contains("budget"));
        assert!(plan_overworld_command_jigsaw(generator,pool,target,origin,0,2048).is_err());
        assert!(plan_overworld_command_jigsaw(generator,pool,"minecraft:not_a_real_connector",origin,1,2048).is_err());
        assert!(plan_overworld_command_structure(generator,"minecraft:buried_treasure",[0,0],2048)
            .unwrap_err().to_string().contains("native sidecar/processor owner"));
    }

    #[test]
    fn s12k_command_jigsaw_enforces_official_128_max_distance() {
        let generator = overworld_seed_12345();
        let pool = "minecraft:trial_chambers/entrance";
        let target = "minecraft:display";
        // Same real official display start as the prior command regression,
        // but away from both world-height limits so both vertical faces exist.
        let start = [0, 128, 0];
        let mut config = overworld_command_jigsaw_config(generator, pool, target, start, 20, 2048)
            .expect("real pinned command context");
        assert_eq!((config.distance_x, config.distance_y), (128, 128),
            "MC 26.3 generateJigsaw uses MaxDistance(128), not 229");
        let root = select_jigsaw_root(generator, &mut config)
            .unwrap().expect("real pinned root");
        let center = root.generation_point;
        let outer = config.outer_bounds(center).unwrap();
        assert_eq!(P1Box::min(&outer), center.map(|coord| coord - 128));
        assert_eq!(outer.max_inclusive(), center.map(|coord| coord + 128));

        // Observe the public production command plan for the actual pool.
        let plan = plan_overworld_command_jigsaw(generator, pool, target, start, 20, 2048)
            .expect("real command plan");
        assert_eq!(plan.bounds, root.piece.bounds);
        assert_eq!(plan.blocks.len(), 288);
        assert!(plan.blocks.iter().all(|block| outer.contains(block.position)));

        // Translate the actual selected piece's geometry to each of the six
        // outer faces. These are explicit collision boundary probes, not
        // claimed naturally generated child pieces. The same collision owner
        // used by plan_jigsaw_pieces admits the face-aligned bounding box
        // and rejects moving it one block beyond either horizontal/vertical face.
        for axis in 0..3 {
            for side in [-1, 1] {
                let mut shift = [0; 3];
                shift[axis] = if side < 0 {
                    center[axis] - 128 - P1Box::min(&root.piece.bounds)[axis]
                } else {
                    center[axis] + 128 - root.piece.bounds.max_inclusive()[axis]
                };
                let boundary = move_box(root.piece.bounds, shift).unwrap();
                shift[axis] += side;
                let beyond = move_box(root.piece.bounds, shift).unwrap();
                let mut forest = JigsawCollisionForest::new(outer, root.piece.bounds).unwrap();
                assert_eq!(forest.reserve_child(0, P1Box::min(&beyond), beyond).unwrap(), None,
                    "axis {axis}, side {side}: candidate beyond 128 must be rejected");
                assert_eq!(forest.piece_count(), 1);
                assert_eq!(forest.reserve_child(0, P1Box::min(&boundary), boundary).unwrap(), Some(1),
                    "axis {axis}, side {side}: candidate exactly within 128 must fit");
            }
        }

        // The same production bounds clip vertical limits near actual world edges.
        let near_bottom = config.outer_bounds([center[0], crate::types::MIN_Y, center[2]]).unwrap();
        assert_eq!(P1Box::min(&near_bottom)[1], crate::types::MIN_Y);
        let near_top = config.outer_bounds([center[0], crate::types::MAX_Y_EXCLUSIVE - 1, center[2]]).unwrap();
        assert_eq!(near_top.max_exclusive()[1], crate::types::MAX_Y_EXCLUSIVE);
    }

    #[test]
    fn worldgen_specialized_locate_official_generation_point_and_offset(){
        let generator=overworld_seed_12345();
        let assets=generator.assets();
        // The pinned origin region is ocean. Verify the actual selected
        // specialized shipwreck against its official set, generation point,
        // ocean-floor biome and native selected template authority.
        let start=std::time::Instant::now();
        let [x,y,z]=locate_overworld_structure_position(generator,"minecraft:shipwreck",[0,0],64)
            .unwrap().expect("pinned ocean shipwreck locate hit");
        let elapsed=start.elapsed().as_millis();
        assert_eq!(y,0);
        assert_eq!((x.rem_euclid(16),z.rem_euclid(16)),(0,0));
        let (cx,cz)=(x.div_euclid(16),z.div_euclid(16));
        assert!(is_random_spread_structure_chunk(assets,"minecraft:shipwrecks",generator.seed(),cx,cz).unwrap());
        let occupied=generator.base_ocean_floor_y(x+8,z+8).unwrap()-1;
        let def=&assets.structures["minecraft:shipwreck"];
        let valid=resolved_biome_ids(assets,&def.biomes).unwrap();
        assert!(valid.contains(generator.sample_biome((x+8).div_euclid(4),occupied.div_euclid(4),(z+8).div_euclid(4)).unwrap()));
        crate::worldgen_dims_structures::ShipwreckStart::selected_start(assets,generator.seed(),cx,cz,false).unwrap();
        assert_eq!(placement_locate_offset(&assets.structure_sets["minecraft:buried_treasures"].placement).unwrap(),[9,0,9]);
        assert_eq!(placement_locate_offset(&assets.structure_sets["minecraft:shipwrecks"].placement).unwrap(),[0,0,0]);
        assert!(locate_overworld_structure_position(generator,"minecraft:not_an_official_structure",[0,0],1).is_err());
        eprintln!("W8_SPECIALIZED_SHIPWRECK_HIT_MS={elapsed} LOCATE=[{x},{y},{z}] OCEAN_FLOOR={occupied}");
    }

    #[test]
    fn p1_jigsaw_planner_determinism_chunk_clips_and_vanilla_placement_math() {
        let assets = pinned_assets();
        let generator = overworld_seed_12345();

        // Cross-check official minecraft:villages placement math against MC 26.3 golden
        // `/locate structure minecraft:village_plains` => `[160, ~, 880]` => chunk `[10, 55]`.
        let golden: serde_json::Value = serde_json::from_str(include_str!(
            "../../../verify/mc263-oracle/golden/server_oracle_golden.json"
        ))
        .expect("server_oracle_golden.json must parse");
        let locate_str = golden["rcon_probes"]["locate_structure_village_plains_from_origin"]
            .as_str()
            .expect("golden village_plains locate probe");
        assert!(
            locate_str.contains("[160, ~, 880]"),
            "unexpected golden village locate string: {locate_str}"
        );

        let villages_set = assets
            .structure_sets
            .get("minecraft:villages")
            .expect("minecraft:villages structure_set must exist");
        let StructurePlacement::RandomSpread {
            spacing,
            separation,
            salt,
            extras,
        } = &villages_set.placement
        else {
            panic!("minecraft:villages must use RandomSpread placement");
        };
        let spread_type = extras
            .get("spread_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("linear");

        // Derive the exact region (0, 1) village candidate via independent vanilla LCG math.
        let target_cx = 160i32.div_euclid(16);
        let target_cz = 880i32.div_euclid(16);
        let region_x = target_cx.div_euclid(*spacing);
        let region_z = target_cz.div_euclid(*spacing);
        let expected_chunk = vanilla_random_spread_chunk(
            *spacing,
            *separation,
            *salt,
            spread_type,
            12345,
            region_x,
            region_z,
        );
        assert_eq!(expected_chunk, [target_cx, target_cz]);
        assert_eq!(
            random_spread_candidate(&villages_set.placement, 12345, target_cx, target_cz)
                .expect("random_spread_candidate must succeed"),
            expected_chunk
        );
        assert!(
            is_random_spread_structure_chunk(
                assets,
                "minecraft:villages",
                12345,
                target_cx,
                target_cz,
            )
            .expect("is_random_spread_structure_chunk must succeed")
        );

        // Run StructurePlanner::plan_chunk_structures twice from fresh planners (and a cached repeat)
        // to prove full determinism without relying on cache hits.
        let mut planner_a = StructurePlanner::new(generator);
        let plan_a = planner_a
            .plan_chunk_structures(12345, target_cx, target_cz)
            .expect("first plan_chunk_structures must succeed");
        let plan_a_cached = planner_a
            .plan_chunk_structures(12345, target_cx, target_cz)
            .expect("cached plan_chunk_structures must succeed");

        let mut planner_b = StructurePlanner::new(generator);
        let plan_b = planner_b
            .plan_chunk_structures(12345, target_cx, target_cz)
            .expect("second fresh plan_chunk_structures must succeed");

        // Snapshot comparable deterministic signatures across all runs.
        let plan_signature = |plan: &JigsawChunkPlan| {
            let starts: Vec<_> = plan
                .starts
                .iter()
                .map(|s| {
                    let pieces: Vec<_> = s
                        .pieces
                        .iter()
                        .map(|p| {
                            (
                                p.bounds,
                                p.transform.origin,
                                p.transform.rotation,
                                p.ground_level_delta,
                                p.depth,
                                p.junctions.len(),
                            )
                        })
                        .collect();
                    (
                        s.structure.clone(),
                        s.source_chunk,
                        s.generation_point,
                        s.actual_bounds,
                        s.reference_bounds,
                        s.adaptation,
                        s.keep_liquids,
                        pieces,
                    )
                })
                .collect();
            (
                plan.seed,
                plan.target,
                starts,
                plan.references.clone(),
                plan.clips.clone(),
                plan.unresolved_non_jigsaw.clone(),
            )
        };
        assert_eq!(plan_signature(&plan_a), plan_signature(&plan_b));
        assert_eq!(plan_signature(&plan_a), plan_signature(&plan_a_cached));

        // Verify the real minecraft:village_plains start was planned at the exact vanilla chunk.
        let village_start = plan_a
            .starts
            .iter()
            .find(|s| s.source_chunk == expected_chunk && s.structure == "minecraft:village_plains")
            .expect("planned chunk must contain real minecraft:village_plains start at [10, 55]");
        assert!(
            village_start.pieces.len() > 1,
            "village_plains Jigsaw BFS must expand beyond root piece (got {})",
            village_start.pieces.len()
        );
        for piece in &village_start.pieces {
            assert!(village_start.actual_bounds.contains(P1Box::min(&piece.bounds)));
            assert!(village_start.actual_bounds.contains(piece.bounds.max_inclusive()));
        }
        assert!(village_start.reference_bounds.contains(P1Box::min(&village_start.actual_bounds)));
        assert!(village_start.reference_bounds.contains(village_start.actual_bounds.max_inclusive()));
        let beard = plan_a
            .resolved_jigsaw_beardifier()
            .expect("resolved_jigsaw_beardifier must succeed for planned village");
        assert!(
            beard
                .sample(
                    village_start.generation_point[0],
                    village_start.generation_point[1],
                    village_start.generation_point[2],
                )
                .is_finite()
        );
        assert!(
            plan_a
                .references
                .get("minecraft:village_plains")
                .is_some_and(|srcs| srcs.contains(&expected_chunk)),
            "chunk references must include minecraft:village_plains start"
        );

        // Verify every planned piece clip lies strictly within the chunk's writable box.
        assert!(
            !plan_a.clips.is_empty(),
            "village start chunk must have clipped pieces inside the chunk"
        );
        let bx = target_cx * 16;
        let bz = target_cz * 16;
        let chunk_writable = P1Box::half_open(
            [bx, crate::types::MIN_Y + 1, bz],
            [bx + 16, crate::types::MAX_Y_EXCLUSIVE, bz + 16],
        )
        .expect("writable chunk box must be valid");
        for clip in &plan_a.clips {
            assert!(clip.start_index < plan_a.starts.len());
            let start = &plan_a.starts[clip.start_index];
            assert!(clip.piece_index < start.pieces.len());
            let piece = &start.pieces[clip.piece_index];

            assert!(chunk_writable.contains(P1Box::min(&clip.clip)));
            assert!(chunk_writable.contains(clip.clip.max_inclusive()));
            assert_eq!(
                piece.bounds.intersection(chunk_writable),
                Some(clip.clip),
                "planned clip must equal exact piece bbox intersection with writable chunk"
            );
        }

        // Seed mismatch must fail closed.
        assert!(planner_a
            .plan_chunk_structures(99999, target_cx, target_cz)
            .is_err());
    }

    #[test]
    fn p1_compile_dimension_overworld_nether_end_and_nether_floor_bedrock() {
        let assets = pinned_assets();

        let overworld_settings = assets
            .noise_settings
            .get("minecraft:overworld")
            .expect("overworld noise_settings must exist");
        assert!(!overworld_settings.legacy_random_source);
        assert_eq!(overworld_settings.min_y, -64);
        assert_eq!(overworld_settings.height, 384);

        let nether_settings = assets
            .noise_settings
            .get("minecraft:nether")
            .expect("nether noise_settings must exist");
        assert!(
            nether_settings.legacy_random_source,
            "minecraft:nether must use legacy random source"
        );
        assert_eq!(
            nether_settings.min_y, 0,
            "minecraft:nether noise min_y must be 0"
        );
        assert_eq!(
            nether_settings.height, 128,
            "minecraft:nether noise height must be 128"
        );

        let end_settings = assets
            .noise_settings
            .get("minecraft:end")
            .expect("end noise_settings must exist");
        assert_eq!(end_settings.min_y, 0);
        assert_eq!(end_settings.height, 128);

        let overworld_graph = CompiledDensityGraph::compile_dimension(
            assets,
            "minecraft:overworld",
            12345,
        )
        .expect("compile_dimension(minecraft:overworld) must succeed");
        assert!(overworld_graph.has_aquifers());
        assert!(overworld_graph.node_count() > 0);
        assert!(
            overworld_graph
                .cursor()
                .router("final_density", 0, 64, 0)
                .expect("overworld final_density")
                .is_finite()
        );

        let nether_graph =
            CompiledDensityGraph::compile_dimension(assets, "minecraft:nether", 12345)
                .expect("compile_dimension(minecraft:nether) must succeed");
        assert!(!nether_graph.has_aquifers());
        assert!(nether_graph.node_count() > 0);
        let mut nether_cursor = nether_graph.cursor();
        assert!(
            nether_cursor
                .router("final_density", 0, 64, 0)
                .expect("nether final_density")
                .is_finite()
        );

        let end_graph = CompiledDensityGraph::compile_dimension(assets, "minecraft:end", 12345)
            .expect("compile_dimension(minecraft:end) must succeed");
        assert!(!end_graph.has_aquifers());
        assert!(end_graph.node_count() > 0);
        assert!(
            end_graph
                .cursor()
                .router("final_density", 0, 64, 0)
                .expect("end final_density")
                .is_finite()
        );

        // Unknown dimension ids must fail closed.
        assert!(
            CompiledDensityGraph::compile_dimension(assets, "minecraft:nonexistent_dim", 12345)
                .is_err()
        );
        assert!(
            DimensionMaterialProgram::for_dimension(assets, "minecraft:nonexistent_dim", 12345)
                .is_err()
        );

        // DimensionMaterialProgram::for_dimension for Nether must give bedrock at y=0 column floor
        // (and y=127 ceiling from noise height=128), while mid-column y=64 is not bedrock.
        let nether_materials =
            DimensionMaterialProgram::for_dimension(assets, "minecraft:nether", 12345)
                .expect("DimensionMaterialProgram::for_dimension(minecraft:nether) must succeed");
        let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;

        for (x, z) in [(0, 0), (7, 13), (-19, 42), (128, -64)] {
            let surface_depth = nether_materials
                .surface_depth(x, z)
                .expect("nether surface_depth");
            let secondary = nether_materials
                .surface_secondary(x, z)
                .expect("nether surface_secondary");
            let floor_point = DimensionMaterialPoint {
                pos: [x, 0, z],
                above: 1,
                below: 1,
                water_height: i32::MIN,
                surface_depth,
                secondary,
                min_surface: 0,
                gradient_x: 0,
                gradient_z: 0,
                biome: "minecraft:nether_wastes",
            };
            assert_eq!(
                nether_materials
                    .sample_column_point(assets, &mut nether_cursor, &floor_point)
                    .expect("nether y=0 material evaluation"),
                Some(bedrock_id),
                "Nether column ({x},{z}) floor y=0 must be minecraft:bedrock"
            );

            let roof_point = DimensionMaterialPoint {
                pos: [x, 127, z],
                above: 1,
                below: 1,
                water_height: i32::MIN,
                surface_depth,
                secondary,
                min_surface: 0,
                gradient_x: 0,
                gradient_z: 0,
                biome: "minecraft:nether_wastes",
            };
            assert_eq!(
                nether_materials
                    .sample_column_point(assets, &mut nether_cursor, &roof_point)
                    .expect("nether y=127 material evaluation"),
                Some(bedrock_id),
                "Nether column ({x},{z}) ceiling y=127 (noise height 128) must be minecraft:bedrock"
            );

            let mid_point = DimensionMaterialPoint {
                pos: [x, 64, z],
                above: 10,
                below: 10,
                water_height: i32::MIN,
                surface_depth,
                secondary,
                min_surface: 0,
                gradient_x: 0,
                gradient_z: 0,
                biome: "minecraft:nether_wastes",
            };
            assert_ne!(
                nether_materials
                    .sample_column_point(assets, &mut nether_cursor, &mid_point)
                    .expect("nether y=64 material evaluation"),
                Some(bedrock_id),
                "Nether column ({x},{z}) interior y=64 must not be bedrock"
            );
        }
    }

    #[test]
    fn p1_negative_guards_fail_closed() {
        let assets = pinned_assets();

        // 1. read_f32_list2: valid controls + malformed Rotation tags/lengths/types/nonfinite values.
        let empty = NbtCompound::new();
        assert_eq!(read_f32_list2(&empty).expect("absent Rotation defaults"), [0.0, 0.0]);

        let mut valid = NbtCompound::new();
        valid.insert(
            "Rotation",
            NbtTag::List(vec![NbtTag::Float(90.0), NbtTag::Float(-15.5)]),
        );
        assert_eq!(read_f32_list2(&valid).expect("valid Rotation"), [90.0, -15.5]);

        let malformed_cases = [
            NbtTag::Int(7),
            NbtTag::String("bad".to_owned()),
            NbtTag::List(vec![]),
            NbtTag::List(vec![NbtTag::Float(1.0)]),
            NbtTag::List(vec![NbtTag::Float(1.0), NbtTag::Float(2.0), NbtTag::Float(3.0)]),
            NbtTag::List(vec![NbtTag::Double(1.0), NbtTag::Float(2.0)]),
            NbtTag::List(vec![NbtTag::Int(1), NbtTag::Float(2.0)]),
            NbtTag::List(vec![NbtTag::Float(1.0), NbtTag::Double(2.0)]),
            NbtTag::List(vec![NbtTag::Float(1.0), NbtTag::String("bad".to_owned())]),
            NbtTag::List(vec![NbtTag::Float(f32::NAN), NbtTag::Float(0.0)]),
            NbtTag::List(vec![NbtTag::Float(0.0), NbtTag::Float(f32::INFINITY)]),
            NbtTag::List(vec![NbtTag::Float(f32::NEG_INFINITY), NbtTag::Float(0.0)]),
        ];
        for bad_tag in malformed_cases {
            let mut nbt = NbtCompound::new();
            nbt.insert("Rotation", bad_tag.clone());
            assert!(
                read_f32_list2(&nbt).is_err(),
                "malformed Rotation {bad_tag:?} must fail closed"
            );
        }

        // 2. Missing template and out-of-bounds palette fail closed.
        let origin_transform = TemplateTransform {
            origin: [0, 64, 0],
            pivot: [0, 0, 0],
            rotation: BlockRotation::None,
            mirror: BlockMirror::None,
        };
        assert!(
            prepare_template_geometry(
                assets,
                "minecraft:nonexistent/template_guard",
                0,
                origin_transform,
                TemplateGeometryMode::Single,
                false,
            )
            .is_err()
        );

        let (real_template_id, real_template) = assets
            .templates
            .iter()
            .find(|(_, t)| !t.blocks.is_empty() && t.size[0] <= 16 && t.size[2] <= 16)
            .expect("pinned assets must have at least one non-empty small template");
        assert!(
            prepare_template_geometry(
                assets,
                real_template_id,
                real_template.palettes.len(),
                origin_transform,
                TemplateGeometryMode::Single,
                false,
            )
            .is_err()
        );

        let mut region = GeneratedStructureRegion::default();
        region
            .chunks
            .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
        let mut rng = TemplatePlacementRandom::legacy(12345);
        let missing_element = PoolElement::Single {
            legacy: false,
            location: "minecraft:nonexistent/template_guard".to_owned(),
            processors: ProcessorBinding::Reference("minecraft:empty".to_owned()),
            projection: PoolProjection::Rigid,
        };
        assert!(
            place_pool_element_in_generated_region(
                region,
                assets,
                &missing_element,
                PoolElementPlacement {
                    transform: origin_transform,
                    reference: [0, 64, 0],
                    cx: 0,
                    cz: 0,
                    seed: 12345,
                    keep_jigsaws: false,
                    keep_liquids: true,
                },
                &mut rng,
            )
            .is_err()
        );

        // 3. Unknown processor kind (both direct per-block and via place_pool_element)
        //    and missing processor list reference all fail closed.
        let mut region_for_proc = GeneratedStructureRegion::default();
        region_for_proc
            .chunks
            .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
        let unknown_proc = ProcessorNode {
            kind: "minecraft:unknown_processor_kind".to_owned(),
            parameters: BTreeMap::new(),
        };
        let sample_block = PreparedTemplateBlock {
            position: [0, 64, 0],
            state: arrow_protocol::generated::blocks::STONE as u32,
            nbt: None,
            original_index: 0,
        };
        assert!(
            process_each_block(
                assets,
                &region_for_proc,
                &unknown_proc,
                [0, 64, 0],
                sample_block,
            )
            .is_err()
        );

        let unknown_inline_proc_element = PoolElement::Single {
            legacy: false,
            location: real_template_id.clone(),
            processors: ProcessorBinding::Inline(ProcessorList {
                processors: vec![unknown_proc],
            }),
            projection: PoolProjection::Rigid,
        };
        let mut region_for_inline = GeneratedStructureRegion::default();
        region_for_inline
            .chunks
            .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
        assert!(
            place_pool_element_in_generated_region(
                region_for_inline,
                assets,
                &unknown_inline_proc_element,
                PoolElementPlacement {
                    transform: origin_transform,
                    reference: [0, 64, 0],
                    cx: 0,
                    cz: 0,
                    seed: 12345,
                    keep_jigsaws: false,
                    keep_liquids: true,
                },
                &mut rng,
            )
            .is_err()
        );

        let missing_proc_ref_element = PoolElement::Single {
            legacy: false,
            location: real_template_id.clone(),
            processors: ProcessorBinding::Reference("minecraft:nonexistent_processor_list".to_owned()),
            projection: PoolProjection::Rigid,
        };
        let mut region_for_ref = GeneratedStructureRegion::default();
        region_for_ref
            .chunks
            .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
        assert!(
            place_pool_element_in_generated_region(
                region_for_ref,
                assets,
                &missing_proc_ref_element,
                PoolElementPlacement {
                    transform: origin_transform,
                    reference: [0, 64, 0],
                    cx: 0,
                    cz: 0,
                    seed: 12345,
                    keep_jigsaws: false,
                    keep_liquids: true,
                },
                &mut rng,
            )
            .is_err()
        );

        // 4. Additional P1 geometry/codec fail-closed guards.
        assert!(TerrainAdaptation::from_id("beard_thick").is_err());
        assert!(resolve_jigsaw_final_state(&assets.transforms, "").is_err());
        assert!(resolve_jigsaw_final_state(&assets.transforms, "minecraft:no_such_block").is_err());
        assert!(resolve_jigsaw_final_state(&assets.transforms, "minecraft:stone[no_prop=1]").is_err());
        assert!(P1Box::half_open([5, 0, 0], [5, 1, 1]).is_err());
        let mut mask = P1CarvingMask::new(0, 0, -63, 312).expect("valid carving mask");
        assert!(
            carve_configured_source(
                assets,
                "minecraft:nonexistent_carver",
                CarverSourceInput {
                    world_seed: 12345,
                    ordinal: 0,
                    source: [0, 0],
                    generation_min_y: -64,
                    generation_height: 384,
                },
                &mut mask,
            )
            .is_err()
        );
    }

    #[test]
    fn s8j_all_official_263_structure_sets_and_salts_match_jar() {
        let assets=pinned_assets();
        // Lossless registry rows are read from the SHA-pinned nested JAR by
        // WorldgenAssets::load, not from a separately authored table.
        let raw_sets=&assets.registries["structure_set"];
        let raw_defs=&assets.registries["structure"];
        assert_eq!((raw_sets.len(),raw_defs.len()),(21,52));
        assert_eq!(raw_sets.keys().collect::<Vec<_>>(),assets.structure_sets.keys().collect::<Vec<_>>());
        assert_eq!(raw_defs.keys().collect::<Vec<_>>(),assets.structures.keys().collect::<Vec<_>>());
        let mut included=BTreeSet::new();
        for (id,row) in raw_sets {
            let typed=&assets.structure_sets[id];
            let members:Vec<_>=row["structures"].as_array().unwrap().iter().map(|m|(
                m["structure"].as_str().unwrap().to_owned(),m["weight"].as_i64().unwrap() as i32)).collect();
            assert_eq!(typed.structures,members,"{id}");
            included.extend(members.into_iter().map(|(name,_)|name));
            let p=&row["placement"];
            match &typed.placement {
                StructurePlacement::RandomSpread{spacing,separation,salt,extras}=>{
                    assert_eq!(p["type"],"minecraft:random_spread");
                    assert_eq!(p["spacing"],*spacing,"{id}");
                    assert_eq!(p["separation"],*separation,"{id}");
                    assert_eq!(p["salt"],*salt,"{id}");
                    let raw_extras:BTreeMap<_,_>=p.as_object().unwrap().iter()
                        .filter(|(key,_)|!["type","spacing","separation","salt"].contains(&key.as_str()))
                        .map(|(k,v)|(k.clone(),v.clone())).collect();
                    assert_eq!(*extras,raw_extras,"{id}");
                }
                StructurePlacement::ConcentricRings{distance,spread,count,salt,preferred_biomes}=>{
                    assert_eq!(p["type"],"minecraft:concentric_rings");
                    assert_eq!(p["distance"],*distance);assert_eq!(p["spread"],*spread);
                    assert_eq!(p["count"],*count);assert_eq!(p["salt"],*salt);
                    let tag=p["preferred_biomes"].as_str().unwrap().trim_start_matches('#');
                    assert_eq!(resolved_biome_ids(assets,preferred_biomes).unwrap(),assets.biome_tags[tag]);
                }
            }
        }
        assert_eq!(included,raw_defs.keys().cloned().collect());
        for (id,row) in raw_defs {
            let def=&assets.structures[id];
            assert_eq!(row["type"],def.kind);assert_eq!(row["step"],def.step);
            assert_eq!(row["spawn_overrides"],def.spawn_overrides);
            let raw_biomes=&row["biomes"];
            let expected:BTreeSet<String>=if let Some(key)=raw_biomes.as_str(){
                if let Some(tag)=key.strip_prefix('#'){assets.biome_tags[tag].clone()}else{[key.to_owned()].into_iter().collect()}
            }else{raw_biomes.as_array().unwrap().iter().map(|v|v.as_str().unwrap().to_owned()).collect()};
            assert_eq!(resolved_biome_ids(assets,&def.biomes).unwrap(),expected,"{id}");
            let raw_params:BTreeMap<_,_>=row.as_object().unwrap().iter()
                .filter(|(key,_)|!["type","biomes","step","spawn_overrides"].contains(&key.as_str()))
                .map(|(k,v)|(k.clone(),v.clone())).collect();
            assert_eq!(def.parameters,raw_params,"{id}");
            assert_eq!(TerrainAdaptation::for_structure(assets,id).unwrap(),
                TerrainAdaptation::from_id(row.get("terrain_adaptation").and_then(JsonValue::as_str).unwrap_or("none")).unwrap());
        }
        eprintln!("S8J_JAR_STRUCTURE_SETS={} DEFINITIONS={} POOLS={}",raw_sets.len(),raw_defs.len(),assets.pools.len());
    }

    #[test]
    fn s8j_overworld_nether_end_structure_placement_determinism_263() {
        let assets=pinned_assets();
        let mut spread_samples=0;
        for (id,set) in &assets.structure_sets {
            let StructurePlacement::RandomSpread{spacing,separation,salt,extras}=&set.placement else{continue;};
            let spread=extras.get("spread_type").and_then(JsonValue::as_str).unwrap_or("linear");
            for seed in [12345,-987654321,i64::MAX] {
                for [cx,cz] in [[0i32,0],[-1,-1],[-81,37],[82,-69],[1024,-1024]] {
                    let expected=vanilla_random_spread_chunk(*spacing,*separation,*salt,spread,seed,cx.div_euclid(*spacing),cz.div_euclid(*spacing));
                    assert_eq!(random_spread_candidate(&set.placement,seed,cx,cz).unwrap(),expected,"{id}");
                    let order=weighted_structure_attempt_order(assets,id,seed,expected[0],expected[1]).unwrap();
                    assert_eq!(order,weighted_structure_attempt_order(assets,id,seed,expected[0],expected[1]).unwrap());
                    assert_eq!(order.iter().collect::<BTreeSet<_>>(),set.structures.iter().map(|(k,_)|k).collect());
                    spread_samples+=1;
                }
            }
        }
        assert_eq!(spread_samples,300);
        // Compare the optimized actual outpost exclusion route to Java's
        // exhaustive inclusive square traversal using the actual JAR assets.
        let id="minecraft:pillager_outposts";
        let p=&assets.structure_sets[id].placement;
        let (spacing,_,salt,extras)=random_spread_parameters(p).unwrap();
        let n=extras["exclusion_zone"]["chunk_count"].as_i64().unwrap() as i32;
        let other=extras["exclusion_zone"]["other_set"].as_str().unwrap();
        let mut admitted=0;let mut excluded=0;
        for rx in -12..=12 {for rz in -12..=12 {
            let [x,z]=random_spread_candidate(p,12345,rx*spacing,rz*spacing).unwrap();
            if !passes_frequency(12345,x,z,salt,extras).unwrap(){continue;}
            let mut forbidden=false;
            for nx in x-n..=x+n {for nz in z-n..=z+n {
                if is_random_spread_structure_chunk(assets,other,12345,nx,nz).unwrap(){forbidden=true;}
            }}
            assert_eq!(is_random_spread_structure_chunk(assets,id,12345,x,z).unwrap(),!forbidden,"candidate {x},{z}");
            if forbidden{excluded+=1;}else{admitted+=1;}
        }}
        assert!(admitted>0&&excluded>0);
        for id in ["minecraft:fortress","minecraft:bastion_remnant","minecraft:nether_fossil","minecraft:ruined_portal_nether"] {
            assert!(is_structure_locate_eligible_in_dimension(assets,id,"minecraft:the_nether").unwrap());
            assert!(!is_structure_locate_eligible_in_dimension(assets,id,"minecraft:overworld").unwrap());
        }
        assert!(is_structure_locate_eligible_in_dimension(assets,"minecraft:end_city","minecraft:the_end").unwrap());
        assert!(!is_structure_locate_eligible_in_dimension(assets,"minecraft:end_city","minecraft:the_nether").unwrap());
        let nether=crate::worldgen_large_structures::generate_nether_fortress(assets,12345,-5,7).unwrap();
        let repeat=crate::worldgen_large_structures::generate_nether_fortress(assets,12345,-5,7).unwrap();
        assert_eq!(nether.bounding_box,repeat.bounding_box);
        assert_eq!(nether.pieces.iter().map(|p|(&p.name,p.bounds)).collect::<Vec<_>>(),repeat.pieces.iter().map(|p|(&p.name,p.bounds)).collect::<Vec<_>>());
        eprintln!("S8J_SPREAD_SAMPLES={spread_samples} OUTPOST_ADMITTED={admitted} EXCLUDED={excluded} FORTRESS_PIECES={}",nether.pieces.len());
    }

    #[test]
    fn s8j_stronghold_concentric_rings_and_mansion_monument_parity() {
        let generator=overworld_seed_12345();let assets=generator.assets();
        let (rings,preferred)=concentric_ring_candidates(generator,"minecraft:strongholds").unwrap();
        assert_eq!(rings.len(),128);
        for (i,expected) in [[-105,124],[-35,-103],[110,23]].into_iter().enumerate(){
            let (initial,seed)=rings[i];let r=resolve_concentric_ring_candidate(generator,initial,seed,&preferred).unwrap();
            assert_eq!(r.chosen_chunk,expected);
            assert!(r.initial_chunk.iter().zip(r.chosen_chunk).all(|(&a,b)|a.abs_diff(b)<=7));
        }
        let stronghold=crate::worldgen_large_structures::generate_stronghold_topology(12345,-105,124,63,-64).unwrap();
        assert_eq!(stronghold.pieces[stronghold.portal_index].kind,crate::worldgen_large_structures::StrongholdPieceKind::PortalRoom);
        let [mx,mz]=random_spread_candidate(&assets.structure_sets["minecraft:woodland_mansions"].placement,12345,0,0).unwrap();
        let [ox,oz]=random_spread_candidate(&assets.structure_sets["minecraft:ocean_monuments"].placement,12345,0,0).unwrap();
        let monument=crate::worldgen_large_structures::generate_ocean_monument_topology(12345,ox,oz).unwrap();
        let lo=P1Box::min(&monument.building_bounds);let hi=monument.building_bounds.max_exclusive();
        assert_eq!(lo,[ox*16-29,39,oz*16-29]);assert_eq!([hi[0]-lo[0],hi[1]-lo[1],hi[2]-lo[2]],[58,23,58]);
        assert!(!monument.pieces.is_empty());
        // Actual generated base height and source-seeded template geometry;
        // this is a selected-piece probe, not a claim that this candidate's
        // biome/terrain gate allows a natural mansion.
        let y=generator.base_world_surface_y(mx*16+7,mz*16+7).unwrap()-1;
        let mansion=crate::worldgen_large_structures::generate_woodland_mansion(assets,12345,mx,mz,y).unwrap();
        assert_eq!(mansion.structure_id,"minecraft:mansion");
        assert!(mansion.pieces.iter().any(|p|p.template_name.as_deref()==Some("minecraft:woodland_mansion/entrance")));
        assert!(mansion.pieces.iter().all(|p|p.template_name.as_ref().is_some_and(|name|assets.templates.get(name).is_ok())));
        eprintln!("S8J_RING_COUNT={} STRONGHOLD_PIECES={} MONUMENT_PIECES={} MANSION_PIECES={}",rings.len(),stronghold.pieces.len(),monument.pieces.len(),mansion.pieces.len());
    }

    #[test]
    fn s8j_jigsaw_trial_chambers_ancient_city_and_villages_bounds() {
        let generator=overworld_seed_12345();let assets=generator.assets();
        for (id,set_id) in [("minecraft:trial_chambers","minecraft:trial_chambers"),
            ("minecraft:ancient_city","minecraft:ancient_cities"),("minecraft:village_plains","minecraft:villages"),
            ("minecraft:trail_ruins","minecraft:trail_ruins")] {
            let source=if id=="minecraft:village_plains"{[10,55]}else{
                random_spread_candidate(&assets.structure_sets[set_id].placement,12345,0,0).unwrap()};
            // Use the command's true bypass-biome configuration to observe
            // the official selected root geometry independent of occurrence.
            let (mut config,_)=overworld_jigsaw_config(generator,id,source,false,None).unwrap().unwrap();
            let (distance_x,distance_y)=distance_bounds(&assets.structures[id].parameters["max_distance_from_center"]).unwrap();
            assert_eq!((config.distance_x,config.distance_y),(distance_x,distance_y));
            let root=select_jigsaw_root(generator,&mut config).unwrap().expect("actual selected official root");
            let outer=config.outer_bounds(root.generation_point).unwrap();
            let lo=P1Box::min(&outer);let hi=outer.max_exclusive();
            assert_eq!(lo[0],root.generation_point[0]-distance_x);assert_eq!(hi[2],root.generation_point[2]+distance_x+1);
            assert!(lo[1]>=crate::types::MIN_Y+config.padding_bottom&&hi[1]<=crate::types::MAX_Y_EXCLUSIVE-config.padding_top);
            assert!(outer.intersection(root.piece.bounds).is_some());
            assert_eq!(root.piece.depth,0);
            if id=="minecraft:trail_ruins" {
                assert!(config.project_surface);assert_eq!(config.start[1],-15);
                assert_eq!(root.generation_point[1],generator.base_world_surface_y(root.generation_point[0],root.generation_point[2]).unwrap()-15);
                let valid=resolved_biome_ids(assets,&assets.structures[id].biomes).unwrap();
                let p=root.generation_point;
                let mut column_can_match=false;
                for qy in crate::types::MIN_Y.div_euclid(4)..=(crate::types::MAX_Y_EXCLUSIVE-1).div_euclid(4){
                    if valid.contains(generator.sample_biome(p[0].div_euclid(4),qy,p[2].div_euclid(4)).unwrap()) {column_can_match=true;break;}
                }
                let actual_point_valid=valid.contains(generator.sample_biome(p[0].div_euclid(4),p[1].div_euclid(4),p[2].div_euclid(4)).unwrap());
                let (mut gated,_)=overworld_jigsaw_config(generator,id,source,true,None).unwrap().unwrap();
                assert_eq!(select_jigsaw_root(generator,&mut gated).unwrap().is_some(),column_can_match&&actual_point_valid);
            }
            if id=="minecraft:village_plains"{
                let (mut gated,_)=overworld_jigsaw_config(generator,id,source,true,None).unwrap().unwrap();
                assert_eq!(select_jigsaw_root(generator,&mut gated).unwrap().unwrap().generation_point,root.generation_point);
            }
            eprintln!("S8J_JIGSAW_ROOT {id} candidate={source:?} generation={:?} piece={:?} outer={outer:?}",root.generation_point,root.piece.bounds);
        }
    }

    #[test]
    fn s8j_no_dead_locate_wrappers_and_invalid_structure_id_rejected() {
        // The separate git grep audit verifies declaration-only wrapper
        // removal; exercise the surviving real command and SDK owners here.
        let generator=overworld_seed_12345();let assets=generator.assets();
        let invalid="minecraft:not_an_official_structure";
        for result in [locate_overworld_structure_position(generator,invalid,[0,0],0),
            locate_overworld_command_structure_position(generator,invalid,[0,0])] {
            assert!(result.unwrap_err().to_string().contains("There is no structure with type"));
        }
        assert!(is_overworld_structure_locate_eligible(assets,invalid).is_err());
        assert!(locate_overworld_structure_position(generator,"minecraft:village_plains",[0,0],1025).is_err());
        assert!(locate_overworld_command_structure_position(generator,"minecraft:village_plains",[30_000_001,0]).is_err());
        assert_eq!(locate_overworld_command_structure_position(generator,"minecraft:end_city",[0,0]).unwrap(),None);
        let started=std::time::Instant::now();
        let hit=locate_overworld_command_structure_position(generator,"minecraft:village_plains",[0,0]).unwrap();
        assert_eq!(hit,Some([160,0,880]));
        eprintln!("S8J_NATIVE_LOCATE_VILLAGE_MS={:.3} HIT={hit:?}",started.elapsed().as_secs_f64()*1000.0);
    }

    #[test]
    fn s8k_jigsaw_processor_list_and_terrain_matching_projection_263() {
        let generator=overworld_seed_12345();let assets=generator.assets();
        let mut region=GeneratedStructureRegion::default();
        region.chunks.insert([0,0],generator.generate_chunk(0,0).unwrap());
        // Use the actual pinned village street element, not an authored
        // replacement template or a permissive synthetic terrain sample.
        let element=assets.pools["minecraft:village/plains/streets"].elements.iter().find_map(|(_,element)|match element{
            PoolElement::Single{location,..} if location=="minecraft:village/plains/streets/corner_01"=>Some(element.clone()),_=>None}).unwrap();
        let PoolElement::Single{legacy,location,processors,projection}= &element else{panic!("expected pinned street element");};
        assert!(*legacy);assert_eq!(location,"minecraft:village/plains/streets/corner_01");assert_eq!(*projection,PoolProjection::TerrainMatching);
        assert!(matches!(processors,ProcessorBinding::Reference(id) if id=="minecraft:street_plains"));
        let transform=TemplateTransform{origin:[0,60,0],pivot:[0;3],mirror:BlockMirror::None,rotation:BlockRotation::None};
        let mut leaves=Vec::new();append_native_jigsaw_leaves(&mut leaves,&element,transform,None);
        let plan=NativeJigsawChunkPlan{target:[0,0],reference:[0,60,0],seed:12345,keep_liquids:true,leaves};
        let rng=TemplatePlacementRandom::legacy(12345);
        let Some(NativeJigsawChunkStep::Template{overlay,next_step})=plan.prepare_step(assets,&region,0,&rng,None).unwrap()else{panic!("expected actual processed street");};
        assert_eq!(next_step,1);assert_eq!(plan.step_count(),1);assert!(plan.prepare_step(assets,&region,next_step,&rng,None).unwrap().is_none());
        assert!(!overlay.block_writes.is_empty());assert!(overlay.new_entities.is_empty());
        let t=assets.templates.get("minecraft:village/plains/streets/corner_01").unwrap();
        let palette=LegacyStructureRandom::seeded(block_position_seed(transform.origin)).int(t.palettes.len() as i32).unwrap() as usize;
        let path=resolve_jigsaw_final_state(&assets.transforms,"minecraft:dirt_path").unwrap();let water=resolve_jigsaw_final_state(&assets.transforms,"minecraft:water").unwrap();
        let planks=resolve_jigsaw_final_state(&assets.transforms,"minecraft:oak_planks").unwrap();
        let mut water_path_matches=0;
        for b in &t.blocks{
            let p=transform.block(b.position).unwrap();
            if p[0].div_euclid(16)!=0||p[2].div_euclid(16)!=0||t.palettes[palette][b.palette_index]!=path||region.state_at(p).unwrap()!=water{continue;}
            let q=[p[0],region.heightmap("WORLD_SURFACE_WG",p[0],p[2]).unwrap()-1+b.position[1],p[2]];
            assert_eq!(overlay.block_writes.get(&q),Some(&planks),"actual terrain-matching rule/height {q:?}");water_path_matches+=1;
        }
        assert!(water_path_matches>0,"pinned ocean preimage must exercise water-path rule");
        for (p,state) in &overlay.block_writes{assert_eq!(overlay.chunk.get_block(p[0].rem_euclid(16) as usize,p[1],p[2].rem_euclid(16) as usize),*state);}
        // Trial chamber's actual registered Rule + ProtectedBlock processors.
        let trial=assets.pools["minecraft:trial_chambers/chamber/end"].elements[0].1.clone();
        let mut leaves=Vec::new();append_native_jigsaw_leaves(&mut leaves,&trial,TemplateTransform{origin:[0,-64,0],..transform},None);
        let trial=NativeJigsawChunkPlan{target:[0,0],reference:[0,-64,0],seed:12345,keep_liquids:false,leaves};
        let Some(NativeJigsawChunkStep::Template{overlay:trial_overlay,..})=trial.prepare_step(assets,&region,0,&rng,None).unwrap()else{panic!("actual copper-bulb/protected template");};
        assert!(!trial_overlay.block_writes.is_empty());
        let protected=&assets.block_tags["minecraft:features_cannot_replace"];
        for p in trial_overlay.block_writes.keys(){let old=region.state_at(*p).unwrap();assert!(!protected.contains(&assets.transforms.describe(old).unwrap().name));}
        // The actual trail-ruins tower uses globally capped archaeology;
        // all source blocks in this template fit within the supplied chunk.
        let trail=assets.pools["minecraft:trail_ruins/tower"].elements[0].1.clone();
        let mut leaves=Vec::new();append_native_jigsaw_leaves(&mut leaves,&trail,transform,None);
        let trail=NativeJigsawChunkPlan{target:[0,0],reference:[0,60,0],seed:12345,keep_liquids:true,leaves};
        let first=trail.prepare_step(assets,&region,0,&rng,None).unwrap();
        let repeat=trail.prepare_step(assets,&region,0,&rng,None).unwrap();
        let (Some(NativeJigsawChunkStep::Template{overlay:first,..}),Some(NativeJigsawChunkStep::Template{overlay:repeat,..}))=(first,repeat)else{panic!("actual capped trail ruins template");};
        assert_eq!(first.block_writes,repeat.block_writes);assert_eq!(first.new_block_entities,repeat.new_block_entities);
        assert!(!first.block_writes.is_empty());
        let archaeology=first.new_block_entities.values().filter(|nbt|nbt.get_str("LootTable").is_some_and(|s|s.starts_with("minecraft:archaeology/trail_ruins_"))).count();
        assert!(archaeology>0&&archaeology<=9,"actual capped common/rare loot metadata");
        eprintln!("S8K_STREET_WRITES={} WATER_PATH_RULE={water_path_matches} TRIAL_WRITES={} CAPPED_TRAIL_WRITES={} ARCHAEOLOGY={archaeology}",overlay.block_writes.len(),trial_overlay.block_writes.len(),first.block_writes.len());
    }

    #[test]
    fn s8k_jigsaw_selected_payload_emits_real_be_entity_marker_sidecars() {
        let generator=overworld_seed_12345();let assets=generator.assets();
        let mut region=GeneratedStructureRegion::default();region.chunks.insert([0,0],generator.generate_chunk(0,0).unwrap());
        let tent=assets.pools["minecraft:abandoned_camp/tent/forest"].elements.iter().find_map(|(_,e)|match e{
            PoolElement::Single{location,..} if location=="minecraft:abandoned_camp/tent/forest/tent_forest_1"=>Some(e.clone()),_=>None}).unwrap();
        let cage=assets.pools["minecraft:pillager_outpost/features"].elements.iter().find_map(|(_,e)|match e{
            PoolElement::Single{location,..} if location=="minecraft:pillager_outpost/feature_cage1"=>Some(e.clone()),_=>None}).unwrap();
        let transform=TemplateTransform{origin:[0,64,0],pivot:[0;3],mirror:BlockMirror::None,rotation:BlockRotation::None};
        let mut leaves=Vec::new();append_native_jigsaw_leaves(&mut leaves,&tent,transform,None);append_native_jigsaw_leaves(&mut leaves,&cage,TemplateTransform{origin:[8,64,0],..transform},None);
        let plan=NativeJigsawChunkPlan{target:[0,0],reference:[0,64,0],seed:12345,keep_liquids:true,leaves};
        let rng=TemplatePlacementRandom::legacy(999);let mut witness_rng=rng.clone();let expected_next=witness_rng.next_long();
        let Some(NativeJigsawChunkStep::Template{overlay,next_step})=plan.prepare_step(assets,&region,0,&rng,None).unwrap()else{panic!("actual abandoned tent");};
        assert_eq!(next_step,1);assert_eq!(overlay.new_block_entities.len(),1);assert!(!overlay.block_writes.is_empty());
        let raw=assets.templates.get("minecraft:abandoned_camp/tent/forest/tent_forest_1").unwrap();
        let barrel=raw.blocks.iter().find(|b|b.block_entity.as_ref().and_then(|n|n.get_str("id"))==Some("minecraft:barrel")).unwrap();
        let actual=overlay.new_block_entities.get(&transform.block(barrel.position).unwrap()).unwrap();
        assert_eq!(actual,barrel.block_entity.as_ref().unwrap(),"raw pinned native payload, no fake stamped loot seed");
        assert!(overlay.data_markers.is_empty(),"actual Jigsaw pool template has no DATA marker");
        region.chunks.insert([0,0],overlay.chunk);
        let Some(NativeJigsawChunkStep::Template{overlay,next_step})=plan.prepare_step(assets,&region,next_step,&rng,None).unwrap()else{panic!("actual outpost cage");};
        assert_eq!(next_step,2);assert_eq!(overlay.new_entities.len(),1);
        assert_eq!(overlay.new_entities[0].source_id,"minecraft:iron_golem");assert!(overlay.new_entities[0].nbt.get("UUID").is_none());
        assert_eq!(overlay.new_entities[0].block_position[0].div_euclid(16),0);
        assert!(overlay.data_markers.is_empty());assert!(plan.prepare_step(assets,&region,next_step,&rng,None).unwrap().is_none());
        assert_eq!(rng.clone().next_long(),expected_next,"preparation did not consume native loot/entity RNG");
        // Exercise actual start→ordered leaf selection (not a hand-authored
        // structure): pinned camp placement RNG plus official pool geometry.
        let source=random_spread_candidate(&assets.structure_sets["minecraft:abandoned_camp"].placement,12345,0,0).unwrap();
        let start=select_native_overworld_start(generator,"minecraft:abandoned_camp_forest",source,1024).unwrap();
        let NativeOverworldStart::Jigsaw{start:actual_start,..}=&start else{panic!("official Jigsaw branch");};
        assert!(!actual_start.pieces.is_empty());
        let root=P1Box::min(&actual_start.pieces[0].bounds);let target=[root[0].div_euclid(16),root[2].div_euclid(16)];
        let selected=start.jigsaw_chunk_plan(target).unwrap();assert!(selected.step_count()>0);
        eprintln!("S8K_REAL_TENT_BE=1 CAGE_NATIVE_ENTITY=1 JIGSAW_DATA_MARKERS=0 SELECTED_CAMP_PIECES={} CHUNK_STEPS={}",actual_start.pieces.len(),selected.step_count());
    }

    #[test]
    fn s8k_specialized_structure_placement_processor_owners_263() {
        let generator=overworld_seed_12345();let assets=generator.assets();
        let set=&assets.structure_sets["minecraft:igloos"].placement;
        // Choose an actual official seed/spacing candidate whose native
        // start RNG selected a basement. No synthetic IglooStart fields.
        let (source,start)=(-2..=2).flat_map(|x|(-2..=2).map(move |z|[x,z])).find_map(|[x,z]|{
            let source=random_spread_candidate(set,12345,x*32,z*32).unwrap();
            let start=select_native_overworld_start(generator,"minecraft:igloo",source,1024).unwrap();
            if let NativeOverworldStart::Template(start)=start {
                if matches!(&start,NativeSpecializedTemplateStart::Igloo(i) if i.basement_units().is_some()){Some((source,start))}else{None}
            } else {None}
        }).expect("pinned seeded igloo with basement");
        let mut region=GeneratedStructureRegion::default();
        for x in source[0]-1..=source[0]+1{for z in source[1]-1..=source[1]+1{region.chunks.insert([x,z],generator.generate_chunk(x,z).unwrap());}}
        let mut rng=TemplatePlacementRandom::legacy(12345);let mut blocks=0;let mut be=0;let mut entities=0;let mut loot=0;let mut marker_writes=0;
        for x in source[0]-1..=source[0]+1{for z in source[1]-1..=source[1]+1{
            for piece in start.specialized_template_chunk(assets,&region,[x,z],&mut rng).unwrap(){
                blocks+=piece.blocks.len();be+=piece.blocks.iter().filter(|b|b.nbt.is_some()).count();entities+=piece.entities.len();
                for intent in piece.loot{assert_eq!(intent.loot_table,"minecraft:chests/igloo_chest");loot+=1;}
                marker_writes+=piece.marker_writes.len();
            }
        }}
        assert!(blocks>0&&be>=3);assert_eq!(entities,2);assert_eq!(loot,1);assert_eq!(marker_writes,1);
        // Stronghold real selected topology is the actual specialized
        // projector's plan; project one selected portal piece on live-like
        // pinned generated terrain, keeping sidecars as intents.
        let NativeOverworldStart::Large(plan)=select_native_overworld_start(generator,"minecraft:stronghold",[-105,124],1024).unwrap()else{panic!("real stronghold topology");};
        let portal=plan.pieces.iter().position(|p|p.name=="PortalRoom").unwrap();
        let bounds=plan.pieces[portal].bounds;let min=P1Box::min(&bounds);let max=bounds.max_inclusive();
        let center=[(min[0]+max[0])/2,(min[2]+max[2])/2];let target=[center[0].div_euclid(16),center[1].div_euclid(16)];
        let mut region=GeneratedStructureRegion::default();for x in target[0]-1..=target[0]+1{for z in target[1]-1..=target[1]+1{region.chunks.insert([x,z],generator.generate_chunk(x,z).unwrap());}}
        let mut r=crate::worldgen::WorldgenRandom::legacy(12345);
        let writes=plan.rasterize_piece_chunk(assets,portal,crate::worldgen_large_structures::LargeRasterChunk{chunk_x:target[0],chunk_z:target[1],min_y:crate::types::MIN_Y,height:crate::types::WORLD_HEIGHT as i32},|p|{
            let state=region.state_at(p)?;let facts=crate::block_props::official_block_physics_26_3(state).ok_or_else(||fail("missing pinned terrain state"))?;
            Ok(crate::worldgen_large_structures::LargeTerrainBlock{state_id:state,liquid:facts.is_liquid(),biome:None,ocean_floor_wg:None})
        },|req|crate::worldgen_large_structures::draw_legacy_random(&mut r,req)).unwrap();
        assert!(!writes.block_writes.is_empty());assert!(writes.block_writes.iter().all(|b|assets.transforms.describe(b.state_id).is_some()));
        eprintln!("S8K_IGLOO_BLOCKS={blocks} NBT={be} ENTITIES={entities} LOOT_INTENTS={loot} MARKER_WRITES={marker_writes} STRONGHOLD_PIECES={} PORTAL_CHUNK_WRITES={}",plan.pieces.len(),writes.block_writes.len());
        // Existing block-only path remains fail-closed until the actual
        // runtime consumes sidecars; no success from dropped native data.
        assert!(plan_overworld_command_structure(generator,"minecraft:buried_treasure",[0,0],2048).is_err());
    }
}
