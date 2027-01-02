use super::*;
use serde_json::Value;

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(in crate::worldgen) struct BiomeBitSet {
    pub(super) mask: u128,
    pub(super) extra: Vec<usize>,
}
impl BiomeBitSet {
    pub(super) fn from_indices(indices: impl IntoIterator<Item = usize>) -> Self {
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
    pub(super) fn contains(&self, idx: usize) -> bool {
        if idx < 128 {
            (self.mask & (1u128 << idx)) != 0
        } else {
            self.extra.binary_search(&idx).is_ok()
        }
    }
}
#[derive(Debug)]
pub(in crate::worldgen) enum MaterialConditionNode {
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
pub(in crate::worldgen) enum MaterialRuleNode {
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
        density_id: Option<DensityNodeId>,
        richness_id: Option<DensityNodeId>,
        gap_id: Option<DensityNodeId>,
        fast_guard: Option<OreDensityFastGuard>,
        raw_chance: f32,
        ore: u32,
        raw: u32,
        filler: u32,
    },
}
#[derive(Debug)]
pub(in crate::worldgen) struct MaterialCompiler<'a> {
    assets: &'a WorldgenAssets,
    biome_ids: &'a BTreeMap<String, usize>,
    noise_ids: &'a BTreeMap<String, usize>,
    random: DimensionRandomFactory,
    min_y: i32,
    height: i32,
    visiting: BTreeSet<(String, String)>,
}
pub(in crate::worldgen) fn material_block(
    assets: &WorldgenAssets,
    name: &Value,
) -> AssetResult<u32> {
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
    pub(super) fn get_ref(&self, registry: &str, name: &str) -> AssetResult<&Value> {
        self.assets
            .registries
            .get(registry)
            .and_then(|r| r.get(name))
            .ok_or_else(|| invalid(format!("missing {registry} reference {name}")))
    }
    pub(super) fn anchor(&self, v: &Value) -> AssetResult<i32> {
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
    pub(super) fn condition(&mut self, v: &Value) -> AssetResult<MaterialConditionNode> {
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
    pub(super) fn rule(&mut self, v: &Value) -> AssetResult<MaterialRuleNode> {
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
                    density_id: None,
                    richness_id: None,
                    gap_id: None,
                    fast_guard: None,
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
pub(in crate::worldgen) struct LegacyBiomeTemperatures {
    temperature: EndIslandNoise,
    info: EndIslandNoise,
    frozen: [EndIslandNoise; 3],
}
impl LegacyBiomeTemperatures {
    pub(super) fn new() -> Self {
        let mut frozen = EndIslandNoise::legacy_state(3456);
        Self {
            temperature: EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(1234)),
            info: EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(2345)),
            frozen: std::array::from_fn(|_| EndIslandNoise::from_legacy_state(&mut frozen)),
        }
    }
    pub(in crate::worldgen) fn temperature(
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

impl DimensionMaterialProgram {
    pub(in crate::worldgen) fn from_assets(
        assets: &WorldgenAssets,
        seed: i64,
    ) -> AssetResult<Self> {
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
            overworld_fast: None,
        })
    }
    pub(in crate::worldgen) fn bind_density_graph(
        &mut self,
        graph: &CompiledDensityGraph,
    ) -> AssetResult<()> {
        fn bind_node(node: &mut MaterialRuleNode, graph: &CompiledDensityGraph) -> AssetResult<()> {
            match node {
                MaterialRuleNode::Block(_) | MaterialRuleNode::Bands => Ok(()),
                MaterialRuleNode::Sequence(rules) => {
                    for r in rules {
                        bind_node(r, graph)?;
                    }
                    Ok(())
                }
                MaterialRuleNode::Conditional { rule, .. } => bind_node(rule, graph),
                MaterialRuleNode::Ore {
                    density,
                    richness,
                    gap,
                    density_id,
                    richness_id,
                    gap_id,
                    fast_guard,
                    ..
                } => {
                    let did = graph
                        .named_id(density)
                        .ok_or_else(|| invalid(format!("unknown compiled density {density}")))?;
                    let rid = graph
                        .named_id(richness)
                        .ok_or_else(|| invalid(format!("unknown compiled density {richness}")))?;
                    let gid = graph
                        .named_id(gap)
                        .ok_or_else(|| invalid(format!("unknown compiled density {gap}")))?;
                    *density_id = Some(did);
                    *richness_id = Some(rid);
                    *gap_id = Some(gid);
                    *fast_guard = graph.analyze_ore_density(did);
                    Ok(())
                }
            }
        }
        bind_node(&mut self.root, graph)?;
        self.overworld_fast = detect_overworld_fast(&self.root);
        Ok(())
    }
}

fn detect_overworld_fast(root: &MaterialRuleNode) -> Option<OverworldFastUnderground> {
    let MaterialRuleNode::Sequence(top) = root else {
        return None;
    };
    if top.len() != 5 {
        return None;
    }
    // [0]: bedrock_floor
    let MaterialRuleNode::Conditional {
        condition:
            MaterialConditionNode::Vertical {
                true_y: b_ty,
                false_y: b_fy,
                random: b_rng,
            },
        rule: b_rule,
    } = &top[0]
    else {
        return None;
    };
    let MaterialRuleNode::Block(bedrock_block) = b_rule.as_ref() else {
        return None;
    };
    // [1], [2]: ore veins
    let MaterialRuleNode::Ore {
        fast_guard: Some(g1),
        ..
    } = &top[1]
    else {
        return None;
    };
    let MaterialRuleNode::Ore {
        fast_guard: Some(g2),
        ..
    } = &top[2]
    else {
        return None;
    };
    // [3]: If AboveSurface -> surface
    let MaterialRuleNode::Conditional {
        condition: MaterialConditionNode::AboveSurface,
        ..
    } = &top[3]
    else {
        return None;
    };
    // [4]: underground Seq([If Biome(sulfur) -> ..., If Vertical(deepslate) -> Block(deepslate)])
    let MaterialRuleNode::Sequence(ug) = &top[4] else {
        return None;
    };
    if ug.len() != 2 {
        return None;
    }
    let MaterialRuleNode::Conditional {
        condition: MaterialConditionNode::Biome(sulfur_set),
        ..
    } = &ug[0]
    else {
        return None;
    };
    let MaterialRuleNode::Conditional {
        condition:
            MaterialConditionNode::Vertical {
                true_y: d_ty,
                false_y: d_fy,
                random: d_rng,
            },
        rule: d_rule,
    } = &ug[1]
    else {
        return None;
    };
    let MaterialRuleNode::Block(deepslate_block) = d_rule.as_ref() else {
        return None;
    };
    Some(OverworldFastUnderground {
        bedrock_true_y: *b_ty,
        bedrock_false_y: *b_fy,
        bedrock_rng: *b_rng,
        bedrock_block: *bedrock_block,
        deepslate_true_y: *d_ty,
        deepslate_false_y: *d_fy,
        deepslate_rng: *d_rng,
        deepslate_block: *deepslate_block,
        sulfur_mask: sulfur_set.mask,
        sulfur_has_extra: !sulfur_set.extra.is_empty(),
        ore_y_min: g1.y_min.min(g2.y_min),
        ore_y_max: g1.y_max.max(g2.y_max),
    })
}
