//! Hot-path material caches (ore toggle cells, 2D column noise) and biome zoom math.

use super::*;
use sha2::{Digest, Sha256};

struct OreToggleSlot {
    key: (usize, u32, u32, i8),
    states: [u8; 768],
}

pub(in crate::worldgen) struct OreToggleCellCache {
    pub(super) bx: i32,
    pub(super) bz: i32,
    slots: Vec<OreToggleSlot>,
}
impl OreToggleCellCache {
    pub(in crate::worldgen) fn new() -> Self {
        Self {
            bx: 0,
            bz: 0,
            slots: Vec::with_capacity(4),
        }
    }
    #[inline]
    pub(in crate::worldgen) fn reset_chunk(&mut self, bx: i32, bz: i32) {
        self.bx = bx;
        self.bz = bz;
        for slot in &mut self.slots {
            slot.key = (usize::MAX, 0, 0, 0);
            slot.states.fill(0);
        }
    }
    #[inline]
    pub(super) fn cell_active(
        &mut self,
        d: &mut DensityCursor<'_>,
        toggle_src: DensityNodeId,
        [t_min, t_max]: [f32; 2],
        toggle_sign: i8,
        ridge_interps: Option<(DensityNodeId, DensityNodeId, f32)>,
        [x, y, z]: [i32; 3],
    ) -> bool {
        let lx = x - self.bx;
        let lz = z - self.bz;
        let ly = y + 64;
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..384).contains(&ly) {
            return true;
        }
        let key = (toggle_src, t_min.to_bits(), t_max.to_bits(), toggle_sign);
        let slot_idx = if let Some(i) = self.slots.iter().position(|s| s.key == key) {
            i
        } else if let Some(i) = self.slots.iter().position(|s| s.key.0 == usize::MAX) {
            self.slots[i].key = key;
            i
        } else {
            self.slots.push(OreToggleSlot {
                key,
                states: [0u8; 768],
            });
            self.slots.len() - 1
        };
        let cx = (lx >> 2) as usize;
        let cz = (lz >> 2) as usize;
        let cy = (ly >> 3) as usize;
        let idx = (((cx << 2) | cz) * 48) + cy;
        let st = self.slots[slot_idx].states[idx];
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
        let mut inactive = match toggle_sign {
            1 => hi <= t_max - 1.0e-4,
            -1 => lo >= t_min + 1.0e-4,
            _ => lo >= t_min + 1.0e-4 && hi <= t_max - 1.0e-4,
        };
        if !inactive && let Some((ra, rb, lim)) = ridge_interps {
            let ca = d.cell_corners_4x8x4(ra, cell_x, cell_y, cell_z);
            let mut alo = f32::INFINITY;
            let mut ahi = f32::NEG_INFINITY;
            for &v in &ca {
                if v < alo {
                    alo = v;
                }
                if v > ahi {
                    ahi = v;
                }
            }
            if alo > lim + 1.0e-4 || ahi < -lim - 1.0e-4 {
                inactive = true;
            } else {
                let cb = d.cell_corners_4x8x4(rb, cell_x, cell_y, cell_z);
                let mut blo = f32::INFINITY;
                let mut bhi = f32::NEG_INFINITY;
                for &v in &cb {
                    if v < blo {
                        blo = v;
                    }
                    if v > bhi {
                        bhi = v;
                    }
                }
                if blo > lim + 1.0e-4 || bhi < -lim - 1.0e-4 {
                    inactive = true;
                }
            }
        }
        self.slots[slot_idx].states[idx] = if inactive { 1 } else { 2 };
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
        for &(id, val) in &self.entries[..self.len] {
            if id == noise_idx {
                return val;
            }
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
