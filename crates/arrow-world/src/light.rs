//! Offline SkyLight & BlockLight baker for Minecraft Java Edition 26.3.
//!
//! Ignores Paper `starlight.*` metadata and `isLightOn` completely, computing clean
//! vanilla 26.3 light sections (`section_y = -5..=20`, 26 sections of `[u8; 2048]`
//! 4-bit nibbles matching `net.minecraft.world.level.chunk.DataLayer`) via:
//! 1. **Phase 1 (Rayon-parallel per chunk)**:
//!    - Top-down direct skylight columns + intra-chunk skylight BFS
//!    - Blocklight emission seeding + intra-chunk blocklight BFS
//! 2. **Phase 2 (Cross-chunk border BFS)**:
//!    - Propagates boundary light smoothly across chunk edges for both SkyLight and BlockLight.

use std::collections::{BTreeMap, HashMap, VecDeque};

use rayon::prelude::*;

use crate::anvil::DecodedChunk;
use crate::block_props::block_meta;
use crate::types::{
    LIGHT_ARRAY_LEN, LIGHT_MIN_SECTION_Y, LIGHT_SECTION_COUNT, MAX_Y, MIN_Y, SECTION_COUNT,
    section_block_index,
};

const LIGHT_MIN_Y: i32 = LIGHT_MIN_SECTION_Y * 16; // -80
const LIGHT_MAX_Y: i32 = (LIGHT_MIN_SECTION_Y + LIGHT_SECTION_COUNT as i32) * 16 - 1; // 335

/// Baked SkyLight and BlockLight data for one chunk column (26 light sections `-5..=20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkLightData {
    /// Bitmask (`0..26`) of non-empty sky light sections included in wire updates.
    pub sky_y_mask: u64,
    /// Bitmask (`0..26`) of non-empty block light sections included in wire updates.
    pub block_y_mask: u64,
    /// Bitmask (`0..26`) of all-zero sky light sections.
    pub empty_sky_y_mask: u64,
    /// Bitmask (`0..26`) of all-zero block light sections.
    pub empty_block_y_mask: u64,
    /// Non-empty 2048-byte sky light sections indexed by `0..26` (`section_y + 5`).
    pub sky_sections: [Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
    /// Non-empty 2048-byte block light sections indexed by `0..26` (`section_y + 5`).
    pub block_sections: [Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
}

impl Default for ChunkLightData {
    fn default() -> Self {
        Self::all_dark()
    }
}

impl ChunkLightData {
    /// Creates an all-zero light data struct (every section marked empty).
    #[must_use]
    pub fn all_dark() -> Self {
        let all_26 = (1u64 << LIGHT_SECTION_COUNT) - 1;
        Self {
            sky_y_mask: 0,
            block_y_mask: 0,
            empty_sky_y_mask: all_26,
            empty_block_y_mask: all_26,
            sky_sections: std::array::from_fn(|_| None),
            block_sections: std::array::from_fn(|_| None),
        }
    }

    /// Reads baked sky light (`0..=15`) at chunk-local `x in 0..16`, world `y in -80..=335`, `z in 0..16`.
    #[inline]
    #[must_use]
    pub fn get_sky_light(&self, x: usize, world_y: i32, z: usize) -> u8 {
        get_section_nibble(&self.sky_sections, x, world_y, z)
    }

    /// Reads baked block light (`0..=15`) at chunk-local `x in 0..16`, world `y in -80..=335`, `z in 0..16`.
    #[inline]
    #[must_use]
    pub fn get_block_light(&self, x: usize, world_y: i32, z: usize) -> u8 {
        get_section_nibble(&self.block_sections, x, world_y, z)
    }

    /// Returns ordered sky light section byte arrays corresponding to set bits in `sky_y_mask`.
    #[must_use]
    pub fn sky_update_arrays(&self) -> Vec<[u8; LIGHT_ARRAY_LEN]> {
        let mut out = Vec::new();
        for idx in 0..LIGHT_SECTION_COUNT {
            if (self.sky_y_mask & (1u64 << idx)) != 0
                && let Some(arr) = &self.sky_sections[idx]
            {
                out.push(**arr);
            }
        }
        out
    }

    /// Returns ordered block light section byte arrays corresponding to set bits in `block_y_mask`.
    #[must_use]
    pub fn block_update_arrays(&self) -> Vec<[u8; LIGHT_ARRAY_LEN]> {
        let mut out = Vec::new();
        for idx in 0..LIGHT_SECTION_COUNT {
            if (self.block_y_mask & (1u64 << idx)) != 0
                && let Some(arr) = &self.block_sections[idx]
            {
                out.push(**arr);
            }
        }
        out
    }
}

#[inline]
fn get_section_nibble(
    sections: &[Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
    x: usize,
    world_y: i32,
    z: usize,
) -> u8 {
    if x >= 16 || z >= 16 {
        return 0;
    }
    let sec_idx = (world_y >> 4) - LIGHT_MIN_SECTION_Y;
    if sec_idx < 0 || (sec_idx as usize) >= LIGHT_SECTION_COUNT {
        return 0;
    }
    let Some(data) = &sections[sec_idx as usize] else {
        return 0;
    };
    let ly = (world_y & 0xF) as usize;
    read_nibble(data, section_block_index(x & 0xF, ly, z & 0xF))
}

/// Reads one 4-bit nibble from a 2048-byte `DataLayer` buffer (`index = (y<<8)|(z<<4)|x`).
#[inline]
#[must_use]
pub const fn read_nibble(data: &[u8; LIGHT_ARRAY_LEN], block_idx: usize) -> u8 {
    if block_idx >= LIGHT_ARRAY_LEN * 2 {
        return 0;
    }
    let byte = data[block_idx >> 1];
    if (block_idx & 1) == 0 {
        byte & 0x0F
    } else {
        (byte >> 4) & 0x0F
    }
}

/// Writes one 4-bit nibble into a 2048-byte `DataLayer` buffer (`index = (y<<8)|(z<<4)|x`).
#[inline]
pub fn write_nibble(data: &mut [u8; LIGHT_ARRAY_LEN], block_idx: usize, value: u8) {
    if block_idx >= LIGHT_ARRAY_LEN * 2 {
        return;
    }
    let byte = &mut data[block_idx >> 1];
    let v = value & 0x0F;
    if (block_idx & 1) == 0 {
        *byte = (*byte & 0xF0) | v;
    } else {
        *byte = (*byte & 0x0F) | (v << 4);
    }
}

// ============================================================================
// Internal Mutable Per-Chunk Working Light Storage
// ============================================================================

struct WorkingChunkLight {
    sky: [Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
    block: [Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
}

impl WorkingChunkLight {
    fn new() -> Self {
        Self {
            sky: std::array::from_fn(|_| None),
            block: std::array::from_fn(|_| None),
        }
    }

    #[inline]
    fn get_sky(&self, x: usize, y: i32, z: usize) -> u8 {
        get_section_nibble(&self.sky, x, y, z)
    }

    #[inline]
    fn set_sky(&mut self, x: usize, y: i32, z: usize, val: u8) {
        set_section_nibble(&mut self.sky, x, y, z, val);
    }

    #[inline]
    fn get_block(&self, x: usize, y: i32, z: usize) -> u8 {
        get_section_nibble(&self.block, x, y, z)
    }

    #[inline]
    fn set_block(&mut self, x: usize, y: i32, z: usize, val: u8) {
        set_section_nibble(&mut self.block, x, y, z, val);
    }

    fn finalize(self) -> ChunkLightData {
        let mut sky_y_mask = 0u64;
        let mut block_y_mask = 0u64;
        let mut empty_sky_y_mask = 0u64;
        let mut empty_block_y_mask = 0u64;

        let mut sky_sections = self.sky;
        let mut block_sections = self.block;

        for idx in 0..LIGHT_SECTION_COUNT {
            let bit = 1u64 << idx;
            match &sky_sections[idx] {
                Some(arr) if arr.iter().any(|&b| b != 0) => sky_y_mask |= bit,
                _ => {
                    sky_sections[idx] = None;
                    empty_sky_y_mask |= bit;
                }
            }
            match &block_sections[idx] {
                Some(arr) if arr.iter().any(|&b| b != 0) => block_y_mask |= bit,
                _ => {
                    block_sections[idx] = None;
                    empty_block_y_mask |= bit;
                }
            }
        }

        ChunkLightData {
            sky_y_mask,
            block_y_mask,
            empty_sky_y_mask,
            empty_block_y_mask,
            sky_sections,
            block_sections,
        }
    }
}

#[inline]
fn set_section_nibble(
    sections: &mut [Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
    x: usize,
    world_y: i32,
    z: usize,
    val: u8,
) {
    let sec_idx = (world_y >> 4) - LIGHT_MIN_SECTION_Y;
    if sec_idx < 0 || (sec_idx as usize) >= LIGHT_SECTION_COUNT {
        return;
    }
    let idx = sec_idx as usize;
    if val == 0 && sections[idx].is_none() {
        return;
    }
    let data = sections[idx].get_or_insert_with(|| Box::new([0u8; LIGHT_ARRAY_LEN]));
    let ly = (world_y & 0xF) as usize;
    write_nibble(data, section_block_index(x & 0xF, ly, z & 0xF), val);
}

/// Internal immutable terrain read for the common lighting algorithm. Both
/// the legacy decoded chunk and validated borrowed CoW sections use it.
pub(crate) trait LightingChunkRead: Sync {
    fn section_is_all_air(&self, section: usize) -> bool;
    fn section_block(&self, section: usize, index: usize) -> u32;
}

impl LightingChunkRead for DecodedChunk {
    fn section_is_all_air(&self, section: usize) -> bool {
        self.sections[section].is_all_air()
    }

    fn section_block(&self, section: usize, index: usize) -> u32 {
        self.sections[section].get_block_by_index(index)
    }
}

#[inline]
fn block_state_at(chunk: &impl LightingChunkRead, x: usize, y: i32, z: usize) -> u32 {
    if !(MIN_Y..=MAX_Y).contains(&y) {
        0
    } else {
        let section = ((y - MIN_Y) / 16) as usize;
        chunk.section_block(
            section,
            section_block_index(x & 15, (y & 15) as usize, z & 15),
        )
    }
}

/// LightEngine.isEmptyShape is !canOcclude || !useShapeForLightOcclusion.
/// Pinned 26.3 SlabBlock uses the exact half shape for non-double slabs;
/// StairBlock uses its exact half-voxel shape. Their face projections are
/// unions of four half-by-half quadrants. The scalar official bitfield has
/// no general face-shape table, so other families retain scalar behavior
/// rather than treating arbitrary collision boxes as light occlusion.
fn verified_half_shape_faces(id: u32) -> [u8; 6] {
    use crate::block_props::{
        BlockCollisionShape, SlabKind, official_26_3::official_block_props_26_3,
    };
    let Some(props) = official_block_props_26_3(id as usize) else {
        return [0; 6];
    };
    if !props.can_occlude() {
        return [0; 6];
    }
    let shape = block_meta(id).shape;
    if !matches!(
        shape,
        BlockCollisionShape::Slab(SlabKind::Bottom)
            | BlockCollisionShape::Slab(SlabKind::Top)
            | BlockCollisionShape::Stairs { .. }
    ) {
        return [0; 6];
    }
    let mut boxes = Vec::with_capacity(3);
    crate::collision::push_shape_aabbs(0, 0, 0, shape, &mut boxes);
    let mut masks = [0u8; 6];
    for (face, mask) in masks.iter_mut().enumerate() {
        for a in 0..2 {
            for b in 0..2 {
                let u = (a as f64 + 0.5) * 0.5;
                let v = (b as f64 + 0.5) * 0.5;
                let point = match face {
                    0 => glam::DVec3::new(1.0, u, v),
                    1 => glam::DVec3::new(0.0, u, v),
                    2 => glam::DVec3::new(u, 1.0, v),
                    3 => glam::DVec3::new(u, 0.0, v),
                    4 => glam::DVec3::new(u, v, 1.0),
                    5 => glam::DVec3::new(u, v, 0.0),
                    _ => unreachable!(),
                };
                if boxes
                    .iter()
                    .any(|shape| point.cmpge(shape.min).all() && point.cmple(shape.max).all())
                {
                    *mask |= 1 << (a * 2 + b);
                }
            }
        }
    }
    masks
}
fn half_shape_faces(id: u32) -> [u8; 6] {
    static TABLE: std::sync::OnceLock<Box<[[u8; 6]]>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        (0..crate::block_props::official_26_3::OFFICIAL_BLOCK_STATE_COUNT_26_3)
            .map(|id| verified_half_shape_faces(id as u32))
            .collect::<Vec<_>>()
            .into_boxed_slice()
    });
    table.get(id as usize).copied().unwrap_or([0; 6])
}
#[inline]
fn edge_occludes(from: u32, to: u32, face: usize) -> bool {
    // The two opposing projections share world-space tangential axes.
    // The exact Shapes.faceShapeOccludes predicate is full union coverage.
    (half_shape_faces(from)[face] | half_shape_faces(to)[face ^ 1]) == 0b1111
}

// ============================================================================
// Public Parallel + Cross-Chunk Light Baker
// ============================================================================

/// Bakes SkyLight and BlockLight for all chunks in `chunks` using Rayon-parallel
/// intra-chunk initialization followed by cross-chunk border BFS propagation.
#[must_use]
pub fn bake_world_lighting(
    chunks: &HashMap<(i32, i32), DecodedChunk>,
) -> HashMap<(i32, i32), ChunkLightData> {
    if chunks.is_empty() {
        return HashMap::new();
    }
    let working = bake_working_lighting(chunks);
    // Finalize masks and prune any all-zero arrays (in parallel).
    let entries: Vec<((i32, i32), WorkingChunkLight)> = working.into_iter().collect();
    entries
        .into_par_iter()
        .map(|(coord, w)| (coord, w.finalize()))
        .collect()
}

/// Validate/read views are prepared by the wire boundary. All loaded
/// neighbors participate in both propagation phases; only the target's
/// final mask and owned byte arrays are exported.
pub(crate) fn bake_target_lighting<C: LightingChunkRead>(
    chunks: &BTreeMap<(i32, i32), C>,
    target: (i32, i32),
) -> Option<ChunkLightData> {
    bake_working_lighting(chunks)
        .remove(&target)
        .map(WorkingChunkLight::finalize)
}

// Preserve the existing legacy world-only working map. The borrowed
// input stays in its ordered map; no secondary terrain map is built.
type LightingMap<T> = HashMap<(i32, i32), T>;

trait LightingChunkLookup<C> {
    fn entries<'a>(&'a self) -> impl Iterator<Item = (&'a (i32, i32), &'a C)>
    where
        C: 'a;
    fn chunk(&self, coord: &(i32, i32)) -> Option<&C>;
}

impl<C> LightingChunkLookup<C> for LightingMap<C> {
    fn entries<'a>(&'a self) -> impl Iterator<Item = (&'a (i32, i32), &'a C)>
    where
        C: 'a,
    {
        self.iter()
    }
    fn chunk(&self, coord: &(i32, i32)) -> Option<&C> {
        self.get(coord)
    }
}

impl<C> LightingChunkLookup<C> for BTreeMap<(i32, i32), C> {
    fn entries<'a>(&'a self) -> impl Iterator<Item = (&'a (i32, i32), &'a C)>
    where
        C: 'a,
    {
        self.iter()
    }
    fn chunk(&self, coord: &(i32, i32)) -> Option<&C> {
        self.get(coord)
    }
}

fn bake_working_lighting<C: LightingChunkRead>(
    chunks: &(impl LightingChunkLookup<C> + Sync),
) -> LightingMap<WorkingChunkLight> {
    let chunk_list = chunks.entries().collect::<Vec<_>>();

    // Phase 1: Parallel per-chunk skylight columns, blocklight emission seeds,
    // and intra-chunk BFS propagation.
    let phase1: Vec<((i32, i32), WorkingChunkLight)> = chunk_list
        .par_iter()
        .map(|&(&(cx, cz), chunk)| {
            let light = bake_chunk_local(chunk);
            ((cx, cz), light)
        })
        .collect();

    let mut working: HashMap<(i32, i32), WorkingChunkLight> = HashMap::with_capacity(phase1.len());
    for (coord, light) in phase1 {
        working.insert(coord, light);
    }

    // Phase 2: Cross-chunk border BFS for both BlockLight and SkyLight.
    propagate_cross_chunk_borders(chunks, &mut working, true);
    propagate_cross_chunk_borders(chunks, &mut working, false);

    working
}

/// Phase 1 worker: initializes direct sky beams, seeds block emitters, and resolves
/// all intra-chunk light propagation.
fn bake_chunk_local(chunk: &impl LightingChunkRead) -> WorkingChunkLight {
    let mut light = WorkingChunkLight::new();

    // Section 25 (section_y = 20, above world top y=320..335) is full sky light 15.
    light.sky[LIGHT_SECTION_COUNT - 1] = Some(Box::new([0xFFu8; LIGHT_ARRAY_LEN]));

    // Find highest non-air section so completely open upper sky sections can be filled fast.
    let mut top_non_air_sec: Option<usize> = None;
    for sec_idx in (0..SECTION_COUNT).rev() {
        if !chunk.section_is_all_air(sec_idx) {
            top_non_air_sec = Some(sec_idx);
            break;
        }
    }

    let mut sky_queue: VecDeque<(u8, i16, u8, u8)> = VecDeque::new();
    let mut block_queue: VecDeque<(u8, i16, u8, u8)> = VecDeque::new();

    match top_non_air_sec {
        None => {
            // Entire chunk is air: every sky light section -5..=20 is full sky light 15!
            for slot in &mut light.sky {
                *slot = Some(Box::new([0xFFu8; LIGHT_ARRAY_LEN]));
            }
        }
        Some(top_sec) => {
            // Fill all completely-empty sections strictly above `top_sec` with 0xFF (sky = 15).
            for sec_idx in (top_sec + 1)..SECTION_COUNT {
                // block section `sec_idx` maps to light section `sec_idx + 1`.
                light.sky[sec_idx + 1] = Some(Box::new([0xFFu8; LIGHT_ARRAY_LEN]));
            }

            let scan_top_y = (MIN_Y + ((top_sec + 1) as i32) * 16 - 1).min(MAX_Y);
            // Lowest Y per column still receiving direct sky light 15 (`MAX_Y + 1` if blocked at top).
            let mut lowest_direct_sky_y = [scan_top_y + 1; 256];

            // Top-down vertical sky beam pass (direct sky = 15 passes through opacity 0 unattenuated).
            for z in 0..16usize {
                for x in 0..16usize {
                    let mut sky = 15u8;
                    let mut above = block_state_at(chunk, x, scan_top_y + 1, z);
                    for y in (MIN_Y..=scan_top_y).rev() {
                        let state = block_state_at(chunk, x, y, z);
                        if edge_occludes(above, state, 3) {
                            sky = 0;
                            break;
                        }
                        above = state;
                        let opacity = block_meta(state).light_opacity;
                        if opacity == 0 && sky == 15 {
                            light.set_sky(x, y, z, 15);
                            lowest_direct_sky_y[z * 16 + x] = y;
                        } else {
                            let atten = opacity.max(1);
                            sky = sky.saturating_sub(atten);
                            if sky > 0 {
                                light.set_sky(x, y, z, sky);
                                if sky > 1 {
                                    sky_queue.push_back((x as u8, y as i16, z as u8, sky));
                                }
                            } else {
                                break;
                            }
                        }
                    }
                    // If direct skylight reached y = MIN_Y, fill section -5 below this column.
                    if sky > 0 && !edge_occludes(above, 0, 3) {
                        for by in (LIGHT_MIN_Y..MIN_Y).rev() {
                            if sky < 15 {
                                sky = sky.saturating_sub(1);
                            }
                            if sky == 0 {
                                break;
                            }
                            light.set_sky(x, by, z, sky);
                        }
                    }
                }
            }

            // Seed BFS ONLY along shadow borders where a sunlit cell neighbors a darker transparent cell.
            for z in 0..16usize {
                for x in 0..16usize {
                    let my_low = lowest_direct_sky_y[z * 16 + x];
                    let mut max_neighbor_low = my_low;
                    if x > 0 {
                        max_neighbor_low =
                            max_neighbor_low.max(lowest_direct_sky_y[z * 16 + (x - 1)]);
                    }
                    if x < 15 {
                        max_neighbor_low =
                            max_neighbor_low.max(lowest_direct_sky_y[z * 16 + (x + 1)]);
                    }
                    if z > 0 {
                        max_neighbor_low =
                            max_neighbor_low.max(lowest_direct_sky_y[(z - 1) * 16 + x]);
                    }
                    if z < 15 {
                        max_neighbor_low =
                            max_neighbor_low.max(lowest_direct_sky_y[(z + 1) * 16 + x]);
                    }
                    if max_neighbor_low <= my_low {
                        continue;
                    }
                    let y_end = (max_neighbor_low - 1).min(scan_top_y);
                    for y in my_low..=y_end {
                        let level = light.get_sky(x, y, z);
                        if level <= 1 {
                            continue;
                        }
                        let mut spills = false;
                        for &(dx, dz) in &[(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
                            let nx = x as i32 + dx;
                            let nz = z as i32 + dz;
                            if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
                                continue;
                            }
                            let nux = nx as usize;
                            let nuz = nz as usize;
                            let n_state = block_state_at(chunk, nux, y, nuz);
                            let n_op = block_meta(n_state).light_opacity;
                            if n_op < 15
                                && light.get_sky(nux, y, nuz) < level.saturating_sub(n_op.max(1))
                            {
                                spills = true;
                                break;
                            }
                        }
                        if spills {
                            sky_queue.push_back((x as u8, y as i16, z as u8, level));
                        }
                    }
                }
            }
        }
    }

    // Seed block light emitters across all non-air sections.
    for sec_idx in 0..SECTION_COUNT {
        if chunk.section_is_all_air(sec_idx) {
            continue;
        }
        let base_y = MIN_Y + (sec_idx as i32) * 16;
        for ly in 0..16usize {
            let wy = base_y + ly as i32;
            for lz in 0..16usize {
                for lx in 0..16usize {
                    let state_id = chunk.section_block(sec_idx, section_block_index(lx, ly, lz));
                    if state_id == 0 {
                        continue;
                    }
                    let emission = block_meta(state_id).light_emission;
                    if emission > 0 {
                        light.set_block(lx, wy, lz, emission);
                        if emission > 1 {
                            block_queue.push_back((lx as u8, wy as i16, lz as u8, emission));
                        }
                    }
                }
            }
        }
    }

    // Intra-chunk BFS for SkyLight.
    run_local_bfs(chunk, &mut light, &mut sky_queue, true);
    // Intra-chunk BFS for BlockLight.
    run_local_bfs(chunk, &mut light, &mut block_queue, false);

    light
}

const NEIGHBORS_6: [(i32, i32, i32); 6] = [
    (1, 0, 0),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
    (0, 0, 1),
    (0, 0, -1),
];

fn run_local_bfs(
    chunk: &impl LightingChunkRead,
    light: &mut WorkingChunkLight,
    queue: &mut VecDeque<(u8, i16, u8, u8)>,
    is_sky: bool,
) {
    while let Some((x, y, z, level)) = queue.pop_front() {
        let cur = if is_sky {
            light.get_sky(usize::from(x), i32::from(y), usize::from(z))
        } else {
            light.get_block(usize::from(x), i32::from(y), usize::from(z))
        };
        if level < cur || level <= 1 {
            continue;
        }

        let from = block_state_at(chunk, usize::from(x), i32::from(y), usize::from(z));
        for (face, &(dx, dy, dz)) in NEIGHBORS_6.iter().enumerate() {
            let nx = i32::from(x) + dx;
            let ny = i32::from(y) + dy;
            let nz = i32::from(z) + dz;
            if !(0..16).contains(&nx)
                || !(0..16).contains(&nz)
                || !(LIGHT_MIN_Y..=LIGHT_MAX_Y).contains(&ny)
            {
                continue;
            }
            let nux = nx as usize;
            let nuz = nz as usize;
            let to = block_state_at(chunk, nux, ny, nuz);
            let opacity = block_meta(to).light_opacity;
            if opacity >= 15 || edge_occludes(from, to, face) {
                continue;
            }
            let next_level = if is_sky && dy == -1 && level == 15 && opacity == 0 {
                15
            } else {
                level.saturating_sub(opacity.max(1))
            };
            if next_level == 0 {
                continue;
            }
            let existing = if is_sky {
                light.get_sky(nux, ny, nuz)
            } else {
                light.get_block(nux, ny, nuz)
            };
            if next_level > existing {
                if is_sky {
                    light.set_sky(nux, ny, nuz, next_level);
                } else {
                    light.set_block(nux, ny, nuz, next_level);
                }
                if next_level > 1 {
                    queue.push_back((nux as u8, ny as i16, nuz as u8, next_level));
                }
            }
        }
    }
}

/// Phase 2: collects all border cells whose light can improve an adjacent loaded chunk,
/// then runs a global BFS over only the cross-chunk spillover frontier.
fn propagate_cross_chunk_borders<C: LightingChunkRead>(
    chunks: &(impl LightingChunkLookup<C> + Sync),
    working: &mut HashMap<(i32, i32), WorkingChunkLight>,
    is_sky: bool,
) {
    // Phase 2a: Parallel read-only scan of all chunk borders with hoisted HashMap lookups
    // and O(1) open-sky (`0xFF`) skip — eliminates ~120M+ redundant SipHash lookups.
    let coords: Vec<(i32, i32)> = chunks.entries().map(|(&coord, _)| coord).collect();
    let seeds: Vec<(i64, i32, i64, u8)> = coords
        .par_iter()
        .flat_map_iter(|&(cx, cz)| {
            let mut local_seeds: Vec<(i64, i32, i64, u8)> = Vec::new();
            let (Some(src), Some(src_chunk)) = (working.get(&(cx, cz)), chunks.chunk(&(cx, cz)))
            else {
                return local_seeds;
            };
            let border_specs = [
                (cx.checked_sub(1), Some(cz), 0, true, 1),
                (cx.checked_add(1), Some(cz), 15, true, 0),
                (Some(cx), cz.checked_sub(1), 0, false, 5),
                (Some(cx), cz.checked_add(1), 15, false, 4),
            ];
            for (ncx, ncz, edge, is_x_edge, face) in border_specs {
                let (Some(ncx), Some(ncz)) = (ncx, ncz) else {
                    continue;
                };
                let (Some(neighbor_chunk), Some(dst)) =
                    (chunks.chunk(&(ncx, ncz)), working.get(&(ncx, ncz)))
                else {
                    continue;
                };
                let n_edge = if edge == 0 { 15 } else { 0 };
                for sec_idx in 0..LIGHT_SECTION_COUNT {
                    let src_arr = if is_sky {
                        src.sky[sec_idx].as_deref()
                    } else {
                        src.block[sec_idx].as_deref()
                    };
                    let Some(src_arr) = src_arr else {
                        continue;
                    };
                    // O(1) open-sky skip: if destination sky section is all-15 (`0xFF`), no neighbor
                    // can ever improve any cell in this section.
                    let dst_arr = if is_sky {
                        dst.sky[sec_idx].as_deref()
                    } else {
                        dst.block[sec_idx].as_deref()
                    };
                    if is_sky && dst_arr.is_some_and(|a| a.iter().all(|&b| b == 0xFF)) {
                        continue;
                    }
                    let sec_base_y = (LIGHT_MIN_SECTION_Y + sec_idx as i32) * 16;
                    for ly in 0..16usize {
                        let wy = sec_base_y + ly as i32;
                        for along in 0..16usize {
                            let (sx, sz, nx, nz) = if is_x_edge {
                                (edge, along, n_edge, along)
                            } else {
                                (along, edge, along, n_edge)
                            };
                            let sidx = (ly << 8) | (sz << 4) | sx;
                            let sbyte = src_arr[sidx >> 1];
                            let src_level = if (sidx & 1) == 0 {
                                sbyte & 0x0F
                            } else {
                                (sbyte >> 4) & 0x0F
                            };
                            if src_level <= 1 {
                                continue;
                            }
                            let from = block_state_at(src_chunk, sx, wy, sz);
                            let to = block_state_at(neighbor_chunk, nx, wy, nz);
                            let n_opacity = block_meta(to).light_opacity;
                            if n_opacity >= 15 || edge_occludes(from, to, face) {
                                continue;
                            }
                            let candidate = src_level.saturating_sub(n_opacity.max(1));
                            if candidate == 0 {
                                continue;
                            }
                            let existing = match dst_arr {
                                Some(a) => {
                                    let didx = (ly << 8) | (nz << 4) | nx;
                                    let dbyte = a[didx >> 1];
                                    if (didx & 1) == 0 {
                                        dbyte & 0x0F
                                    } else {
                                        (dbyte >> 4) & 0x0F
                                    }
                                }
                                None => 0,
                            };
                            if candidate > existing {
                                let nwx = i64::from(ncx) * 16 + nx as i64;
                                let nwz = i64::from(ncz) * 16 + nz as i64;
                                local_seeds.push((nwx, wy, nwz, candidate));
                            }
                        }
                    }
                }
            }
            local_seeds
        })
        .collect();

    let mut queue: VecDeque<(i64, i32, i64, u8)> = VecDeque::with_capacity(seeds.len());
    for (nwx, wy, nwz, candidate) in seeds {
        let (Ok(ncx), Ok(ncz)) = (i32::try_from(nwx >> 4), i32::try_from(nwz >> 4)) else {
            continue;
        };
        let nx = (nwx & 0xF) as usize;
        let nz = (nwz & 0xF) as usize;
        if let Some(dst) = working.get_mut(&(ncx, ncz)) {
            let existing = if is_sky {
                dst.get_sky(nx, wy, nz)
            } else {
                dst.get_block(nx, wy, nz)
            };
            if candidate > existing {
                if is_sky {
                    dst.set_sky(nx, wy, nz, candidate);
                } else {
                    dst.set_block(nx, wy, nz, candidate);
                }
                if candidate > 1 {
                    queue.push_back((nwx, wy, nwz, candidate));
                }
            }
        }
    }

    // Global BFS across loaded chunks until frontier drains.
    while let Some((wx, wy, wz, level)) = queue.pop_front() {
        let (Ok(cx), Ok(cz)) = (i32::try_from(wx >> 4), i32::try_from(wz >> 4)) else {
            continue;
        };
        let lx = (wx & 0xF) as usize;
        let lz = (wz & 0xF) as usize;
        let cur = {
            let Some(w) = working.get(&(cx, cz)) else {
                continue;
            };
            if is_sky {
                w.get_sky(lx, wy, lz)
            } else {
                w.get_block(lx, wy, lz)
            }
        };
        if level < cur || level <= 1 {
            continue;
        }

        let Some(src_chunk) = chunks.chunk(&(cx, cz)) else {
            continue;
        };
        let from = block_state_at(src_chunk, lx, wy, lz);
        for (face, &(dx, dy, dz)) in NEIGHBORS_6.iter().enumerate() {
            let nwx = wx + i64::from(dx);
            let nwy = wy + dy;
            let nwz = wz + i64::from(dz);
            if !(LIGHT_MIN_Y..=LIGHT_MAX_Y).contains(&nwy) {
                continue;
            }
            let (Ok(ncx), Ok(ncz)) = (i32::try_from(nwx >> 4), i32::try_from(nwz >> 4)) else {
                continue;
            };
            let Some(n_chunk) = chunks.chunk(&(ncx, ncz)) else {
                continue;
            };
            let nlx = (nwx & 0xF) as usize;
            let nlz = (nwz & 0xF) as usize;
            let to = block_state_at(n_chunk, nlx, nwy, nlz);
            let n_opacity = block_meta(to).light_opacity;
            if n_opacity >= 15 || edge_occludes(from, to, face) {
                continue;
            }
            let next_level = if is_sky && dy == -1 && level == 15 && n_opacity == 0 {
                15
            } else {
                level.saturating_sub(n_opacity.max(1))
            };
            if next_level == 0 {
                continue;
            }
            let dst = working
                .get_mut(&(ncx, ncz))
                .expect("loaded chunk has light");
            let existing = if is_sky {
                dst.get_sky(nlx, nwy, nlz)
            } else {
                dst.get_block(nlx, nwy, nlz)
            };
            if next_level > existing {
                if is_sky {
                    dst.set_sky(nlx, nwy, nlz, next_level);
                } else {
                    dst.set_block(nlx, nwy, nlz, next_level);
                }
                if next_level > 1 {
                    queue.push_back((nwx, nwy, nwz, next_level));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_props::{official_26_3::official_block_props_26_3, resolve_block_state_id};

    #[test]
    fn s11n_light_sky_and_block_propagation_occlusion_and_removal_263() {
        let state = |name, props: &[(&str, &str)]| resolve_block_state_id(name, props).unwrap();
        let stone = state("minecraft:stone", &[]);
        let glass = state("minecraft:glass", &[]);
        let torch = state("minecraft:torch", &[]);
        let bottom = state(
            "minecraft:stone_slab",
            &[("type", "bottom"), ("waterlogged", "false")],
        );
        let top = state(
            "minecraft:stone_slab",
            &[("type", "top"), ("waterlogged", "false")],
        );
        let stair = state(
            "minecraft:stone_stairs",
            &[
                ("half", "bottom"),
                ("facing", "north"),
                ("shape", "straight"),
                ("waterlogged", "false"),
            ],
        );
        assert_eq!(
            official_block_props_26_3(torch as usize)
                .unwrap()
                .light_emission(),
            14
        );
        assert_eq!(half_shape_faces(bottom), [3, 3, 0, 15, 5, 5]);
        assert_eq!(half_shape_faces(top), [12, 12, 15, 0, 10, 10]);
        assert!(edge_occludes(bottom, top, 0));
        assert!(edge_occludes(stair, 0, 3));
        assert!(!edge_occludes(glass, 0, 3));

        let mut roof = DecodedChunk::empty(0, 0);
        for x in 0..16 {
            for z in 0..16 {
                roof.set_block(x, 70, z, bottom);
            }
        }
        let mut roof_chunks = HashMap::from([((0, 0), roof)]);
        let first = bake_world_lighting(&roof_chunks);
        assert_eq!(first[&(0, 0)].get_sky_light(8, 70, 8), 15);
        assert_eq!(first[&(0, 0)].get_sky_light(8, 69, 8), 0);
        roof_chunks
            .get_mut(&(0, 0))
            .unwrap()
            .set_block(8, 70, 8, glass);
        let open = bake_world_lighting(&roof_chunks);
        assert_eq!(open[&(0, 0)].get_sky_light(8, 69, 8), 15);
        assert_eq!(open[&(0, 0)].get_sky_light(9, 69, 8), 14);
        roof_chunks
            .get_mut(&(0, 0))
            .unwrap()
            .set_block(8, 70, 8, top);
        let shut = bake_world_lighting(&roof_chunks);
        assert_eq!(shut[&(0, 0)].get_sky_light(8, 69, 8), 0);

        let mut left = DecodedChunk::empty(-1, 0);
        let mut right = DecodedChunk::empty(0, 0);
        for y in 64..=66 {
            for x in 0..16 {
                for z in 0..16 {
                    left.set_block(x, y, z, stone);
                    right.set_block(x, y, z, stone);
                }
            }
        }
        left.set_block(14, 65, 8, torch);
        left.set_block(15, 65, 8, bottom);
        right.set_block(0, 65, 8, top);
        right.set_block(1, 65, 8, 0);
        let mut chunks = HashMap::from([((-1, 0), left), ((0, 0), right)]);
        let closed = bake_world_lighting(&chunks);
        assert_eq!(closed[&(-1, 0)].get_block_light(15, 65, 8), 13);
        assert_eq!(closed[&(0, 0)].get_block_light(0, 65, 8), 0);
        assert_eq!(closed[&(0, 0)].get_block_light(1, 65, 8), 0);
        chunks.get_mut(&(0, 0)).unwrap().set_block(0, 65, 8, 0);
        let open = bake_world_lighting(&chunks);
        assert_eq!(open[&(0, 0)].get_block_light(0, 65, 8), 12);
        assert_eq!(open[&(0, 0)].get_block_light(1, 65, 8), 11);
        chunks.get_mut(&(-1, 0)).unwrap().set_block(14, 65, 8, 0);
        let removed = bake_world_lighting(&chunks);
        assert_eq!(removed[&(-1, 0)].block_y_mask, 0);
        assert_eq!(removed[&(0, 0)].block_y_mask, 0);
        let mut bytes = [0u8; LIGHT_ARRAY_LEN];
        write_nibble(&mut bytes, 0, 15);
        write_nibble(&mut bytes, 1, 7);
        write_nibble(&mut bytes, LIGHT_ARRAY_LEN * 2, 15);
        assert_eq!(
            (
                read_nibble(&bytes, 0),
                read_nibble(&bytes, 1),
                read_nibble(&bytes, LIGHT_ARRAY_LEN * 2)
            ),
            (15, 7, 0)
        );
        let extremes = HashMap::from([
            ((i32::MIN, 0), DecodedChunk::empty(i32::MIN, 0)),
            ((i32::MAX, 0), DecodedChunk::empty(i32::MAX, 0)),
        ]);
        let extreme_lights = bake_world_lighting(&extremes);
        assert_eq!(extreme_lights.len(), 2);
        assert_eq!(extreme_lights[&(i32::MAX, 0)].get_sky_light(0, 65, 0), 15);
    }
}
