//! Hot-path material caches (ore toggle cells, 2D column noise) and biome zoom math.

use super::*;
use sha2::{Digest, Sha256};

pub(in crate::worldgen) struct OreToggleCellCache {
    pub(super) bx: i32,
    pub(super) bz: i32,
    pub(super) toggle_src: usize,
    pub(super) states: [u8; 768],
}
impl OreToggleCellCache {
    pub(in crate::worldgen) fn new() -> Self {
        Self {
            bx: 0,
            bz: 0,
            toggle_src: usize::MAX,
            states: [0u8; 768],
        }
    }
    #[inline]
    pub(in crate::worldgen) fn reset_chunk(&mut self, bx: i32, bz: i32) {
        self.bx = bx;
        self.bz = bz;
        self.toggle_src = usize::MAX;
        self.states.fill(0);
    }
    #[inline]
    pub(super) fn cell_active(
        &mut self,
        d: &mut DensityCursor<'_>,
        toggle_src: DensityNodeId,
        [t_min, t_max]: [f32; 2],
        [x, y, z]: [i32; 3],
    ) -> bool {
        let lx = x - self.bx;
        let lz = z - self.bz;
        let ly = y + 64;
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..384).contains(&ly) {
            return true;
        }
        if self.toggle_src != toggle_src {
            self.toggle_src = toggle_src;
            self.states.fill(0);
        }
        let cx = (lx >> 2) as usize;
        let cz = (lz >> 2) as usize;
        let cy = (ly >> 3) as usize;
        let idx = (((cx << 2) | cz) * 48) + cy;
        let st = self.states[idx];
        if st != 0 {
            return st == 2;
        }
        let cell_x = self.bx + (cx as i32) * 4;
        let cell_y = -64 + (cy as i32) * 8;
        let cell_z = self.bz + (cz as i32) * 4;
        let c = d.cell_corners_4x8x4(toggle_src, cell_x, cell_y, cell_z);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &v in &c {
            if v < lo {
                lo = v;
            }
            if v > hi {
                hi = v;
            }
        }
        let inactive = lo >= t_min + 1.0e-4 && hi <= t_max - 1.0e-4;
        self.states[idx] = if inactive { 1 } else { 2 };
        !inactive
    }
}

pub(in crate::worldgen) struct Col2dNoiseCache {
    entries: [(usize, f64); 8],
    len: usize,
}
impl Col2dNoiseCache {
    #[inline]
    pub(in crate::worldgen) fn new() -> Self {
        Self {
            entries: [(0, 0.0); 8],
            len: 0,
        }
    }
    #[inline]
    pub(in crate::worldgen) fn clear(&mut self) {
        self.len = 0;
    }
    #[inline]
    pub(super) fn get_or_sample(
        &mut self,
        noises: &[NamedWorldgenNoise],
        noise_idx: usize,
        x: i32,
        z: i32,
    ) -> f64 {
        if let Some(&(_, v)) = self.entries[..self.len]
            .iter()
            .find(|(idx, _)| *idx == noise_idx)
        {
            return v;
        }
        let v = f64::from(noises[noise_idx].sample(f64::from(x), 0.0, f64::from(z)));
        if self.len < self.entries.len() {
            self.entries[self.len] = (noise_idx, v);
            self.len += 1;
        }
        v
    }
}

pub(in crate::worldgen) struct MaterialEvalScratch {
    pub ore_toggle: OreToggleCellCache,
    pub col_2d_noise: Col2dNoiseCache,
}
impl MaterialEvalScratch {
    pub(in crate::worldgen) fn new() -> Self {
        Self {
            ore_toggle: OreToggleCellCache::new(),
            col_2d_noise: Col2dNoiseCache::new(),
        }
    }
}

pub(in crate::worldgen) struct FastMaterialPoint {
    pub pos: [i32; 3],
    pub above: i32,
    pub below: i32,
    pub water_height: i32,
    pub surface_depth: i32,
    pub secondary: f64,
    pub min_surface: i32,
    pub gradient_x: i32,
    pub gradient_z: i32,
    pub biome_idx: Option<usize>,
    pub interior_biome_mask: u128,
    pub interior_has_extra: bool,
    pub in_interior: bool,
}

pub(in crate::worldgen) fn biome_zoom_seed(seed: i64) -> i64 {
    let bytes = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}
pub(in crate::worldgen) fn biome_zoom_corner(seed: i64, p: [i32; 3]) -> [i32; 3] {
    fn mix(s: i64, n: i64) -> i64 {
        s.wrapping_mul(
            s.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        )
        .wrapping_add(n)
    }
    fn fiddle(s: i64) -> f64 {
        (f64::from(((s >> 24).rem_euclid(1024)) as i32) / 1024.0 - 0.5) * 0.9
    }
    let shifted = p.map(|v| v.wrapping_sub(2));
    let base = shifted.map(|v| v >> 2);
    let frac = shifted.map(|v| f64::from(v & 3) / 4.0);
    let mut best = base;
    let mut distance = f64::INFINITY;
    for i in 0..8 {
        let bit = [(i >> 2) & 1, (i >> 1) & 1, i & 1];
        let corner: [i32; 3] = std::array::from_fn(|j| base[j] + bit[j]);
        let mut s = seed;
        for _ in 0..2 {
            for c in corner {
                s = mix(s, i64::from(c));
            }
        }
        let jitter_x = fiddle(s);
        s = mix(s, seed);
        let jitter_y = fiddle(s);
        s = mix(s, seed);
        let jitter_z = fiddle(s);
        let dx = frac[0] - f64::from(bit[0]) + jitter_x;
        let dy = frac[1] - f64::from(bit[1]) + jitter_y;
        let dz = frac[2] - f64::from(bit[2]) + jitter_z;
        let d = dz * dz + dy * dy + dx * dx;
        if d < distance {
            distance = d;
            best = corner;
        }
    }
    best
}
