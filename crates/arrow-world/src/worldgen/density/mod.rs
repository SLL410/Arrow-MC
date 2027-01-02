mod compile;
mod eval;
mod fast_grid;

use super::*;

pub(super) use compile::density_float;
pub use eval::DensityCursor;
pub(super) use eval::DensityScratch;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type DensityNodeId = usize;
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityUnary {
    Abs,
    Cube,
    HalfNegative,
    Log,
    Negate,
    QuarterNegative,
    Reciprocal,
    Sign,
    Sqrt,
    Square,
    Squeeze,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityBinary {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Pow,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityRound {
    Ceil,
    Floor,
    Round,
    Truncate,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityShift {
    All,
    A,
    B,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityTiling {
    Clamp,
    Repeat,
    MirroredRepeat,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityDistance {
    Euclidean,
    Squared,
    Manhattan,
    Chebyshev,
}
#[derive(Debug, Clone)]
pub(super) struct DensityKnot {
    location: f32,
    derivative: f32,
    value: DensityNodeId,
}
#[derive(Debug)]
pub(super) enum CompiledDensityOp {
    Constant(f32),
    Beardifier,
    Unary(DensityUnary, DensityNodeId),
    Binary(DensityBinary, DensityNodeId, DensityNodeId),
    Round(DensityRound, DensityNodeId, DensityNodeId),
    Cache(DensityNodeId),
    Interpolate {
        input: DensityNodeId,
        cell: [i32; 3],
    },
    Clamp {
        input: DensityNodeId,
        min: f32,
        max: f32,
    },
    Range {
        input: DensityNodeId,
        min: f32,
        max: f32,
        inside: DensityNodeId,
        outside: DensityNodeId,
    },
    Intervals {
        input: DensityNodeId,
        thresholds: Vec<f32>,
        choices: Vec<DensityNodeId>,
    },
    Lerp {
        alpha: DensityNodeId,
        first: DensityNodeId,
        second: DensityNodeId,
    },
    Spline {
        coordinate: DensityNodeId,
        knots: Vec<DensityKnot>,
    },
    Gradient {
        axis: usize,
        from: i32,
        to: i32,
        start: f32,
        slope: f32,
        tiling: DensityTiling,
    },
    Slice {
        input: DensityNodeId,
        axis: usize,
        coordinate: i32,
    },
    FindTop {
        density: DensityNodeId,
        upper: DensityNodeId,
        lower: i32,
        cell: i32,
    },
    Noise {
        noise: usize,
        xz: f64,
        y: f64,
        shift: [Option<DensityNodeId>; 3],
    },
    Shift {
        noise: usize,
        mode: DensityShift,
    },
    Blended(usize),
    EndIslands,
    Distance {
        point: [i32; 3],
        metric: DensityDistance,
    },
}
#[derive(Debug)]
pub(super) struct CompiledDensityNode {
    axes: u8,
    op: CompiledDensityOp,
}
#[derive(Debug)]
pub(super) struct EndIslandNoise {
    permutation: [u8; 256],
}
impl EndIslandNoise {
    pub(super) fn legacy_state(seed: i64) -> u64 {
        (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1)
    }
    pub(super) fn legacy_next(s: &mut u64, bits: u32) -> u32 {
        *s = s.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1u64 << 48) - 1);
        (*s >> (48 - bits)) as u32
    }
    fn new(seed: i64) -> Self {
        let mut state = Self::legacy_state(seed);
        for _ in 0..17292 {
            Self::legacy_next(&mut state, 32);
        }
        Self::from_legacy_state(&mut state)
    }
    pub(super) fn from_legacy_state(state: &mut u64) -> Self {
        fn next(s: &mut u64, bits: u32) -> u32 {
            EndIslandNoise::legacy_next(s, bits)
        }
        fn bound(s: &mut u64, n: u32) -> u32 {
            if n.is_power_of_two() {
                return ((u64::from(n) * u64::from(next(s, 31))) >> 31) as u32;
            }
            loop {
                let a = next(s, 31);
                let b = a % n;
                if (a.wrapping_sub(b).wrapping_add(n - 1) as i32) >= 0 {
                    return b;
                }
            }
        }
        // SimplexNoise(..., true) still consumes three nextDouble calls,
        // although their offsets are multiplied by zero.
        for _ in 0..3 {
            next(state, 26);
            next(state, 27);
        }
        let mut permutation = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + bound(state, (256 - i) as u32) as usize;
            permutation.swap(i, j);
        }
        Self { permutation }
    }
    pub(super) fn simplex(&self, x: f64, y: f64) -> f32 {
        let f = (3.0f64.sqrt() - 1.0) * 0.5;
        let g = (3.0 - 3.0f64.sqrt()) / 6.0;
        let skew = (x + y) * f;
        let i = (x + skew).floor() as i32;
        let j = (y + skew).floor() as i32;
        let unskew = f64::from(i.wrapping_add(j)) * g;
        let a = x - (f64::from(i) - unskew);
        let b = y - (f64::from(j) - unskew);
        let (di, dj) = if a > b { (1, 0) } else { (0, 1) };
        let perm = |n: i32| i32::from(self.permutation[(n & 255) as usize]);
        let corner = |dx: i32, dy: i32, px: f64, py: f64| {
            const G: [[f64; 2]; 12] = [
                [1., 1.],
                [-1., 1.],
                [1., -1.],
                [-1., -1.],
                [1., 0.],
                [-1., 0.],
                [1., 0.],
                [-1., 0.],
                [0., 1.],
                [0., -1.],
                [0., 1.],
                [0., -1.],
            ];
            let grad = G[(perm(i + dx + perm(j + dy)) % 12) as usize];
            let t = 0.5 - px * px - py * py;
            if t < 0.0 {
                0.0
            } else {
                let q = t * t;
                q * q * (grad[0] * px + grad[1] * py)
            }
        };
        (70.0
            * (corner(0, 0, a, b)
                + corner(di, dj, a - f64::from(di) + g, b - f64::from(dj) + g)
                + corner(1, 1, a - 1.0 + 2.0 * g, b - 1.0 + 2.0 * g))) as f32
    }
    fn sample(&self, x: i32, z: i32) -> f32 {
        let x = x / 8;
        let z = z / 8;
        let (cx, cz) = (x / 2, z / 2);
        let (rx, rz) = (x % 2, z % 2);
        let mut height = -100.0f32;
        for dx in -12..=12 {
            for dz in -12..=12 {
                let ax = i64::from(cx + dx);
                let az = i64::from(cz + dz);
                if ax * ax + az * az > 4096 && self.simplex(ax as f64, az as f64) < -0.9 {
                    let scale =
                        ((ax as f32).abs() * 3439.0 + (az as f32).abs() * 147.0) % 13.0 + 9.0;
                    let px = (rx - dx * 2) as f32;
                    let pz = (rz - dz * 2) as f32;
                    height = height
                        .max((100.0 - (px * px + pz * pz).sqrt() * scale).clamp(-100.0, 80.0));
                }
            }
        }
        (height - 8.0) / 128.0
    }
}
/// Compiled fresh-terrain density graph. Legacy blending remains empty-region
/// alpha=1/offset=0; the beardifier node samples a concrete optional per-chunk
/// structure-density context. A cursor without starts retains the P0 behavior.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RouterNodeIds {
    pub(super) chunk_surface_level: DensityNodeId,
    pub(super) continents: DensityNodeId,
    pub(super) depth: DensityNodeId,
    pub(super) erosion: DensityNodeId,
    pub(super) final_density: DensityNodeId,
    pub(super) ridges: DensityNodeId,
    pub(super) temperature: DensityNodeId,
    pub(super) vegetation: DensityNodeId,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OreDensityFastGuard {
    pub(super) y_min: i32,
    pub(super) y_max: i32,
    pub(super) toggle_interp: Option<(DensityNodeId, f32, f32)>,
    /// 1 = active only when toggle >= t_max (copper), -1 = active only when toggle <= t_min (iron), 0 = both.
    pub(super) toggle_sign: i8,
    /// Optional (ridge_a_src, ridge_b_src, ridge_limit) for `limit - max(|interp(a)|, |interp(b)|) >= 0`.
    pub(super) ridge_interps: Option<(DensityNodeId, DensityNodeId, f32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AquiferNodeIds {
    pub(super) barrier: DensityNodeId,
    pub(super) exclusion: DensityNodeId,
    pub(super) fluid_level_floodedness: DensityNodeId,
    pub(super) fluid_level_spread: DensityNodeId,
    pub(super) lava: DensityNodeId,
    pub(super) surface_level: DensityNodeId,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum FinalDensityFastTop {
    Interp(DensityNodeId),
    SqueezeInterp(DensityNodeId),
    SqueezeAddBeardifier(DensityNodeId),
    OverworldNoodleBeardifier {
        terrain_input: DensityNodeId,
        noodle_toggle: DensityNodeId,
        noodle_thickness: DensityNodeId,
        noodle_ridge_a: DensityNodeId,
        noodle_ridge_b: DensityNodeId,
        noodle_min: f32,
        noodle_max: f32,
        noodle_in_range: f32,
        noodle_mul: f32,
    },
    Generic,
}

#[derive(Debug)]
pub struct CompiledDensityGraph {
    nodes: Vec<CompiledDensityNode>,
    names: BTreeMap<String, DensityNodeId>,
    router: BTreeMap<String, DensityNodeId>,
    aquifers: BTreeMap<String, DensityNodeId>,
    router_ids: RouterNodeIds,
    aquifer_ids: Option<AquiferNodeIds>,
    final_fast_top: FinalDensityFastTop,
    noises: Vec<NamedWorldgenNoise>,
    blended: Vec<BlendedTerrainNoise>,
    end: EndIslandNoise,
    noise_col49_slot: Vec<u16>,
    noise_col49_count: usize,
}
