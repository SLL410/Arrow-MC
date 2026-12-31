use super::*;
use serde_json::Value;
use std::collections::BTreeSet;

/// A completed local chunk and exact fluid-boundary marks produced by the
/// noise/aquifer pass. The current DecodedChunk type has no postprocess list,
/// so callers needing native fluid updates should retain this result.
#[derive(Debug)]
pub struct GeneratedOverworldChunk {
    pub chunk: crate::anvil::DecodedChunk,
    pub fluid_updates: BTreeSet<[i32; 3]>,
}
pub type WorldgenError = AssetError;
/// Fresh Overworld P0 generation from pinned official 26.3 data. Structures,
/// legacy blending, carvers, features, mobs and runtime publication are
/// intentionally separate passes; this is not a full generated-save parity claim.
#[derive(Debug)]
pub struct OverworldGenerator<'a> {
    assets: &'a WorldgenAssets,
    seed: i64,
    zoom_seed: i64,
    graph: CompiledDensityGraph,
    climate: BiomeClimateTree,
    materials: MaterialProgram,
    climate_to_material_biome: Vec<usize>,
    stone: u32,
    water: u32,
    lava: u32,
}

/// Column-major flat scratch buffer for chunk generation (`col = (x << 4) | z`,
/// `y_idx = (y + 64) as usize`), plus an incrementally maintained top non-air Y
/// heightmap so `column_top` is O(1) instead of scanning 384 blocks per lookup.
struct ChunkScratch {
    blocks: Vec<u32>,
    top_y: [i32; 256],
}

impl ChunkScratch {
    fn new() -> Self {
        Self {
            blocks: vec![0u32; 256 * 384],
            top_y: [-65i32; 256],
        }
    }
    #[inline(always)]
    fn get(&self, x: usize, y: i32, z: usize) -> u32 {
        if !(-64..320).contains(&y) {
            return 0;
        }
        self.blocks[((x << 4) | z) * 384 + (y + 64) as usize]
    }
    #[inline(always)]
    fn set(&mut self, x: usize, y: i32, z: usize, state: u32, is_air: bool) {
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
    fn column_top(&self, x: usize, z: usize) -> i32 {
        self.top_y[(x << 4) | z]
    }
    fn write_to_chunk(&self, chunk: &mut crate::anvil::DecodedChunk) {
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
pub(super) struct CarvingCursors<'a, 'density, 'climate> {
    density: &'a mut DensityCursor<'density>,
    climate: &'a mut BiomeClimateCursor<'climate>,
}
pub(super) struct FrozenOceanColumn {
    x: usize,
    z: usize,
    gx: i32,
    gz: i32,
}
impl<'a> OverworldGenerator<'a> {
    pub fn new(assets: &'a WorldgenAssets, seed: i64) -> Result<Self, WorldgenError> {
        let s = assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| invalid("missing overworld settings"))?;
        checked(
            s.min_y == -64 && s.height == 384 && s.sea_level == 63,
            "overworld shape incompatible with DecodedChunk",
        )?;
        let b = |name: &str| material_block(assets, &Value::String(format!("minecraft:{name}")));
        let stone = b("stone")?;
        let water = b("water")?;
        let lava = b("lava")?;
        let air = b("air")?;
        checked(
            stone == s.default_block && water == s.default_fluid,
            "official overworld block defaults mismatch",
        )?;
        checked(air == 0, "DecodedChunk air index differs from registry")?;
        let climate = BiomeClimateTree::from_assets(assets)?;
        let materials = MaterialProgram::from_assets(assets, seed)?;
        let climate_to_material_biome = (0..climate.entry_count())
            .map(|i| {
                materials
                    .biome_idx(climate.biome_name(i))
                    .ok_or_else(|| invalid("climate leaf references unknown material biome"))
            })
            .collect::<AssetResult<Vec<_>>>()?;
        Ok(Self {
            assets,
            seed,
            zoom_seed: biome_zoom_seed(seed),
            graph: CompiledDensityGraph::compile_overworld(assets, seed)?,
            climate,
            materials,
            climate_to_material_biome,
            stone,
            water,
            lava,
        })
    }
    pub fn compiled_density_graph(&self) -> &CompiledDensityGraph {
        &self.graph
    }
    pub(crate) fn assets(&self) -> &WorldgenAssets {
        self.assets
    }
    pub(crate) fn seed(&self) -> i64 {
        self.seed
    }
    #[inline(always)]
    fn is_air_fast(&self, state: u32) -> bool {
        if state == 0 {
            true
        } else if state == self.stone || state == self.water || state == self.lava {
            false
        } else {
            crate::block_props::block_meta(state).is_air()
        }
    }
    #[inline(always)]
    fn has_fluid_fast(&self, state: u32) -> bool {
        if state == 0 || state == self.stone {
            false
        } else if state == self.water || state == self.lava {
            true
        } else {
            crate::block_props::block_meta(state).has_fluid()
        }
    }
    #[inline(always)]
    fn quart_biome_idx(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        quart: [i32; 3],
    ) -> AssetResult<usize> {
        let [x, y, z] = quart.map(|v| v.wrapping_mul(4));
        let values = d.climate_sample(x, y, z);
        climate.find_index(values)
    }
    #[inline(always)]
    fn quart_biome_str(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        quart: [i32; 3],
    ) -> AssetResult<&str> {
        let idx = self.quart_biome_idx(d, climate, quart)?;
        Ok(self.climate.biome_name(idx))
    }
    /// Fail closed on invalid coordinates/invalid density rather than return an
    /// unrelated default biome. All ordinary vanilla positions have a name.
    pub fn sample_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
    ) -> Result<&str, WorldgenError> {
        let q = [quart_x, quart_y, quart_z];
        checked(
            q.iter().all(|v| v.checked_mul(4).is_some()),
            "quart block-coordinate overflow",
        )?;
        let mut d = self.graph.cursor();
        let mut climate = self.climate.cursor();
        let [x, y, z] = q.map(|v| v * 4);
        let values = d.climate_sample(x, y, z);
        climate.find(values)
    }
    /// The official non-closest BiomeSource.findBiomeHorizontal scans one
    /// quart square, Z outer/X inner. Preserve that order for reservoir RNG.
    pub(crate) fn preferred_biome_quart_square(
        &self,
        origin: [i32; 3],
        radius: i32,
        preferred: &BTreeSet<String>,
    ) -> AssetResult<Vec<[i32; 3]>> {
        checked(radius >= 0, "negative biome search radius")?;
        let [qx, qy, qz] = origin.map(|v| v.div_euclid(4));
        let radius = radius.div_euclid(4);
        let mut d = self.graph.cursor();
        let mut climate = self.climate.cursor();
        let mut result = Vec::new();
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let x = qx
                    .checked_add(dx)
                    .ok_or_else(|| invalid("biome search X overflow"))?;
                let z = qz
                    .checked_add(dz)
                    .ok_or_else(|| invalid("biome search Z overflow"))?;
                let name = self.quart_biome_str(&mut d, &mut climate, [x, qy, z])?;
                if preferred.contains(name) {
                    result.push([
                        x.checked_mul(4)
                            .ok_or_else(|| invalid("biome search X overflow"))?,
                        origin[1],
                        z.checked_mul(4)
                            .ok_or_else(|| invalid("biome search Z overflow"))?,
                    ]);
                }
            }
        }
        Ok(result)
    }
    /// The official getFirstFreeHeight(WORLD_SURFACE_WG) reads the
    /// actual unblended/no-start single-column noise + aquifer states,
    /// not the low-resolution preliminary-surface router.
    pub fn base_world_surface_y(&self, x: i32, z: i32) -> AssetResult<i32> {
        let mut d = self.graph.cursor();
        let mut aquifer = NoiseBasedAquifer::for_column(self.assets, self.seed, x, z, &mut d)?;
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev() {
            let value = d.final_density(x, y, z);
            let sample = aquifer.compute(&mut d, x, y, z, value)?;
            let block = sample.block_override.unwrap_or(self.stone);
            if !crate::block_props::block_meta(block).is_air() {
                return Ok(y + 1);
            }
        }
        Ok(crate::types::MIN_Y)
    }
    /// Exact unblended base NoiseColumn for specialized structure
    /// generation-point selection, from minY inclusive to maxY exclusive.
    pub(crate) fn base_noise_column(&self, x: i32, z: i32) -> AssetResult<Vec<u32>> {
        let mut d = self.graph.cursor();
        let mut aquifer = NoiseBasedAquifer::for_column(self.assets, self.seed, x, z, &mut d)?;
        let mut out = Vec::with_capacity(crate::types::WORLD_HEIGHT);
        for y in crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE {
            let value = d.final_density(x, y, z);
            let sample = aquifer.compute(&mut d, x, y, z, value)?;
            out.push(sample.block_override.unwrap_or(self.stone));
        }
        Ok(out)
    }
    /// Native OCEAN_FLOOR_WG first-free height from the same base-noise
    /// column and aquifer as WORLD_SURFACE_WG, using the pinned heightmap
    /// motion predicate rather than treating the water surface as ground.
    pub fn base_ocean_floor_y(&self, x: i32, z: i32) -> AssetResult<i32> {
        let mut d = self.graph.cursor();
        let mut aquifer = NoiseBasedAquifer::for_column(self.assets, self.seed, x, z, &mut d)?;
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev() {
            let value = d.final_density(x, y, z);
            let sample = aquifer.compute(&mut d, x, y, z, value)?;
            let block = sample.block_override.unwrap_or(self.stone);
            let physics = crate::block_props::official_block_physics_26_3(block)
                .ok_or_else(|| invalid("missing official base state physics"))?;
            if physics.is_ocean_floor() {
                return Ok(y + 1);
            }
        }
        Ok(crate::types::MIN_Y)
    }
    /// The GenerationContext column precondition scans all quart Y in
    /// [minY-1,maxY] inclusively, distinct from the final generation-point gate.
    pub(crate) fn biome_column_can_match(
        &self,
        x: i32,
        z: i32,
        valid: &BTreeSet<String>,
    ) -> AssetResult<bool> {
        self.biome_range_can_match(
            x,
            z,
            crate::types::MIN_Y - 1,
            crate::types::MAX_Y_EXCLUSIVE - 1,
            valid,
        )
    }
    /// Exact quart interval exclusion for a start whose eventual projection
    /// can have any height in the proven inclusive block range.
    pub(crate) fn biome_range_can_match(
        &self,
        x: i32,
        z: i32,
        min_y: i32,
        max_y: i32,
        valid: &BTreeSet<String>,
    ) -> AssetResult<bool> {
        checked(min_y <= max_y, "invalid biome height interval")?;
        let mut d = self.graph.cursor();
        let mut climate = self.climate.cursor();
        for qy in min_y.div_euclid(4)..=max_y.div_euclid(4) {
            if valid.contains(self.quart_biome_str(
                &mut d,
                &mut climate,
                [x.div_euclid(4), qy, z.div_euclid(4)],
            )?) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// BiomeResolver.getBiomesWithin: all quart samples in the inclusive
    /// block-radius cube, using actual seeded climate and the official tag.
    pub(crate) fn biomes_within_all(
        &self,
        p: [i32; 3],
        radius: i32,
        valid: &BTreeSet<String>,
    ) -> AssetResult<bool> {
        checked(radius >= 0, "negative biome volume radius")?;
        let lo = p.map(|n| n.checked_sub(radius).map(|v| v.div_euclid(4)));
        let hi = p.map(|n| n.checked_add(radius).map(|v| v.div_euclid(4)));
        let [Some(x0), Some(y0), Some(z0)] = lo else {
            return Err(invalid("biome volume low overflow"));
        };
        let [Some(x1), Some(y1), Some(z1)] = hi else {
            return Err(invalid("biome volume high overflow"));
        };
        let mut d = self.graph.cursor();
        let mut climate = self.climate.cursor();
        for z in z0..=z1 {
            for x in x0..=x1 {
                for y in y0..=y1 {
                    if !valid.contains(self.quart_biome_str(&mut d, &mut climate, [x, y, z])?) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
    pub fn estimate_surface_y(&self, x: i32, z: i32) -> Result<i32, WorldgenError> {
        let f = self.graph.cursor().chunk_surface_level(x, z);
        checked(f.is_finite(), "nonfinite preliminary surface")?;
        Ok(f.floor() as i32)
    }
    #[inline(always)]
    fn block_biome_leaf_idx(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut Grid3Cache<u32>,
        p: [i32; 3],
    ) -> AssetResult<usize> {
        let q = biome_zoom_corner(self.zoom_seed, p);
        if let Some(idx) = cache.get(q) {
            return Ok(idx as usize);
        }
        // Out-of-region noise biome sampling is clamped to the generated
        // dimension's quart Y range, as ChunkAccess.getNoiseBiome does.
        let clamped = [q[0], q[1].clamp(-16, 79), q[2]];
        if let Some(idx) = cache.get(clamped) {
            return Ok(idx as usize);
        }
        let idx = self.quart_biome_idx(d, climate, clamped)?;
        cache.insert(clamped, idx as u32);
        Ok(idx)
    }
    #[inline(always)]
    fn block_biome_material_idx(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut Grid3Cache<u32>,
        p: [i32; 3],
    ) -> AssetResult<usize> {
        let leaf = self.block_biome_leaf_idx(d, climate, cache, p)?;
        Ok(self.climate_to_material_biome[leaf])
    }
    #[inline(always)]
    fn block_biome(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut Grid3Cache<u32>,
        p: [i32; 3],
    ) -> AssetResult<&str> {
        let leaf = self.block_biome_leaf_idx(d, climate, cache, p)?;
        Ok(self.climate.biome_name(leaf))
    }
    pub fn generate_chunk(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<crate::anvil::DecodedChunk, WorldgenError> {
        Ok(self.generate_chunk_with_updates(chunk_x, chunk_z)?.chunk)
    }
    pub fn generate_chunk_with_updates(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.generate_chunk_stages(chunk_x, chunk_z, None, false)
    }
    /// Generate terrain with the actual configured carvers and the optional
    /// structure adaptation density supplied by the structure-start stage.
    /// This does not place templates or create native entity receipts.
    pub fn generate_chunk_carved(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.generate_chunk_stages(chunk_x, chunk_z, beardifier, true)
    }
    /// Evaluate the structure-derived beardifier in the terrain and carver
    /// stages before a separately generated placement overlay. The supplied
    /// context contains actual pieces/junctions; no default synthetic start.
    pub fn generate_chunk_with_structures(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: &crate::worldgen_p1::BeardifierDensity,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.generate_chunk_carved(chunk_x, chunk_z, Some(beardifier))
    }
    fn generate_chunk_stages(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
        carve: bool,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        let mut chunk = crate::anvil::DecodedChunk::empty(chunk_x, chunk_z);
        let mut d = self.graph.cursor_with_beardifier(beardifier);
        let mut climates = self.climate.cursor();
        let mut cache = Grid3Cache::<u32>::with_capacity(2048);
        let qbx = bx.div_euclid(4);
        let qbz = bz.div_euclid(4);
        for (section, sec) in chunk.sections.iter_mut().enumerate() {
            let mut palette = Vec::<String>::new();
            let mut palette_idx = Vec::<usize>::new();
            let mut indices = [0u8; 64];
            let qby = section as i32 * 4 - 16;
            for x in 0..4usize {
                for y in 0..4usize {
                    for z in 0..4usize {
                        let p = [qbx + x as i32, qby + y as i32, qbz + z as i32];
                        let bidx = self.quart_biome_idx(&mut d, &mut climates, p)?;
                        cache.insert(p, bidx as u32);
                        let id = if let Some(pos) = palette_idx.iter().position(|&k| k == bidx) {
                            pos as u8
                        } else {
                            let name = self.climate.biome_name(bidx);
                            if let Some(pos) = palette.iter().position(|s| s == name) {
                                pos as u8
                            } else {
                                let i = u8::try_from(palette.len())
                                    .map_err(|_| invalid("biome palette exceeds quart volume"))?;
                                palette.push(name.to_owned());
                                palette_idx.push(bidx);
                                i
                            }
                        };
                        indices[crate::types::section_biome_index(x, y, z)] = id;
                    }
                }
            }
            sec.biomes = if palette.len() == 1 {
                crate::anvil::DecodedBiomeSection::Uniform(palette.remove(0))
            } else {
                crate::anvil::DecodedBiomeSection::Paletted { palette, indices }
            };
        }
        let mut aquifer =
            NoiseBasedAquifer::for_chunk(self.assets, self.seed, chunk_x, chunk_z, &mut d)?;
        let mut scratch = ChunkScratch::new();
        let mut initial_fluids = Vec::<[i32; 3]>::new();
        let mut cell_densities = [0.0f32; 128];
        for cx in 0..4usize {
            let cell_x = bx + (cx * 4) as i32;
            for cz in 0..4usize {
                let cell_z = bz + (cz * 4) as i32;
                for cy in 0..48usize {
                    let cell_y = -64 + (cy * 8) as i32;
                    d.fill_final_density_cell_4x8x4(cell_x, cell_y, cell_z, &mut cell_densities);
                    for lx in 0..4usize {
                        let x = cx * 4 + lx;
                        let gx = cell_x + lx as i32;
                        for lz in 0..4usize {
                            let z = cz * 4 + lz;
                            let gz = cell_z + lz as i32;
                            let col = (x << 4) | z;
                            let col_base = col * 384;
                            for ly in 0..8usize {
                                let y = cell_y + ly as i32;
                                let value = cell_densities[(lx << 5) | (lz << 3) | ly];
                                let sample = aquifer.compute_in_bounds(&mut d, gx, y, gz, value)?;
                                let state = sample.block_override.unwrap_or(self.stone);
                                scratch.blocks[col_base + (y + 64) as usize] = state;
                                if !self.is_air_fast(state) && y > scratch.top_y[col] {
                                    scratch.top_y[col] = y;
                                }
                                if sample.schedule_fluid_update && self.has_fluid_fast(state) {
                                    initial_fluids.push([gx, y, gz]);
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut fluid_updates: BTreeSet<[i32; 3]> = initial_fluids.into_iter().collect();
        self.apply_materials(
            chunk_x,
            chunk_z,
            &mut scratch,
            &mut d,
            &mut climates,
            &mut cache,
            &mut fluid_updates,
        )?;
        if carve {
            let mask = crate::worldgen_p1::generate_overworld_carving_mask(self, chunk_x, chunk_z)?;
            self.apply_carving_mask(
                chunk_x,
                chunk_z,
                &mut scratch,
                &mask,
                &mut aquifer,
                CarvingCursors {
                    density: &mut d,
                    climate: &mut climates,
                },
                &mut cache,
                &mut fluid_updates,
            )?;
        }
        scratch.write_to_chunk(&mut chunk);
        Ok(GeneratedOverworldChunk {
            chunk,
            fluid_updates,
        })
    }
    /// MaterialSystem.topMaterial uses stoneDepthAbove=1, stoneDepthBelow=1
    /// and waterHeight=y+1 iff the just-carved state contains a fluid.
    /// It evaluates the same compiled rules and actual current heightmap.
    #[allow(clippy::too_many_arguments)]
    fn top_material(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &ChunkScratch,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut Grid3Cache<u32>,
        pos: [i32; 3],
        has_fluid: bool,
    ) -> AssetResult<Option<u32>> {
        let [gx, y, gz] = pos;
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        checked(
            (bx..bx + 16).contains(&gx) && (bz..bz + 16).contains(&gz) && (-64..320).contains(&y),
            "top material outside chunk",
        )?;
        let x = (gx - bx) as usize;
        let z = (gz - bz) as usize;
        let gradient_x =
            scratch.column_top((x + 1).min(15), z) - scratch.column_top(x.saturating_sub(1), z);
        let gradient_z =
            scratch.column_top(x, (z + 1).min(15)) - scratch.column_top(x, z.saturating_sub(1));
        let m = &self.materials;
        let fx = f64::from(gx);
        let fz = f64::from(gz);
        let surface_depth = (f64::from(m.surface_noise_sample(fx, 0.0, fz)?) * 2.75
            + 3.0
            + m.random.at(gx, 0, gz).next_double() * 0.25) as i32;
        let secondary = f64::from(m.secondary_noise_sample(fx, 0.0, fz)?);
        let min_surface = d.chunk_surface_level(gx, gz).floor() as i32 + surface_depth - 8;
        let mut point = FastMaterialPoint {
            pos,
            above: 1,
            below: 1,
            water_height: if has_fluid { y + 1 } else { i32::MIN },
            surface_depth,
            secondary,
            min_surface,
            gradient_x,
            gradient_z,
            biome_idx: None,
        };
        m.eval_lazy(&m.root, &mut point, d, &mut |d| {
            self.block_biome_material_idx(d, climate, cache, pos)
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn apply_carving_mask(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &mut ChunkScratch,
        mask: &crate::worldgen_p1::P1CarvingMask,
        aquifer: &mut NoiseBasedAquifer,
        cursors: CarvingCursors<'_, '_, '_>,
        cache: &mut Grid3Cache<u32>,
        fluid_updates: &mut BTreeSet<[i32; 3]>,
    ) -> AssetResult<()> {
        let CarvingCursors {
            density: d,
            climate,
        } = cursors;
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        let uncarvable = self
            .assets
            .block_tags
            .get("minecraft:uncarvable")
            .ok_or_else(|| invalid("missing UNCARVABLE tag"))?;
        // Actual 26.3 iterates marked contiguous vertical segments top-down;
        // grass/mycelium witness is local to each segment, not whole column.
        for segment in mask.segments() {
            let x = usize::from(segment.x);
            let z = usize::from(segment.z);
            let gx = bx + i32::from(segment.x);
            let gz = bz + i32::from(segment.z);
            let mut seen_surface = false;
            for y in (segment.min_y..=segment.max_y).rev() {
                let old = scratch.get(x, y, z);
                let block = self
                    .assets
                    .transforms
                    .describe(old)
                    .ok_or_else(|| invalid("unknown carved block state"))?;
                if uncarvable.contains(&block.name) {
                    continue;
                }
                if matches!(
                    block.name.as_str(),
                    "minecraft:grass_block" | "minecraft:mycelium"
                ) {
                    seen_surface = true;
                }
                // New official carver does not synthesize cave_air or run a
                // separate old replaceables/water-neighbour precheck.
                let sample = aquifer.compute_in_bounds(d, gx, y, gz, 0.0)?;
                let Some(state) = sample.block_override else {
                    continue;
                };
                scratch.set(x, y, z, state, self.is_air_fast(state));
                let has_fluid = self.has_fluid_fast(state);
                if !has_fluid {
                    fluid_updates.remove(&[gx, y, gz]);
                } else if sample.schedule_fluid_update {
                    fluid_updates.insert([gx, y, gz]);
                }
                if seen_surface && y > -64 {
                    let below = scratch.get(x, y - 1, z);
                    let name = self
                        .assets
                        .transforms
                        .describe(below)
                        .ok_or_else(|| invalid("unknown carve-floor state"))?;
                    if name.name == "minecraft:dirt"
                        && let Some(floor) = self.top_material(
                            chunk_x,
                            chunk_z,
                            scratch,
                            d,
                            climate,
                            cache,
                            [gx, y - 1, gz],
                            has_fluid,
                        )?
                    {
                        scratch.set(x, y - 1, z, floor, self.is_air_fast(floor));
                        if self.has_fluid_fast(floor) {
                            fluid_updates.insert([gx, y - 1, gz]);
                        } else {
                            fluid_updates.remove(&[gx, y - 1, gz]);
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn eroded_badlands(
        &self,
        scratch: &mut ChunkScratch,
        x: usize,
        z: usize,
        gx: i32,
        gz: i32,
        top: i32,
    ) -> AssetResult<()> {
        let m = &self.materials;
        let fx = f64::from(gx);
        let fz = f64::from(gz);
        let pillar = (f64::from(m.noise("minecraft:badlands_surface", fx, 0.0, fz)?) * 8.25)
            .abs()
            .min(f64::from(
                m.noise("minecraft:badlands_pillar", fx * 0.2, 0.0, fz * 0.2)? * 15.0,
            ));
        if pillar <= 0.0 {
            return Ok(());
        }
        let roof =
            (f64::from(m.noise("minecraft:badlands_pillar_roof", fx * 0.75, 0.0, fz * 0.75)?)
                * 1.5)
                .abs();
        let target =
            (64.0 + (pillar * pillar * 2.5).min((roof * 50.0).ceil() + 24.0)).floor() as i32;
        if top > target {
            return Ok(());
        }
        for y in (-64..=target).rev() {
            let b = scratch.get(x, y, z);
            if b == self.stone {
                break;
            }
            if b == self.water {
                return Ok(());
            }
        }
        for y in (-64..=target).rev() {
            if !self.is_air_fast(scratch.get(x, y, z)) {
                break;
            }
            scratch.set(x, y, z, self.stone, false);
        }
        Ok(())
    }
    fn frozen_ocean(
        &self,
        scratch: &mut ChunkScratch,
        column: FrozenOceanColumn,
        top: i32,
        min_surface: i32,
        biome: &str,
    ) -> AssetResult<()> {
        let FrozenOceanColumn { x, z, gx, gz } = column;
        let m = &self.materials;
        let fx = f64::from(gx);
        let fz = f64::from(gz);
        let pillar = (f64::from(m.noise("minecraft:iceberg_surface", fx, 0.0, fz)?) * 8.25)
            .abs()
            .min(f64::from(
                m.noise("minecraft:iceberg_pillar", fx * 1.28, 0.0, fz * 1.28)? * 15.0,
            ));
        if pillar <= 1.8 {
            return Ok(());
        }
        let roof =
            (f64::from(m.noise("minecraft:iceberg_pillar_roof", fx * 1.17, 0.0, fz * 1.17)?) * 1.5)
                .abs();
        let mut height = (pillar * pillar * 1.2).min((roof * 40.0).ceil() + 14.0);
        let biome = self
            .assets
            .biomes
            .get(biome)
            .ok_or_else(|| invalid("iceberg biome missing"))?;
        if m.temperature.temperature(biome, gx, m.sea, gz, m.sea)? > 0.1 {
            height -= 2.0;
        }
        if height <= 2.0 {
            return Ok(());
        }
        let below = f64::from(m.sea) - height - 7.0;
        let above = height + f64::from(m.sea);
        let mut rng = m.random.at(gx, 0, gz);
        let snow_limit = 2 + rng.bounded_nonzero(4);
        let snow_y = m.sea + 18 + rng.bounded_nonzero(10) as i32;
        let mut snow_count = 0;
        for y in (min_surface..=top.max(above as i32 + 1)).rev() {
            let b = scratch.get(x, y, z);
            let air_ok = self.is_air_fast(b) && y < (above as i32) && rng.next_double() > 0.01;
            let water_ok = !air_ok
                && b == self.water
                && y > below as i32
                && y < m.sea
                && rng.next_double() > 0.15;
            if air_ok || water_ok {
                let state = if snow_count <= snow_limit && y > snow_y {
                    snow_count += 1;
                    m.snow
                } else {
                    m.ice
                };
                scratch.set(x, y, z, state, self.is_air_fast(state));
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn apply_materials(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &mut ChunkScratch,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut Grid3Cache<u32>,
        fluid_updates: &mut BTreeSet<[i32; 3]>,
    ) -> AssetResult<()> {
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        let m = &self.materials;
        for x in 0..16usize {
            for z in 0..16usize {
                let gx = bx + x as i32;
                let gz = bz + z as i32;
                let original_top = scratch.column_top(x, z) + 1;
                let biome_at_top = self.block_biome(d, climate, cache, [gx, original_top, gz])?;
                if biome_at_top == "minecraft:eroded_badlands" {
                    self.eroded_badlands(scratch, x, z, gx, gz, original_top)?;
                }
                let top = scratch.column_top(x, z) + 1;
                let gradient_x = scratch.column_top((x + 1).min(15), z)
                    - scratch.column_top(x.saturating_sub(1), z);
                let gradient_z = scratch.column_top(x, (z + 1).min(15))
                    - scratch.column_top(x, z.saturating_sub(1));
                let f64x = f64::from(gx);
                let f64z = f64::from(gz);
                let surface_depth = (f64::from(m.surface_noise_sample(f64x, 0.0, f64z)?) * 2.75
                    + 3.0
                    + m.random.at(gx, 0, gz).next_double() * 0.25)
                    as i32;
                let secondary = f64::from(m.secondary_noise_sample(f64x, 0.0, f64z)?);
                let min_surface = d.chunk_surface_level(gx, gz).floor() as i32 + surface_depth - 8;
                let mut depth_above = 0i32;
                let mut water_height = i32::MIN;
                let mut stone_bottom = i32::MAX;
                for y in (-64..=top).rev() {
                    let state = scratch.get(x, y, z);
                    if self.is_air_fast(state) {
                        depth_above = 0;
                        water_height = i32::MIN;
                        continue;
                    }
                    if self.has_fluid_fast(state) {
                        if water_height == i32::MIN {
                            water_height = y + 1;
                        }
                        continue;
                    }
                    if stone_bottom >= y {
                        stone_bottom = AQUIFER_DRY_LEVEL;
                        for q in (-65..y).rev() {
                            let b = scratch.get(x, q, z);
                            if self.is_air_fast(b) || self.has_fluid_fast(b) {
                                stone_bottom = q + 1;
                                break;
                            }
                        }
                    }
                    depth_above += 1;
                    let pos = [gx, y, gz];
                    let mut point = FastMaterialPoint {
                        pos,
                        above: depth_above,
                        below: y - stone_bottom + 1,
                        water_height,
                        surface_depth,
                        secondary,
                        min_surface,
                        gradient_x,
                        gradient_z,
                        biome_idx: None,
                    };
                    if let Some(state) = m.eval_lazy(&m.root, &mut point, d, &mut |d| {
                        self.block_biome_material_idx(d, climate, cache, pos)
                    })? {
                        scratch.set(x, y, z, state, self.is_air_fast(state));
                        if self.has_fluid_fast(state) {
                            fluid_updates.insert([gx, y, gz]);
                        }
                    }
                }
                if biome_at_top == "minecraft:frozen_ocean"
                    || biome_at_top == "minecraft:deep_frozen_ocean"
                {
                    self.frozen_ocean(
                        scratch,
                        FrozenOceanColumn { x, z, gx, gz },
                        original_top,
                        min_surface,
                        biome_at_top,
                    )?;
                }
            }
        }
        fluid_updates.retain(|p| {
            if p[0] < bx || p[0] >= bx + 16 || p[2] < bz || p[2] >= bz + 16 {
                return false;
            }
            self.has_fluid_fast(scratch.get((p[0] - bx) as usize, p[1], (p[2] - bz) as usize))
        });
        Ok(())
    }
}
