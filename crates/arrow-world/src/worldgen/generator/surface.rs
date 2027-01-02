//! Hot-path surface material evaluation, carving mask application, and badlands/frozen-ocean pillars.

use super::cache::{ChunkBiomeCache, ChunkScratch};
use super::*;

impl<'a> OverworldGenerator<'a> {
    /// MaterialSystem.topMaterial uses stoneDepthAbove=1, stoneDepthBelow=1
    /// and waterHeight=y+1 iff the just-carved state contains a fluid.
    /// It evaluates the same compiled rules and actual current heightmap.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn top_material(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &ChunkScratch,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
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
            interior_biome_mask: cache.interior_mask,
            interior_has_extra: cache.interior_has_extra,
            in_interior: (2..14).contains(&x) && (2..14).contains(&z),
        };
        m.eval_lazy(&m.root, &mut point, d, &mut |d| {
            self.block_biome_material_idx(d, climate, cache, pos)
        })
    }
    /// Look up the 20 quart columns around the chunk once, up to its highest
    /// solid block, so border columns get the same biome shortcuts as inner ones.
    /// Returns the highest covered block. `None` means a lookup was tied between
    /// biomes: only the lazy per-block query order reproduces that result, so the
    /// halo is left empty and the tie state is put back.
    fn fill_halo(
        &self,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
        scratch: &ChunkScratch,
        [bx, bz]: [i32; 2],
    ) -> AssetResult<Option<i32>> {
        let tie_leaf = climate.tie_leaf();
        let halo_top = scratch.top_y.iter().copied().max().unwrap_or(-64) + 1;
        let top_quart = (((halo_top + 2).div_euclid(4)).clamp(-16, 79) + 16) as usize;
        let flat_climate = d.is_climate_2d();
        for hx in 0..6usize {
            for hz in 0..6usize {
                if (1..5).contains(&hx) && (1..5).contains(&hz) {
                    continue;
                }
                let x = (bx.div_euclid(4) - 1 + hx as i32).wrapping_mul(4);
                let z = (bz.div_euclid(4) - 1 + hz as i32).wrapping_mul(4);
                let flat = flat_climate.then(|| d.climate_sample_2d(x, z));
                for ly in 0..=top_quart {
                    let y = (ly as i32 - 16) * 4;
                    let values = match flat {
                        Some([t, v, c, e, r]) => [t, v, c, e, d.climate_depth(x, y, z), r],
                        None => d.climate_sample(x, y, z),
                    };
                    let Some(leaf) = climate.find_index_untied(values)? else {
                        climate.set_tie_leaf(tie_leaf);
                        cache.clear_halo();
                        return Ok(None);
                    };
                    cache.set_halo(hx, ly, hz, leaf, self.climate_to_material_biome[leaf]);
                }
            }
        }
        Ok(Some(halo_top))
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_carving_mask(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &mut ChunkScratch,
        mask: &crate::worldgen_p1::P1CarvingMask,
        aquifer: &mut NoiseBasedAquifer,
        cursors: CarvingCursors<'_, '_, '_>,
        cache: &mut ChunkBiomeCache,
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
    pub(super) fn eroded_badlands(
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
    pub(super) fn frozen_ocean(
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
    pub(super) fn apply_materials(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        scratch: &mut ChunkScratch,
        d: &mut DensityCursor<'_>,
        climate: &mut BiomeClimateCursor<'_>,
        cache: &mut ChunkBiomeCache,
        mat_scratch: &mut MaterialEvalScratch,
        fluid_updates: &mut BTreeSet<[i32; 3]>,
    ) -> AssetResult<()> {
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        let m = &self.materials;
        mat_scratch.ore_toggle.reset_chunk(bx, bz);
        let halo_top = self.fill_halo(d, climate, cache, scratch, [bx, bz])?;
        let ow_fast = m.overworld_fast.as_ref().filter(|f| {
            !cache.halo_has_extra && !f.sulfur_has_extra && (f.sulfur_mask & cache.halo_mask) == 0
        });
        for x in 0..16usize {
            for z in 0..16usize {
                mat_scratch.col_2d_noise.clear();
                let inner_column = (2..14).contains(&x) && (2..14).contains(&z);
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
                    let halo_covers = halo_top.is_some_and(|top| y <= top);
                    if halo_covers
                        && y < min_surface
                        && let Some(f) = ow_fast
                    {
                        let state = if y <= f.bedrock_true_y
                            || (y < f.bedrock_false_y
                                && (f.bedrock_rng.at(gx, y, gz).next_float() as f64)
                                    < (f64::from(f.bedrock_false_y - y)
                                        / f64::from(f.bedrock_false_y - f.bedrock_true_y)))
                        {
                            Some(f.bedrock_block)
                        } else if let Some(ore) = if y >= f.ore_y_min && y < f.ore_y_max {
                            m.eval_overworld_ores(pos, d, mat_scratch)?
                        } else {
                            None
                        } {
                            Some(ore)
                        } else if y <= f.deepslate_true_y
                            || (y < f.deepslate_false_y
                                && (f.deepslate_rng.at(gx, y, gz).next_float() as f64)
                                    < (f64::from(f.deepslate_false_y - y)
                                        / f64::from(f.deepslate_false_y - f.deepslate_true_y)))
                        {
                            Some(f.deepslate_block)
                        } else {
                            None
                        };
                        if let Some(state) = state {
                            scratch.set(x, y, z, state, self.is_air_fast(state));
                        }
                        continue;
                    }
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
                        interior_biome_mask: cache.halo_mask,
                        interior_has_extra: cache.halo_has_extra,
                        in_interior: inner_column || halo_covers,
                    };
                    if let Some(state) =
                        m.eval_scratch(&m.root, &mut point, d, Some(mat_scratch), &mut |d| {
                            self.block_biome_material_idx(d, climate, cache, pos)
                        })?
                    {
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
