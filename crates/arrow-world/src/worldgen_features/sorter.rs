use super::*;
use crate::types::MIN_SECTION_Y;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A generator's global FeatureSorter index, not the position of the entry
/// in an individual biome array. FIN must provide actual sorted indices for
/// that biome source; this standalone core never invents them from key order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureInvocation {
    pub step_index: u8,
    pub feature_index: i32,
    pub placed_feature: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeaturePlacementIssue {
    pub step_index: u8,
    pub feature_index: i32,
    pub placed_feature: String,
    pub position: Pos,
    pub error: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeatureDecorationReport {
    pub placed: usize,
    pub skipped: usize,
    pub changed_blocks: usize,
    pub postprocess_positions: usize,
    pub errors: Vec<FeaturePlacementIssue>,
}
impl FeatureDecorationReport {
    fn error(&mut self, inv: &FeatureInvocation, p: Pos, error: FeatureError) {
        self.errors.push(FeaturePlacementIssue {
            step_index: inv.step_index,
            feature_index: inv.feature_index,
            placed_feature: inv.placed_feature.clone(),
            position: p,
            error: error.to_string(),
        });
    }
}
pub(super) struct AttemptBudget {
    pub(super) remaining: usize,
}
impl AttemptBudget {
    fn consume(&mut self) -> FeatureResult<()> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(FeatureError::Capacity("placement chain work"))?;
        Ok(())
    }
}
pub(super) fn configured_value<'a>(
    data: &'a OfficialFeatureData<'_>,
    v: &'a Value,
) -> FeatureResult<&'a Value> {
    if let Some(id) = v.as_str() {
        data.configured(id)
    } else {
        obj(v)?;
        Ok(v)
    }
}
pub(super) fn placed_value<'a>(
    data: &'a OfficialFeatureData<'_>,
    v: &'a Value,
) -> FeatureResult<&'a Value> {
    if let Some(id) = v.as_str() {
        data.placed(id)
    } else {
        obj(v)?;
        Ok(v)
    }
}

pub(super) fn apply_extended(
    tx: &mut FeatureTxn<'_, '_>,
    plan: crate::worldgen_features_ext::StagedFeaturePlan,
) -> FeatureResult<bool> {
    if !plan.completed {
        return Ok(false);
    }
    // Validate all preimages against the still-open transaction before staging.
    for write in &plan.writes {
        let q = Pos::new(write.pos[0], write.pos[1], write.pos[2]);
        if tx.read(q)? != write.before {
            return Err(invalid("extended feature stale preimage"));
        }
        tx.data.state(write.state_id)?;
        if tx.region.contains_entity(q)? {
            return Err(FeatureError::BlockEntity(q));
        }
    }
    for &[x, y, z] in &plan.postprocess {
        tx.read(Pos::new(x, y, z))?;
    }
    for write in plan.writes {
        tx.write(
            Pos::new(write.pos[0], write.pos[1], write.pos[2]),
            write.state_id,
        )?;
    }
    for [x, y, z] in plan.postprocess {
        tx.mark_postprocess(Pos::new(x, y, z))?;
    }
    tx.effects.extend(plan.effects);
    Ok(true)
}
pub(super) fn extended_feature(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
) -> FeatureResult<bool> {
    let plan = crate::worldgen_features_ext::stage_feature(
        tx.data.assets,
        &*tx.region,
        &tx.writes,
        &mut r.source,
        v,
        [p.x, p.y, p.z],
    )
    .map_err(|e| missing(e.to_string()))?;
    apply_extended(tx, plan)
}

pub(super) fn configured_attempt(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    budget: &mut AttemptBudget,
    depth: usize,
) -> FeatureResult<bool> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("configured feature recursion"));
    }
    budget.consume()?;
    let feat_ty = string(get(v, "type")?)?;
    if !tx.region.in_height(p) && feat_ty != "minecraft:ore" {
        return Ok(false);
    }
    match feat_ty {
        "minecraft:tree" => tree_feature(tx, r, v, p),
        "minecraft:simple_block" => simple_block(tx, r, v, p),
        "minecraft:disk" => disk(tx, r, v, p),
        "minecraft:scattered_ore" => scattered_ore(tx, r, v, p),
        "minecraft:ore"
        | "minecraft:block_column"
        | "minecraft:end_island"
        | "minecraft:end_gateway"
        | "minecraft:spring_feature"
        | "minecraft:monster_room"
        | "minecraft:huge_red_mushroom"
        | "minecraft:huge_brown_mushroom"
        | "minecraft:bamboo"
        | "minecraft:delta_feature" => extended_feature(tx, r, v, p),
        "minecraft:random_selector" => {
            for f in array(get(v, "features")?)? {
                if r.next_float() < probability(get(f, "chance")?)? {
                    return nested_placed(tx, r, get(f, "feature")?, p, budget, depth + 1);
                }
            }
            nested_placed(tx, r, get(v, "default")?, p, budget, depth + 1)
        }
        "minecraft:random_boolean_selector" => {
            let key = if r.bits(1) != 0 {
                "feature_true"
            } else {
                "feature_false"
            };
            nested_placed(tx, r, get(v, key)?, p, budget, depth + 1)
        }
        "minecraft:simple_random_selector" => {
            let list = array(get(v, "features")?)?;
            let n = i32::try_from(list.len()).map_err(|_| invalid("selector size"))?;
            let index = r.next_int(n)? as usize;
            nested_placed(tx, r, &list[index], p, budget, depth + 1)
        }
        "minecraft:weighted_random_selector" => {
            let chosen = weighted(r, array(get(v, "features")?)?)?;
            nested_placed(tx, r, chosen, p, budget, depth + 1)
        }
        "minecraft:sequence" => {
            for feature in array(get(v, "features")?)? {
                if !nested_placed(tx, r, feature, p, budget, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "minecraft:no_op" => Ok(true),
        ty => Err(missing(format!("configured feature {ty}"))),
    }
}
pub(super) fn nested_placed(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    budget: &mut AttemptBudget,
    depth: usize,
) -> FeatureResult<bool> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("placed feature recursion"));
    }
    let data = tx.data;
    let placed = placed_value(data, v)?;
    let feature = configured_value(data, get(placed, "feature")?)?;
    nested_chain(
        tx,
        r,
        PlacementChain {
            feature,
            mods: array(get(placed, "placement")?)?,
            at: 0,
        },
        p,
        budget,
        depth,
    )
}
pub(super) struct PlacementChain<'a> {
    feature: &'a Value,
    mods: &'a [Value],
    at: usize,
}
pub(super) fn nested_chain(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    chain: PlacementChain<'_>,
    p: Pos,
    budget: &mut AttemptBudget,
    depth: usize,
) -> FeatureResult<bool> {
    let PlacementChain { feature, mods, at } = chain;
    budget.consume()?;
    if mods.len() > MAX_RECURSION {
        return Err(FeatureError::Capacity("placement chain length"));
    }
    if at == mods.len() {
        let mark = tx.checkpoint();
        let result = configured_attempt(tx, r, feature, p, budget, depth);
        if !matches!(result, Ok(true)) {
            tx.rollback(mark);
        }
        return result;
    }
    let positions = modifier_positions(tx, r, &mods[at], p, None)?;
    let mut success = false;
    for q in positions {
        // 26.3 FeaturePlacer pushes emitted positions in reverse onto a
        // stack, then consumes them in original order. Subsequent modifier
        // and feature RNG consumption interleaves with each branch.
        let one = nested_chain(
            tx,
            r,
            PlacementChain {
                feature,
                mods,
                at: at + 1,
            },
            q,
            budget,
            depth,
        )?;
        success |= one;
    }
    Ok(success)
}
pub(super) fn root_chain(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    chain: PlacementChain<'_>,
    p: Pos,
    inv: &FeatureInvocation,
    budget: &mut AttemptBudget,
    report: &mut FeatureDecorationReport,
) -> FeatureResult<()> {
    let PlacementChain { feature, mods, at } = chain;
    budget.consume()?;
    if mods.len() > MAX_RECURSION {
        return Err(FeatureError::Capacity("placement chain length"));
    }
    if at == mods.len() {
        tx.discard();
        match configured_attempt(tx, r, feature, p, budget, 0) {
            Ok(true) => match tx.commit() {
                Ok((blocks, effects)) => {
                    if blocks == 0 && effects == 0 {
                        report.skipped += 1;
                    } else {
                        report.placed += 1;
                        report.changed_blocks += blocks;
                        report.postprocess_positions += effects;
                    }
                }
                Err(e) => {
                    tx.discard();
                    report.error(inv, p, e);
                }
            },
            Ok(false) => {
                tx.discard();
                report.skipped += 1;
            }
            Err(e) => {
                tx.discard();
                report.error(inv, p, e);
            }
        }
        return Ok(());
    }
    let positions = match modifier_positions(tx, r, &mods[at], p, Some(&inv.placed_feature)) {
        Ok(v) => v,
        Err(e) => {
            report.error(inv, p, e);
            return Ok(());
        }
    };
    if positions.is_empty() {
        report.skipped += 1;
    }
    for q in positions {
        root_chain(
            tx,
            r,
            PlacementChain {
                feature,
                mods,
                at: at + 1,
            },
            q,
            inv,
            budget,
            report,
        )?;
    }
    Ok(())
}
/// Local full attempt isolation. Prior successful postimages are retained
/// when a distinct attempt fails. No native world, chunk publication, block
/// entities, feature-order sorting or authoritative protochunk lighting is
/// manufactured; caller owns the region and ordered feature indices.
pub fn decorate_region(
    data: &OfficialFeatureData<'_>,
    region: &mut DecorationRegion,
    world_seed: i64,
    center_chunk: (i32, i32),
    invocations: &[FeatureInvocation],
) -> FeatureResult<FeatureDecorationReport> {
    if !region.chunks.contains_key(&center_chunk) {
        return Err(FeatureError::MissingChunk(center_chunk));
    }
    let x = center_chunk
        .0
        .checked_mul(16)
        .ok_or_else(|| invalid("chunk x"))?;
    let z = center_chunk
        .1
        .checked_mul(16)
        .ok_or_else(|| invalid("chunk z"))?;
    let origin = Pos::new(x, region.build_height.start, z);
    let mut prior = None;
    for inv in invocations {
        let key = (inv.step_index, inv.feature_index);
        if inv.step_index > 10 || inv.feature_index < 0 || prior.is_some_and(|p| p >= key) {
            return Err(invalid("feature invocation order or index"));
        }
        data.placed(&inv.placed_feature)?;
        prior = Some(key);
    }
    let seed = FeatureRandom::decoration_seed(world_seed, x, z);
    let mut report = FeatureDecorationReport::default();
    let mut r = FeatureRandom::from_seed(seed);
    for inv in invocations {
        r.reseed(FeatureRandom::feature_seed(
            seed,
            inv.feature_index,
            i32::from(inv.step_index),
        ));
        let row = data.placed(&inv.placed_feature)?;
        let feature = configured_value(data, get(row, "feature")?)?;
        let modifiers = array(get(row, "placement")?)?;
        let mut budget = AttemptBudget { remaining: 65_536 };
        let mut tx = FeatureTxn::new(region, data);
        if let Err(error) = root_chain(
            &mut tx,
            &mut r,
            PlacementChain {
                feature,
                mods: modifiers,
                at: 0,
            },
            origin,
            inv,
            &mut budget,
            &mut report,
        ) {
            tx.discard();
            report.error(inv, origin, error);
        }
    }
    Ok(report)
}
/// Direct, real configured-feature execution for an already selected position.
/// Useful for the tree/camp-like standalone engine; not a claim that the
/// native placement chain or global feature indices have been established.
pub fn execute_configured_feature(
    data: &OfficialFeatureData<'_>,
    region: &mut DecorationRegion,
    configured_id: &str,
    position: Pos,
    seed: i64,
) -> FeatureResult<(usize, usize)> {
    let v = data.configured(configured_id)?;
    let mut r = FeatureRandom::from_seed(seed);
    let mut tx = FeatureTxn::new(region, data);
    let mut budget = AttemptBudget { remaining: 65_536 };
    if configured_attempt(&mut tx, &mut r, v, position, &mut budget, 0)? {
        tx.commit()
    } else {
        Ok((0, 0))
    }
}

/// MC 26.3 FeatureSorter.buildFeaturesPerStep on the pinned holder IDs.
/// The input is the generator's possibleBiomes encounter order (the Java
/// constructor uses List.copyOf(biomeSource.possibleBiomes())). Registry IDs
/// identify the same holder throughout these official direct lists.
#[derive(Clone, Debug)]
pub struct FeatureSorter {
    steps: Vec<Vec<String>>,
    possible: BTreeSet<String>,
    positions: BTreeMap<(u8, String), i32>,
}
pub(super) type SortNode = (u8, usize);
impl FeatureSorter {
    pub fn build(
        data: &OfficialFeatureData<'_>,
        ordered_possible_biomes: &[String],
    ) -> FeatureResult<Self> {
        let mut ids = BTreeMap::<String, usize>::new();
        let mut names = Vec::new();
        let mut adjacency = BTreeMap::<SortNode, BTreeSet<SortNode>>::new();
        let mut possible = BTreeSet::new();
        let mut step_count = 0usize;
        for biome in ordered_possible_biomes {
            if !possible.insert(biome.clone()) {
                return Err(invalid(format!("duplicate possible biome {biome}")));
            }
            let definition = data.assets.registries["biome"]
                .get(biome)
                .ok_or_else(|| invalid(format!("unknown possible biome {biome}")))?;
            let holders = array(get(definition, "features")?)?;
            if holders.len() > 11 {
                return Err(invalid("feature step count"));
            }
            step_count = step_count.max(holders.len());
            let mut flat = Vec::new();
            for (step, list) in holders.iter().enumerate() {
                // All pinned biome lists are direct located holder IDs.
                // Preserve their exact encounter ordering, not key sorting.
                for v in array(list)? {
                    let id = string(v)?;
                    data.placed(id)?;
                    let global = if let Some(&n) = ids.get(id) {
                        n
                    } else {
                        let n = names.len();
                        names.push(id.to_owned());
                        ids.insert(id.to_owned(), n);
                        n
                    };
                    flat.push((step as u8, global));
                }
            }
            for (i, &n) in flat.iter().enumerate() {
                let edges = adjacency.entry(n).or_default();
                if let Some(&next) = flat.get(i + 1) {
                    edges.insert(next);
                }
            }
        }
        // Java TreeMap/TreeSet comparator = (step, first-discovered ID).
        // Graph.depthFirstSearch marks gray, visits outgoing TreeSet in
        // comparator order, marks black and emits postorder. Iterative DFS
        // here avoids recursion-depth dependence without changing order.
        let mut finished = BTreeSet::new();
        let mut active = BTreeSet::new();
        let mut postorder = Vec::new();
        for &root in adjacency.keys() {
            if finished.contains(&root) {
                continue;
            }
            active.insert(root);
            let mut stack = vec![(
                root,
                adjacency[&root].iter().copied().collect::<Vec<_>>(),
                0usize,
            )];
            while let Some((node, edges, next)) = stack.last_mut() {
                if let Some(&neighbor) = edges.get(*next) {
                    *next += 1;
                    if finished.contains(&neighbor) {
                        continue;
                    }
                    if active.contains(&neighbor) {
                        return Err(invalid(format!(
                            "feature order cycle at step {} feature {}",
                            neighbor.0, names[neighbor.1]
                        )));
                    }
                    active.insert(neighbor);
                    let children = adjacency
                        .get(&neighbor)
                        .ok_or_else(|| invalid("feature graph node absent"))?
                        .iter()
                        .copied()
                        .collect();
                    stack.push((neighbor, children, 0));
                } else {
                    let done = *node;
                    stack.pop();
                    active.remove(&done);
                    finished.insert(done);
                    postorder.push(done);
                }
            }
        }
        postorder.reverse();
        let mut steps = vec![Vec::new(); step_count];
        let mut positions = BTreeMap::new();
        for (step, global) in postorder {
            let list = &mut steps[usize::from(step)];
            let index = i32::try_from(list.len()).map_err(|_| invalid("feature index overflow"))?;
            let id = names[global].clone();
            if positions.insert((step, id.clone()), index).is_some() {
                return Err(invalid("duplicate sorted feature identity"));
            }
            list.push(id);
        }
        Ok(Self {
            steps,
            possible,
            positions,
        })
    }
    /// Official Overworld MultiNoiseBiomeSource encounter order from the pinned parameter list.
    pub fn overworld(data: &OfficialFeatureData<'_>) -> FeatureResult<Self> {
        Self::build(data, &data.overworld_biomes)
    }
    pub fn steps(&self) -> &[Vec<String>] {
        &self.steps
    }
    pub fn index(&self, step: u8, feature: &str) -> Option<i32> {
        self.positions.get(&(step, feature.to_owned())).copied()
    }
    /// ChunkGenerator.applyBiomeDecoration unions the actual chunk-section
    /// biome holder values from the full 3x3 neighborhood, retains possible
    /// biomes, collects the global indices for each step and sorts them.
    pub fn select_for_chunk(
        &self,
        data: &OfficialFeatureData<'_>,
        region: &DecorationRegion,
        center: (i32, i32),
    ) -> FeatureResult<Vec<FeatureInvocation>> {
        let mut region_biomes = BTreeSet::new();
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                let x = center
                    .0
                    .checked_add(dx)
                    .ok_or_else(|| invalid("biome neighbor x"))?;
                let z = center
                    .1
                    .checked_add(dz)
                    .ok_or_else(|| invalid("biome neighbor z"))?;
                let chunk = region
                    .chunks
                    .get(&(x, z))
                    .ok_or(FeatureError::MissingChunk((x, z)))?;
                let first = ((region.build_height.start >> 4) - MIN_SECTION_Y) as usize;
                let end = ((region.build_height.end >> 4) - MIN_SECTION_Y) as usize;
                for section in &chunk.sections[first..end] {
                    for by in 0..4 {
                        for bz in 0..4 {
                            for bx in 0..4 {
                                let b = section.biomes.get_biome(bx, by, bz);
                                if self.possible.contains(b) {
                                    region_biomes.insert(b.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut selected = BTreeSet::new();
        for b in region_biomes {
            let definition = data.assets.registries["biome"]
                .get(&b)
                .ok_or_else(|| invalid("sorted biome disappeared"))?;
            for (step, list) in array(get(definition, "features")?)?.iter().enumerate() {
                for v in array(list)? {
                    let id = string(v)?;
                    let index = self.index(step as u8, id).ok_or_else(|| {
                        invalid(format!("missing global feature index {id} step {step}"))
                    })?;
                    selected.insert((step as u8, index));
                }
            }
        }
        let mut out = Vec::with_capacity(selected.len());
        for (step_index, feature_index) in selected {
            let placed_feature =
                self.steps[usize::from(step_index)][feature_index as usize].clone();
            out.push(FeatureInvocation {
                step_index,
                feature_index,
                placed_feature,
            });
        }
        Ok(out)
    }
}
pub fn decorate_sorted_region(
    data: &OfficialFeatureData<'_>,
    region: &mut DecorationRegion,
    world_seed: i64,
    center_chunk: (i32, i32),
    sorter: &FeatureSorter,
) -> FeatureResult<FeatureDecorationReport> {
    let selected = sorter.select_for_chunk(data, region, center_chunk)?;
    decorate_region(data, region, world_seed, center_chunk, &selected)
}

// Legacy-seeded feature noise is not the named Xoroshiro terrain stream.
