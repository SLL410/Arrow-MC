use super::*;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct AquiferFluidStatus {
    level: i32,
    state: u32,
}
impl AquiferFluidStatus {
    fn at(self, y: i32, air: u32) -> u32 {
        if y < self.level { self.state } else { air }
    }
}
/// A solid outcome means density/pressure selected the default solid block,
/// not a missing result. Fluid update indicates an actual boundary witness;
/// any future runtime caller must schedule the corresponding native update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AquiferSample {
    pub block_override: Option<u32>,
    pub schedule_fluid_update: bool,
}
impl AquiferSample {
    fn solid() -> Self {
        Self {
            block_override: None,
            schedule_fluid_update: false,
        }
    }
    fn fluid(state: u32, schedule_fluid_update: bool) -> Self {
        Self {
            block_override: Some(state),
            schedule_fluid_update,
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) struct AquiferConfig {
    pub(super) random: WorldgenRandomFactory,
    pub(super) sea: i32,
    pub(super) air: u32,
    pub(super) water: u32,
    pub(super) lava: u32,
}
impl AquiferConfig {
    pub(super) fn from_overworld(assets: &WorldgenAssets, seed: i64) -> AssetResult<Self> {
        let settings = assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| invalid("missing overworld settings"))?;
        let air = json_default_state(&Value::String("minecraft:air".into()), &assets.transforms)?;
        let lava = json_default_state(&Value::String("minecraft:lava".into()), &assets.transforms)?;
        let water =
            json_default_state(&Value::String("minecraft:water".into()), &assets.transforms)?;
        checked(
            water == settings.default_fluid,
            "unexpected overworld default fluid",
        )?;
        Ok(Self {
            random: WorldgenRandomFactory::from_world_seed(seed).named_factory("minecraft:aquifer"),
            sea: settings.sea_level,
            air,
            water,
            lava,
        })
    }
}

#[derive(Debug)]
pub struct NoiseBasedAquifer {
    random: WorldgenRandomFactory,
    pub(super) sea: i32,
    air: u32,
    water: u32,
    lava: u32,
    start: [i32; 2],
    size: [i32; 2],
    pub(super) skip_above: i32,
    grid_min: [i32; 3],
    grid_size: [usize; 3],
    positions: Vec<Option<[i32; 3]>>,
    statuses: Vec<Option<AquiferFluidStatus>>,
    surfaces: Grid2Cache<i32>,
}
pub(super) const AQUIFER_DRY_LEVEL: i32 = -(((1i32 << 12) - 32) / 2) * 16;
pub(super) const AQUIFER_SURFACE_OFFSETS: [[i32; 2]; 13] = [
    [0, 0],
    [-2, -1],
    [-1, -1],
    [0, -1],
    [1, -1],
    [-3, 0],
    [-2, 0],
    [-1, 0],
    [1, 0],
    [-2, 1],
    [-1, 1],
    [0, 1],
    [1, 1],
];
pub(super) fn aq_similarity(a: i32, b: i32) -> f64 {
    1.0 - f64::from(b - a) / 25.0
}
pub(super) fn aq_coords(cx: i32, cz: i32) -> AssetResult<[i32; 2]> {
    // Exact game coordinate packing limits: horizontal 26 bits signed;
    // leave room for the neighbouring surface-sampling grid.
    let x = cx
        .checked_mul(16)
        .ok_or_else(|| invalid("chunk x overflow"))?;
    let z = cz
        .checked_mul(16)
        .ok_or_else(|| invalid("chunk z overflow"))?;
    checked(
        (-30_000_000..=29_999_984).contains(&x) && (-30_000_000..=29_999_984).contains(&z),
        "chunk outside vanilla horizontal limit",
    )?;
    Ok([x, z])
}
impl NoiseBasedAquifer {
    pub(super) fn new_empty(cfg: &AquiferConfig) -> Self {
        Self {
            random: cfg.random,
            sea: cfg.sea,
            air: cfg.air,
            water: cfg.water,
            lava: cfg.lava,
            start: [0, 0],
            size: [16, 16],
            skip_above: 0,
            grid_min: [0, 0, 0],
            grid_size: [0, 0, 0],
            positions: Vec::with_capacity(3 * 36 * 3),
            statuses: Vec::with_capacity(3 * 36 * 3),
            surfaces: Grid2Cache::with_capacity(512),
        }
    }
    pub(super) fn reset_for_chunk(
        &mut self,
        cfg: &AquiferConfig,
        start: [i32; 2],
        density: &mut DensityCursor<'_>,
    ) -> AssetResult<()> {
        let size = [16, 16];
        let min_gx = (start[0] - 5).div_euclid(16);
        let max_gx = (start[0] + size[0] - 1 - 5).div_euclid(16) + 1;
        let min_gy = (-64 + 1i32).div_euclid(12) - 1;
        let max_gy = (319 + 1i32).div_euclid(12) + 1;
        let min_gz = (start[1] - 5).div_euclid(16);
        let max_gz = (start[1] + size[1] - 1 - 5).div_euclid(16) + 1;
        let grid_size = [
            (max_gx - min_gx + 1) as usize,
            (max_gy - min_gy + 1) as usize,
            (max_gz - min_gz + 1) as usize,
        ];
        let grid_len = grid_size[0] * grid_size[1] * grid_size[2];
        self.random = cfg.random;
        self.sea = cfg.sea;
        self.air = cfg.air;
        self.water = cfg.water;
        self.lava = cfg.lava;
        self.start = start;
        self.size = size;
        self.grid_min = [min_gx, min_gy, min_gz];
        self.grid_size = grid_size;
        self.positions.clear();
        self.positions.resize(grid_len, None);
        self.statuses.clear();
        self.statuses.resize(grid_len, None);
        self.surfaces.clear();
        let min_x = (start[0] - 5).div_euclid(16) * 16;
        let min_z = (start[1] - 5).div_euclid(16) * 16;
        let max_x = ((start[0] + size[0] - 1 - 5).div_euclid(16) + 1) * 16 + 9;
        let max_z = ((start[1] + size[1] - 1 - 5).div_euclid(16) + 1) * 16 + 9;
        let mut max = i32::MIN;
        for qz in min_z.div_euclid(4)..=max_z.div_euclid(4) {
            for qx in min_x.div_euclid(4)..=max_x.div_euclid(4) {
                max = max.max(self.surface(density, qx * 4, qz * 4)?);
            }
        }
        self.skip_above = ((max + 8 + 12).div_euclid(12) - 1) * 12 + 10;
        Ok(())
    }
    pub fn for_chunk(
        assets: &WorldgenAssets,
        seed: i64,
        chunk_x: i32,
        chunk_z: i32,
        density: &mut DensityCursor<'_>,
    ) -> AssetResult<Self> {
        Self::for_bounds(
            assets,
            seed,
            aq_coords(chunk_x, chunk_z)?,
            [16, 16],
            density,
        )
    }
    pub(super) fn for_column(
        assets: &WorldgenAssets,
        seed: i64,
        x: i32,
        z: i32,
        density: &mut DensityCursor<'_>,
    ) -> AssetResult<Self> {
        aq_coords(x.div_euclid(16), z.div_euclid(16))?;
        Self::for_bounds(assets, seed, [x, z], [1, 1], density)
    }
    fn for_bounds(
        assets: &WorldgenAssets,
        seed: i64,
        start: [i32; 2],
        size: [i32; 2],
        density: &mut DensityCursor<'_>,
    ) -> AssetResult<Self> {
        let settings = assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| invalid("missing overworld settings"))?;
        let air = json_default_state(&Value::String("minecraft:air".into()), &assets.transforms)?;
        let lava = json_default_state(&Value::String("minecraft:lava".into()), &assets.transforms)?;
        let water =
            json_default_state(&Value::String("minecraft:water".into()), &assets.transforms)?;
        checked(
            water == settings.default_fluid,
            "unexpected overworld default fluid",
        )?;
        let min_gx = (start[0] - 5).div_euclid(16);
        let max_gx = (start[0] + size[0] - 1 - 5).div_euclid(16) + 1;
        let min_gy = (-64 + 1i32).div_euclid(12) - 1;
        let max_gy = (319 + 1i32).div_euclid(12) + 1;
        let min_gz = (start[1] - 5).div_euclid(16);
        let max_gz = (start[1] + size[1] - 1 - 5).div_euclid(16) + 1;
        let grid_size = [
            (max_gx - min_gx + 1) as usize,
            (max_gy - min_gy + 1) as usize,
            (max_gz - min_gz + 1) as usize,
        ];
        let grid_len = grid_size[0] * grid_size[1] * grid_size[2];
        let mut self_ = Self {
            random: WorldgenRandomFactory::from_world_seed(seed).named_factory("minecraft:aquifer"),
            sea: settings.sea_level,
            air,
            water,
            lava,
            start,
            size,
            skip_above: 0,
            grid_min: [min_gx, min_gy, min_gz],
            grid_size,
            positions: vec![None; grid_len],
            statuses: vec![None; grid_len],
            surfaces: Grid2Cache::with_capacity(512),
        };
        let min_x = (start[0] - 5).div_euclid(16) * 16;
        let min_z = (start[1] - 5).div_euclid(16) * 16;
        let max_x = ((start[0] + size[0] - 1 - 5).div_euclid(16) + 1) * 16 + 9;
        let max_z = ((start[1] + size[1] - 1 - 5).div_euclid(16) + 1) * 16 + 9;
        let mut max = i32::MIN;
        for qz in min_z.div_euclid(4)..=max_z.div_euclid(4) {
            for qx in min_x.div_euclid(4)..=max_x.div_euclid(4) {
                max = max.max(self_.surface(density, qx * 4, qz * 4)?);
            }
        }
        self_.skip_above = ((max + 8 + 12).div_euclid(12) - 1) * 12 + 10;
        Ok(self_)
    }
    fn global(&self, y: i32) -> AquiferFluidStatus {
        if y < (-54).min(self.sea) {
            AquiferFluidStatus {
                level: -54,
                state: self.lava,
            }
        } else {
            AquiferFluidStatus {
                level: self.sea,
                state: self.water,
            }
        }
    }
    fn surface(&mut self, density: &mut DensityCursor<'_>, x: i32, z: i32) -> AssetResult<i32> {
        let key = [x.div_euclid(4) * 4, z.div_euclid(4) * 4];
        if let Some(v) = self.surfaces.get(key) {
            return Ok(v);
        }
        let value = density.aquifer_surface_level(key[0], key[1])?;
        checked(value.is_finite(), "nonfinite aquifer surface density")?;
        let v = value.floor() as i32;
        self.surfaces.insert(key, v);
        Ok(v)
    }
    #[inline(always)]
    fn grid_index(&self, grid: [i32; 3]) -> usize {
        let ix = (grid[0] - self.grid_min[0]) as usize;
        let iy = (grid[1] - self.grid_min[1]) as usize;
        let iz = (grid[2] - self.grid_min[2]) as usize;
        (iy * self.grid_size[0] + ix) * self.grid_size[2] + iz
    }
    #[inline(always)]
    fn position(&mut self, grid: [i32; 3]) -> [i32; 3] {
        let idx = self.grid_index(grid);
        if let Some(pos) = self.positions[idx] {
            return pos;
        }
        let mut r = self.random.at(grid[0], grid[1], grid[2]);
        let p = [
            grid[0] * 16 + r.bounded_nonzero(10) as i32,
            grid[1] * 12 + r.bounded_nonzero(9) as i32,
            grid[2] * 16 + r.bounded_nonzero(10) as i32,
        ];
        self.positions[idx] = Some(p);
        p
    }
    fn status(
        &mut self,
        density: &mut DensityCursor<'_>,
        grid: [i32; 3],
    ) -> AssetResult<AquiferFluidStatus> {
        let idx = self.grid_index(grid);
        if let Some(s) = self.statuses[idx] {
            return Ok(s);
        }
        let [x, y, z] = self.position(grid);
        let global = self.global(y);
        let mut min_surface = i32::MAX;
        let mut fluid_near = false;
        for [dx, dz] in AQUIFER_SURFACE_OFFSETS {
            let sx = x + dx * 16;
            let sz = z + dz * 16;
            let surface = self.surface(density, sx, sz)?;
            let adjusted = surface + 8;
            let center = dx == 0 && dz == 0;
            if center && y - 12 > adjusted {
                self.statuses[idx] = Some(global);
                return Ok(global);
            }
            let overlaps = y + 12 > adjusted;
            if overlaps || center {
                let candidate = self.global(adjusted);
                if candidate.at(adjusted, self.air) != self.air {
                    if center {
                        fluid_near = true;
                    }
                    if overlaps {
                        self.statuses[idx] = Some(candidate);
                        return Ok(candidate);
                    }
                }
            }
            min_surface = min_surface.min(surface);
        }
        let level = if density.aquifer_exclusion(x, y, z)? > 0.0 {
            AQUIFER_DRY_LEVEL
        } else {
            let depth = min_surface + 8 - y;
            let factor = if fluid_near {
                1.0 - (f64::from(depth) / 64.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let flooded = f64::from(density.aquifer_floodedness(x, y, z)?).clamp(-1.0, 1.0);
            let t = 1.0 - factor;
            let full = -0.3 + t * (0.8 - (-0.3));
            let partial = -0.8 + t * (0.4 - (-0.8));
            if flooded - full > 0.0 {
                global.level
            } else if flooded - partial > 0.0 {
                let gx = x.div_euclid(16);
                let gy = y.div_euclid(40);
                let gz = z.div_euclid(16);
                let spread = f64::from(density.aquifer_spread(gx, gy, gz)? * 10.0);
                min_surface.min(gy * 40 + 20 + (spread / 3.0).floor() as i32 * 3)
            } else {
                AQUIFER_DRY_LEVEL
            }
        };
        let mut state = global.state;
        if level <= -10
            && level != AQUIFER_DRY_LEVEL
            && state != self.lava
            && f64::from(density.aquifer_lava(
                x.div_euclid(64),
                y.div_euclid(40),
                z.div_euclid(64),
            )?)
            .abs()
                > 0.3
        {
            state = self.lava;
        }
        let result = AquiferFluidStatus { level, state };
        self.statuses[idx] = Some(result);
        Ok(result)
    }
    fn pressure(
        &self,
        density: &mut DensityCursor<'_>,
        p: [i32; 3],
        barrier: &mut Option<f64>,
        a: AquiferFluidStatus,
        b: AquiferFluidStatus,
    ) -> AssetResult<f64> {
        let [x, y, z] = p;
        let xfluid = a.at(y, self.air);
        let yfluid = b.at(y, self.air);
        if (xfluid == self.lava && yfluid == self.water)
            || (xfluid == self.water && yfluid == self.lava)
        {
            return Ok(2.0);
        }
        let diff = (a.level - b.level).abs();
        if diff == 0 {
            return Ok(0.0);
        }
        let center = 0.5 * f64::from(a.level + b.level);
        let relative = f64::from(y) + 0.5 - center;
        let overlap = f64::from(diff) / 2.0 - relative.abs();
        let value = if relative > 0.0 {
            if overlap > 0.0 {
                overlap / 1.5
            } else {
                overlap / 2.5
            }
        } else {
            let v = 3.0 + overlap;
            if v > 0.0 { v / 3.0 } else { v / 10.0 }
        };
        let noise = if !(-2.0..=2.0).contains(&value) {
            0.0
        } else if let Some(noise) = *barrier {
            noise
        } else {
            let noise = f64::from(density.aquifer_barrier(x, y, z)?);
            *barrier = Some(noise);
            noise
        };
        Ok(2.0 * (noise + value))
    }
    pub fn compute(
        &mut self,
        density: &mut DensityCursor<'_>,
        x: i32,
        y: i32,
        z: i32,
        value: f32,
    ) -> AssetResult<AquiferSample> {
        checked(
            (self.start[0]..self.start[0] + self.size[0]).contains(&x)
                && (self.start[1]..self.start[1] + self.size[1]).contains(&z)
                && (-64..320).contains(&y)
                && value.is_finite(),
            "aquifer sample outside chunk or nonfinite density",
        )?;
        self.compute_in_bounds(density, x, y, z, value)
    }
    #[inline]
    pub(super) fn compute_in_bounds(
        &mut self,
        density: &mut DensityCursor<'_>,
        x: i32,
        y: i32,
        z: i32,
        value: f32,
    ) -> AssetResult<AquiferSample> {
        if !value.is_finite() {
            return Err(invalid("aquifer sample outside chunk or nonfinite density"));
        }
        if value > 0.0 {
            return Ok(AquiferSample::solid());
        }
        let global = self.global(y).at(y, self.air);
        if y > self.skip_above || global == self.lava {
            return Ok(AquiferSample::fluid(global, false));
        }
        let base_x = (x - 5) >> 4;
        let base_y = (y + 1).div_euclid(12);
        let base_z = (z - 5) >> 4;
        let (mut d0, mut d1, mut d2, mut d3) = (i32::MAX, i32::MAX, i32::MAX, i32::MAX);
        let (mut g0, mut g1, mut g2, mut g3) = ([0i32; 3], [0i32; 3], [0i32; 3], [0i32; 3]);
        for dx in 0..=1 {
            let gx = base_x + dx;
            for dy in -1..=1 {
                let gy = base_y + dy;
                for dz in 0..=1 {
                    let grid = [gx, gy, base_z + dz];
                    let pos = self.position(grid);
                    let a = pos[0] - x;
                    let b = pos[1] - y;
                    let c = pos[2] - z;
                    let d = a * a + b * b + c * c;
                    if d <= d3 {
                        if d <= d0 {
                            d3 = d2;
                            g3 = g2;
                            d2 = d1;
                            g2 = g1;
                            d1 = d0;
                            g1 = g0;
                            d0 = d;
                            g0 = grid;
                        } else if d <= d1 {
                            d3 = d2;
                            g3 = g2;
                            d2 = d1;
                            g2 = g1;
                            d1 = d;
                            g1 = grid;
                        } else if d <= d2 {
                            d3 = d2;
                            g3 = g2;
                            d2 = d;
                            g2 = grid;
                        } else {
                            d3 = d;
                            g3 = grid;
                        }
                    }
                }
            }
        }
        let a = self.status(density, g0)?;
        let sim12 = aq_similarity(d0, d1);
        let state = a.at(y, self.air);
        let flow_threshold = aq_similarity(10 * 10, 12 * 12);
        if sim12 <= 0.0 {
            let schedule = sim12 >= flow_threshold && a != self.status(density, g1)?;
            return Ok(AquiferSample::fluid(state, schedule));
        }
        if state == self.water && self.global(y - 1).at(y - 1, self.air) == self.lava {
            return Ok(AquiferSample::fluid(state, true));
        }
        let mut barrier = None;
        let p = [x, y, z];
        let value = f64::from(value);
        let b = self.status(density, g1)?;
        if value + sim12 * self.pressure(density, p, &mut barrier, a, b)? > 0.0 {
            return Ok(AquiferSample::solid());
        }
        let c = self.status(density, g2)?;
        let sim13 = aq_similarity(d0, d2);
        if sim13 > 0.0
            && value + sim12 * sim13 * self.pressure(density, p, &mut barrier, a, c)? > 0.0
        {
            return Ok(AquiferSample::solid());
        }
        let sim23 = aq_similarity(d1, d2);
        if sim23 > 0.0
            && value + sim12 * sim23 * self.pressure(density, p, &mut barrier, b, c)? > 0.0
        {
            return Ok(AquiferSample::solid());
        }
        let mut schedule =
            a != b || (sim23 >= flow_threshold && b != c) || (sim13 >= flow_threshold && a != c);
        if !schedule && sim13 >= flow_threshold && aq_similarity(d0, d3) >= flow_threshold {
            schedule = a != self.status(density, g3)?;
        }
        Ok(AquiferSample::fluid(state, schedule))
    }
}
