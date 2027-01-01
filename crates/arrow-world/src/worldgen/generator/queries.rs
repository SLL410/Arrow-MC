use super::*;

impl<'a> OverworldGenerator<'a> {
    #[inline(always)]
    pub(super) fn quart_biome_idx(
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
    pub(super) fn quart_biome_str(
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
}
