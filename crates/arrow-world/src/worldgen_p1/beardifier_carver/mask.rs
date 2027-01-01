use super::super::*;
use crate::worldgen::AssetResult;

/// Column-major mask layout from official 26.3 CarvingMask, not the
/// pre-26.3 y-major mask. It is an intermediate carve geometry, not an
/// applied carver or an aquifer/replaceability receipt.
#[derive(Debug, Clone)]
pub struct P1CarvingMask {
    pub(super) chunk_x: i32,
    pub(super) chunk_z: i32,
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
