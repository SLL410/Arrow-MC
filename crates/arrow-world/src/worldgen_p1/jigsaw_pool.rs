use super::*;
use crate::block_props::{BlockMirror, BlockRotation};
use crate::worldgen::{AssetResult, WorldgenAssets};
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingPlacement {
    pub initial_chunk: [i32; 2],
    pub chosen_chunk: [i32; 2],
    pub preferred_biome_found: bool,
}
/// ConcentricRingsStructurePlacement in the normal (not flat) generator.
/// The ring RNG is forked once per candidate just as Java's asynchronous
/// biome tasks are; the preferred-biome search uses actual resolved tags
/// and samples the complete quart square in Z-then-X reservoir order.
/// Fallback to initial position only when no eligible biome exists.
pub fn concentric_ring_placements(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    set: &str,
) -> AssetResult<Vec<RingPlacement>> {
    concentric_ring_placements_near(generator, set, None)
}
/// Search only initial positions that can move into the requested chunk
/// region. The official 112-block quart search centered at initial*16+8
/// can move a start at most seven chunks on either axis; retain the full
/// ring RNG draw sequence even when an independent biome task is skipped.
pub(super) fn concentric_ring_placements_near(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    set: &str,
    wanted: Option<([i32; 2], [i32; 2])>,
) -> AssetResult<Vec<RingPlacement>> {
    let (candidates, preferred) = concentric_ring_candidates(generator, set)?;
    candidates
        .into_iter()
        .filter(|(initial, _)| {
            wanted.is_none_or(|(lo, hi)| {
                (0..2).all(|i| {
                    i64::from(initial[i]) + 7 >= i64::from(lo[i])
                        && i64::from(initial[i]) - 7 <= i64::from(hi[i])
                })
            })
        })
        .map(|(initial, search_seed)| {
            resolve_concentric_ring_candidate(generator, initial, search_seed, &preferred)
        })
        .collect()
}

pub(super) type ConcentricRingCandidates = (Vec<([i32; 2], i64)>, BTreeSet<String>);

/// Independent candidate tasks receive a forked RNG seed before biome
/// sampling. Keep their original slot order and every original RNG draw.
pub(super) fn concentric_ring_candidates(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    set: &str,
) -> AssetResult<ConcentricRingCandidates> {
    let assets = generator.assets();
    let p = &assets
        .structure_sets
        .get(set)
        .ok_or_else(|| fail("unknown concentric ring set"))?
        .placement;
    let crate::worldgen::StructurePlacement::ConcentricRings {
        distance,
        spread,
        count,
        preferred_biomes,
        ..
    } = p
    else {
        return Err(fail("set does not use concentric rings"));
    };
    let (distance, mut spread, count) = (*distance, *spread, *count);
    require(
        distance > 0 && spread > 0 && count > 0,
        "invalid ring placement parameters",
    )?;
    let preferred = resolved_biome_ids(assets, preferred_biomes)?;
    let mut r = LegacyStructureRandom::seeded(generator.seed());
    let mut angle = r.double() * std::f64::consts::PI * 2.0;
    let mut ring = 0i32;
    let mut ring_slot = 0i32;
    let mut result = Vec::with_capacity(count as usize);
    for slot in 0..count {
        let radius = f64::from(4 * distance + distance * ring * 6)
            + (r.double() - 0.5) * (f64::from(distance) * 2.5);
        let initial = [
            (angle.cos() * radius + 0.5).floor() as i32,
            (angle.sin() * radius + 0.5).floor() as i32,
        ];
        result.push((initial, r.long()));
        angle += std::f64::consts::TAU / f64::from(spread);
        ring_slot += 1;
        if ring_slot == spread {
            ring += 1;
            ring_slot = 0;
            spread = (spread + 2 * spread / (ring + 1)).min(count - slot);
            angle += r.double() * std::f64::consts::PI * 2.0;
        }
    }
    Ok((result, preferred))
}
pub(super) fn resolve_concentric_ring_candidate(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    initial: [i32; 2],
    search_seed: i64,
    preferred: &BTreeSet<String>,
) -> AssetResult<RingPlacement> {
    let mut search = LegacyStructureRandom::seeded(search_seed);
    let origin = [
        narrow(i64::from(initial[0]) * 16 + 8)?,
        0,
        narrow(i64::from(initial[1]) * 16 + 8)?,
    ];
    let matching = generator.preferred_biome_quart_square(origin, 112, preferred)?;
    let mut selected = None;
    for (index, block) in matching.into_iter().enumerate() {
        if selected.is_none() || search.int(narrow(index as i64 + 1)?)? == 0 {
            selected = Some(block);
        }
    }
    let chosen = selected.map_or(initial, |p| [p[0].div_euclid(16), p[2].div_euclid(16)]);
    Ok(RingPlacement {
        initial_chunk: initial,
        chosen_chunk: chosen,
        preferred_biome_found: selected.is_some(),
    })
}
/// In official createStructures the selection entries are attempted in
/// weighted-without-replacement order per chunk. This result is only the
/// attempt order; a real structure-generation result must determine which
/// candidate succeeds before a start can be recorded.
pub fn weighted_structure_attempt_order(
    assets: &WorldgenAssets,
    set: &str,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<Vec<String>> {
    let mut entries = assets
        .structure_sets
        .get(set)
        .ok_or_else(|| fail(format!("unknown structure set {set}")))?
        .structures
        .clone();
    let mut total = entries.iter().try_fold(0i32, |sum, (_, w)| {
        sum.checked_add(*w)
            .ok_or_else(|| fail("structure weight overflow"))
    })?;
    let mut r = LegacyStructureRandom::feature(seed, cx, cz);
    let mut out = Vec::with_capacity(entries.len());
    while !entries.is_empty() {
        let mut index = r.int(total)?;
        let i = entries
            .iter()
            .position(|(_, w)| {
                index -= *w;
                index < 0
            })
            .ok_or_else(|| fail("invalid structure weight"))?;
        let (id, w) = entries.remove(i);
        total -= w;
        out.push(id);
    }
    Ok(out)
}

pub(super) fn block_position_seed(p: [i32; 3]) -> i64 {
    let n = i64::from(p[0].wrapping_mul(3129871))
        ^ i64::from(p[2]).wrapping_mul(116129781)
        ^ i64::from(p[1]);
    n.wrapping_mul(n)
        .wrapping_mul(42317861)
        .wrapping_add(n.wrapping_mul(11))
        >> 16
}
pub(super) fn positional_legacy(seed: i64, p: [i32; 3]) -> LegacyStructureRandom {
    LegacyStructureRandom::seeded(
        LegacyStructureRandom::seeded(seed).long() ^ block_position_seed(p),
    )
}
pub(super) fn json_string<'a>(v: &'a JsonValue, key: &str) -> AssetResult<&'a str> {
    json_field(v, key)?
        .as_str()
        .ok_or_else(|| fail(format!("invalid {key} string")))
}
pub(super) fn weighted_json_choice<'a>(
    v: &'a JsonValue,
    r: &mut LegacyStructureRandom,
) -> AssetResult<&'a JsonValue> {
    let list = v.as_array().ok_or_else(|| fail("invalid weighted list"))?;
    let total = list.iter().try_fold(0i32, |sum, e| {
        let w = int_json(json_field(e, "weight")?)?;
        require(w > 0, "nonpositive alias weight")?;
        sum.checked_add(w)
            .ok_or_else(|| fail("alias weight overflow"))
    })?;
    let mut index = r.int(total)?;
    for e in list {
        index -= int_json(json_field(e, "weight")?)?;
        if index < 0 {
            return json_field(e, "data");
        }
    }
    Err(fail("weighted alias selection failed"))
}
/// Official per-start PoolAliasLookup using the world's legacy positional
/// random fork. The group binding consumes one weighted RNG choice and then
/// resolves the selected child bindings in order.
pub fn resolve_pool_aliases(
    assets: &WorldgenAssets,
    structure: &str,
    seed: i64,
    start: [i32; 3],
) -> AssetResult<BTreeMap<String, String>> {
    let def = assets
        .structures
        .get(structure)
        .ok_or_else(|| fail("unknown structure for aliases"))?;
    let Some(bindings) = def.parameters.get("pool_aliases") else {
        return Ok(BTreeMap::new());
    };
    let list = bindings
        .as_array()
        .ok_or_else(|| fail("invalid pool_aliases"))?;
    let mut r = positional_legacy(seed, start);
    let mut out = BTreeMap::new();
    fn bind(
        assets: &WorldgenAssets,
        b: &JsonValue,
        r: &mut LegacyStructureRandom,
        out: &mut BTreeMap<String, String>,
    ) -> AssetResult<()> {
        let (alias, target) = match json_string(b, "type")? {
            "minecraft:direct" => (json_string(b, "alias")?, json_string(b, "target")?),
            "minecraft:random" => (
                json_string(b, "alias")?,
                weighted_json_choice(json_field(b, "targets")?, r)?
                    .as_str()
                    .ok_or_else(|| fail("invalid random alias target"))?,
            ),
            "minecraft:random_group" => {
                let group = weighted_json_choice(json_field(b, "groups")?, r)?
                    .as_array()
                    .ok_or_else(|| fail("invalid weighted alias group"))?;
                for child in group {
                    bind(assets, child, r, out)?;
                }
                return Ok(());
            }
            other => return Err(fail(format!("unknown pool alias binding {other}"))),
        };
        require(
            assets.pools.contains_key(target),
            "pool alias target missing from pinned registry",
        )?;
        require(
            out.insert(alias.to_owned(), target.to_owned()).is_none(),
            "duplicate pool alias",
        )?;
        Ok(())
    }
    for b in list {
        bind(assets, b, &mut r, &mut out)?;
    }
    Ok(out)
}
pub(super) fn template_random_int(
    random: &mut TemplatePlacementRandom,
    bound: i32,
) -> AssetResult<i32> {
    require(bound > 0, "nonpositive template RNG bound")?;
    match random {
        TemplatePlacementRandom::Xoroshiro(r) => Ok(r.next_bounded(bound as u32)? as i32),
        TemplatePlacementRandom::Legacy { state } => {
            let mut r = LegacyStructureRandom { state: *state };
            let v = r.int(bound)?;
            *state = r.state;
            Ok(v)
        }
    }
}
/// Weighted flattened pool, as StructureTemplatePool.getRandomTemplate uses.
/// The actual pool alias lookup is single-hop. An empty pool yields the
/// registered empty element, not a substitute template.
pub fn choose_pool_element(
    assets: &WorldgenAssets,
    pool: &str,
    aliases: &BTreeMap<String, String>,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<crate::worldgen::PoolElement> {
    let id = aliases.get(pool).map_or(pool, String::as_str);
    let elements = &assets
        .pools
        .get(id)
        .ok_or_else(|| fail(format!("missing template pool {id}")))?
        .elements;
    if elements.is_empty() {
        return Ok(crate::worldgen::PoolElement::Empty);
    }
    let total = elements.iter().try_fold(0i32, |sum, (w, _)| {
        sum.checked_add(*w)
            .ok_or_else(|| fail("pool weight overflow"))
    })?;
    let mut n = template_random_int(random, total)?;
    for (weight, e) in elements {
        n -= *weight;
        if n < 0 {
            return Ok(e.clone());
        }
    }
    Err(fail("weighted pool choice failed"))
}
/// Actual weighted expansion and Java Fisher-Yates order for child/fallback
/// candidates. Duplicates are important: do not deduplicate the pool.
pub fn shuffled_pool_elements(
    assets: &WorldgenAssets,
    pool: &str,
    aliases: &BTreeMap<String, String>,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<Vec<crate::worldgen::PoolElement>> {
    let id = aliases.get(pool).map_or(pool, String::as_str);
    let src = &assets
        .pools
        .get(id)
        .ok_or_else(|| fail(format!("missing template pool {id}")))?
        .elements;
    let mut indices = Vec::new();
    for (i, (weight, _)) in src.iter().enumerate() {
        require(*weight > 0, "invalid pool weight")?;
        indices.extend(std::iter::repeat_n(i, *weight as usize));
    }
    for n in (2..=indices.len()).rev() {
        let j = template_random_int(random, narrow(n as i64)?)? as usize;
        indices.swap(n - 1, j);
    }
    Ok(indices.into_iter().map(|i| src[i].1.clone()).collect())
}
#[derive(Debug, Clone)]
pub struct DeferredPoolFeature {
    pub feature: String,
    pub position: [i32; 3],
    pub target_chunk: [i32; 2],
    pub random_at_deferred: TemplatePlacementRandom,
}
/// Owned, already-generated chunk values used by a structure-piece stage.
/// All processor world reads use these actual values. Missing adjacent
/// chunks fail closed instead of inventing AIR or a flat height. Generic
/// entities, block-entity payloads and neighbour updates remain explicit
/// sidecars for the later publication owner.
#[derive(Debug, Default)]
pub struct GeneratedStructureRegion {
    pub chunks: BTreeMap<[i32; 2], crate::anvil::DecodedChunk>,
    /// Actual accumulated writes, not a receipt. Keep last state per
    /// coordinate plus order for ordered native publication/reconciliation.
    pub block_writes: BTreeMap<[i32; 3], u32>,
    pub ordered_block_positions: Vec<[i32; 3]>,
    pub removed_block_entities: BTreeSet<[i32; 3]>,
    pub block_entities: BTreeMap<[i32; 3], NbtCompound>,
    pub entities: Vec<PreparedTemplateEntity>,
    pub data_markers: Vec<PreparedTemplateBlock>,
    pub shape_updates: BTreeSet<[i32; 3]>,
    pub fluid_updates: BTreeSet<[i32; 3]>,
    pub deferred_features: Vec<DeferredPoolFeature>,
}
impl GeneratedStructureRegion {
    pub(super) fn chunk_at(&self, x: i32, z: i32) -> AssetResult<&crate::anvil::DecodedChunk> {
        let key = [x.div_euclid(16), z.div_euclid(16)];
        let chunk = self
            .chunks
            .get(&key)
            .ok_or_else(|| fail(format!("processor requires generated chunk {key:?}")))?;
        require(
            [chunk.chunk_x, chunk.chunk_z] == key,
            "processor chunk key mismatch",
        )?;
        Ok(chunk)
    }
    pub(super) fn state_at(&self, p: [i32; 3]) -> AssetResult<u32> {
        let [x, y, z] = p;
        let chunk = self.chunk_at(x, z)?;
        // Outside the dimension is AIR in the official chunk access, not a
        // substitute for a missing horizontal chunk.
        Ok(chunk.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }
    pub(super) fn heightmap(&self, kind: &str, x: i32, z: i32) -> AssetResult<i32> {
        let chunk = self.chunk_at(x, z)?;
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        let predicate: fn(crate::block_props::OfficialBlockPhysics263) -> bool = match kind {
            "WORLD_SURFACE" | "WORLD_SURFACE_WG" => {
                crate::block_props::OfficialBlockPhysics263::is_world_surface
            }
            "OCEAN_FLOOR" | "OCEAN_FLOOR_WG" => {
                crate::block_props::OfficialBlockPhysics263::is_ocean_floor
            }
            "MOTION_BLOCKING" => crate::block_props::OfficialBlockPhysics263::is_motion_blocking,
            "MOTION_BLOCKING_NO_LEAVES" => {
                crate::block_props::OfficialBlockPhysics263::is_motion_blocking_no_leaves
            }
            _ => return Err(fail(format!("unsupported native heightmap {kind}"))),
        };
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev() {
            let state = chunk.get_block(lx, y, lz);
            let facts = crate::block_props::official_block_physics_26_3(state)
                .ok_or_else(|| fail("unknown block state in processor heightmap"))?;
            if predicate(facts) {
                return Ok(y + 1);
            }
        }
        Ok(crate::types::MIN_Y)
    }
}
pub(super) fn processor_block_state(assets: &WorldgenAssets, v: &JsonValue) -> AssetResult<u32> {
    if let Some(name) = v.as_str() {
        return resolve_jigsaw_final_state(&assets.transforms, name);
    }
    let name = json_string(v, "id")?;
    let raw = resolve_jigsaw_final_state(&assets.transforms, name)?;
    let mut state = assets
        .transforms
        .describe(raw)
        .ok_or_else(|| fail("unknown processor state"))?
        .clone();
    if let Some(props) = v.get("properties") {
        let o = props
            .as_object()
            .ok_or_else(|| fail("invalid processor output properties"))?;
        for (k, v) in o {
            require(
                state.properties.contains_key(k),
                "unknown processor block property",
            )?;
            state.properties.insert(
                k.clone(),
                v.as_str()
                    .ok_or_else(|| fail("invalid processor property value"))?
                    .to_owned(),
            );
        }
    }
    assets
        .transforms
        .resolve_exact(&state)
        .ok_or_else(|| fail("processor state absent from pinned block registry"))
}
pub(super) fn block_tag_contains(
    assets: &WorldgenAssets,
    tag: &str,
    name: &str,
) -> AssetResult<bool> {
    let id = tag.strip_prefix('#').unwrap_or(tag);
    Ok(assets
        .block_tags
        .get(id)
        .ok_or_else(|| fail(format!("unknown resolved block tag {id}")))?
        .contains(name))
}
pub(super) fn block_holder_matches(
    assets: &WorldgenAssets,
    holder: &JsonValue,
    state: u32,
) -> AssetResult<bool> {
    let s = assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("unknown block for processor holder"))?;
    if let Some(id) = holder.as_str() {
        if id.starts_with('#') {
            return block_tag_contains(assets, id, &s.name);
        }
        return Ok(s.name == id);
    }
    let values = holder
        .as_array()
        .ok_or_else(|| fail("invalid processor block holder"))?;
    for id in values {
        if block_holder_matches(assets, id, state)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn rule_predicate(
    assets: &WorldgenAssets,
    v: &JsonValue,
    state: u32,
    r: &mut LegacyStructureRandom,
) -> AssetResult<bool> {
    let name = &assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("unknown rule input state"))?
        .name;
    match json_string(v, "predicate_type")? {
        "minecraft:always_true" => Ok(true),
        "minecraft:block_match" => Ok(name == json_string(v, "block")?),
        "minecraft:random_block_match" => Ok(name == json_string(v, "block")?
            && r.float() < float_json(json_field(v, "probability")?)?),
        "minecraft:tag_match" => block_tag_contains(assets, json_string(v, "tag")?, name),
        "minecraft:blockstate_match" => {
            Ok(state == processor_block_state(assets, json_field(v, "block_state")?)?)
        }
        other => Err(fail(format!("unknown pinned RuleTest {other}"))),
    }
}
pub(super) fn position_rule(
    v: &JsonValue,
    p: [i32; 3],
    reference: [i32; 3],
    r: &mut LegacyStructureRandom,
) -> AssetResult<bool> {
    match json_string(v, "predicate_type")? {
        "minecraft:always_true" => Ok(true),
        "minecraft:axis_aligned_linear_pos" => {
            // Exact defaults from AxisAlignedLinearPosTest.CODEC.
            let axis = match v.get("axis").and_then(JsonValue::as_str).unwrap_or("y") {
                "x" => 0,
                "y" => 1,
                "z" => 2,
                other => return Err(fail(format!("unknown position-rule axis {other}"))),
            };
            let min = v.get("min_dist").map(int_json).transpose()?.unwrap_or(0);
            let max = v.get("max_dist").map(int_json).transpose()?.unwrap_or(0);
            require(max > min, "invalid position-rule range")?;
            let min_chance = v
                .get("min_chance")
                .map(float_json)
                .transpose()?
                .unwrap_or(0.0);
            let max_chance = v
                .get("max_chance")
                .map(float_json)
                .transpose()?
                .unwrap_or(0.0);
            let dist = (p[axis].wrapping_sub(reference[axis])).wrapping_abs() as f32;
            let t = (dist - min as f32) / (max as f32 - min as f32);
            let u = r.float();
            let chance = if t < 0.0 {
                min_chance
            } else if t > 1.0 {
                max_chance
            } else {
                min_chance + t * (max_chance - min_chance)
            };
            Ok(u <= chance)
        }
        other => Err(fail(format!("unknown pinned PosRuleTest {other}"))),
    }
}
pub(super) fn apply_rule_list(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    rules: &JsonValue,
    reference: [i32; 3],
    mut block: PreparedTemplateBlock,
) -> AssetResult<PreparedTemplateBlock> {
    let list = rules
        .as_array()
        .ok_or_else(|| fail("invalid RuleProcessor rule list"))?;
    let mut r = LegacyStructureRandom::seeded(block_position_seed(block.position));
    for rule in list {
        if !rule_predicate(
            assets,
            json_field(rule, "input_predicate")?,
            block.state,
            &mut r,
        )? {
            continue;
        }
        let loc = json_field(rule, "location_predicate")?;
        if json_string(loc, "predicate_type")? != "minecraft:always_true"
            && !rule_predicate(assets, loc, region.state_at(block.position)?, &mut r)?
        {
            continue;
        }
        if let Some(pos) = rule.get("position_predicate")
            && !position_rule(pos, block.position, reference, &mut r)?
        {
            continue;
        }
        block.state = processor_block_state(assets, json_field(rule, "output_state")?)?;
        if let Some(modifier) = rule.get("block_entity_modifier") {
            match json_string(modifier, "type")? {
                "minecraft:passthrough" => {}
                "minecraft:append_loot" => {
                    let mut nbt = block
                        .nbt
                        .take()
                        .unwrap_or_else(|| NbtCompound::with_capacity(2));
                    nbt.insert(
                        "LootTable",
                        NbtTag::String(json_string(modifier, "loot_table")?.to_owned()),
                    );
                    nbt.insert("LootTableSeed", NbtTag::Long(r.long()));
                    block.nbt = Some(nbt);
                }
                other => return Err(fail(format!("unsupported RuleBlockEntityModifier {other}"))),
            }
        }
        return Ok(block);
    }
    Ok(block)
}
pub(super) fn process_each_block(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    processor: &crate::worldgen::ProcessorNode,
    reference: [i32; 3],
    block: PreparedTemplateBlock,
) -> AssetResult<Option<PreparedTemplateBlock>> {
    let p = &processor.parameters;
    match processor.kind.as_str() {
        "minecraft:block_ignore" => {
            let state = assets
                .transforms
                .describe(block.state)
                .ok_or_else(|| fail("unknown ignored block state"))?;
            let list = field(p, "blocks")?
                .as_array()
                .ok_or_else(|| fail("invalid BlockIgnoreProcessor blocks"))?;
            for value in list {
                let id = processor_block_state(assets, value)?;
                let ignored = assets
                    .transforms
                    .describe(id)
                    .ok_or_else(|| fail("unknown ignore processor block"))?;
                if ignored.name == state.name {
                    return Ok(None);
                }
            }
            Ok(Some(block))
        }
        "minecraft:block_age" => {
            let mossiness = float_json(field(p, "mossiness")?)?;
            require(
                (0.0..=1.0).contains(&mossiness),
                "block age mossiness outside codec",
            )?;
            let mut output = block;
            output.state = crate::worldgen_dims_structures::portal_age(
                assets,
                output.state,
                output.position,
                mossiness,
            )
            .map_err(|e| fail(e.to_string()))?;
            Ok(Some(output))
        }
        "minecraft:blackstone_replace" => {
            let mut output = block;
            output.state = crate::worldgen_dims_structures::portal_blackstone(
                &assets.transforms,
                output.state,
            )
            .map_err(|e| fail(e.to_string()))?;
            Ok(Some(output))
        }
        "minecraft:rule" => Ok(Some(apply_rule_list(
            assets,
            region,
            field(p, "rules")?,
            reference,
            block,
        )?)),
        "minecraft:block_rot" => {
            if let Some(holder) = p.get("rottable_blocks")
                && !block_holder_matches(assets, holder, block.state)?
            {
                return Ok(Some(block));
            }
            let integrity = float_json(field(p, "integrity")?)?;
            require(
                (0.0..=1.0).contains(&integrity),
                "block rot integrity outside codec",
            )?;
            let r = LegacyStructureRandom::seeded(block_position_seed(block.position)).float();
            Ok((r <= integrity).then_some(block))
        }
        "minecraft:protected_blocks" => {
            let protected =
                block_holder_matches(assets, field(p, "value")?, region.state_at(block.position)?)?;
            Ok((!protected).then_some(block))
        }
        // The actual capped processor is a whole-piece finalizer and does
        // not change blocks during the ordinary per-block stage.
        "minecraft:capped" => Ok(Some(block)),
        "minecraft:nop" => Ok(Some(block)),
        other => Err(fail(format!("unsupported structure processor {other}"))),
    }
}
pub(super) fn finalize_capped(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    processor: &crate::worldgen::ProcessorNode,
    origin: [i32; 3],
    reference: [i32; 3],
    seed: i64,
    blocks: &mut [PreparedTemplateBlock],
) -> AssetResult<()> {
    let p = &processor.parameters;
    let mut r = positional_legacy(seed, origin);
    let limit = CarverCount::parse(field(p, "limit")?)?.sample(&mut r)? as usize;
    let limit = limit.min(blocks.len());
    if limit == 0 {
        return Ok(());
    }
    let d = field(p, "delegate")?
        .as_object()
        .ok_or_else(|| fail("invalid capped processor delegate"))?;
    let kind = d
        .get("processor_type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| fail("missing capped delegate type"))?;
    require(
        kind == "minecraft:rule",
        "unsupported capped processor delegate",
    )?;
    let rules = d
        .get("rules")
        .ok_or_else(|| fail("capped rule delegate missing rules"))?;
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    for n in (2..=order.len()).rev() {
        let i = r.int(narrow(n as i64)?)? as usize;
        order.swap(n - 1, i);
    }
    let mut changed = 0usize;
    for i in order {
        let out = apply_rule_list(assets, region, rules, reference, blocks[i].clone())?;
        if out != blocks[i] {
            blocks[i] = out;
            changed += 1;
            if changed >= limit {
                break;
            }
        }
    }
    Ok(())
}
pub(super) fn project_gravity(
    region: &GeneratedStructureRegion,
    block: &mut PreparedTemplateBlock,
    original_y: i32,
    kind: &str,
    offset: i32,
) -> AssetResult<()> {
    // GravityProcessor uses original template local Y, not the transformed
    // block's absolute Y; WORLD_SURFACE_WG/OCEAN_FLOOR_WG use live heightmaps
    // for an actual ServerLevel reader. Our supplied preimage is authoritative.
    block.position[1] = narrow(
        i64::from(region.heightmap(kind, block.position[0], block.position[2])?)
            + i64::from(offset)
            + i64::from(original_y),
    )?;
    Ok(())
}
pub(super) type FullShapeRead<'a> = &'a dyn Fn([i32; 3], u32) -> AssetResult<bool>;

pub(super) struct RawTemplateInput<'a> {
    pub(super) location: &'a str,
    pub(super) legacy: bool,
    pub(super) processors: &'a crate::worldgen::ProcessorBinding,
    pub(super) projection: crate::worldgen::PoolProjection,
    pub(super) transform: TemplateTransform,
    pub(super) reference: [i32; 3],
    pub(super) cx: i32,
    pub(super) cz: i32,
    pub(super) seed: i64,
    pub(super) keep_jigsaws: bool,
    pub(super) command_clip: bool,
    pub(super) full_shape: Option<FullShapeRead<'a>>,
}

pub(super) fn raw_processed_template(
    assets: &WorldgenAssets,
    region: &GeneratedStructureRegion,
    input: RawTemplateInput<'_>,
) -> AssetResult<ClippedTemplateGeometry> {
    let RawTemplateInput {
        location,
        legacy,
        processors,
        projection,
        transform,
        reference,
        cx,
        cz,
        seed,
        keep_jigsaws,
        command_clip,
        full_shape,
    } = input;
    let t = assets.templates.get(location)?;
    let palette = LegacyStructureRandom::seeded(block_position_seed(transform.origin))
        .int(narrow(t.palettes.len() as i64)?)? as usize;
    let states = &t.palettes[palette];
    let mut geometry = prepare_template_geometry(
        assets,
        location,
        palette,
        transform,
        if legacy {
            TemplateGeometryMode::Raw
        } else {
            TemplateGeometryMode::Single
        },
        keep_jigsaws,
    )?;
    // Processor input state is the unrotated template state, while its
    // position has already been transformed; rotation/mirror happens at the
    // final StructureTemplate placement after all processor finalizers.
    let list = match processors {
        crate::worldgen::ProcessorBinding::Reference(id) => assets
            .processors
            .get(id)
            .ok_or_else(|| fail(format!("missing processor list {id}")))?,
        crate::worldgen::ProcessorBinding::Inline(v) => v,
    };
    let full_piece = list.processors.iter().any(|p| p.kind == "minecraft:capped");
    let clip = P1Box::half_open(
        [
            narrow(i64::from(cx) * 16)?,
            crate::types::MIN_Y + i32::from(!command_clip),
            narrow(i64::from(cz) * 16)?,
        ],
        [
            narrow(i64::from(cx) * 16 + 16)?,
            crate::types::MAX_Y_EXCLUSIVE,
            narrow(i64::from(cz) * 16 + 16)?,
        ],
    )?;
    let mut processed = Vec::with_capacity(geometry.blocks.len());
    for mut b in std::mem::take(&mut geometry.blocks) {
        if !full_piece && !clip.contains(b.position) {
            continue;
        }
        let original = &t.blocks[b.original_index];
        let raw = *states
            .get(original.palette_index)
            .ok_or_else(|| fail("invalid template palette index"))?;
        let name = &assets
            .transforms
            .describe(raw)
            .ok_or_else(|| fail("unknown original state"))?
            .name;
        if name == "minecraft:structure_block"
            && legacy
            && let Some(nbt) = &original.block_entity
            && nbt.get_str("mode") == Some("DATA")
        {
            geometry.data_markers.push(b.clone());
        }
        b.state = if name == "minecraft:jigsaw" && !keep_jigsaws {
            if let Some(nbt) = &original.block_entity {
                resolve_jigsaw_final_state(
                    &assets.transforms,
                    nbt.get_str("final_state").unwrap_or("minecraft:air"),
                )?
            } else {
                raw
            }
        } else {
            raw
        };
        let mut next = Some(b);
        for proc in &list.processors {
            let Some(mut current) = next else {
                break;
            };
            next = match proc.kind.as_str() {
                "minecraft:gravity" => {
                    let kind = proc
                        .parameters
                        .get("heightmap")
                        .map(|v| v.as_str().ok_or_else(|| fail("invalid gravity heightmap")))
                        .transpose()?
                        .unwrap_or("WORLD_SURFACE_WG");
                    let offset = proc
                        .parameters
                        .get("offset")
                        .map(int_json)
                        .transpose()?
                        .unwrap_or(0);
                    project_gravity(region, &mut current, original.position[1], kind, offset)?;
                    Some(current)
                }
                "minecraft:lava_submerged_block" => {
                    let old = region.state_at(current.position)?;
                    current.state=crate::worldgen_dims_structures::lava_submerged_state(assets,old,current.state,||{
                        let read=full_shape.ok_or(crate::worldgen_dims_structures::DimensionStructureError::Invalid("native outline-shape owner required for lava-submerged processor"))?;
                        read(current.position,current.state).map_err(crate::worldgen_dims_structures::DimensionStructureError::from)
                    }).map_err(|e|fail(e.to_string()))?;
                    Some(current)
                }
                _ => process_each_block(assets, region, proc, reference, current)?,
            };
        }
        let Some(mut b) = next else {
            continue;
        };
        if projection == crate::worldgen::PoolProjection::TerrainMatching {
            project_gravity(region, &mut b, original.position[1], "WORLD_SURFACE_WG", -1)?;
        }
        if legacy {
            let name = &assets
                .transforms
                .describe(b.state)
                .ok_or_else(|| fail("unknown processed state"))?
                .name;
            if matches!(name.as_str(), "minecraft:structure_block" | "minecraft:air") {
                continue;
            }
        }
        processed.push(b);
    }
    for p in &list.processors {
        if p.kind == "minecraft:capped" {
            finalize_capped(
                assets,
                region,
                p,
                transform.origin,
                reference,
                seed,
                &mut processed,
            )?;
        }
    }
    for b in &mut processed {
        b.state = transform.state(&assets.transforms, b.state)?;
    }
    geometry.blocks = processed;
    let mut result = geometry.clip(
        cx,
        cz,
        crate::types::MIN_Y,
        crate::types::WORLD_HEIGHT as i32,
    )?;
    // ChunkGenerator.getWritableArea excludes the dimension bottom layer.
    result.blocks.retain(|b| clip.contains(b.position));
    result.entities.retain(|e| clip.contains(e.block_position));
    result.data_markers.retain(|b| clip.contains(b.position));
    Ok(result)
}
#[derive(Debug, Clone, Copy)]
pub struct PoolElementPlacement {
    pub transform: TemplateTransform,
    pub reference: [i32; 3],
    pub cx: i32,
    pub cz: i32,
    pub seed: i64,
    pub keep_jigsaws: bool,
    pub keep_liquids: bool,
}

/// Execute actual selected pool elements against owned generated chunk
/// values, including four pinned list processor types and injected terrain
/// projection. Each list child observes prior placed block values. Features
/// are explicitly deferred, not silently reported as placed. Native BE,
/// entity/shape/marker/liquid publish and feature effects are outside this
/// local stage; this is not a full JigsawStart/Reference owner.
pub fn place_pool_element_in_generated_region(
    mut region: GeneratedStructureRegion,
    assets: &WorldgenAssets,
    element: &crate::worldgen::PoolElement,
    placement: PoolElementPlacement,
    random: &mut TemplatePlacementRandom,
) -> AssetResult<GeneratedStructureRegion> {
    let PoolElementPlacement {
        transform,
        reference,
        cx,
        cz,
        seed,
        keep_jigsaws,
        keep_liquids,
    } = placement;
    struct Context<'a> {
        assets: &'a WorldgenAssets,
        transform: TemplateTransform,
        reference: [i32; 3],
        cx: i32,
        cz: i32,
        seed: i64,
        keep_jigsaws: bool,
        keep_liquids: bool,
    }
    fn place(
        region: &mut GeneratedStructureRegion,
        e: &crate::worldgen::PoolElement,
        c: &Context<'_>,
        inherited: Option<crate::worldgen::PoolProjection>,
        r: &mut TemplatePlacementRandom,
    ) -> AssetResult<()> {
        match e {
            crate::worldgen::PoolElement::Empty => Ok(()),
            crate::worldgen::PoolElement::Feature { feature, .. } => {
                require(
                    c.assets
                        .registries
                        .get("placed_feature")
                        .is_some_and(|v| v.contains_key(feature)),
                    "unknown placed feature",
                )?;
                region.deferred_features.push(DeferredPoolFeature {
                    feature: feature.clone(),
                    position: c.transform.origin,
                    target_chunk: [c.cx, c.cz],
                    random_at_deferred: r.clone(),
                });
                Ok(())
            }
            crate::worldgen::PoolElement::List {
                elements,
                projection,
            } => {
                let projection = inherited.unwrap_or(*projection);
                for child in elements {
                    place(region, child, c, Some(projection), r)?;
                }
                Ok(())
            }
            crate::worldgen::PoolElement::Single {
                legacy,
                location,
                processors,
                projection,
            } => {
                let mut clipped = raw_processed_template(
                    c.assets,
                    region,
                    RawTemplateInput {
                        location,
                        legacy: *legacy,
                        processors,
                        projection: inherited.unwrap_or(*projection),
                        transform: c.transform,
                        reference: c.reference,
                        cx: c.cx,
                        cz: c.cz,
                        seed: c.seed,
                        keep_jigsaws: c.keep_jigsaws,
                        command_clip: false,
                        full_shape: None,
                    },
                )?;
                clipped.stamp_container_seeds(r);
                for b in &clipped.blocks {
                    region.block_entities.remove(&b.position);
                    region.fluid_updates.remove(&b.position);
                }
                let key = [c.cx, c.cz];
                let chunk = region
                    .chunks
                    .remove(&key)
                    .ok_or_else(|| fail("missing generated target chunk"))?;
                let overlay = clipped.overlay_geometry_only(c.assets, chunk, c.keep_liquids)?;
                region.chunks.insert(key, overlay.chunk);
                region.block_writes.extend(overlay.block_writes);
                region
                    .ordered_block_positions
                    .extend(overlay.ordered_block_positions);
                region
                    .removed_block_entities
                    .extend(overlay.removed_block_entities);
                region.block_entities.extend(overlay.new_block_entities);
                region.entities.extend(overlay.new_entities);
                region.data_markers.extend(overlay.data_markers);
                region.shape_updates.extend(overlay.shape_updates);
                region.fluid_updates.extend(overlay.fluid_updates);
                Ok(())
            }
        }
    }
    let ctx = Context {
        assets,
        transform,
        reference,
        cx,
        cz,
        seed,
        keep_jigsaws,
        keep_liquids,
    };
    place(&mut region, element, &ctx, None, random)?;
    Ok(region)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectorDirection {
    Down,
    Up,
    North,
    South,
    West,
    East,
}
impl ConnectorDirection {
    pub(super) fn parse(s: &str) -> AssetResult<Self> {
        match s {
            "down" => Ok(Self::Down),
            "up" => Ok(Self::Up),
            "north" => Ok(Self::North),
            "south" => Ok(Self::South),
            "west" => Ok(Self::West),
            "east" => Ok(Self::East),
            other => Err(fail(format!("invalid jigsaw direction {other}"))),
        }
    }
    pub(super) fn delta(self) -> [i32; 3] {
        match self {
            Self::Down => [0, -1, 0],
            Self::Up => [0, 1, 0],
            Self::North => [0, 0, -1],
            Self::South => [0, 0, 1],
            Self::West => [-1, 0, 0],
            Self::East => [1, 0, 0],
        }
    }
    fn opposite(self) -> Self {
        match self {
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }
}
#[derive(Debug, Clone)]
pub(super) struct JigsawConnector {
    pub(super) pos: [i32; 3],
    pub(super) front: ConnectorDirection,
    top: ConnectorDirection,
    rollable: bool,
    pub(super) name: Option<String>,
    target: String,
    pub(super) pool: String,
    pub(super) placement_priority: i32,
    selection_priority: i32,
}
impl JigsawConnector {
    pub(super) fn can_attach(&self, child: &Self) -> bool {
        self.front == child.front.opposite()
            && (self.rollable || self.top == child.top)
            && child.name.as_ref().is_none_or(|id| id == &self.target)
    }
}
pub(super) fn normalize_identifier(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}
pub(super) fn jigsaw_orientation(
    assets: &WorldgenAssets,
    state: u32,
) -> AssetResult<(ConnectorDirection, ConnectorDirection)> {
    let desc = assets
        .transforms
        .describe(state)
        .ok_or_else(|| fail("invalid jigsaw state"))?;
    require(
        desc.name == "minecraft:jigsaw",
        "connector not a jigsaw block",
    )?;
    let v = desc
        .properties
        .get("orientation")
        .ok_or_else(|| fail("jigsaw orientation missing"))?;
    let (a, b) = v
        .split_once('_')
        .ok_or_else(|| fail("invalid FrontAndTop orientation"))?;
    Ok((ConnectorDirection::parse(a)?, ConnectorDirection::parse(b)?))
}
pub(super) fn shuffled<T>(
    items: &mut [T],
    random: &mut TemplatePlacementRandom,
) -> AssetResult<()> {
    for n in (2..=items.len()).rev() {
        let i = template_random_int(random, narrow(n as i64)?)? as usize;
        items.swap(n - 1, i);
    }
    Ok(())
}
pub(super) const ROTATIONS: [BlockRotation; 4] = [
    BlockRotation::None,
    BlockRotation::Clockwise90,
    BlockRotation::Clockwise180,
    BlockRotation::Counterclockwise90,
];
pub(super) fn jigsaw_transform(origin: [i32; 3], rotation: BlockRotation) -> TemplateTransform {
    TemplateTransform {
        origin,
        pivot: [0; 3],
        rotation,
        mirror: BlockMirror::None,
    }
}
/// Exact StructureTemplate.getJigsaws + SinglePoolElement priority shuffle.
/// Jigsaw block palette choice is coordinate-seeded by the placement origin;
/// the template loader's block-entity list is sorted Y, X, Z before shuffle.
pub(super) fn shuffled_connectors(
    assets: &WorldgenAssets,
    element: &crate::worldgen::PoolElement,
    origin: [i32; 3],
    rotation: BlockRotation,
    r: &mut TemplatePlacementRandom,
) -> AssetResult<Vec<JigsawConnector>> {
    match element {
        crate::worldgen::PoolElement::Empty => Ok(Vec::new()),
        crate::worldgen::PoolElement::Feature { .. } => Ok(vec![JigsawConnector {
            pos: origin,
            front: ConnectorDirection::Down,
            top: ConnectorDirection::South,
            rollable: true,
            name: None,
            target: "minecraft:empty".to_owned(),
            pool: "minecraft:empty".to_owned(),
            placement_priority: 0,
            selection_priority: 0,
        }]),
        crate::worldgen::PoolElement::List { elements, .. } => {
            let first = elements
                .first()
                .ok_or_else(|| fail("empty list pool element"))?;
            shuffled_connectors(assets, first, origin, rotation, r)
        }
        crate::worldgen::PoolElement::Single { location, .. } => {
            let t = assets.templates.planning(location)?;
            if t.connector_palettes.is_empty() {
                return Ok(Vec::new());
            }
            let index = LegacyStructureRandom::seeded(block_position_seed(origin))
                .int(narrow(t.connector_palettes.len() as i64)?)? as usize;
            let transform = jigsaw_transform(origin, rotation);
            let mut entries = Vec::new();
            for b in &t.connector_palettes[index] {
                let raw = b.state;
                let nbt = b
                    .nbt
                    .as_ref()
                    .ok_or_else(|| fail("jigsaw connector NBT missing"))?;
                let (raw_front, _) = jigsaw_orientation(assets, raw)?;
                let state = transform.state(&assets.transforms, raw)?;
                let (front, top) = jigsaw_orientation(assets, state)?;
                let rollable = match nbt.get_str("joint") {
                    Some("rollable") => true,
                    Some("aligned") => false,
                    _ => matches!(raw_front, ConnectorDirection::Up | ConnectorDirection::Down),
                };
                let c = JigsawConnector {
                    pos: transform.block(b.position)?,
                    front,
                    top,
                    rollable,
                    name: Some(normalize_identifier(
                        nbt.get_str("name").unwrap_or("minecraft:empty"),
                    )),
                    target: normalize_identifier(
                        nbt.get_str("target").unwrap_or("minecraft:empty"),
                    ),
                    pool: normalize_identifier(nbt.get_str("pool").unwrap_or("minecraft:empty")),
                    placement_priority: nbt.get_int("placement_priority").unwrap_or(0),
                    selection_priority: nbt.get_int("selection_priority").unwrap_or(0),
                };
                entries.push(([b.position[1], b.position[0], b.position[2]], c));
            }
            entries.sort_by_key(|(k, _)| *k);
            let mut out: Vec<_> = entries.into_iter().map(|(_, v)| v).collect();
            shuffled(&mut out, r)?;
            out.sort_by_key(|c| std::cmp::Reverse(c.selection_priority));
            Ok(out)
        }
    }
}
pub(super) fn projection_of(
    e: &crate::worldgen::PoolElement,
) -> AssetResult<crate::worldgen::PoolProjection> {
    match e {
        crate::worldgen::PoolElement::Single { projection, .. }
        | crate::worldgen::PoolElement::List { projection, .. }
        | crate::worldgen::PoolElement::Feature { projection, .. } => Ok(*projection),
        crate::worldgen::PoolElement::Empty => Err(fail("empty element has no placed projection")),
    }
}
pub(super) fn union_box(a: P1Box, b: P1Box) -> P1Box {
    P1Box {
        min: std::array::from_fn(|i| a.min[i].min(b.min[i])),
        max_exclusive: std::array::from_fn(|i| a.max_exclusive[i].max(b.max_exclusive[i])),
    }
}
pub(super) fn move_box(b: P1Box, delta: [i32; 3]) -> AssetResult<P1Box> {
    P1Box::half_open(add_pos(b.min, delta)?, add_pos(b.max_exclusive, delta)?)
}
pub(super) fn subtract_pos(a: [i32; 3], b: [i32; 3]) -> AssetResult<[i32; 3]> {
    Ok([
        narrow(i64::from(a[0]) - i64::from(b[0]))?,
        narrow(i64::from(a[1]) - i64::from(b[1]))?,
        narrow(i64::from(a[2]) - i64::from(b[2]))?,
    ])
}
pub(super) fn element_box(
    assets: &WorldgenAssets,
    e: &crate::worldgen::PoolElement,
    origin: [i32; 3],
    rotation: BlockRotation,
) -> AssetResult<P1Box> {
    match e {
        crate::worldgen::PoolElement::Single { location, .. } => {
            let t = assets.templates.planning(location)?;
            jigsaw_transform(origin, rotation).bounds(t.size)
        }
        crate::worldgen::PoolElement::Feature { .. } => P1Box::from_inclusive(origin, origin),
        crate::worldgen::PoolElement::List { elements, .. } => {
            let mut acc = None;
            for child in elements {
                if matches!(child, crate::worldgen::PoolElement::Empty) {
                    continue;
                }
                let b = element_box(assets, child, origin, rotation)?;
                acc = Some(acc.map_or(b, |a| union_box(a, b)));
            }
            acc.ok_or_else(|| fail("empty list pool bounding box"))
        }
        crate::worldgen::PoolElement::Empty => Err(fail("empty pool element has no bounding box")),
    }
}
pub(super) fn alias_id<'a>(aliases: &'a BTreeMap<String, String>, pool: &'a str) -> &'a str {
    aliases.get(pool).map_or(pool, String::as_str)
}
pub(super) fn pool_max_y(assets: &WorldgenAssets, id: &str) -> AssetResult<i32> {
    let Some(pool) = assets.pools.get(id) else {
        return Ok(0);
    };
    let mut max = 0i32;
    for (_, element) in &pool.elements {
        if matches!(element, crate::worldgen::PoolElement::Empty) {
            continue;
        }
        let b = element_box(assets, element, [0; 3], BlockRotation::None)?;
        max = max.max(b.max_exclusive[1] - b.min[1]);
    }
    Ok(max)
}
pub(super) fn expansion_span(
    assets: &WorldgenAssets,
    aliases: &BTreeMap<String, String>,
    bounds: P1Box,
    connectors: &[JigsawConnector],
    enabled: bool,
) -> AssetResult<i32> {
    if !enabled || bounds.max_exclusive[1] - bounds.min[1] > 16 {
        return Ok(0);
    }
    let mut max = 0;
    for c in connectors {
        if !bounds.contains(add_pos(c.pos, c.front.delta())?) {
            continue;
        }
        let id = alias_id(aliases, &c.pool);
        max = max.max(pool_max_y(assets, id)?);
        if let Some(p) = assets.pools.get(id) {
            max = max.max(pool_max_y(assets, &p.fallback)?);
        }
    }
    Ok(max)
}
