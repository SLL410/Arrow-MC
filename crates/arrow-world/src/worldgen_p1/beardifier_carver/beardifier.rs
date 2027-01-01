use super::super::*;
use crate::worldgen::{AssetResult, WorldgenAssets};

/// Actual 26.3 TerrainAdjustment enum serializations. "beard_thick" is
/// not a registered 26.3 identifier: the current form is beard_box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainAdaptation {
    None,
    Bury,
    BeardThin,
    BeardBox,
    Encapsulate,
}
impl TerrainAdaptation {
    pub fn from_id(s: &str) -> AssetResult<Self> {
        match s {
            "none" => Ok(Self::None),
            "bury" => Ok(Self::Bury),
            "beard_thin" => Ok(Self::BeardThin),
            "beard_box" => Ok(Self::BeardBox),
            "encapsulate" => Ok(Self::Encapsulate),
            other => Err(fail(format!("unknown terrain adaptation {other}"))),
        }
    }
    pub fn for_structure(assets: &WorldgenAssets, structure: &str) -> AssetResult<Self> {
        let s = assets
            .structures
            .get(structure)
            .ok_or_else(|| fail(format!("unknown structure {structure}")))?;
        match s.parameters.get("terrain_adaptation") {
            None => Ok(Self::None),
            Some(serde_json::Value::String(s)) => Self::from_id(s),
            Some(other) => Err(fail(format!(
                "invalid structure terrain adaptation {other}"
            ))),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardPiece {
    pub bounds: P1Box,
    pub ground_level_delta: i32,
    pub adaptation: TerrainAdaptation,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardJunction {
    pub source_x: i32,
    pub source_ground_y: i32,
    pub source_z: i32,
}
/// Exact structure-density delta in the pre-noise context. The owner must
/// supply actual starts/references (rigid pieces and their junctions) in
/// traversal order, before chunk density evaluation. WG-2 currently has no
/// public integration point to inject this result into its beardifier node.
#[derive(Debug, Clone)]
pub struct BeardifierDensity {
    pieces: Vec<BeardPiece>,
    junctions: Vec<BeardJunction>,
}
pub(in crate::worldgen_p1) fn bury(x: f32, y: f32, z: f32) -> f32 {
    let len = x * x + y * y + z * z;
    if len >= 36.0 {
        0.0
    } else {
        1.0 - len.sqrt() / 6.0
    }
}
pub(in crate::worldgen_p1) fn fast_inverse_sqrt(x: f64) -> f64 {
    let half = 0.5 * x;
    let bits = 6910469410427058090i64.wrapping_sub((x.to_bits() as i64) >> 1);
    let t = f64::from_bits(bits as u64);
    t * (1.5 - half * t * t)
}
static BEARD_KERNEL: std::sync::LazyLock<Box<[f32; 24 * 24 * 24]>> =
    std::sync::LazyLock::new(|| {
        let mut table = Box::new([0.0f32; 24 * 24 * 24]);
        for xi in 0..24usize {
            let kx = (xi as i64 - 12) as f64;
            for yi in 0..24usize {
                let ky = (yi as i64 - 12) as f64 + 0.5;
                for zi in 0..24usize {
                    let kz = (zi as i64 - 12) as f64;
                    table[(xi * 24 + yi) * 24 + zi] =
                        std::f64::consts::E.powf(-(kx * kx + ky * ky + kz * kz) / 16.0) as f32;
                }
            }
        }
        table
    });

#[inline(always)]
pub(in crate::worldgen_p1) fn beard(x: i64, y: i64, z: i64, vertical: i64) -> f32 {
    if !(-12..12).contains(&x) || !(-12..12).contains(&y) || !(-12..12).contains(&z) {
        return 0.0;
    }
    let v = vertical as f32 + 0.5;
    let xf = x as f32;
    let zf = z as f32;
    let len = xf * xf + v * v + zf * zf;
    let factor = -v * (fast_inverse_sqrt(f64::from(len / 2.0)) as f32) / 2.0;
    let idx = (((x + 12) as usize) * 24 + ((y + 12) as usize)) * 24 + ((z + 12) as usize);
    factor * BEARD_KERNEL[idx]
}
impl BeardifierDensity {
    pub fn from_actual_pieces(pieces: Vec<BeardPiece>, junctions: Vec<BeardJunction>) -> Self {
        Self { pieces, junctions }
    }
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        let [x, y, z] = [i64::from(x), i64::from(y), i64::from(z)];
        let mut result = 0.0f32;
        for p in &self.pieces {
            if matches!(p.adaptation, TerrainAdaptation::None) {
                continue;
            }
            let min = p.bounds.min.map(i64::from);
            let max = p.bounds.max_inclusive().map(i64::from);
            let away_x = 0.max(min[0] - x).max(x - max[0]);
            if away_x >= 12 {
                continue;
            }
            let away_z = 0.max(min[2] - z).max(z - max[2]);
            if away_z >= 12 {
                continue;
            }
            let ground = min[1] + i64::from(p.ground_level_delta);
            let vertical = y - ground;
            result += match p.adaptation {
                TerrainAdaptation::None => 0.0,
                TerrainAdaptation::Bury => {
                    bury(away_x as f32, vertical as f32 / 2.0, away_z as f32)
                }
                TerrainAdaptation::BeardThin => beard(away_x, vertical, away_z, vertical) * 0.8,
                TerrainAdaptation::BeardBox => {
                    beard(away_x, 0.max(ground - y).max(y - max[1]), away_z, vertical) * 0.8
                }
                TerrainAdaptation::Encapsulate => {
                    bury(
                        away_x as f32 / 2.0,
                        0.max(min[1] - y).max(y - max[1]) as f32 / 2.0,
                        away_z as f32 / 2.0,
                    ) * 0.8
                }
            };
        }
        for j in &self.junctions {
            let dy = y - i64::from(j.source_ground_y);
            result += beard(x - i64::from(j.source_x), dy, z - i64::from(j.source_z), dy) * 0.4;
        }
        result
    }
}
