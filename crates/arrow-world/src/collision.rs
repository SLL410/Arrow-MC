//! Shared AABB collision detection, fluid contact checks, and 3D raycast LOS engine.
//!
//! Used uniformly by player movement validation, mob physics/pathfinding, and
//! combat line-of-sight wall occlusion checks.

use std::collections::HashMap;

use glam::{DVec3, IVec3};
use rayon::prelude::*;

use crate::anvil::{DecodedBlockSection, DecodedChunk};
use crate::block_props::{
    BlockAxis, BlockCollisionShape, CardinalDir, SlabKind, StairShape, block_meta,
};
use crate::types::{
    MAX_Y, MIN_SECTION_Y, MIN_Y, SECTION_COUNT, SECTION_VOLUME, section_block_index,
};

const COLLISION_EPS: f64 = 1e-7;
const PX: f64 = 1.0 / 16.0;

// ============================================================================
// Public Collision & Raycast Data Types
// ============================================================================

/// Axis-aligned bounding box in world-space coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldAabb {
    pub min: DVec3,
    pub max: DVec3,
}

impl WorldAabb {
    #[inline]
    #[must_use]
    pub const fn new(min: DVec3, max: DVec3) -> Self {
        Self { min, max }
    }

    /// Creates a standard standing Minecraft player AABB (`0.6 x 1.8 x 0.6`) centered at foot `pos`.
    #[inline]
    #[must_use]
    pub fn from_player_pos(pos: DVec3) -> Self {
        Self {
            min: DVec3::new(pos.x - 0.3, pos.y, pos.z - 0.3),
            max: DVec3::new(pos.x + 0.3, pos.y + 1.8, pos.z + 0.3),
        }
    }

    /// Creates an AABB centered horizontally on `foot_pos` with given `width` and `height`.
    #[inline]
    #[must_use]
    pub fn from_foot_pos(foot_pos: DVec3, width: f64, height: f64) -> Self {
        let half = width * 0.5;
        Self {
            min: DVec3::new(foot_pos.x - half, foot_pos.y, foot_pos.z - half),
            max: DVec3::new(foot_pos.x + half, foot_pos.y + height, foot_pos.z + half),
        }
    }

    /// Bottom-center foot position of this AABB.
    #[inline]
    #[must_use]
    pub fn foot_position(&self) -> DVec3 {
        DVec3::new(
            (self.min.x + self.max.x) * 0.5,
            self.min.y,
            (self.min.z + self.max.z) * 0.5,
        )
    }

    #[inline]
    #[must_use]
    pub fn translated(&self, delta: DVec3) -> Self {
        Self {
            min: self.min + delta,
            max: self.max + delta,
        }
    }

    #[inline]
    #[must_use]
    pub fn deflated(&self, margin: f64) -> Self {
        let v = DVec3::splat(margin);
        Self {
            min: self.min + v,
            max: self.max - v,
        }
    }

    #[inline]
    #[must_use]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min.x < other.max.x
            && self.max.x > other.min.x
            && self.min.y < other.max.y
            && self.max.y > other.min.y
            && self.min.z < other.max.z
            && self.max.z > other.min.z
    }
}

/// Outcome of a swept AABB movement query (`WorldCollisionGrid::move_aabb`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveOutcome {
    /// Resulting entity foot position (`aabb.foot_position() + delta_applied`).
    pub position: DVec3,
    /// Actual displacement applied after collision clipping and optional step-up.
    pub delta_applied: DVec3,
    /// True if resting on a solid surface beneath the AABB.
    pub on_ground: bool,
    pub collided_x: bool,
    pub collided_y: bool,
    pub collided_z: bool,
    /// True if the entity automatically stepped onto a low ledge (`<= step_height`).
    pub stepped_up: bool,
}

/// Fluid overlap summary for an entity AABB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FluidContacts {
    pub in_water: bool,
    pub in_lava: bool,
}

/// Nearest solid collision surface intersected by a line-of-sight raycast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaycastHit {
    /// Distance from ray `origin` to intersection point.
    pub distance: f64,
    /// World-space intersection coordinates.
    pub pos: DVec3,
    /// Integer coordinates `(x, y, z)` of the hit block.
    pub block: (i32, i32, i32),
    /// Outward integer unit face normal of the hit box surface.
    pub normal: IVec3,
}

// ============================================================================
// Compact Immutable Collision Grid
// ============================================================================

/// Memory-compact per-section block-state storage for collision queries.
///
/// All-air or uniform sections occupy only 8 bytes (`Uniform`), keeping RAM usage
/// minimal across 4,096-chunk dungeon maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollisionSection {
    Uniform(u32),
    Dense16(Box<[u16; SECTION_VOLUME]>),
    Dense32(Box<[u32; SECTION_VOLUME]>),
}

impl Default for CollisionSection {
    fn default() -> Self {
        Self::Uniform(0)
    }
}

impl CollisionSection {
    /// Converts a decoded block section into compact collision storage.
    #[must_use]
    pub fn from_decoded(sec: &DecodedBlockSection) -> Self {
        match sec {
            DecodedBlockSection::Uniform(id) => Self::Uniform(*id),
            DecodedBlockSection::Dense(arr) => Self::from_dense_u32(arr),
        }
    }

    /// Packs a 4096-element block state array into `Uniform`, `Dense16`, or `Dense32`.
    #[must_use]
    pub fn from_dense_u32(arr: &[u32; SECTION_VOLUME]) -> Self {
        let first = arr[0];
        let mut all_same = true;
        let mut max_id = first;
        for &v in &arr[1..] {
            if v != first {
                all_same = false;
            }
            if v > max_id {
                max_id = v;
            }
        }
        if all_same {
            return Self::Uniform(first);
        }
        if max_id <= u32::from(u16::MAX) {
            let mut compact = Box::new([0u16; SECTION_VOLUME]);
            for (dst, &src) in compact.iter_mut().zip(arr.iter()) {
                *dst = src as u16;
            }
            Self::Dense16(compact)
        } else {
            Self::Dense32(Box::new(*arr))
        }
    }

    #[inline]
    #[must_use]
    pub fn get(&self, idx: usize) -> u32 {
        match self {
            Self::Uniform(id) => *id,
            Self::Dense16(arr) => u32::from(arr[idx]),
            Self::Dense32(arr) => arr[idx],
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_all_air(&self) -> bool {
        matches!(self, Self::Uniform(0))
    }
}

/// 24 collision sections (`section_y = -4..=19`) for one chunk column.
#[derive(Debug, Clone)]
pub struct ChunkCollisionData {
    pub sections: [CollisionSection; SECTION_COUNT],
}

impl ChunkCollisionData {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            sections: std::array::from_fn(|_| CollisionSection::Uniform(0)),
        }
    }

    #[must_use]
    pub fn from_decoded_chunk(chunk: &DecodedChunk) -> Self {
        Self {
            sections: std::array::from_fn(|idx| {
                CollisionSection::from_decoded(&chunk.sections[idx].blocks)
            }),
        }
    }

    #[inline]
    #[must_use]
    pub fn get_block(&self, lx: usize, world_y: i32, lz: usize) -> u32 {
        let sec_offset = (world_y >> 4) - MIN_SECTION_Y;
        if sec_offset < 0 || (sec_offset as usize) >= SECTION_COUNT {
            return 0;
        }
        let ly = (world_y & 0xF) as usize;
        self.sections[sec_offset as usize].get(section_block_index(lx & 0xF, ly, lz & 0xF))
    }
}

/// Immutable chunk-indexed collision world supporting swept AABB movement,
/// fluid contact detection, and 3D line-of-sight raycasts.
#[derive(Debug, Clone, Default)]
pub struct WorldCollisionGrid {
    chunks: HashMap<(i32, i32), ChunkCollisionData>,
}

impl WorldCollisionGrid {
    #[must_use]
    pub fn new() -> Self {
        Self {
            chunks: HashMap::new(),
        }
    }

    /// Builds a collision grid from a map of decoded chunks in parallel using Rayon.
    #[must_use]
    pub fn from_decoded_chunks(chunks: &HashMap<(i32, i32), DecodedChunk>) -> Self {
        let entries: Vec<(&(i32, i32), &DecodedChunk)> = chunks.iter().collect();
        let map: HashMap<(i32, i32), ChunkCollisionData> = entries
            .par_iter()
            .map(|&(&coord, chunk)| (coord, ChunkCollisionData::from_decoded_chunk(chunk)))
            .collect();
        Self { chunks: map }
    }

    /// Inserts a chunk's collision data directly (used by `.arrowmap` loader and builders).
    pub fn insert_chunk(&mut self, cx: i32, cz: i32, data: ChunkCollisionData) {
        self.chunks.insert((cx, cz), data);
    }

    /// Returns the number of loaded chunks in the collision grid.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Exposes the underlying chunk map (e.g. for `.arrowmap` serialization).
    #[must_use]
    pub fn chunks(&self) -> &HashMap<(i32, i32), ChunkCollisionData> {
        &self.chunks
    }

    /// Returns the Minecraft 26.3 block state ID at world block `(x, y, z)`, or `0` (air) outside loaded chunks.
    #[inline]
    #[must_use]
    pub fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        if !(MIN_Y..=MAX_Y).contains(&y) {
            return 0;
        }
        let cx = x >> 4;
        let cz = z >> 4;
        let Some(chunk) = self.chunks.get(&(cx, cz)) else {
            return 0;
        };
        chunk.get_block((x & 0xF) as usize, y, (z & 0xF) as usize)
    }

    /// Returns true if the block at `(x, y, z)` has non-empty solid collision geometry.
    #[inline]
    #[must_use]
    pub fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        is_solid_in(self, x, y, z)
    }

    /// Appends all solid world-space collision AABBs for the block at `(x, y, z)`.
    #[inline]
    pub fn block_aabbs(&self, x: i32, y: i32, z: i32, out: &mut Vec<WorldAabb>) {
        block_aabbs_in(self, x, y, z, out);
    }

    /// Sweeps `aabb` by `delta` with optional automatic step-up up to `step_height` blocks.
    #[inline]
    #[must_use]
    pub fn move_aabb(&self, aabb: WorldAabb, delta: DVec3, step_height: f64) -> MoveOutcome {
        move_aabb_in(self, aabb, delta, step_height)
    }

    /// Checks whether `aabb` intersects water (including waterlogged blocks) or lava.
    #[inline]
    #[must_use]
    pub fn check_fluid_contacts(&self, aabb: WorldAabb) -> FluidContacts {
        check_fluid_contacts_in(self, aabb)
    }

    /// Casts a line-of-sight segment from `origin` to `target` using 3D voxel DDA and exact
    /// per-block AABB intersection, returning the nearest solid hit if occluded.
    #[inline]
    #[must_use]
    pub fn raycast_los(&self, origin: DVec3, target: DVec3) -> Option<RaycastHit> {
        raycast_los_in(self, origin, target)
    }
}

// ============================================================================
// Shared BlockStateRead Trait & Monomorphized Collision Kernels
// ============================================================================

/// Lightweight block-state read abstraction shared by both immutable [`WorldCollisionGrid`]
/// and mutable [`crate::mutable::MutableDimensionLayer`] overlays (zero heap overhead on
/// the immutable fast path).
pub trait BlockStateRead {
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32;
}

impl BlockStateRead for WorldCollisionGrid {
    #[inline]
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        WorldCollisionGrid::get_block_state(self, x, y, z)
    }
}

/// Returns true if the block at `(x, y, z)` in `source` has non-empty solid collision geometry.
#[inline]
#[must_use]
pub fn is_solid_in<S: BlockStateRead + ?Sized>(source: &S, x: i32, y: i32, z: i32) -> bool {
    let id = source.get_block_state(x, y, z);
    let shape=block_meta(id).shape;
    // Official WallBlock.makeShapes starts with an empty shape if UP
    // is false, including the isolated (all side states NONE) registry state.
    if matches!(shape,BlockCollisionShape::Wall{up:false,north:false,south:false,east:false,west:false}) {
        return false;
    }
    id != 0 && shape.is_solid()
}

/// Appends all solid world-space collision AABBs for the block at `(x, y, z)` in `source`.
#[inline]
pub fn block_aabbs_in<S: BlockStateRead + ?Sized>(
    source: &S,
    x: i32,
    y: i32,
    z: i32,
    out: &mut Vec<WorldAabb>,
) {
    let id = source.get_block_state(x, y, z);
    if id == 0 {
        return;
    }
    // HoneyBlock.<clinit>: Block.column(14, 0, 15), i.e. one pixel
    // inset on each horizontal side and 15/16 height. Its legacy
    // BlockMeta uses FullCube; distinguish the exact registry state here
    // where both physical sweep and raycast read the actual block ID.
    static HONEY_STATE: std::sync::OnceLock<Option<u32>>=std::sync::OnceLock::new();
    if *HONEY_STATE.get_or_init(||crate::block_props::resolve_block_state_id("minecraft:honey_block",&[]))==Some(id) {
        push_px_box(out,x,y,z,1.0,0.0,1.0,15.0,15.0,15.0);
    } else {
        push_shape_aabbs(x, y, z, block_meta(id).shape, out);
    }
}

fn collect_colliders_in_region<S: BlockStateRead + ?Sized>(
    source: &S,
    min: DVec3,
    max: DVec3,
    out: &mut Vec<WorldAabb>,
) {
    let min_x = min.x.floor() as i32;
    let max_x = max.x.floor() as i32;
    let min_y = (min.y.floor() as i32).max(MIN_Y);
    let max_y = (max.y.floor() as i32).min(MAX_Y);
    let min_z = min.z.floor() as i32;
    let max_z = max.z.floor() as i32;

    for by in min_y..=max_y {
        for bz in min_z..=max_z {
            for bx in min_x..=max_x {
                block_aabbs_in(source, bx, by, bz, out);
            }
        }
    }
}

/// Sweeps `aabb` by `delta` with optional automatic step-up up to `step_height` blocks against `source`.
#[must_use]
pub fn move_aabb_in<S: BlockStateRead + ?Sized>(
    source: &S,
    aabb: WorldAabb,
    delta: DVec3,
    step_height: f64,
) -> MoveOutcome {
    let step_h = step_height.max(0.0);

    // Collect all solid colliders covering the swept volume + step_height margin + 1 block below
    // (extra -1 in Y captures 1.5-tall fences/walls rooted in the block underneath!).
    let swept_min = aabb.min.min(aabb.min + delta) - DVec3::new(0.05, 1.05, 0.05);
    let swept_max = aabb.max.max(aabb.max + delta) + DVec3::new(0.05, step_h + 0.05, 0.05);
    let mut colliders = Vec::with_capacity(64);
    collect_colliders_in_region(source, swept_min, swept_max, &mut colliders);

    let initial_foot = aabb.foot_position();

    // Check if already standing on solid ground before horizontal motion (important when delta.y == 0).
    let probe_dy = clip_y(aabb, -1e-3, &colliders);
    let initially_grounded = probe_dy.abs() < 1e-4;

    // Primary axis-separated sweep: Y -> horizontal (largest axis first, matching vanilla MC).
    let norm = sweep_axes(aabb, delta, &colliders);
    let norm_on_ground = (norm.collided_y && delta.y < 0.0)
        || (delta.y <= 0.0 && is_resting_on_ground(aabb.translated(norm.delta), &colliders));

    // Attempt step-up if horizontally blocked while grounded.
    let horiz_blocked = norm.collided_x || norm.collided_z;
    if step_h > 0.0
        && horiz_blocked
        && (norm_on_ground || initially_grounded)
        && let Some(stepped) = try_step_up(aabb, delta, step_h, &colliders)
    {
        let norm_horiz_sq = norm.delta.x * norm.delta.x + norm.delta.z * norm.delta.z;
        let step_horiz_sq =
            stepped.delta.x * stepped.delta.x + stepped.delta.z * stepped.delta.z;
        if step_horiz_sq > norm_horiz_sq + 1e-9 {
            let final_box = aabb.translated(stepped.delta);
            let on_ground = stepped.collided_y || is_resting_on_ground(final_box, &colliders);
            return MoveOutcome {
                position: initial_foot + stepped.delta,
                delta_applied: stepped.delta,
                on_ground,
                collided_x: stepped.collided_x,
                collided_y: stepped.collided_y,
                collided_z: stepped.collided_z,
                stepped_up: true,
            };
        }
    }

    MoveOutcome {
        position: initial_foot + norm.delta,
        delta_applied: norm.delta,
        on_ground: norm_on_ground,
        collided_x: norm.collided_x,
        collided_y: norm.collided_y,
        collided_z: norm.collided_z,
        stepped_up: false,
    }
}

/// Checks whether `aabb` intersects water (including waterlogged blocks) or lava in `source`.
#[must_use]
pub fn check_fluid_contacts_in<S: BlockStateRead + ?Sized>(
    source: &S,
    aabb: WorldAabb,
) -> FluidContacts {
    let shrunk = aabb.deflated(1e-3);
    if shrunk.min.x >= shrunk.max.x
        || shrunk.min.y >= shrunk.max.y
        || shrunk.min.z >= shrunk.max.z
    {
        return FluidContacts::default();
    }

    let min_x = shrunk.min.x.floor() as i32;
    let max_x = shrunk.max.x.floor() as i32;
    let min_y = (shrunk.min.y.floor() as i32).max(MIN_Y);
    let max_y = (shrunk.max.y.floor() as i32).min(MAX_Y);
    let min_z = shrunk.min.z.floor() as i32;
    let max_z = shrunk.max.z.floor() as i32;

    let mut contacts = FluidContacts::default();
    for by in min_y..=max_y {
        for bz in min_z..=max_z {
            for bx in min_x..=max_x {
                let id = source.get_block_state(bx, by, bz);
                if id == 0 {
                    continue;
                }
                let meta = block_meta(id);
                if !meta.has_fluid() {
                    continue;
                }
                let fluid_top = f64::from(by) + fluid_height_for_level(meta.fluid_level);
                if shrunk.min.y < fluid_top && shrunk.max.y > f64::from(by) {
                    if meta.has_water() {
                        contacts.in_water = true;
                    }
                    if meta.is_lava() {
                        contacts.in_lava = true;
                    }
                    if contacts.in_water && contacts.in_lava {
                        return contacts;
                    }
                }
            }
        }
    }
    contacts
}

/// Casts a line-of-sight segment from `origin` to `target` using 3D voxel DDA and exact
/// per-block AABB intersection against `source`.
#[must_use]
pub fn raycast_los_in<S: BlockStateRead + ?Sized>(
    source: &S,
    origin: DVec3,
    target: DVec3,
) -> Option<RaycastHit> {
    // Reject non-finite/out-of-i32-block-range endpoints before casting.
    // A cast otherwise saturates and can alias a different queried voxel.
    let within = |p: DVec3| p.is_finite() && p.min_element()>=f64::from(i32::MIN)
        && p.max_element()<f64::from(i32::MAX)+1.0;
    if !within(origin) || !within(target) { return None; }
    let diff = target - origin;
    let total_dist = diff.length();
    if !total_dist.is_finite() || total_dist <= 1e-9 {
        return None;
    }
    let dir = diff / total_dist;

    let mut vx = origin.x.floor() as i32;
    let mut vy = origin.y.floor() as i32;
    let mut vz = origin.z.floor() as i32;

    let end_x = target.x.floor() as i32;
    let end_y = target.y.floor() as i32;
    let end_z = target.z.floor() as i32;

    let (step_x, mut t_max_x, t_delta_x) = dda_axis(origin.x, dir.x, vx);
    let (step_y, mut t_max_y, t_delta_y) = dda_axis(origin.y, dir.y, vy);
    let (step_z, mut t_max_z, t_delta_z) = dda_axis(origin.z, dir.z, vz);

    let mut aabbs = Vec::with_capacity(8);
    let mut best_hit: Option<RaycastHit> = None;

    // Guard against pathological infinite rays (max steps bounded by Manhattan voxel distance + 4).
    let max_steps = usize::try_from(i64::from(end_x).abs_diff(i64::from(vx))
        + i64::from(end_y).abs_diff(i64::from(vy))
        + i64::from(end_z).abs_diff(i64::from(vz)) + 4).ok()?;

    for _ in 0..=max_steps {
        // Test current voxel and the voxel directly below (for 1.5-tall walls/fences).
        let mut hit_in_voxel = |bx: i32, by: i32, bz: i32| {
            aabbs.clear();
            block_aabbs_in(source, bx, by, bz, &mut aabbs);
            for b in &aabbs {
                if let Some((t, normal)) = ray_aabb_intersect(origin, dir, b, total_dist) {
                    let is_closer = best_hit.is_none_or(|prev| t < prev.distance);
                    if is_closer {
                        best_hit = Some(RaycastHit {
                            distance: t,
                            pos: origin + dir * t,
                            block: (bx, by, bz),
                            normal,
                        });
                    }
                }
            }
        };

        hit_in_voxel(vx, vy, vz);
        if vy > MIN_Y {
            let below_id = source.get_block_state(vx, vy - 1, vz);
            if below_id != 0 && block_meta(below_id).shape.is_tall_over_one_block() {
                hit_in_voxel(vx, vy - 1, vz);
            }
        }

        let next_t = t_max_x.min(t_max_y).min(t_max_z);
        if let Some(hit) = best_hit
            && hit.distance <= next_t + 1e-9
        {
            return Some(hit);
        }
        if next_t > total_dist || (vx == end_x && vy == end_y && vz == end_z) {
            break;
        }

        if t_max_x <= t_max_y && t_max_x <= t_max_z {
            vx = vx.checked_add(step_x)?;
            t_max_x += t_delta_x;
        } else if t_max_y <= t_max_z {
            vy = vy.checked_add(step_y)?;
            t_max_y += t_delta_y;
        } else {
            vz = vz.checked_add(step_z)?;
            t_max_z += t_delta_z;
        }
    }

    best_hit
}

// ============================================================================
// Sweep & Step-Up Math
// ============================================================================

struct SweepResult {
    delta: DVec3,
    collided_x: bool,
    collided_y: bool,
    collided_z: bool,
}

fn sweep_axes(aabb: WorldAabb, delta: DVec3, colliders: &[WorldAabb]) -> SweepResult {
    let mut cur = aabb;

    let dy = clip_y(cur, delta.y, colliders);
    cur = cur.translated(DVec3::new(0.0, dy, 0.0));

    let (dx, dz) = if delta.x.abs() >= delta.z.abs() {
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        let dz = clip_z(cur, delta.z, colliders);
        (dx, dz)
    } else {
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        let dx = clip_x(cur, delta.x, colliders);
        (dx, dz)
    };

    SweepResult {
        delta: DVec3::new(dx, dy, dz),
        collided_x: (dx - delta.x).abs() > COLLISION_EPS,
        collided_y: (dy - delta.y).abs() > COLLISION_EPS,
        collided_z: (dz - delta.z).abs() > COLLISION_EPS,
    }
}

fn try_step_up(
    aabb: WorldAabb,
    delta: DVec3,
    step_height: f64,
    colliders: &[WorldAabb],
) -> Option<SweepResult> {
    let mut cur = aabb;

    // 1. Lift upward up to `step_height` (respecting ceilings).
    let up = clip_y(cur, step_height, colliders);
    if up <= COLLISION_EPS {
        return None;
    }
    cur = cur.translated(DVec3::new(0.0, up, 0.0));

    // 2. Sweep horizontally at elevated height.
    let (dx, dz) = if delta.x.abs() >= delta.z.abs() {
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        (dx, dz)
    } else {
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        (dx, dz)
    };

    // 3. Settle back down onto the new step surface.
    let drop_target = -(up + (-delta.y).max(0.0));
    let down = clip_y(cur, drop_target, colliders);
    let total_dy = up + down;

    Some(SweepResult {
        delta: DVec3::new(dx, total_dy, dz),
        collided_x: (dx - delta.x).abs() > COLLISION_EPS,
        collided_y: (down - drop_target).abs() > COLLISION_EPS,
        collided_z: (dz - delta.z).abs() > COLLISION_EPS,
    })
}

fn is_resting_on_ground(aabb: WorldAabb, colliders: &[WorldAabb]) -> bool {
    let probe = clip_y(aabb, -1e-3, colliders);
    probe.abs() < 1e-4
}

fn clip_y(aabb: WorldAabb, mut dy: f64, colliders: &[WorldAabb]) -> f64 {
    if dy.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.x <= aabb.min.x + COLLISION_EPS || b.min.x >= aabb.max.x - COLLISION_EPS {
            continue;
        }
        if b.max.z <= aabb.min.z + COLLISION_EPS || b.min.z >= aabb.max.z - COLLISION_EPS {
            continue;
        }
        if dy > 0.0 && b.min.y >= aabb.max.y - COLLISION_EPS {
            let max_move = b.min.y - aabb.max.y;
            if max_move < dy {
                dy = max_move.max(0.0);
            }
        } else if dy < 0.0 && b.max.y <= aabb.min.y + COLLISION_EPS {
            let max_move = b.max.y - aabb.min.y;
            if max_move > dy {
                dy = max_move.min(0.0);
            }
        }
    }
    dy
}

fn clip_x(aabb: WorldAabb, mut dx: f64, colliders: &[WorldAabb]) -> f64 {
    if dx.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.y <= aabb.min.y + COLLISION_EPS || b.min.y >= aabb.max.y - COLLISION_EPS {
            continue;
        }
        if b.max.z <= aabb.min.z + COLLISION_EPS || b.min.z >= aabb.max.z - COLLISION_EPS {
            continue;
        }
        if dx > 0.0 && b.min.x >= aabb.max.x - COLLISION_EPS {
            let max_move = b.min.x - aabb.max.x;
            if max_move < dx {
                dx = max_move.max(0.0);
            }
        } else if dx < 0.0 && b.max.x <= aabb.min.x + COLLISION_EPS {
            let max_move = b.max.x - aabb.min.x;
            if max_move > dx {
                dx = max_move.min(0.0);
            }
        }
    }
    dx
}

fn clip_z(aabb: WorldAabb, mut dz: f64, colliders: &[WorldAabb]) -> f64 {
    if dz.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.x <= aabb.min.x + COLLISION_EPS || b.min.x >= aabb.max.x - COLLISION_EPS {
            continue;
        }
        if b.max.y <= aabb.min.y + COLLISION_EPS || b.min.y >= aabb.max.y - COLLISION_EPS {
            continue;
        }
        if dz > 0.0 && b.min.z >= aabb.max.z - COLLISION_EPS {
            let max_move = b.min.z - aabb.max.z;
            if max_move < dz {
                dz = max_move.max(0.0);
            }
        } else if dz < 0.0 && b.max.z <= aabb.min.z + COLLISION_EPS {
            let max_move = b.max.z - aabb.min.z;
            if max_move > dz {
                dz = max_move.min(0.0);
            }
        }
    }
    dz
}

#[inline]
fn fluid_height_for_level(level: u8) -> f64 {
    if level == 0 || level >= 8 {
        8.0 / 9.0
    } else {
        f64::from(8 - level) / 9.0
    }
}

// ============================================================================
// 3D Raycast DDA & Slab-Method Intersection
// ============================================================================

#[inline]
fn dda_axis(origin: f64, dir: f64, voxel: i32) -> (i32, f64, f64) {
    if dir > 1e-12 {
        let next_boundary = f64::from(voxel) + 1.0;
        (1, (next_boundary - origin) / dir, 1.0 / dir)
    } else if dir < -1e-12 {
        let next_boundary = f64::from(voxel);
        (-1, (next_boundary - origin) / dir, -1.0 / dir)
    } else {
        (0, f64::INFINITY, f64::INFINITY)
    }
}

fn ray_aabb_intersect(
    origin: DVec3,
    dir: DVec3,
    aabb: &WorldAabb,
    max_t: f64,
) -> Option<(f64, IVec3)> {
    let mut t_min = 0.0f64;
    let mut t_max = max_t;
    let mut hit_normal = IVec3::ZERO;

    let axes = [
        (origin.x, dir.x, aabb.min.x, aabb.max.x, IVec3::X),
        (origin.y, dir.y, aabb.min.y, aabb.max.y, IVec3::Y),
        (origin.z, dir.z, aabb.min.z, aabb.max.z, IVec3::Z),
    ];

    for (o, d, bmin, bmax, axis_normal) in axes {
        if d.abs() < 1e-12 {
            if o < bmin || o > bmax {
                return None;
            }
            continue;
        }
        let inv_d = 1.0 / d;
        let mut t1 = (bmin - o) * inv_d;
        let mut t2 = (bmax - o) * inv_d;
        let mut n = -axis_normal;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            n = axis_normal;
        }
        if t1 > t_min {
            t_min = t1;
            hit_normal = n;
        }
        t_max = t_max.min(t2);
        if t_min > t_max {
            return None;
        }
    }

    if t_min <= max_t && t_max >= 0.0 {
        Some((t_min, hit_normal))
    } else {
        None
    }
}

// ============================================================================
// Exact Minecraft 26.3 Per-Block AABB Shape Expansion
// ============================================================================

#[inline]
#[allow(clippy::too_many_arguments)]
fn push_px_box(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    x0: f64,
    y0: f64,
    z0: f64,
    x1: f64,
    y1: f64,
    z1: f64,
) {
    let fx = f64::from(bx);
    let fy = f64::from(by);
    let fz = f64::from(bz);
    out.push(WorldAabb::new(
        DVec3::new(fx + x0 * PX, fy + y0 * PX, fz + z0 * PX),
        DVec3::new(fx + x1 * PX, fy + y1 * PX, fz + z1 * PX),
    ));
}

/// Expands a [`BlockCollisionShape`] at integer block `(bx, by, bz)` into world-space AABBs.
pub fn push_shape_aabbs(
    bx: i32,
    by: i32,
    bz: i32,
    shape: BlockCollisionShape,
    out: &mut Vec<WorldAabb>,
) {
    match shape {
        BlockCollisionShape::Empty => {}
        BlockCollisionShape::FullCube => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Bottom) => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 8.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Top) => {
            push_px_box(out, bx, by, bz, 0.0, 8.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Double) => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::PartialColumn { height_sixteenths } => {
            push_px_box(
                out,
                bx,
                by,
                bz,
                0.0,
                0.0,
                0.0,
                16.0,
                f64::from(height_sixteenths),
                16.0,
            );
        }
        BlockCollisionShape::Snow { layers } => {
            // Verified against 26.3 SnowLayerBlock.getCollisionShape: SHAPES[layers - 1]
            // (layers=1 is passable; layers=2..=8 is (layers-1)*2/16).
            if layers > 1 {
                let h = f64::from((layers.min(8) - 1) * 2);
                push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, h, 16.0);
            }
        }
        BlockCollisionShape::Lantern { hanging } => {
            // Verified against 26.3 LanternBlock.SHAPE_STANDING / SHAPE_HANGING.
            let y_off = if hanging { 1.0 } else { 0.0 };
            push_px_box(out, bx, by, bz, 5.0, y_off, 5.0, 11.0, 7.0 + y_off, 11.0);
            push_px_box(
                out,
                bx,
                by,
                bz,
                6.0,
                7.0 + y_off,
                6.0,
                10.0,
                9.0 + y_off,
                10.0,
            );
        }
        BlockCollisionShape::Chain { axis } => {
            // Verified against 26.3 ChainBlock: centered 3x3x16 rod.
            match axis {
                BlockAxis::Y => push_px_box(out, bx, by, bz, 6.5, 0.0, 6.5, 9.5, 16.0, 9.5),
                BlockAxis::X => push_px_box(out, bx, by, bz, 0.0, 6.5, 6.5, 16.0, 9.5, 9.5),
                BlockAxis::Z => push_px_box(out, bx, by, bz, 6.5, 6.5, 0.0, 9.5, 9.5, 16.0),
            }
        }
        BlockCollisionShape::Fence {
            north,
            south,
            east,
            west,
        } => {
            // Verified against 26.3 FenceBlock: 4px post + 4px arms, 1.5 blocks (24px) tall.
            push_px_box(out, bx, by, bz, 6.0, 0.0, 6.0, 10.0, 24.0, 10.0);
            if north {
                push_px_box(out, bx, by, bz, 6.0, 0.0, 0.0, 10.0, 24.0, 6.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 6.0, 0.0, 10.0, 10.0, 24.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 6.0, 6.0, 24.0, 10.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 10.0, 0.0, 6.0, 16.0, 24.0, 10.0);
            }
        }
        BlockCollisionShape::FenceGate { facing, open } => {
            if !open {
                match facing {
                    CardinalDir::North | CardinalDir::South => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 6.0, 16.0, 24.0, 10.0);
                    }
                    CardinalDir::East | CardinalDir::West => {
                        push_px_box(out, bx, by, bz, 6.0, 0.0, 0.0, 10.0, 24.0, 16.0);
                    }
                }
            }
        }
        BlockCollisionShape::Wall {
            up,
            north,
            south,
            east,
            west,
        } => {
            // Official WallBlock.makeShapes(24,24): optional 8px
            // center post and each 6px arm extends 11px from its edge.
            // Do not shorten an arm to the center: UP=false is a real
            // state and no post fills the omitted half-width.
            if up {
                push_px_box(out, bx, by, bz, 4.0, 0.0, 4.0, 12.0, 24.0, 12.0);
            }
            if north {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 0.0, 11.0, 24.0, 11.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 5.0, 11.0, 24.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 5.0, 11.0, 24.0, 11.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 5.0, 16.0, 24.0, 11.0);
            }
        }
        BlockCollisionShape::Door {
            facing,
            open,
            hinge_right,
        } => {
            // Verified against 26.3 DoorBlock.getShape: 3/16 thin slab rotated by facing/open/hinge.
            let dir = if open {
                if hinge_right {
                    facing.counter_clockwise()
                } else {
                    facing.clockwise()
                }
            } else {
                facing
            };
            match dir {
                CardinalDir::North => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 13.0, 16.0, 16.0, 16.0);
                }
                CardinalDir::South => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 3.0);
                }
                CardinalDir::East => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 3.0, 16.0, 16.0);
                }
                CardinalDir::West => {
                    push_px_box(out, bx, by, bz, 13.0, 0.0, 0.0, 16.0, 16.0, 16.0);
                }
            }
        }
        BlockCollisionShape::Trapdoor { facing, top, open } => {
            if !open {
                if top {
                    push_px_box(out, bx, by, bz, 0.0, 13.0, 0.0, 16.0, 16.0, 16.0);
                } else {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 3.0, 16.0);
                }
            } else {
                match facing {
                    CardinalDir::North => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 13.0, 16.0, 16.0, 16.0);
                    }
                    CardinalDir::South => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 3.0);
                    }
                    CardinalDir::East => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 3.0, 16.0, 16.0);
                    }
                    CardinalDir::West => {
                        push_px_box(out, bx, by, bz, 13.0, 0.0, 0.0, 16.0, 16.0, 16.0);
                    }
                }
            }
        }
        BlockCollisionShape::ThinCross {
            north,
            south,
            east,
            west,
        } => {
            push_px_box(out, bx, by, bz, 7.0, 0.0, 7.0, 9.0, 16.0, 9.0);
            if north {
                push_px_box(out, bx, by, bz, 7.0, 0.0, 0.0, 9.0, 16.0, 7.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 7.0, 0.0, 9.0, 9.0, 16.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 7.0, 7.0, 16.0, 9.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 9.0, 0.0, 7.0, 16.0, 16.0, 9.0);
            }
        }
        BlockCollisionShape::Stairs { facing, top, shape } => {
            // Base half slab
            let (base_y0, base_y1, step_y0, step_y1) = if top {
                (8.0, 16.0, 0.0, 8.0)
            } else {
                (0.0, 8.0, 8.0, 16.0)
            };
            push_px_box(out, bx, by, bz, 0.0, base_y0, 0.0, 16.0, base_y1, 16.0);

            match shape {
                StairShape::Straight => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                }
                StairShape::InnerLeft => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                    push_stair_half(
                        out,
                        bx,
                        by,
                        bz,
                        facing.counter_clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
                StairShape::InnerRight => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                    push_stair_half(out, bx, by, bz, facing.clockwise(), step_y0, step_y1);
                }
                StairShape::OuterLeft => {
                    push_stair_octant(
                        out,
                        bx,
                        by,
                        bz,
                        facing,
                        facing.counter_clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
                StairShape::OuterRight => {
                    push_stair_octant(
                        out,
                        bx,
                        by,
                        bz,
                        facing,
                        facing.clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
            }
        }
    }
}

fn push_stair_half(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    dir: CardinalDir,
    y0: f64,
    y1: f64,
) {
    match dir {
        CardinalDir::North => push_px_box(out, bx, by, bz, 0.0, y0, 0.0, 16.0, y1, 8.0),
        CardinalDir::South => push_px_box(out, bx, by, bz, 0.0, y0, 8.0, 16.0, y1, 16.0),
        CardinalDir::West => push_px_box(out, bx, by, bz, 0.0, y0, 0.0, 8.0, y1, 16.0),
        CardinalDir::East => push_px_box(out, bx, by, bz, 8.0, y0, 0.0, 16.0, y1, 16.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_stair_octant(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    dir_a: CardinalDir,
    dir_b: CardinalDir,
    y0: f64,
    y1: f64,
) {
    let (mut x0, mut x1, mut z0, mut z1) = (0.0, 16.0, 0.0, 16.0);
    for dir in [dir_a, dir_b] {
        match dir {
            CardinalDir::North => z1 = 8.0,
            CardinalDir::South => z0 = 8.0,
            CardinalDir::West => x1 = 8.0,
            CardinalDir::East => x0 = 8.0,
        }
    }
    push_px_box(out, bx, by, bz, x0, y0, z0, x1, y1, z1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_props::resolve_block_state_id;

    #[test]
    fn s11n_collision_shapes_fence_slab_soul_sand_and_nonsolid_263() {
        let state=|name,props:&[(&str,&str)]|resolve_block_state_id(name,props).unwrap();
        let mut chunk=DecodedChunk::empty(0,0);
        let cases=[
            (0,state("minecraft:stone",&[])),
            (1,state("minecraft:stone_slab",&[("type","bottom")])),
            (2,state("minecraft:stone_slab",&[("type","top")])),
            (3,state("minecraft:stone_slab",&[("type","double")])),
            (4,state("minecraft:oak_fence",&[("north","true"),("south","false"),("east","false"),("west","false")])),
            (5,state("minecraft:cobblestone_wall",&[("up","false"),("north","low"),("south","none"),("east","none"),("west","none")])),
            (6,state("minecraft:cobblestone_wall",&[("up","false"),("north","none"),("south","none"),("east","none"),("west","none")])),
            (7,state("minecraft:soul_sand",&[])),
            (8,state("minecraft:honey_block",&[])),
            (9,state("minecraft:poppy",&[])),
            (10,state("minecraft:water",&[("level","0")])),
            (11,state("minecraft:torch",&[])),
            (12,state("minecraft:oak_sign",&[])),
            (13,state("minecraft:oak_fence_gate",&[("open","true")])),
            (14,state("minecraft:oak_leaves",&[])),
            (15,state("minecraft:scaffolding",&[])),
        ];
        for (x,id) in cases {chunk.set_block(x,65,0,id);}
        let mut grid=WorldCollisionGrid::new();
        grid.insert_chunk(0,0,ChunkCollisionData::from_decoded_chunk(&chunk));
        let boxes=|x|{let mut boxes=Vec::new();grid.block_aabbs(x,65,0,&mut boxes);boxes};
        let one=|x,min:DVec3,max:DVec3| {
            let b=boxes(x);
            assert_eq!(b.len(),1,"x={x}");
            let offset=DVec3::new(f64::from(x),65.0,0.0);
            assert_eq!(b[0].min-offset,min);
            assert_eq!(b[0].max-offset,max);
        };
        one(0,DVec3::ZERO,DVec3::ONE);
        one(1,DVec3::ZERO,DVec3::new(1.0,0.5,1.0));
        one(2,DVec3::new(0.0,0.5,0.0),DVec3::ONE);
        one(3,DVec3::ZERO,DVec3::ONE);
        assert_eq!(boxes(4).iter().map(|b|b.max.y).reduce(f64::max),Some(66.5));
        one(5,DVec3::new(5.0/16.0,0.0,0.0),DVec3::new(11.0/16.0,1.5,11.0/16.0));
        assert!(boxes(6).is_empty()&&!grid.is_solid(6,65,0));
        one(7,DVec3::ZERO,DVec3::new(1.0,14.0/16.0,1.0));
        one(8,DVec3::new(1.0/16.0,0.0,1.0/16.0),DVec3::new(15.0/16.0,15.0/16.0,15.0/16.0));
        for x in [9,10,11,12,13] {assert!(boxes(x).is_empty()&&!grid.is_solid(x,65,0));}
        // Leaves have ordinary collision; scaffolding is context-sensitive
        // in Java and the current context-free API cannot model standing.
        one(14,DVec3::ZERO,DVec3::ONE);
        assert!(boxes(15).is_empty());
        assert!(grid.raycast_los(DVec3::new(8.01,66.0,0.5),DVec3::new(8.01,64.9,0.5)).is_none());
        let hit=grid.raycast_los(DVec3::new(8.5,66.0,0.5),DVec3::new(8.5,64.9,0.5)).unwrap();
        assert_eq!(hit.pos.y,65.0+15.0/16.0);
        assert!(grid.raycast_los(DVec3::splat(f64::NAN),DVec3::ZERO).is_none());
        assert!(grid.raycast_los(DVec3::new(f64::from(i32::MAX)+0.25,70.0,0.0),
            DVec3::new(f64::from(i32::MAX)+0.75,70.0,0.0)).is_none());
    }
}
