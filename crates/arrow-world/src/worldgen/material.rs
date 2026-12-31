use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(super) struct BiomeBitSet {
    mask: u128,
    extra: Vec<usize>,
}
impl BiomeBitSet {
    fn from_indices(indices: impl IntoIterator<Item = usize>) -> Self {
        let mut mask = 0u128;
        let mut extra = Vec::new();
        for idx in indices {
            if idx < 128 {
                mask |= 1u128 << idx;
            } else {
                extra.push(idx);
            }
        }
        extra.sort_unstable();
        extra.dedup();
        Self { mask, extra }
    }
    #[inline(always)]
    fn contains(&self, idx: usize) -> bool {
        if idx < 128 {
            (self.mask & (1u128 << idx)) != 0
        } else {
            self.extra.binary_search(&idx).is_ok()
        }
    }
}
#[derive(Debug)]
pub(super) enum MaterialConditionNode {
    AboveSurface,
    Biome(BiomeBitSet),
    Hole,
    Steep,
    Temperature,
    Noise {
        noise_idx: usize,
        min: f64,
        max: f64,
        three_d: bool,
    },
    StoneDepth {
        ceiling: bool,
        offset: i32,
        add_depth: bool,
        secondary: i32,
    },
    Water {
        add_depth: bool,
        offset: i32,
        multiplier: i32,
    },
    Y {
        add_depth: bool,
        anchor: i32,
        multiplier: i32,
    },
    Vertical {
        true_y: i32,
        false_y: i32,
        random: DimensionRandomFactory,
    },
    Not(Box<MaterialConditionNode>),
}
#[derive(Debug)]
pub(super) enum MaterialRuleNode {
    Block(u32),
    Bands,
    Sequence(Vec<MaterialRuleNode>),
    Conditional {
        condition: MaterialConditionNode,
        rule: Box<MaterialRuleNode>,
    },
    Ore {
        density: String,
        richness: String,
        gap: String,
        raw_chance: f32,
        ore: u32,
        raw: u32,
        filler: u32,
    },
}
#[derive(Debug)]
pub(super) struct MaterialCompiler<'a> {
    assets: &'a WorldgenAssets,
    biome_ids: &'a BTreeMap<String, usize>,
    noise_ids: &'a BTreeMap<String, usize>,
    random: DimensionRandomFactory,
    min_y: i32,
    height: i32,
    visiting: BTreeSet<(String, String)>,
}
pub(super) fn material_block(assets: &WorldgenAssets, name: &Value) -> AssetResult<u32> {
    if name.is_string() {
        return json_default_state(name, &assets.transforms);
    }
    let o = object(name)?;
    let id = id(get(o, "id")?)?;
    let mut properties = BTreeMap::new();
    if let Some(v) = o.get("properties") {
        for (k, v) in object(v)? {
            properties.insert(k.clone(), string(v)?);
        }
    }
    assets
        .transforms
        .resolve_exact(&crate::block_props::ExactBlockState {
            name: id,
            properties,
        })
        .ok_or_else(|| invalid("material result block state absent from pinned registry"))
}
impl MaterialCompiler<'_> {
    fn get_ref(&self, registry: &str, name: &str) -> AssetResult<&Value> {
        self.assets
            .registries
            .get(registry)
            .and_then(|r| r.get(name))
            .ok_or_else(|| invalid(format!("missing {registry} reference {name}")))
    }
    fn anchor(&self, v: &Value) -> AssetResult<i32> {
        let o = object(v)?;
        checked(o.len() == 1, "vertical anchor must have a single key")?;
        if let Some(n) = o.get("absolute") {
            int(n)
        } else if let Some(n) = o.get("above_bottom") {
            self.min_y
                .checked_add(int(n)?)
                .ok_or_else(|| invalid("anchor overflow"))
        } else if let Some(n) = o.get("below_top") {
            (self.min_y + self.height - 1)
                .checked_sub(int(n)?)
                .ok_or_else(|| invalid("anchor overflow"))
        } else {
            Err(invalid("unknown vertical anchor"))
        }
    }
    fn condition(&mut self, v: &Value) -> AssetResult<MaterialConditionNode> {
        if v.is_string() {
            let name = id(v)?;
            let key = ("material_condition".to_owned(), name.clone());
            checked(
                self.visiting.insert(key.clone()),
                "material condition reference cycle",
            )?;
            let value = self.get_ref("material_condition", &name)?.clone();
            let node = self.condition(&value)?;
            self.visiting.remove(&key);
            return Ok(node);
        }
        let o = object(v)?;
        let t = id(get(o, "type")?)?;
        let n = |k| int(get(o, k)?);
        let b = |k| boolean(get(o, k)?);
        Ok(match t.as_str() {
            "minecraft:above_preliminary_surface" => MaterialConditionNode::AboveSurface,
            "minecraft:temperature" => MaterialConditionNode::Temperature,
            "minecraft:hole" => MaterialConditionNode::Hole,
            "minecraft:steep" => MaterialConditionNode::Steep,
            "minecraft:biome" => {
                let holder = holder_set(get(o, "biome_is")?)?;
                let ids = match holder {
                    HolderSet::Ids(ids) => ids,
                    HolderSet::Tag(tag) => self
                        .assets
                        .biome_tags
                        .get(tag.strip_prefix('#').unwrap_or(&tag))
                        .ok_or_else(|| invalid(format!("missing material biome tag {tag}")))?
                        .iter()
                        .cloned()
                        .collect(),
                };
                let mut resolved = Vec::with_capacity(ids.len());
                for name in &ids {
                    let idx = *self
                        .biome_ids
                        .get(name)
                        .ok_or_else(|| invalid("material condition unknown biome"))?;
                    resolved.push(idx);
                }
                MaterialConditionNode::Biome(BiomeBitSet::from_indices(resolved))
            }
            "minecraft:noise_threshold" => {
                let noise = id(get(o, "noise")?)?;
                let noise_idx = *self
                    .noise_ids
                    .get(&noise)
                    .ok_or_else(|| invalid("unknown material noise"))?;
                MaterialConditionNode::Noise {
                    noise_idx,
                    min: num(get(o, "min_threshold")?)?,
                    max: num(get(o, "max_threshold")?)?,
                    three_d: o.get("is_3d").map(boolean).transpose()?.unwrap_or(false),
                }
            }
            "minecraft:stone_depth" => {
                let ceiling = match strv(get(o, "surface_type")?)? {
                    "floor" => false,
                    "ceiling" => true,
                    other => return Err(invalid(format!("invalid stone depth surface {other}"))),
                };
                MaterialConditionNode::StoneDepth {
                    ceiling,
                    offset: n("offset")?,
                    add_depth: b("add_surface_depth")?,
                    secondary: n("secondary_depth_range")?,
                }
            }
            "minecraft:water" => MaterialConditionNode::Water {
                add_depth: b("add_stone_depth")?,
                offset: n("offset")?,
                multiplier: n("surface_depth_multiplier")?,
            },
            "minecraft:y_above" => MaterialConditionNode::Y {
                add_depth: b("add_stone_depth")?,
                anchor: self.anchor(get(o, "anchor")?)?,
                multiplier: n("surface_depth_multiplier")?,
            },
            "minecraft:vertical_gradient" => {
                let true_y = self.anchor(get(o, "true_at_and_below")?)?;
                let false_y = self.anchor(get(o, "false_at_and_above")?)?;
                let name = id(get(o, "random_name")?)?;
                MaterialConditionNode::Vertical {
                    true_y,
                    false_y,
                    random: self.random.named_factory(&name),
                }
            }
            "minecraft:not" => {
                MaterialConditionNode::Not(Box::new(self.condition(get(o, "invert")?)?))
            }
            other => return Err(invalid(format!("unknown material condition {other}"))),
        })
    }
    fn rule(&mut self, v: &Value) -> AssetResult<MaterialRuleNode> {
        if v.is_string() {
            let name = id(v)?;
            let key = ("material_rule".to_owned(), name.clone());
            checked(
                self.visiting.insert(key.clone()),
                "material rule reference cycle",
            )?;
            let value = self.get_ref("material_rule", &name)?.clone();
            let rule = self.rule(&value)?;
            self.visiting.remove(&key);
            return Ok(rule);
        }
        let o = object(v)?;
        let t = id(get(o, "type")?)?;
        Ok(match t.as_str() {
            "minecraft:block" => {
                MaterialRuleNode::Block(material_block(self.assets, get(o, "result_state")?)?)
            }
            "minecraft:bandlands" => MaterialRuleNode::Bands,
            "minecraft:sequence" => MaterialRuleNode::Sequence(
                arr(get(o, "sequence")?)?
                    .iter()
                    .map(|r| self.rule(r))
                    .collect::<AssetResult<Vec<_>>>()?,
            ),
            "minecraft:condition" => MaterialRuleNode::Conditional {
                condition: self.condition(get(o, "if_true")?)?,
                rule: Box::new(self.rule(get(o, "then_run")?)?),
            },
            "minecraft:ore_vein" => {
                let density = id(get(o, "density")?)?;
                let richness = id(get(o, "richness")?)?;
                let gap = id(get(o, "filler_gap")?)?;
                for name in [&density, &richness, &gap] {
                    checked(
                        self.assets.densities.contains_key(name),
                        "material ore density reference absent",
                    )?;
                }
                let raw_chance = density_float(num(get(o, "raw_ore_chance")?)?)?;
                checked(
                    (0.0..=1.0).contains(&raw_chance),
                    "ore raw chance outside codec",
                )?;
                MaterialRuleNode::Ore {
                    density,
                    richness,
                    gap,
                    raw_chance,
                    ore: material_block(self.assets, get(o, "ore_block")?)?,
                    raw: material_block(self.assets, get(o, "raw_ore_block")?)?,
                    filler: material_block(self.assets, get(o, "filler_block")?)?,
                }
            }
            other => return Err(invalid(format!("unknown material rule {other}"))),
        })
    }
}
#[derive(Debug)]
pub(super) struct LegacyBiomeTemperatures {
    temperature: EndIslandNoise,
    info: EndIslandNoise,
    frozen: [EndIslandNoise; 3],
}
impl LegacyBiomeTemperatures {
    fn new() -> Self {
        let mut frozen = EndIslandNoise::legacy_state(3456);
        Self {
            temperature: EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(1234)),
            info: EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(2345)),
            frozen: std::array::from_fn(|_| EndIslandNoise::from_legacy_state(&mut frozen)),
        }
    }
    pub(super) fn temperature(
        &self,
        biome: &BiomeDefinition,
        x: i32,
        y: i32,
        z: i32,
        sea: i32,
    ) -> AssetResult<f32> {
        let mut v = biome.temperature as f32;
        match biome.temperature_modifier.as_deref() {
            None | Some("none") => {}
            Some("frozen") => {
                let fx = f64::from(x);
                let fz = f64::from(z);
                let mut f = 0.0f32;
                for (i, n) in self.frozen.iter().enumerate() {
                    let freq = [1.0, 0.5, 0.25][i];
                    let amp = [0.14285715f32, 0.2857143f32, 0.5714286f32][i];
                    f += amp * n.simplex(fx * 0.05 * freq, fz * 0.05 * freq);
                }
                if f64::from(f * 7.0) + f64::from(self.info.simplex(fx * 0.2, fz * 0.2)) < 0.3
                    && self.info.simplex(fx * 0.09, fz * 0.09) < 0.8
                {
                    v = 0.2;
                }
            }
            Some(other) => {
                return Err(invalid(format!(
                    "unknown biome temperature modifier {other}"
                )));
            }
        }
        let threshold = sea + 17;
        if y > threshold {
            let n = self
                .temperature
                .simplex(f64::from(x as f32 / 8.0), f64::from(z as f32 / 8.0))
                * 8.0;
            v -= (n + y as f32 - threshold as f32) * 0.05 / 40.0;
        }
        Ok(v)
    }
}
#[derive(Debug)]
pub struct DimensionMaterialProgram {
    pub(super) root: MaterialRuleNode,
    pub(super) random: DimensionRandomFactory,
    pub(super) noise_ids: BTreeMap<String, usize>,
    pub(super) noises_vec: Vec<NamedWorldgenNoise>,
    pub(super) biome_ids: BTreeMap<String, usize>,
    pub(super) biome_defs: Vec<BiomeDefinition>,
    pub(super) clay_bands_noise: Option<usize>,
    pub(super) surface_noise: Option<usize>,
    pub(super) secondary_noise: Option<usize>,
    pub(super) bands: [u32; 192],
    pub(super) ore_random: DimensionRandomFactory,
    pub(super) temperature: LegacyBiomeTemperatures,
    pub(super) sea: i32,
    pub(super) ice: u32,
    pub(super) snow: u32,
}
pub(super) struct FastMaterialPoint {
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
pub(super) type MaterialProgram = DimensionMaterialProgram;
impl DimensionMaterialProgram {
    pub(super) fn from_assets(assets: &WorldgenAssets, seed: i64) -> AssetResult<Self> {
        Self::for_dimension(assets, "minecraft:overworld", seed)
    }
    /// Compile the pinned dimension's material rule registry. Vertical
    /// anchors use noise generation height, not the dimension's physical
    /// storage height (Nether/End physically 256; noise 128).
    pub fn for_dimension(
        assets: &WorldgenAssets,
        noise_settings_id: &str,
        seed: i64,
    ) -> AssetResult<Self> {
        let settings = assets
            .noise_settings
            .get(noise_settings_id)
            .ok_or_else(|| invalid(format!("missing material settings {noise_settings_id}")))?;
        let random = DimensionRandomFactory::from_world_seed(seed, settings.legacy_random_source);
        let mut biome_ids = BTreeMap::new();
        let mut biome_defs = Vec::with_capacity(assets.biomes.len());
        for (name, def) in &assets.biomes {
            let idx = biome_defs.len();
            biome_ids.insert(name.clone(), idx);
            biome_defs.push(def.clone());
        }
        let mut noise_ids = BTreeMap::new();
        let mut noises_vec = Vec::with_capacity(assets.noises.len());
        for id in assets.noises.keys() {
            let idx = noises_vec.len();
            noise_ids.insert(id.clone(), idx);
            noises_vec.push(NamedWorldgenNoise::from_dimension_assets(
                assets, random, id, None,
            )?);
        }
        let mut compiler = MaterialCompiler {
            assets,
            biome_ids: &biome_ids,
            noise_ids: &noise_ids,
            random,
            min_y: settings.min_y,
            height: settings.height,
            visiting: BTreeSet::new(),
        };
        let root = compiler.rule(&settings.material_rule)?;
        let block =
            |name: &str| material_block(assets, &Value::String(format!("minecraft:{name}")));
        let mut bands = [block("terracotta")?; 192];
        let orange = block("orange_terracotta")?;
        let white = block("white_terracotta")?;
        let light_gray = block("light_gray_terracotta")?;
        let mut rng = random.random_for_hash("minecraft:clay_bands");
        let mut i = 0usize;
        while i < bands.len() {
            i += rng.bounded_nonzero(5) as usize + 1;
            if i < bands.len() {
                bands[i] = orange;
            }
            i += 1;
        }
        for (min, state) in [
            (1, block("yellow_terracotta")?),
            (2, block("brown_terracotta")?),
            (1, block("red_terracotta")?),
        ] {
            let count = 6 + rng.bounded_nonzero(10);
            for _ in 0..count {
                let width = min + rng.bounded_nonzero(3) as usize;
                let start = rng.bounded_nonzero(bands.len() as u32) as usize;
                let len = bands.len();
                bands[start..(start + width).min(len)].fill(state);
            }
        }
        let count = 9 + rng.bounded_nonzero(7);
        let mut i = 0usize;
        for _ in 0..count {
            if i >= bands.len() {
                break;
            }
            bands[i] = white;
            if i > 1 && rng.next_long() & 1 != 0 {
                bands[i - 1] = light_gray;
            }
            if i + 1 < bands.len() && rng.next_long() & 1 != 0 {
                bands[i + 1] = light_gray;
            }
            i += 4 + rng.bounded_nonzero(16) as usize;
        }
        let clay_bands_noise = noise_ids.get("minecraft:clay_bands_offset").copied();
        let surface_noise = noise_ids.get("minecraft:surface").copied();
        let secondary_noise = noise_ids.get("minecraft:surface_secondary").copied();
        Ok(Self {
            root,
            random,
            noise_ids,
            noises_vec,
            biome_ids,
            biome_defs,
            clay_bands_noise,
            surface_noise,
            secondary_noise,
            bands,
            ore_random: random.named_factory("minecraft:ore"),
            temperature: LegacyBiomeTemperatures::new(),
            sea: settings.sea_level,
            ice: block("packed_ice")?,
            snow: block("snow_block")?,
        })
    }
    #[inline(always)]
    pub(super) fn biome_idx(&self, name: &str) -> Option<usize> {
        self.biome_ids.get(name).copied()
    }
    pub(super) fn noise(&self, id: &str, x: f64, y: f64, z: f64) -> AssetResult<f32> {
        let idx = *self
            .noise_ids
            .get(id)
            .ok_or_else(|| invalid(format!("missing seeded material noise {id}")))?;
        Ok(self.noises_vec[idx].sample(x, y, z))
    }
    #[inline(always)]
    pub(super) fn surface_noise_sample(&self, x: f64, y: f64, z: f64) -> AssetResult<f32> {
        let idx = self
            .surface_noise
            .ok_or_else(|| invalid("missing seeded material noise minecraft:surface"))?;
        Ok(self.noises_vec[idx].sample(x, y, z))
    }
    #[inline(always)]
    pub(super) fn secondary_noise_sample(&self, x: f64, y: f64, z: f64) -> AssetResult<f32> {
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
        };
        self.eval_lazy(&self.root, &mut fast, d, &mut |_| Ok(idx))
    }
    #[inline]
    fn resolve_biome_idx<F>(
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        resolve_biome: &mut F,
    ) -> AssetResult<usize>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        if let Some(idx) = point.biome_idx {
            return Ok(idx);
        }
        let idx = resolve_biome(d)?;
        point.biome_idx = Some(idx);
        Ok(idx)
    }
    fn condition_lazy<F>(
        &self,
        condition: &MaterialConditionNode,
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        resolve_biome: &mut F,
    ) -> AssetResult<bool>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        let [x, y, z] = point.pos;
        Ok(match condition {
            MaterialConditionNode::AboveSurface => y >= point.min_surface,
            MaterialConditionNode::Biome(set) => {
                let idx = Self::resolve_biome_idx(point, d, resolve_biome)?;
                set.contains(idx)
            }
            MaterialConditionNode::Hole => point.surface_depth <= 0,
            MaterialConditionNode::Steep => point.gradient_x <= -4 || point.gradient_z >= 4,
            MaterialConditionNode::Temperature => {
                let idx = Self::resolve_biome_idx(point, d, resolve_biome)?;
                self.temperature
                    .temperature(&self.biome_defs[idx], x, y, z, self.sea)?
                    < 0.15
            }
            MaterialConditionNode::Noise {
                noise_idx,
                min,
                max,
                three_d,
            } => {
                let v = f64::from(self.noises_vec[*noise_idx].sample(
                    f64::from(x),
                    if *three_d { f64::from(y) } else { 0.0 },
                    f64::from(z),
                ));
                v >= *min && v <= *max
            }
            MaterialConditionNode::StoneDepth {
                ceiling,
                offset,
                add_depth,
                secondary,
            } => {
                let d_val = if *ceiling { point.below } else { point.above };
                let depth = if *add_depth { point.surface_depth } else { 0 };
                let extra = if *secondary == 0 {
                    0
                } else {
                    ((point.secondary + 1.0) / 2.0 * f64::from(*secondary)) as i32
                };
                d_val <= 1 + offset + depth + extra
            }
            MaterialConditionNode::Water {
                add_depth,
                offset,
                multiplier,
            } => {
                point.water_height == i32::MIN
                    || y + (if *add_depth { point.above } else { 0 })
                        >= point.water_height + offset + point.surface_depth * multiplier
            }
            MaterialConditionNode::Y {
                add_depth,
                anchor,
                multiplier,
            } => {
                y + (if *add_depth { point.above } else { 0 })
                    >= anchor + point.surface_depth * multiplier
            }
            MaterialConditionNode::Vertical {
                true_y,
                false_y,
                random,
            } => {
                if y <= *true_y {
                    true
                } else if y >= *false_y {
                    false
                } else {
                    let prob = 1.0 - (f64::from(y - true_y) / f64::from(false_y - true_y));
                    f64::from(random.at(x, y, z).next_float()) < prob
                }
            }
            MaterialConditionNode::Not(inner) => {
                !self.condition_lazy(inner, point, d, resolve_biome)?
            }
        })
    }
    pub(super) fn eval_lazy<F>(
        &self,
        rule: &MaterialRuleNode,
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        resolve_biome: &mut F,
    ) -> AssetResult<Option<u32>>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        let [x, y, z] = point.pos;
        Ok(match rule {
            MaterialRuleNode::Block(id) => Some(*id),
            MaterialRuleNode::Bands => {
                let idx = self.clay_bands_noise.ok_or_else(|| {
                    invalid("missing seeded material noise minecraft:clay_bands_offset")
                })?;
                let n = self.noises_vec[idx].sample(f64::from(x), 0.0, f64::from(z)) * 4.0;
                let offset = (f64::from(n) + 0.5).floor() as i32;
                Some(self.bands[(y + offset).rem_euclid(self.bands.len() as i32) as usize])
            }
            MaterialRuleNode::Sequence(rules) => {
                for r in rules {
                    if let Some(state) = self.eval_lazy(r, point, d, resolve_biome)? {
                        return Ok(Some(state));
                    }
                }
                None
            }
            MaterialRuleNode::Conditional { condition, rule } => {
                if self.condition_lazy(condition, point, d, resolve_biome)? {
                    self.eval_lazy(rule, point, d, resolve_biome)?
                } else {
                    None
                }
            }
            MaterialRuleNode::Ore {
                density,
                richness,
                gap,
                raw_chance,
                ore,
                raw,
                filler,
            } => {
                let q = d.named(density, x, y, z)?;
                if q <= 0.0 {
                    None
                } else {
                    let mut rng = self.ore_random.at(x, y, z);
                    if rng.next_float() > q {
                        None
                    } else if rng.next_float() < d.named(richness, x, y, z)?
                        && d.named(gap, x, y, z)? < 0.0
                    {
                        Some(if rng.next_float() < *raw_chance {
                            *raw
                        } else {
                            *ore
                        })
                    } else {
                        Some(*filler)
                    }
                }
            }
        })
    }
}

pub(super) fn biome_zoom_seed(seed: i64) -> i64 {
    let bytes = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}
pub(super) fn biome_zoom_corner(seed: i64, p: [i32; 3]) -> [i32; 3] {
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
