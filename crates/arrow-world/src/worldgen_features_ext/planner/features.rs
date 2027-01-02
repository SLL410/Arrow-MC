use super::ore::*;
use super::types::*;
use crate::anvil::DecodedChunk;
use crate::types::{MAX_Y_EXCLUSIVE, MIN_Y};
use crate::worldgen::WorldgenAssets;
use crate::worldgen::WorldgenRandom;
use crate::worldgen_features::{DecorationRegion, Pos as DecorationPos};
use crate::{BlockMirror, BlockRotation, TemplateTransform};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Plans one exact configured-feature attempt; callers select the official
/// configured ID and supply the native RNG state after placement selection.
pub fn plan_feature_attempt<'a>(
    assets: &'a WorldgenAssets,
    region: &'a ExtRegion<'a>,
    configured_id: &str,
    origin: Pos,
    random: ExtFeatureRandom,
) -> R<ExtFeatureAttempt> {
    let mut b = Builder::new(assets, region, random)?;
    let config = b.registry("feature", configured_id)?.clone();
    let result = b.feature(&config, origin, configured_id, 0)?;
    Ok(b.finish(region.stamp, result))
}

#[derive(Clone, Debug)]
pub struct BaseNoiseColumn {
    pub min_y: i32,
    pub states: Vec<u32>,
}
impl BaseNoiseColumn {
    fn get(&self, y: i32) -> R<u32> {
        let offset = y.checked_sub(self.min_y).ok_or(ExtFeatureError::Overflow)?;
        usize::try_from(offset)
            .ok()
            .and_then(|i| self.states.get(i))
            .copied()
            .ok_or_else(|| missing(format!("base noise column y={y}")))
    }
}
/// Inputs from ChunkGenerator.getBaseColumn, not decorated chunk snapshots.
/// Sturdiness is the exact EmptyBlockGetter/position/UP face predicate; the
/// biome IDs are native noise-biome lookups at quart coordinates.
pub struct NetherFossilContext {
    pub stamp: ExtStamp,
    pub base_columns: BTreeMap<(i32, i32), BaseNoiseColumn>,
    pub sturdy_up: BTreeMap<(Pos, u32), bool>,
    pub noise_biomes: BTreeMap<Pos, String>,
}
/// Plans one official Nether Fossil structure-start piece after the caller's
/// structure-set selection. The selected template is deferred to native
/// structure postprocessing (STRUCTURE_AND_AIR processor). No block receipt.
pub fn plan_nether_fossil<'a>(
    assets: &'a WorldgenAssets,
    region: &'a ExtRegion<'a>,
    ctx: &NetherFossilContext,
    chunk: (i32, i32),
    random: ExtFeatureRandom,
) -> R<ExtFeatureAttempt> {
    let mut b = Builder::new(assets, region, random)?;
    if ctx.stamp != region.stamp
        || ctx.base_columns.len() > 256
        || ctx.sturdy_up.len() > MAX_WRITES
        || ctx.noise_biomes.len() > MAX_WRITES
    {
        return Err(ExtFeatureError::Stale);
    }
    let settings = assets
        .noise_settings
        .get("minecraft:nether")
        .ok_or_else(|| missing("Nether noise settings"))?;
    let structure = b.registry("structure", "minecraft:nether_fossil")?;
    let height = field(structure, "height")?;
    if text(field(structure, "type")?)? != "minecraft:nether_fossil"
        || text(field(height, "type")?)? != "minecraft:uniform"
    {
        return Err(invalid("official Nether Fossil configuration"));
    }
    let lower = int(field(field(height, "min_inclusive")?, "absolute")?)?;
    let top = int(field(field(height, "max_inclusive")?, "below_top")?)?;
    let biome_tag = text(field(structure, "biomes")?)?
        .strip_prefix('#')
        .ok_or_else(|| invalid("Nether Fossil biome tag"))?
        .to_owned();
    let x = mul(chunk.0, 16)?
        .checked_add(b.random.bounded(16)? as i32)
        .ok_or(ExtFeatureError::Overflow)?;
    let z = mul(chunk.1, 16)?
        .checked_add(b.random.bounded(16)? as i32)
        .ok_or(ExtFeatureError::Overflow)?;
    let min_y = region.min_y.max(settings.min_y);
    let depth = (region.max_y_exclusive - region.min_y).min(settings.height);
    let upper = min_y
        .checked_add(depth)
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| n.checked_sub(top))
        .ok_or(ExtFeatureError::Overflow)?;
    let mut y = if upper < lower {
        lower
    } else {
        b.random.inclusive(lower, upper)?
    };
    let col = ctx
        .base_columns
        .get(&(x, z))
        .ok_or_else(|| missing(format!("native base noise column ({x},{z})")))?;
    if col.states.len() > 512 {
        return Err(ExtFeatureError::Capacity);
    }
    let sea = settings.sea_level;
    while y > sea {
        let upper = col.get(y)?;
        y -= 1;
        let lower = col.get(y)?;
        if !b.air_state(upper)? {
            continue;
        }
        if b.name(lower)? == "minecraft:soul_sand" {
            break;
        }
        let p = [x, y, z];
        if *ctx
            .sturdy_up
            .get(&(p, lower))
            .ok_or_else(|| missing(format!("EmptyBlockGetter sturdy UP {p:?}/{lower}")))?
        {
            break;
        }
    }
    if y <= sea {
        return Ok(b.finish(region.stamp, AttemptOutcome::Completed(false)));
    }
    let p = [x, y, z];
    let quart = p.map(|n| n.div_euclid(4));
    let biome = ctx
        .noise_biomes
        .get(&quart)
        .ok_or_else(|| missing(format!("native structure noise biome {quart:?}")))?;
    let allowed = assets
        .biome_tags
        .get(&biome_tag)
        .ok_or_else(|| invalid("Nether Fossil biome tag contents"))?;
    if !allowed.contains(biome) {
        return Ok(b.finish(region.stamp, AttemptOutcome::Completed(false)));
    }
    // GenerationStub invokes its piece supplier only after the biome predicate.
    let rotation = [
        BlockRotation::None,
        BlockRotation::Clockwise90,
        BlockRotation::Clockwise180,
        BlockRotation::Counterclockwise90,
    ][b.random.bounded(4)? as usize];
    let index = b.random.bounded(14)? + 1;
    let template_id = format!("minecraft:nether_fossils/fossil_{index}");
    let template = assets
        .templates
        .get(&template_id)
        .map_err(|err| invalid(err.to_string()))?;
    let transform = TemplateTransform {
        origin: p,
        pivot: [0; 3],
        rotation,
        mirror: BlockMirror::None,
    };
    let bounds = transform
        .bounds(template.size)
        .map_err(|e| invalid(e.to_string()))?;
    b.templates.push(TemplateIntent {
        template_id,
        transform,
        bounds,
        ignore_structure_and_air: true,
    });
    Ok(b.finish(region.stamp, AttemptOutcome::Completed(true)))
}

impl Builder<'_> {
    fn chest_facing(&self, p: Pos, base: u32) -> R<u32> {
        let mut single = None;
        for (i, d) in HORIZONTAL.iter().copied().enumerate() {
            let at = add(p, d)?;
            let s = self.state(at)?;
            if self.name(s)? == "minecraft:chest" {
                return Ok(base);
            }
            if self.solid_render(at)? {
                if single.is_some() {
                    single = None;
                    break;
                } else {
                    single = Some(i)
                }
            }
        }
        let names = ["north", "east", "south", "west"];
        if let Some(i) = single {
            return self.property(base, "facing", names[(i + 2) % 4]);
        }
        let desc = self
            .assets
            .transforms
            .describe(base)
            .ok_or_else(|| invalid("chest state"))?;
        let value = desc
            .properties
            .get("facing")
            .ok_or_else(|| invalid("chest facing"))?;
        let mut i = names
            .iter()
            .position(|x| *x == value)
            .ok_or_else(|| invalid("horizontal chest facing"))?;
        if self.solid_render(add(p, HORIZONTAL[i])?)? {
            i = (i + 2) % 4
        }
        if self.solid_render(add(p, HORIZONTAL[i])?)? {
            i = (i + 1) % 4
        }
        if self.solid_render(add(p, HORIZONTAL[i])?)? {
            i = (i + 2) % 4
        }
        self.property(base, "facing", names[i])
    }
    pub(super) fn monster_room(&mut self, p: Pos) -> R<bool> {
        let hx = self.random.bounded(2)? as i32 + 2;
        let hz = self.random.bounded(2)? as i32 + 2;
        let ex = hx + 1;
        let ez = hz + 1;
        let mut openings = 0;
        for x in -ex..=ex {
            for y in -1..=4 {
                for z in -ez..=ez {
                    let at = add(p, [x, y, z])?;
                    let solid = self.solid(at)?;
                    if (y == -1 || y == 4) && !solid {
                        return Ok(false);
                    }
                    if y == 0
                        && (x.abs() == ex || z.abs() == ez)
                        && self.air(at)?
                        && self.air(add(at, [0, 1, 0])?)?
                    {
                        openings += 1
                    }
                }
            }
        }
        if !(1..=5).contains(&openings) {
            return Ok(false);
        }
        let air = self.default_state("minecraft:cave_air")?;
        let cobble = self.default_state("minecraft:cobblestone")?;
        let mossy = self.default_state("minecraft:mossy_cobblestone")?;
        let chest = self.default_state("minecraft:chest")?;
        let spawner = self.default_state("minecraft:spawner")?;
        // Existing spawner NBT can carry weighted spawn potentials affecting
        // setEntityId's subsequent RNG. Never assume a fresh default instance.
        if self.name(self.state(p)?)? == "minecraft:spawner" {
            return Err(missing("existing center spawner NBT/RNG semantics"));
        }
        for x in -ex..=ex {
            for y in (-1..=3).rev() {
                for z in -ez..=ez {
                    let at = add(p, [x, y, z])?;
                    let s = self.state(at)?;
                    let boundary = x.abs() == ex || z.abs() == ez || y == -1;
                    if boundary {
                        if at[1] >= self.input.min_y() && !self.solid(add(at, [0, -1, 0])?)? {
                            self.write(at, air, 2)?;
                        } else if self.solid_state(s)? && self.name(s)? != "minecraft:chest" {
                            let state = if y == -1 && self.random.bounded(4)? != 0 {
                                mossy
                            } else {
                                cobble
                            };
                            self.safe_write(at, state)?;
                        }
                    } else if !matches!(self.name(s)?, "minecraft:chest" | "minecraft:spawner") {
                        self.safe_write(at, air)?;
                    }
                }
            }
        }
        for _ in 0..2 {
            for _ in 0..3 {
                let x = self.random.inclusive(-hx, hx)?;
                let z = self.random.inclusive(-hz, hz)?;
                let at = add(p, [x, 0, z])?;
                if !self.air(at)? {
                    continue;
                }
                let mut count = 0;
                for d in HORIZONTAL {
                    if self.solid(add(at, d)?)? {
                        count += 1
                    }
                }
                if count != 1 {
                    continue;
                }
                let state = self.chest_facing(at, chest)?;
                if self.safe_write(at, state)? {
                    // This is a proposed new ChestBlockEntity, not a real loot
                    // receipt. Apply only if the native owner creates that BE.
                    self.chest.push(ChestLootIntent {
                        pos: at,
                        loot_table: "minecraft:chests/simple_dungeon".into(),
                        loot_seed: self.random.long(),
                    });
                }
                break;
            }
        }
        if self.safe_write(p, spawner)? {
            // Fresh BaseSpawner has empty weighted spawn potentials. The owner
            // must reject a divergent BE postimage rather than use these draws.
            let entity = [
                "minecraft:skeleton",
                "minecraft:zombie",
                "minecraft:zombie",
                "minecraft:spider",
            ][self.random.bounded(4)? as usize];
            self.chest.retain(|v| v.pos != p);
            self.spawner.push(SpawnerIntent {
                pos: p,
                entity_id: entity.into(),
            });
        }
        Ok(true)
    }
}

pub(crate) struct StagedFeaturePlan {
    pub(crate) completed: bool,
    pub(crate) writes: Vec<ExtBlockWrite>,
    pub(crate) postprocess: BTreeSet<Pos>,
    pub(crate) effects: Vec<DecorationEffect>,
}
/// A complete decoded local region carries its caller-supplied build
/// bounds. The legacy standard-chunk test caller remains supported without
/// inferring a dimension from block states.
pub(crate) enum LocalDecorationSource<'a> {
    Region(&'a DecorationRegion),
    Standard(&'a BTreeMap<(i32, i32), DecodedChunk>),
}
impl<'a> From<&'a DecorationRegion> for LocalDecorationSource<'a> {
    fn from(region: &'a DecorationRegion) -> Self {
        Self::Region(region)
    }
}
impl<'a> From<&'a BTreeMap<(i32, i32), DecodedChunk>> for LocalDecorationSource<'a> {
    fn from(chunks: &'a BTreeMap<(i32, i32), DecodedChunk>) -> Self {
        Self::Standard(chunks)
    }
}
impl<'a> LocalDecorationSource<'a> {
    fn input(self, staged: &'a BTreeMap<DecorationPos, u32>) -> FeatureInput<'a> {
        let (chunks, heights, bounds) = match self {
            Self::Region(region) => (
                region.chunks(),
                Some(region.worldgen_heights()),
                region.build_bounds(),
            ),
            Self::Standard(chunks) => (chunks, None, MIN_Y..MAX_Y_EXCLUSIVE),
        };
        FeatureInput::Decoration {
            chunks,
            heights,
            staged,
            min_y: bounds.start,
            max_y: bounds.end,
        }
    }
}
/// The caller's exclusive FeatureTxn owns the postimage. No synthetic epoch,
/// guessed facts, cloned world, or reset RNG seed enters this path.
pub(crate) fn stage_feature<'a>(
    assets: &'a WorldgenAssets,
    source: impl Into<LocalDecorationSource<'a>>,
    staged: &'a BTreeMap<DecorationPos, u32>,
    random: &mut WorldgenRandom,
    config: &Value,
    origin: Pos,
) -> R<StagedFeaturePlan> {
    let input = source.into().input(staged);
    let mut b = Builder::with_input(assets, input, ExtFeatureRandom::xoroshiro(random.clone()));
    let t = text(field(config, "type")?)?;
    let result = b.feature(config, origin, "", 0);
    finish_staged(b, random, result, t)
}
pub(crate) fn stage_aquatic<'a>(
    assets: &'a WorldgenAssets,
    source: impl Into<LocalDecorationSource<'a>>,
    staged: &'a BTreeMap<DecorationPos, u32>,
    random: &mut WorldgenRandom,
    config: &Value,
    origin: Pos,
    state: u32,
) -> R<StagedFeaturePlan> {
    let input = source.into().input(staged);
    let mut b = Builder::with_input(assets, input, ExtFeatureRandom::xoroshiro(random.clone()));
    let result = b
        .place_aquatic(config, origin, state)
        .map(AttemptOutcome::Completed);
    finish_staged(b, random, result, "minecraft:simple_block")
}
pub(in crate::worldgen_features_ext) fn finish_staged(
    b: Builder<'_>,
    random: &mut WorldgenRandom,
    result: R<AttemptOutcome>,
    feature_type: &str,
) -> R<StagedFeaturePlan> {
    let Builder {
        random: after,
        writes,
        post,
        chest,
        spawner,
        templates,
        gateway,
        ticks,
        ..
    } = b;
    match after {
        ExtFeatureRandom::WorldgenXoroshiro(source) => *random = source,
        ExtFeatureRandom::Legacy { .. } => {
            return Err(invalid("local decoration random variant changed"));
        }
    }
    let outcome = result?;
    let AttemptOutcome::Completed(completed) = outcome else {
        return Err(missing(
            "nested placement continuation requires the owning placement chain",
        ));
    };
    // Gateways and templates have no decoration effect yet. An end gateway
    // creates a block entity even with no explicit exit.
    if completed
        && (feature_type == "minecraft:end_gateway" || !templates.is_empty() || !gateway.is_empty())
    {
        return Err(missing(format!(
            "native BE/template ownership for {feature_type}"
        )));
    }
    let effects = chest
        .into_iter()
        .map(DecorationEffect::Chest)
        .chain(spawner.into_iter().map(DecorationEffect::Spawner))
        .chain(ticks.into_iter().map(DecorationEffect::Tick))
        .collect();
    Ok(StagedFeaturePlan {
        completed,
        writes: writes.into_values().collect(),
        postprocess: post,
        effects,
    })
}

impl Builder<'_> {
    fn mushroom_set(&mut self, p: Pos, state: u32) -> R<()> {
        let prior = self.state(p)?;
        if self.air_state(prior)? || self.tag("minecraft:replaceable_by_mushrooms", prior)? {
            self.write(p, state, 3)?
        }
        Ok(())
    }
    pub(super) fn mushroom(&mut self, v: &Value, p: Pos, red: bool) -> R<bool> {
        let mut height = self.random.bounded(3)? as i32 + 4;
        if self.random.bounded(12)? == 0 {
            height *= 2
        }
        let radius = opt_int(v, "foliage_radius", 2)?;
        if !(1..=16).contains(&radius) {
            return Err(ExtFeatureError::Capacity);
        }
        if p[1] <= self.input.min_y() || add(p, [0, height + 1, 0])?[1] >= self.input.max_y() {
            return Ok(false);
        }
        if !self.predicate(field(v, "can_place_on")?, add(p, [0, -1, 0])?, 0)? {
            return Ok(false);
        }
        // AbstractHugeMushroomFeature.isValidPosition passes (-1,-1,radius,y)
        // to both subtypes. Red's getTreeRadiusForHeight then always returns
        // zero; Brown returns radius precisely above layer 3.
        for y in 0..=height {
            let reach = if !red && y > 3 { radius } else { 0 };
            for x in -reach..=reach {
                for z in -reach..=reach {
                    let prior = self.state(add(p, [x, y, z])?)?;
                    if !self.air_state(prior)? && !self.tag("minecraft:leaves", prior)? {
                        return Ok(false);
                    }
                }
            }
        }
        let cap = field(v, "cap_provider")?;
        let stem = field(v, "stem_provider")?;
        if red {
            for y in height - 3..=height {
                let reach = if y == height { radius - 1 } else { radius };
                let inner = radius - 2;
                for x in -reach..=reach {
                    for z in -reach..=reach {
                        let edge_x = x.abs() == reach;
                        let edge_z = z.abs() == reach;
                        if y < height && edge_x == edge_z {
                            continue;
                        }
                        let mut state = match self.provider(cap, p, 0)? {
                            Some(id) => id,
                            None => self.state(p)?,
                        };
                        let data = self
                            .assets
                            .transforms
                            .describe(state)
                            .ok_or_else(|| invalid("mushroom cap state"))?;
                        if ["up", "west", "east", "north", "south"]
                            .iter()
                            .all(|name| data.properties.contains_key(*name))
                        {
                            for (key, value) in [
                                ("up", y >= height - 1),
                                ("west", x < -inner),
                                ("east", x > inner),
                                ("north", z < -inner),
                                ("south", z > inner),
                            ] {
                                state = self.property(
                                    state,
                                    key,
                                    if value { "true" } else { "false" },
                                )?;
                            }
                        }
                        self.mushroom_set(add(p, [x, y, z])?, state)?;
                    }
                }
            }
        } else {
            for x in -radius..=radius {
                for z in -radius..=radius {
                    let ex = x.abs() == radius;
                    let ez = z.abs() == radius;
                    if ex && ez {
                        continue;
                    }
                    let mut state = match self.provider(cap, p, 0)? {
                        Some(id) => id,
                        None => self.state(p)?,
                    };
                    let data = self
                        .assets
                        .transforms
                        .describe(state)
                        .ok_or_else(|| invalid("mushroom cap state"))?;
                    if ["west", "east", "north", "south"]
                        .iter()
                        .all(|name| data.properties.contains_key(*name))
                    {
                        for (key, value) in [
                            ("west", x == -radius || (ez && x == 1 - radius)),
                            ("east", x == radius || (ez && x == radius - 1)),
                            ("north", z == -radius || (ex && z == 1 - radius)),
                            ("south", z == radius || (ex && z == radius - 1)),
                        ] {
                            state =
                                self.property(state, key, if value { "true" } else { "false" })?;
                        }
                    }
                    self.mushroom_set(add(p, [x, height, z])?, state)?;
                }
            }
        }
        // Both Java cap and stem providers sample at the ORIGIN, not the
        // individual target, and sample even if target replacement is denied.
        for y in 0..height {
            let state = match self.provider(stem, p, 0)? {
                Some(id) => id,
                None => self.state(p)?,
            };
            self.mushroom_set(add(p, [0, y, 0])?, state)?;
        }
        Ok(true)
    }
    fn world_surface(&self, x: i32, z: i32) -> R<i32> {
        for y in (self.input.min_y()..self.input.max_y()).rev() {
            if !self.air([x, y, z])? {
                return Ok(y + 1);
            }
        }
        Ok(self.input.min_y())
    }
    pub(super) fn bamboo(&mut self, v: &Value, p: Pos) -> R<bool> {
        if !self.air(p)? {
            return Ok(false);
        }
        let below = self.state(add(p, [0, -1, 0])?)?;
        // Native BambooFeature returns true for empty origin even when
        // BambooStalkBlock.canSurvive is false.
        if !self.tag("minecraft:supports_bamboo", below)? {
            return Ok(true);
        }
        let height = self.random.bounded(12)? as i32 + 5;
        if self.random.float() < probability(field(v, "probability")?)? {
            let radius = self.random.bounded(4)? as i32 + 1;
            let podzol = self.default_state("minecraft:podzol")?;
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if dx * dx + dz * dz > radius * radius {
                        continue;
                    }
                    let q = add(p, [dx, 0, dz])?;
                    let top = self.world_surface(q[0], q[2])? - 1;
                    let at = [q[0], top, q[2]];
                    if self.tag(
                        "minecraft:beneath_bamboo_podzol_replaceable",
                        self.state(at)?,
                    )? {
                        self.write(at, podzol, 2)?
                    }
                }
            }
        }
        let base = self.default_state("minecraft:bamboo")?;
        let trunk = self.property(
            self.property(self.property(base, "age", "1")?, "leaves", "none")?,
            "stage",
            "0",
        )?;
        let large = self.property(trunk, "leaves", "large")?;
        let small = self.property(trunk, "leaves", "small")?;
        let final_large = self.property(large, "stage", "1")?;
        let mut cursor = p;
        for _ in 0..height {
            if !self.air(cursor)? {
                break;
            }
            self.write(cursor, trunk, 2)?;
            cursor = add(cursor, [0, 1, 0])?;
        }
        if cursor[1] - p[1] >= 3 {
            // Bytecode writes at the cursor immediately after the trunk loop,
            // then one/two below (including an obstructing top cell).
            self.write(cursor, final_large, 2)?;
            self.write(add(cursor, [0, -1, 0])?, large, 2)?;
            self.write(add(cursor, [0, -2, 0])?, small, 2)?;
        }
        Ok(true)
    }
    fn clear_delta(&self, p: Pos, contents: u32) -> R<bool> {
        let old = self.state(p)?;
        if self.name(old)? == self.name(contents)?
            || matches!(
                self.name(old)?,
                "minecraft:bedrock"
                    | "minecraft:nether_bricks"
                    | "minecraft:nether_brick_fence"
                    | "minecraft:nether_brick_stairs"
                    | "minecraft:nether_wart"
                    | "minecraft:chest"
                    | "minecraft:spawner"
            )
        {
            return Ok(false);
        }
        for (i, d) in DIRECTIONS.into_iter().enumerate() {
            if self.air(add(p, d)?)? != (i == 1) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn delta(&mut self, v: &Value, p: Pos) -> R<bool> {
        let with_rim = self.random.double() < 0.9;
        let rx = if with_rim {
            self.int_provider(field(v, "rim_size")?, 0)?
        } else {
            0
        };
        let rz = if with_rim {
            self.int_provider(field(v, "rim_size")?, 0)?
        } else {
            0
        };
        let emit_rim = with_rim && rx != 0 && rz != 0;
        let sx = self.int_provider(field(v, "size")?, 0)?;
        let sz = self.int_provider(field(v, "size")?, 0)?;
        if [rx, rz, sx, sz].into_iter().any(|n| !(0..=16).contains(&n)) {
            return Err(ExtFeatureError::Capacity);
        }
        let contents = self.config_state(field(v, "contents")?)?;
        let rim = self.config_state(field(v, "rim")?)?;
        let mut placed = false;
        // BlockPos$3 manhattanOrdered: depth ascending, x ascending,
        // positive z then negative mirror (0 only once), Y=0. Delta stops
        // at max(sx,sz), not sx+sz or a Euclidean radius.
        for depth in 0..=sx.max(sz) {
            let max_x = depth.min(sx);
            for x in -max_x..=max_x {
                let z = depth - x.abs();
                if z > sz {
                    continue;
                }
                let zs = [z, -z];
                for &z in &zs[..if z == 0 { 1 } else { 2 }] {
                    let at = add(p, [x, 0, z])?;
                    if !self.clear_delta(at, contents)? {
                        continue;
                    }
                    if emit_rim {
                        self.write(at, rim, 3)?;
                        placed = true;
                    }
                    let q = add(at, [rx, 0, rz])?;
                    if self.clear_delta(q, contents)? {
                        self.write(q, contents, 3)?;
                        placed = true;
                    }
                }
            }
        }
        Ok(placed)
    }
}
