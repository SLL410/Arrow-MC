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
pub(super) fn configured_value(data: &OfficialFeatureData<'_>, v: &Value) -> FeatureResult<Value> {
    if let Some(id) = v.as_str() {
        Ok(data.configured(id)?.clone())
    } else {
        obj(v)?;
        Ok(v.clone())
    }
}
pub(super) fn placed_value(data: &OfficialFeatureData<'_>, v: &Value) -> FeatureResult<Value> {
    if let Some(id) = v.as_str() {
        Ok(data.placed(id)?.clone())
    } else {
        obj(v)?;
        Ok(v.clone())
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
    if !tx.region.in_height(p) {
        return Ok(false);
    }
    match string(get(v, "type")?)? {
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
    let placed = placed_value(tx.data, v)?;
    let feature = configured_value(tx.data, get(&placed, "feature")?)?;
    nested_chain(
        tx,
        r,
        PlacementChain {
            feature: &feature,
            mods: array(get(&placed, "placement")?)?,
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
        let checkpoint = tx.writes.clone();
        let effects = tx.postprocess.clone();
        let result = configured_attempt(tx, r, feature, p, budget, depth);
        if !matches!(result, Ok(true)) {
            tx.writes = checkpoint;
            tx.postprocess = effects;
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
    for inv in invocations {
        let mut r = FeatureRandom::from_seed(FeatureRandom::feature_seed(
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
                feature: &feature,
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
// The official NoiseBasedStateProvider passes a WorldgenRandom wrapping
// LegacyRandomSource to NormalNoise.create. That delegates forkPositional
// to the 48-bit source; each octave hashes its name with Java String.hashCode.
// Gradient math/normalization uses the same source-evidenced MC 26.3
// equations as worldgen::NamedWorldgenNoise, but with the correct source
// and without a named Xoroshiro factory. Independent feature-noise vectors
// were not run in this no-new-tests ticket.
#[derive(Clone, Debug)]
pub(super) struct LegacyNoiseRandom {
    state: u64,
}
impl LegacyNoiseRandom {
    pub(super) fn new(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ 25_214_903_917) & ((1u64 << 48) - 1),
        }
    }
    pub(super) fn bits(&mut self, n: u32) -> i32 {
        self.state = self.state.wrapping_mul(25_214_903_917).wrapping_add(11) & ((1u64 << 48) - 1);
        (self.state >> (48 - n)) as i32
    }
    fn next_int(&mut self, bound: i32) -> i32 {
        if bound & (bound - 1) == 0 {
            return ((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32;
        }
        loop {
            let bits = self.bits(31);
            let v = bits % bound;
            if bits.wrapping_sub(v).wrapping_add(bound - 1) >= 0 {
                return v;
            }
        }
    }
    fn next_long(&mut self) -> i64 {
        (i64::from(self.bits(32)) << 32).wrapping_add(i64::from(self.bits(32)))
    }
    fn next_double(&mut self) -> f64 {
        ((i64::from(self.bits(26)) << 27) + i64::from(self.bits(27))) as f64
            * (1.0 / 9_007_199_254_740_992.0)
    }
    fn positional(seed: i64, name: &str) -> Self {
        let hash = name
            .encode_utf16()
            .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)));
        Self::new(seed ^ i64::from(hash))
    }
}
pub(super) const FEATURE_GRADIENTS: [[f32; 3]; 16] = [
    [1., 1., 0.],
    [-1., 1., 0.],
    [1., -1., 0.],
    [-1., -1., 0.],
    [1., 0., 1.],
    [-1., 0., 1.],
    [1., 0., -1.],
    [-1., 0., -1.],
    [0., 1., 1.],
    [0., -1., 1.],
    [0., 1., -1.],
    [0., -1., -1.],
    [1., 1., 0.],
    [0., -1., 1.],
    [-1., 1., 0.],
    [0., -1., -1.],
];
pub(super) fn feature_noise_wrap(x: f64) -> f64 {
    const PERIOD: f64 = 33_554_432.0;
    let half = f64::from_bits((PERIOD / 2.).to_bits() - 1);
    if x >= -half && x < half {
        x
    } else {
        x - (x / PERIOD + 0.5).floor() * PERIOD
    }
}
#[derive(Debug, Clone)]
pub(super) struct LegacyGradient {
    offset: [f64; 3],
    perm: [u8; 256],
}
impl LegacyGradient {
    pub(super) fn new(r: &mut LegacyNoiseRandom, scale: f64) -> Self {
        let offset = std::array::from_fn(|_| r.next_double() * scale);
        let mut perm = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + r.next_int((256 - i) as i32) as usize;
            perm.swap(i, j);
        }
        Self { offset, perm }
    }
    fn permute(&self, i: i32) -> i32 {
        i32::from(self.perm[(i & 255) as usize])
    }
    fn perlin(&self, pos: [f64; 3]) -> f32 {
        let shifted: [f64; 3] =
            std::array::from_fn(|i| feature_noise_wrap(pos[i]) + self.offset[i]);
        let base = shifted.map(|x| x.floor() as i32);
        let d: [f32; 3] = std::array::from_fn(|i| (shifted[i] - f64::from(base[i])) as f32);
        let lerp = |t: f32, a: f32, b: f32| a + t * (b - a);
        let q = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let corner = |x: i32, y: i32, z: i32| {
            let g = FEATURE_GRADIENTS[(self
                .permute(self.permute(self.permute(base[0] + x) + base[1] + y) + base[2] + z)
                & 15) as usize];
            g[0] * (d[0] - x as f32) + g[1] * (d[1] - y as f32) + g[2] * (d[2] - z as f32)
        };
        let [tx, ty, tz] = d.map(q);
        let plane = |z| {
            lerp(
                ty,
                lerp(tx, corner(0, 0, z), corner(1, 0, z)),
                lerp(tx, corner(0, 1, z), corner(1, 1, z)),
            )
        };
        lerp(tz, plane(0), plane(1))
    }
    fn simplex2(&self, x: f64, z: f64) -> f32 {
        let x = x + self.offset[0];
        let z = z + self.offset[1];
        let f2 = 0.5 * (3.0f64.sqrt() - 1.0);
        let g2 = (3.0 - 3.0f64.sqrt()) / 6.0;
        let skew = (x + z) * f2;
        let i = (x + skew).floor() as i32;
        let j = (z + skew).floor() as i32;
        let unskew = f64::from(i.wrapping_add(j)) * g2;
        let x0 = x - (f64::from(i) - unskew);
        let z0 = z - (f64::from(j) - unskew);
        let (ix, iz) = if x0 > z0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - f64::from(ix) + g2;
        let z1 = z0 - f64::from(iz) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let z2 = z0 - 1.0 + 2.0 * g2;
        let i = i & 255;
        let j = j & 255;
        let g0 = self.permute(i + self.permute(j)) % 12;
        let g1 = self.permute(i + ix + self.permute(j + iz)) % 12;
        let g2i = self.permute(i + 1 + self.permute(j + 1)) % 12;
        let corner = |g: i32, x: f64, z: f64| {
            let t = 0.5 - x * x - z * z - 0.0;
            if t < 0.0 {
                0.0
            } else {
                let t = t * t;
                let [a, b, c] = FEATURE_GRADIENTS[g as usize].map(f64::from);
                t * t * (a * x + b * z + c * 0.0)
            }
        };
        (70.0 * (corner(g0, x0, z0) + corner(g1, x1, z1) + corner(g2i, x2, z2))) as f32
    }
}
#[derive(Debug)]
pub(super) struct LegacyFeatureNoise {
    layers: Vec<(LegacyGradient, f64, f32)>,
}
impl LegacyFeatureNoise {
    pub(super) fn new(seed: i64, params: &Value) -> FeatureResult<Self> {
        let base = int(get(params, "base_octave")?)?;
        let amplitude = get(params, "base_amplitude")?
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| invalid("noise base amplitude"))?;
        let count = int_field(params, "octave_count", 1)?;
        if !(-32..=32).contains(&base) || !(1..=32).contains(&count) {
            return Err(invalid("normal noise octave range"));
        }
        if let Some(n) = params.get("normalization")
            && !matches!(n.as_str(), Some("enabled") | Some("minecraft:enabled"))
        {
            return Err(missing("normal noise normalization variant"));
        }
        let modifiers = if let Some(v) = params.get("amplitude_modifiers") {
            let list = array(v)?;
            if list.len() != count as usize {
                return Err(invalid("octave modifier count"));
            }
            list.iter()
                .map(|v| {
                    v.as_f64()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| invalid("octave modifier"))
                })
                .collect::<FeatureResult<Vec<_>>>()?
        } else {
            vec![1.0; count as usize]
        };
        let mut r = LegacyNoiseRandom::new(seed);
        let factories = [r.next_long(), r.next_long()];
        let mut frequency = 2.0f64.powi(base);
        let mut amp = amplitude * (0.5f64.powi(1 - count) / (0.5f64.powi(-count) - 1.0));
        let mut deviation = 0.0;
        let mut abs_sum = 0.0;
        let mut compensation = 0.0;
        let mut octaves = Vec::new();
        for (i, m) in modifiers.into_iter().enumerate() {
            if m != 0.0 {
                let a = amp * m;
                let term = 0.2702247831245211 * a.abs();
                deviation += term * term;
                let compensated = a.abs() - compensation;
                let s = abs_sum + compensated;
                compensation = (s - abs_sum) - compensated;
                abs_sum = s;
                octaves.push((base + i as i32, frequency, a));
            }
            amp *= 0.5;
            frequency *= 2.0;
        }
        let norm = if deviation == 0.0 {
            0.0
        } else {
            ((abs_sum - compensation) * (1.0 / 3.0)) / (deviation.sqrt() * 2.0f64.sqrt())
        };
        if !norm.is_finite() {
            return Err(invalid("normal noise normalization"));
        }
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for (i, f, a) in octaves {
            let key = format!("octave_{i}");
            let amplitude = (a * norm) as f32;
            for (factory, scale) in [(factories[0], 1.0), (factories[1], 1.0181268882175227)] {
                layers.push((
                    LegacyGradient::new(&mut LegacyNoiseRandom::positional(factory, &key), 256.0),
                    f * scale,
                    amplitude,
                ));
            }
        }
        Ok(Self { layers })
    }
    fn sample(&self, p: [f64; 3]) -> f32 {
        let mut result = 0.0f32;
        for (g, f, a) in &self.layers {
            result += *a * g.perlin(p.map(|v| v * *f));
        }
        result
    }
}
pub(super) fn noise_sample(
    data: &OfficialFeatureData<'_>,
    seed: i64,
    params: &Value,
    scale: f32,
    p: Pos,
) -> FeatureResult<f32> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid("noise provider scale"));
    }
    let key = (seed, params.to_string());
    let mut cache = data.feature_noise.lock();
    if !cache.contains_key(&key) {
        cache.insert(key.clone(), LegacyFeatureNoise::new(seed, params)?);
    }
    let noise = cache
        .get(&key)
        .ok_or_else(|| invalid("feature noise cache invariant"))?;
    let scale = f64::from(scale);
    Ok(noise.sample([
        f64::from(p.x) * scale,
        f64::from(p.y) * scale,
        f64::from(p.z) * scale,
    ]))
}
pub(super) fn noise_index(value: f32, len: usize) -> FeatureResult<usize> {
    if len == 0 || !value.is_finite() {
        return Err(invalid("noise provider state list/value"));
    }
    let v = ((1.0 + value) / 2.0).clamp(0.0, 0.9999);
    Ok((v * len as f32) as usize)
}
pub(super) fn finite_f64(v: &Value) -> FeatureResult<f64> {
    v.as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| invalid("expected finite double"))
}
pub(super) fn finite_f32(v: &Value) -> FeatureResult<f32> {
    let f = finite_f64(v)? as f32;
    if f.is_finite() {
        Ok(f)
    } else {
        Err(invalid("expected finite float"))
    }
}
pub(super) fn noise_provider(
    data: &OfficialFeatureData<'_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    kind: &str,
) -> FeatureResult<u32> {
    let seed = get(v, "seed")?
        .as_i64()
        .ok_or_else(|| invalid("noise seed"))?;
    let scale = finite_f32(get(v, "scale")?)?;
    let params = get(v, "noise")?;
    let sample = |pos| noise_sample(data, seed, params, scale, pos);
    match kind {
        "minecraft:noise" => {
            let states = array(get(v, "states")?)?;
            data.state_spec(&states[noise_index(sample(p)?, states.len())?])
        }
        "minecraft:noise_threshold" => {
            let threshold = finite_f32(get(v, "threshold")?)?;
            let values = if sample(p)? < threshold {
                get(v, "low_states")?
            } else if r.next_float() < probability(get(v, "high_chance")?)? {
                get(v, "high_states")?
            } else {
                return data.state_spec(get(v, "default_state")?);
            };
            let states = array(values)?;
            let len = i32::try_from(states.len()).map_err(|_| invalid("noise state list"))?;
            data.state_spec(&states[r.next_int(len)? as usize])
        }
        "minecraft:dual_noise" => {
            let slow_scale = finite_f32(get(v, "slow_scale")?)?;
            let slow = get(v, "slow_noise")?;
            let range = array(get(v, "variety")?)?;
            if range.len() != 2 {
                return Err(invalid("noise variety range"));
            }
            let lo = int(&range[0])?;
            let hi = int(&range[1])?;
            if lo < 1 || hi < lo || hi > 64 {
                return Err(invalid("noise variety bounds"));
            }
            let slow_value = |p| noise_sample(data, seed, slow, slow_scale, p);
            let value = slow_value(p)?;
            let t = ((f64::from(value) + 1.0) / 2.0).clamp(0.0, 1.0);
            let count = (f64::from(lo) + t * f64::from(hi + 1 - lo)) as usize;
            let states = array(get(v, "states")?)?;
            let mut selected = Vec::with_capacity(count);
            for i in 0..count {
                let q = p.offset(i as i32 * 54_545, 0, i as i32 * 34_234)?;
                selected
                    .push(data.state_spec(&states[noise_index(slow_value(q)?, states.len())?])?);
            }
            Ok(selected[noise_index(sample(p)?, selected.len())?])
        }
        _ => Err(invalid("wrong noise provider dispatch")),
    }
}
pub(super) fn biome_info_noise(data: &OfficialFeatureData<'_>, x: f64, z: f64) -> f32 {
    // Biome.BIOME_INFO_NOISE is SimplexNoise(WorldgenRandom(Legacy(2345)), true).
    // true means zero offsets, but GradientNoise still consumes all three
    // nextDouble draws before the 256-entry permutation.
    data.biome_info.simplex2(x, z)
}
