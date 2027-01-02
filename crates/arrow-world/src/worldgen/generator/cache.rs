//! Hot-path chunk scratch buffers, biome cache, and reusable thread-local workspace.

use std::cell::RefCell;

use super::*;

/// Column-major flat scratch buffer for chunk generation (`col = (x << 4) | z`,
/// `y_idx = (y + 64) as usize`), plus an incrementally maintained top non-air Y
/// heightmap so `column_top` is O(1) instead of scanning 384 blocks per lookup.
pub(super) struct ChunkScratch {
    pub(super) blocks: Vec<u32>,
    pub(super) top_y: [i32; 256],
}

impl ChunkScratch {
    pub(super) fn new() -> Self {
        Self {
            blocks: vec![0u32; 256 * 384],
            top_y: [-65i32; 256],
        }
    }
    #[inline]
    pub(super) fn reset(&mut self) {
        self.top_y.fill(-65i32);
    }
    #[inline(always)]
    pub(super) fn get(&self, x: usize, y: i32, z: usize) -> u32 {
        if !(-64..320).contains(&y) {
            return 0;
        }
        self.blocks[((x << 4) | z) * 384 + (y + 64) as usize]
    }
    #[inline(always)]
    pub(super) fn set(&mut self, x: usize, y: i32, z: usize, state: u32, is_air: bool) {
        if !(-64..320).contains(&y) {
            return;
        }
        let col = (x << 4) | z;
        let col_base = col * 384;
        self.blocks[col_base + (y + 64) as usize] = state;
        if !is_air {
            if y > self.top_y[col] {
                self.top_y[col] = y;
            }
        } else if y == self.top_y[col] {
            let mut ny = y - 1;
            while ny >= -64 {
                let b = self.blocks[col_base + (ny + 64) as usize];
                if b != 0 && !crate::block_props::block_meta(b).is_air() {
                    break;
                }
                ny -= 1;
            }
            self.top_y[col] = ny;
        }
    }
    #[inline(always)]
    pub(super) fn column_top(&self, x: usize, z: usize) -> i32 {
        self.top_y[(x << 4) | z]
    }
    pub(super) fn write_to_chunk(&self, chunk: &mut crate::anvil::DecodedChunk) {
        for (sec_idx, sec) in chunk.sections.iter_mut().enumerate() {
            let y0 = sec_idx * 16;
            let first = self.blocks[y0];
            let mut uniform = true;
            'check: for col in 0..256usize {
                let base = col * 384 + y0;
                for ly in 0..16usize {
                    if self.blocks[base + ly] != first {
                        uniform = false;
                        break 'check;
                    }
                }
            }
            if uniform {
                sec.blocks = crate::anvil::DecodedBlockSection::Uniform(first);
            } else {
                let mut arr = Box::new([0u32; crate::types::SECTION_VOLUME]);
                for x in 0..16usize {
                    for z in 0..16usize {
                        let base = ((x << 4) | z) * 384 + y0;
                        for ly in 0..16usize {
                            arr[crate::types::section_block_index(x, ly, z)] =
                                self.blocks[base + ly];
                        }
                    }
                }
                sec.blocks = crate::anvil::DecodedBlockSection::Dense(arr);
            }
        }
    }
}
const BIOME_CACHE_UNSET: u16 = u16::MAX;

/// Flat chunk-local 6x6x96 quart biome cache covering `[qbx-1..=qbx+4] x [-16..=79] x [qbz-1..=qbz+4]`.
/// Eliminates Grid3Cache hashing and enables zero-Voronoi fast paths when all 8 surrounding quarts agree.
pub(super) struct ChunkBiomeCache {
    qbx: i32,
    qbz: i32,
    leaf_quarts: Vec<u16>,
    mat_quarts: Vec<u16>,
    pub(super) interior_mask: u128,
    pub(super) interior_has_extra: bool,
    pub(super) halo_mask: u128,
    pub(super) halo_has_extra: bool,
}
impl ChunkBiomeCache {
    pub(super) fn new() -> Self {
        Self {
            qbx: 0,
            qbz: 0,
            leaf_quarts: vec![BIOME_CACHE_UNSET; 6 * 6 * 96],
            mat_quarts: vec![BIOME_CACHE_UNSET; 6 * 6 * 96],
            interior_mask: 0,
            interior_has_extra: false,
            halo_mask: 0,
            halo_has_extra: false,
        }
    }
    #[inline]
    pub(super) fn reset(&mut self, qbx: i32, qbz: i32) {
        self.qbx = qbx;
        self.qbz = qbz;
        self.leaf_quarts.fill(BIOME_CACHE_UNSET);
        self.mat_quarts.fill(BIOME_CACHE_UNSET);
        self.interior_mask = 0;
        self.interior_has_extra = false;
        self.halo_mask = 0;
        self.halo_has_extra = false;
    }
    #[inline(always)]
    pub(super) fn slot(&self, qx: i32, qy: i32, qz: i32) -> Option<usize> {
        let lx = qx - (self.qbx - 1);
        let lz = qz - (self.qbz - 1);
        let ly = qy + 16;
        if (0..6).contains(&lx) && (0..6).contains(&lz) && (0..96).contains(&ly) {
            Some(((lx as usize * 6 + lz as usize) * 96) + ly as usize)
        } else {
            None
        }
    }
    #[inline(always)]
    pub(super) fn set_interior(
        &mut self,
        lx: usize,
        ly: usize,
        lz: usize,
        leaf: usize,
        mat: usize,
    ) {
        let idx = (((lx + 1) * 6 + (lz + 1)) * 96) + ly;
        self.leaf_quarts[idx] = leaf as u16;
        self.mat_quarts[idx] = mat as u16;
        if mat < 128 {
            self.interior_mask |= 1u128 << mat;
            self.halo_mask |= 1u128 << mat;
        } else {
            self.interior_has_extra = true;
            self.halo_has_extra = true;
        }
    }
    #[inline(always)]
    pub(super) fn set_halo(&mut self, hx: usize, ly: usize, hz: usize, leaf: usize, mat: usize) {
        let idx = ((hx * 6 + hz) * 96) + ly;
        self.leaf_quarts[idx] = leaf as u16;
        self.mat_quarts[idx] = mat as u16;
        if mat < 128 {
            self.halo_mask |= 1u128 << mat;
        } else {
            self.halo_has_extra = true;
        }
    }
    /// Forget every halo column, leaving the lazy per-block lookup to fill them.
    pub(super) fn clear_halo(&mut self) {
        for hx in 0..6usize {
            for hz in 0..6usize {
                if (1..5).contains(&hx) && (1..5).contains(&hz) {
                    continue;
                }
                let start = (hx * 6 + hz) * 96;
                self.leaf_quarts[start..start + 96].fill(BIOME_CACHE_UNSET);
                self.mat_quarts[start..start + 96].fill(BIOME_CACHE_UNSET);
            }
        }
        self.halo_mask = self.interior_mask;
        self.halo_has_extra = self.interior_has_extra;
    }
    /// If all 8 Voronoi corners of `p` are already cached and map to the same material biome,
    /// returns that material biome index without running `biome_zoom_corner`.
    #[inline(always)]
    pub(super) fn uniform_mat(&self, p: [i32; 3]) -> Option<usize> {
        let bx = (p[0].wrapping_sub(2)) >> 2;
        let by = (p[1].wrapping_sub(2)) >> 2;
        let bz = (p[2].wrapping_sub(2)) >> 2;
        let lx = bx - (self.qbx - 1);
        let lz = bz - (self.qbz - 1);
        if !(0..5).contains(&lx) || !(0..5).contains(&lz) {
            return None;
        }
        let y0 = (by.clamp(-16, 79) + 16) as usize;
        let y1 = ((by + 1).clamp(-16, 79) + 16) as usize;
        let lx = lx as usize;
        let lz = lz as usize;
        let b00 = (lx * 6 + lz) * 96;
        let b01 = (lx * 6 + (lz + 1)) * 96;
        let b10 = ((lx + 1) * 6 + lz) * 96;
        let b11 = ((lx + 1) * 6 + (lz + 1)) * 96;
        let m0 = self.mat_quarts[b00 + y0];
        if m0 == BIOME_CACHE_UNSET {
            return None;
        }
        if self.mat_quarts[b00 + y1] == m0
            && self.mat_quarts[b01 + y0] == m0
            && self.mat_quarts[b01 + y1] == m0
            && self.mat_quarts[b10 + y0] == m0
            && self.mat_quarts[b10 + y1] == m0
            && self.mat_quarts[b11 + y0] == m0
            && self.mat_quarts[b11 + y1] == m0
        {
            Some(m0 as usize)
        } else {
            None
        }
    }
}

/// Reusable per-worker scratch workspace for zero-allocation chunk generation.
/// Create one per worker thread
/// to avoid per-chunk heap allocations across multi-core batches.
pub struct ChunkGenWorkspace {
    pub(super) density: Option<DensityScratch>,
    pub(super) biome_cache: ChunkBiomeCache,
    pub(super) aquifer: Option<NoiseBasedAquifer>,
    pub(super) scratch: ChunkScratch,
    pub(super) mat_scratch: MaterialEvalScratch,
    pub(super) corner_grid: Box<[f32; 5 * 5 * 49]>,
    pub(super) noodle_grid: Box<[f32; 5 * 5 * 49]>,
    pub(super) initial_fluids: Vec<[i32; 3]>,
}

impl ChunkGenWorkspace {
    pub(super) fn new(node_count: usize, aquifer_cfg: &AquiferConfig) -> Self {
        Self {
            density: Some(DensityScratch::new(node_count)),
            biome_cache: ChunkBiomeCache::new(),
            aquifer: Some(NoiseBasedAquifer::new_empty(aquifer_cfg)),
            scratch: ChunkScratch::new(),
            mat_scratch: MaterialEvalScratch::new(),
            corner_grid: Box::new([0.0f32; 5 * 5 * 49]),
            noodle_grid: Box::new([0.0f32; 5 * 5 * 49]),
            initial_fluids: Vec::with_capacity(256),
        }
    }
}

thread_local! {
    pub(super) static TLS_CHUNK_WORKSPACE: RefCell<Option<ChunkGenWorkspace>> = const { RefCell::new(None) };
}

impl<'a> OverworldGenerator<'a> {
    #[inline(always)]
    pub(super) fn is_air_fast(&self, state: u32) -> bool {
        if state == 0 {
            true
        } else if state == self.stone || state == self.water || state == self.lava {
            false
        } else {
            crate::block_props::block_meta(state).is_air()
        }
    }
    #[inline(always)]
    pub(super) fn has_fluid_fast(&self, state: u32) -> bool {
        if state == 0 || state == self.stone {
            false
        } else if state == self.water || state == self.lava {
            true
        } else {
            crate::block_props::block_meta(state).has_fluid()
        }
    }
    #[inline(always)]
    pub(super) fn block_biome_leaf_idx(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
        p: [i32; 3],
    ) -> AssetResult<usize> {
        let q = biome_zoom_corner(self.zoom_seed, p);
        let clamped = [q[0], q[1].clamp(-16, 79), q[2]];
        if let Some(slot) = cache.slot(clamped[0], clamped[1], clamped[2]) {
            let cached = cache.leaf_quarts[slot];
            if cached != BIOME_CACHE_UNSET {
                return Ok(cached as usize);
            }
            let idx = self.quart_biome_idx(d, climate, clamped)?;
            cache.leaf_quarts[slot] = idx as u16;
            cache.mat_quarts[slot] = self.climate_to_material_biome[idx] as u16;
            return Ok(idx);
        }
        self.quart_biome_idx(d, climate, clamped)
    }
    #[inline(always)]
    pub(super) fn block_biome_material_idx(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
        p: [i32; 3],
    ) -> AssetResult<usize> {
        if let Some(m) = cache.uniform_mat(p) {
            return Ok(m);
        }
        let leaf = self.block_biome_leaf_idx(d, climate, cache, p)?;
        Ok(self.climate_to_material_biome[leaf])
    }
    #[inline(always)]
    pub(super) fn block_biome(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
        p: [i32; 3],
    ) -> AssetResult<&str> {
        let leaf = self.block_biome_leaf_idx(d, climate, cache, p)?;
        Ok(self.climate.biome_name(leaf))
    }
}
