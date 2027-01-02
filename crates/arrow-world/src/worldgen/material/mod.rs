mod cache;
mod compile;
mod eval;

use super::*;
pub(in crate::worldgen) use compile::material_block;
use compile::{LegacyBiomeTemperatures, MaterialRuleNode};
use std::collections::BTreeMap;

pub(in crate::worldgen) use cache::{
    FastMaterialPoint, MaterialEvalScratch, biome_zoom_corner, biome_zoom_seed,
};

#[derive(Debug)]
pub struct DimensionMaterialProgram {
    pub(in crate::worldgen) root: MaterialRuleNode,
    pub(in crate::worldgen) random: DimensionRandomFactory,
    pub(in crate::worldgen) noise_ids: BTreeMap<String, usize>,
    pub(in crate::worldgen) noises_vec: Vec<NamedWorldgenNoise>,
    pub(in crate::worldgen) biome_ids: BTreeMap<String, usize>,
    pub(in crate::worldgen) biome_defs: Vec<BiomeDefinition>,
    pub(in crate::worldgen) clay_bands_noise: Option<usize>,
    pub(in crate::worldgen) surface_noise: Option<usize>,
    pub(in crate::worldgen) secondary_noise: Option<usize>,
    pub(in crate::worldgen) bands: [u32; 192],
    pub(in crate::worldgen) ore_random: DimensionRandomFactory,
    pub(in crate::worldgen) temperature: LegacyBiomeTemperatures,
    pub(in crate::worldgen) sea: i32,
    pub(in crate::worldgen) ice: u32,
    pub(in crate::worldgen) snow: u32,
    pub(in crate::worldgen) overworld_fast: Option<OverworldFastUnderground>,
}

#[derive(Debug, Clone)]
pub(in crate::worldgen) struct OverworldFastUnderground {
    pub(in crate::worldgen) bedrock_true_y: i32,
    pub(in crate::worldgen) bedrock_false_y: i32,
    pub(in crate::worldgen) bedrock_rng: DimensionRandomFactory,
    pub(in crate::worldgen) bedrock_block: u32,
    pub(in crate::worldgen) deepslate_true_y: i32,
    pub(in crate::worldgen) deepslate_false_y: i32,
    pub(in crate::worldgen) deepslate_rng: DimensionRandomFactory,
    pub(in crate::worldgen) deepslate_block: u32,
    pub(in crate::worldgen) sulfur_mask: u128,
    pub(in crate::worldgen) sulfur_has_extra: bool,
    pub(in crate::worldgen) ore_y_min: i32,
    pub(in crate::worldgen) ore_y_max: i32,
}

/// Actual MaterialRuleContext column and point quantities. Use the sampled
/// biome and the current dimension's heightmap/solid-depth/fluid data.
/// water_height=i32::MIN means there is no fluid above the point.
#[derive(Debug)]
pub struct DimensionMaterialPoint<'a> {
    pub pos: [i32; 3],
    pub above: i32,
    pub below: i32,
    pub water_height: i32,
    pub surface_depth: i32,
    pub secondary: f64,
    pub min_surface: i32,
    pub gradient_x: i32,
    pub gradient_z: i32,
    pub biome: &'a str,
}
pub(in crate::worldgen) type MaterialProgram = DimensionMaterialProgram;

impl DimensionMaterialProgram {
    #[inline(always)]
    pub(in crate::worldgen) fn biome_idx(&self, name: &str) -> Option<usize> {
        self.biome_ids.get(name).copied()
    }
    pub(in crate::worldgen) fn noise(&self, id: &str, x: f64, y: f64, z: f64) -> AssetResult<f32> {
        let idx = *self
            .noise_ids
            .get(id)
            .ok_or_else(|| invalid(format!("missing seeded material noise {id}")))?;
        Ok(self.noises_vec[idx].sample(x, y, z))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn surface_noise_sample(
        &self,
        x: f64,
        y: f64,
        z: f64,
    ) -> AssetResult<f32> {
        let idx = self
            .surface_noise
            .ok_or_else(|| invalid("missing seeded material noise minecraft:surface"))?;
        Ok(self.noises_vec[idx].sample(x, y, z))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn secondary_noise_sample(
        &self,
        x: f64,
        y: f64,
        z: f64,
    ) -> AssetResult<f32> {
        let idx = self
            .secondary_noise
            .ok_or_else(|| invalid("missing seeded material noise minecraft:surface_secondary"))?;
        Ok(self.noises_vec[idx].sample(x, y, z))
    }
    pub fn surface_depth(&self, x: i32, z: i32) -> AssetResult<i32> {
        Ok(
            (f64::from(self.surface_noise_sample(f64::from(x), 0.0, f64::from(z))?) * 2.75
                + 3.0
                + self.random.at(x, 0, z).next_double() * 0.25) as i32,
        )
    }
    pub fn surface_secondary(&self, x: i32, z: i32) -> AssetResult<f64> {
        Ok(f64::from(self.secondary_noise_sample(
            f64::from(x),
            0.0,
            f64::from(z),
        )?))
    }
    pub fn min_surface_level(
        &self,
        d: &mut DensityCursor<'_>,
        x: i32,
        z: i32,
        surface_depth: i32,
    ) -> AssetResult<i32> {
        let level = d.chunk_surface_level(x, z);
        checked(level.is_finite(), "nonfinite preliminary surface")?;
        (level.floor() as i32)
            .checked_add(surface_depth)
            .and_then(|y| y.checked_sub(8))
            .ok_or_else(|| invalid("minimum surface overflow"))
    }
    pub fn sample_column_point(
        &self,
        assets: &WorldgenAssets,
        d: &mut DensityCursor<'_>,
        point: &DimensionMaterialPoint<'_>,
    ) -> AssetResult<Option<u32>> {
        let biome_idx = self.biome_ids.get(point.biome).copied();
        checked(
            point.secondary.is_finite()
                && assets.biomes.contains_key(point.biome)
                && biome_idx.is_some(),
            "invalid material point",
        )?;
        let idx = biome_idx.unwrap();
        let mut fast = FastMaterialPoint {
            pos: point.pos,
            above: point.above,
            below: point.below,
            water_height: point.water_height,
            surface_depth: point.surface_depth,
            secondary: point.secondary,
            min_surface: point.min_surface,
            gradient_x: point.gradient_x,
            gradient_z: point.gradient_z,
            biome_idx: Some(idx),
            interior_biome_mask: 0,
            interior_has_extra: false,
            in_interior: false,
        };
        self.eval_lazy(&self.root, &mut fast, d, &mut |_| Ok(idx))
    }
}
