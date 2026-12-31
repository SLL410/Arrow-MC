use super::*;
use crate::anvil::DecodedChunk;
use crate::heightmap::HeightmapKind;
use crate::types::{MAX_Y_EXCLUSIVE, MIN_SECTION_Y, MIN_Y};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Actual caller-owned generated chunks. Missing neighbors are errors,
/// never synthesized air or implicit loads. The stored section layout
/// spans the Overworld range, while a caller can specify narrower official
/// build and noise-generator heights (e.g. Nether/End).
#[derive(Debug)]
pub struct DecorationRegion {
    pub(super) chunks: BTreeMap<(i32, i32), DecodedChunk>,
    sea_level: i32,
    postprocess: BTreeSet<Pos>,
    pub(super) build_height: std::ops::Range<i32>,
    generation_height: std::ops::Range<i32>,
}
impl DecorationRegion {
    pub fn new(chunks: BTreeMap<(i32, i32), DecodedChunk>, sea_level: i32) -> FeatureResult<Self> {
        Self::with_height_context(
            chunks,
            sea_level,
            MIN_Y..MAX_Y_EXCLUSIVE,
            MIN_Y..MAX_Y_EXCLUSIVE,
        )
    }
    /// WorldGenerationContext stores generator/level intersection for
    /// VerticalAnchor; writes still respect the actual level build range.
    /// Do not infer either range from biome or sea level.
    pub fn with_height_context(
        chunks: BTreeMap<(i32, i32), DecodedChunk>,
        sea_level: i32,
        build_height: std::ops::Range<i32>,
        generation_height: std::ops::Range<i32>,
    ) -> FeatureResult<Self> {
        if chunks.is_empty()
            || chunks
                .iter()
                .any(|(&(x, z), c)| c.chunk_x != x || c.chunk_z != z)
        {
            return Err(invalid("generated region coordinates"));
        }
        if build_height.start < MIN_Y
            || build_height.end > MAX_Y_EXCLUSIVE
            || build_height.start >= build_height.end
            || build_height.start.rem_euclid(16) != 0
            || build_height.end.rem_euclid(16) != 0
            || generation_height.start < build_height.start
            || generation_height.end > build_height.end
            || generation_height.start >= generation_height.end
        {
            return Err(invalid("generated height context"));
        }
        Ok(Self {
            chunks,
            sea_level,
            postprocess: BTreeSet::new(),
            build_height,
            generation_height,
        })
    }
    pub(crate) fn build_bounds(&self) -> std::ops::Range<i32> {
        self.build_height.clone()
    }
    pub(super) fn in_height(&self, p: Pos) -> bool {
        self.build_height.contains(&p.y)
    }
    pub fn chunks(&self) -> &BTreeMap<(i32, i32), DecodedChunk> {
        &self.chunks
    }
    pub fn postprocessing(&self) -> &BTreeSet<Pos> {
        &self.postprocess
    }
    pub fn into_parts(self) -> (BTreeMap<(i32, i32), DecodedChunk>, BTreeSet<Pos>) {
        (self.chunks, self.postprocess)
    }
    pub fn state_at(&self, p: Pos) -> FeatureResult<u32> {
        if !self.in_height(p) {
            return Err(FeatureError::Outside(p));
        }
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        Ok(c.get_block(x, p.y, z))
    }
    pub fn biome_at(&self, p: Pos) -> FeatureResult<&str> {
        if !self.in_height(p) {
            return Err(FeatureError::Outside(p));
        }
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        let sec = ((p.y >> 4) - MIN_SECTION_Y) as usize;
        Ok(c.sections[sec]
            .biomes
            .get_biome(x >> 2, ((p.y & 15) as usize) >> 2, z >> 2))
    }
    pub(super) fn contains_entity(&self, p: Pos) -> FeatureResult<bool> {
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        Ok(c.block_entities.iter().any(|b| {
            usize::from(b.local_x) == x && i32::from(b.y) == p.y && usize::from(b.local_z) == z
        }))
    }
}
/// One real staged postimage. Commit validation is complete before touching
/// chunk storage. No native BE/NBT/outbox authority is fabricated.
pub(super) struct FeatureTxn<'r, 'a> {
    pub(super) region: &'r mut DecorationRegion,
    pub(super) data: &'r OfficialFeatureData<'a>,
    pub(super) writes: BTreeMap<Pos, u32>,
    pub(super) postprocess: BTreeSet<Pos>,
}
impl<'r, 'a> FeatureTxn<'r, 'a> {
    pub(super) fn new(region: &'r mut DecorationRegion, data: &'r OfficialFeatureData<'a>) -> Self {
        Self {
            region,
            data,
            writes: BTreeMap::new(),
            postprocess: BTreeSet::new(),
        }
    }
    pub(super) fn read(&self, p: Pos) -> FeatureResult<u32> {
        let id = match self.writes.get(&p) {
            Some(v) => *v,
            None => self.region.state_at(p)?,
        };
        self.data.state(id)?;
        Ok(id)
    }
    pub(super) fn write(&mut self, p: Pos, id: u32) -> FeatureResult<()> {
        self.data.state(id)?;
        let old = self.read(p)?;
        if old == id {
            return Ok(());
        }
        if self.region.contains_entity(p)? {
            return Err(FeatureError::BlockEntity(p));
        }
        if self.writes.len() >= MAX_ATTEMPT_WRITES && !self.writes.contains_key(&p) {
            return Err(FeatureError::Capacity("block changes"));
        }
        if self.region.state_at(p)? == id {
            self.writes.remove(&p);
        } else {
            self.writes.insert(p, id);
        }
        Ok(())
    }
    pub(super) fn mark_postprocess(&mut self, p: Pos) -> FeatureResult<()> {
        self.read(p)?;
        if self.postprocess.len() >= MAX_ATTEMPT_WRITES && !self.postprocess.contains(&p) {
            return Err(FeatureError::Capacity("postprocess positions"));
        }
        self.postprocess.insert(p);
        Ok(())
    }
    pub(super) fn discard(&mut self) {
        self.writes.clear();
        self.postprocess.clear();
    }
    pub(super) fn commit(&mut self) -> FeatureResult<(usize, usize)> {
        for (&p, &id) in &self.writes {
            self.data.state(id)?;
            self.data.state(self.region.state_at(p)?)?;
            if self.region.contains_entity(p)? {
                return Err(FeatureError::BlockEntity(p));
            }
        }
        for &p in &self.postprocess {
            self.region.state_at(p)?;
        }
        let count = self.writes.len();
        let effects = self.postprocess.len();
        for (p, id) in std::mem::take(&mut self.writes) {
            // All keys were checked under this exclusive region borrow.
            let c = self
                .region
                .chunks
                .get_mut(&p.chunk())
                .ok_or(FeatureError::MissingChunk(p.chunk()))?;
            let (x, z) = p.local();
            c.set_block(x, p.y, z, id);
        }
        self.region.postprocess.append(&mut self.postprocess);
        Ok((count, effects))
    }
}

impl Face {
    pub(super) fn parse(v: &str) -> FeatureResult<Self> {
        match v {
            "down" => Ok(Self::Down),
            "up" => Ok(Self::Up),
            "north" => Ok(Self::North),
            "south" => Ok(Self::South),
            "west" => Ok(Self::West),
            "east" => Ok(Self::East),
            _ => Err(invalid("unknown direction")),
        }
    }
    fn axis(self) -> &'static str {
        match self {
            Self::Up | Self::Down => "y",
            Self::North | Self::South => "z",
            Self::West | Self::East => "x",
        }
    }
}
pub(super) fn inclusive(r: &mut FeatureRandom, min: i32, max: i32) -> FeatureResult<i32> {
    let bound = max
        .checked_sub(min)
        .and_then(|v| v.checked_add(1))
        .filter(|&v| v > 0)
        .ok_or_else(|| invalid("integer provider interval"))?;
    min.checked_add(r.next_int(bound)?)
        .ok_or_else(|| invalid("integer provider overflow"))
}
pub(super) fn weighted<'a>(
    r: &mut FeatureRandom,
    entries: &'a [Value],
) -> FeatureResult<&'a Value> {
    if entries.is_empty() {
        return Err(invalid("empty weighted provider"));
    }
    let mut total = 0i32;
    for e in entries {
        let w = int(get(e, "weight")?)?;
        if w <= 0 {
            return Err(invalid("nonpositive weight"));
        }
        total = total
            .checked_add(w)
            .ok_or_else(|| invalid("weight overflow"))?;
    }
    let mut n = r.next_int(total)?;
    for e in entries {
        let w = int(get(e, "weight")?)?;
        if n < w {
            return get(e, "data");
        }
        n -= w;
    }
    Err(invalid("weighted provider invariant"))
}
pub(super) fn sample_int(r: &mut FeatureRandom, v: &Value, depth: usize) -> FeatureResult<i32> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("integer provider recursion"));
    }
    if v.is_number() {
        return int(v);
    }
    match string(get(v, "type")?)? {
        "minecraft:constant" => int(get(v, "value")?),
        "minecraft:uniform" => inclusive(
            r,
            int(get(v, "min_inclusive")?)?,
            int(get(v, "max_inclusive")?)?,
        ),
        "minecraft:weighted_list" => {
            let chosen = weighted(r, array(get(v, "distribution")?)?)?;
            sample_int(r, chosen, depth + 1)
        }
        "minecraft:clamped" => {
            let lo = int(get(v, "min_inclusive")?)?;
            let hi = int(get(v, "max_inclusive")?)?;
            if lo > hi {
                return Err(invalid("clamped inverted interval"));
            }
            Ok(sample_int(r, get(v, "source")?, depth + 1)?.clamp(lo, hi))
        }
        "minecraft:biased_to_bottom" => {
            let lo = int(get(v, "min_inclusive")?)?;
            let hi = int(get(v, "max_inclusive")?)?;
            let span = hi
                .checked_sub(lo)
                .and_then(|v| v.checked_add(1))
                .filter(|&v| v > 0)
                .ok_or_else(|| invalid("biased interval"))?;
            let inner = r.next_int(span)? + 1;
            Ok(lo + r.next_int(inner)?)
        }
        "minecraft:trapezoid" => {
            let lo = int(get(v, "min")?)?;
            let hi = int(get(v, "max")?)?;
            let plateau = int(get(v, "plateau")?)?;
            let span = hi
                .checked_sub(lo)
                .filter(|&v| v >= 0)
                .ok_or_else(|| invalid("trapezoid interval"))?;
            if plateau < 0 || plateau > span {
                return Err(invalid("trapezoid plateau"));
            }
            // MC 26.3 TrapezoidInt has a distinct symmetric triangle draw order.
            if plateau == 0 && hi.checked_neg() == Some(lo) {
                return Ok(r.next_int(hi + 1)? - r.next_int(hi + 1)?);
            }
            if plateau == span {
                return inclusive(r, lo, hi);
            }
            let a = (span - plateau) / 2;
            let b = span - a;
            Ok(lo + r.next_int(b + 1)? + r.next_int(a + 1)?)
        }
        ty => Err(missing(format!("integer provider {ty}"))),
    }
}
pub(super) fn sample_height(
    r: &mut FeatureRandom,
    v: &Value,
    region: &DecorationRegion,
    depth: usize,
) -> FeatureResult<i32> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("height provider recursion"));
    }
    fn anchor(v: &Value, region: &DecorationRegion) -> FeatureResult<i32> {
        let a = obj(v)?;
        if a.len() != 1 {
            return Err(invalid("height anchor shape"));
        }
        let (k, v) = a
            .iter()
            .next()
            .ok_or_else(|| invalid("height anchor absent"))?;
        let n = int(v)?;
        match k.as_str() {
            "absolute" => Ok(n),
            "above_bottom" => region
                .generation_height
                .start
                .checked_add(n)
                .ok_or_else(|| invalid("height anchor overflow")),
            "below_top" => (region.generation_height.end - 1)
                .checked_sub(n)
                .ok_or_else(|| invalid("height anchor overflow")),
            "relative_to_sea_level" => region
                .sea_level
                .checked_add(n)
                .ok_or_else(|| invalid("height anchor overflow")),
            _ => Err(invalid("unknown anchor")),
        }
    }
    if let Some(kind) = v.get("type") {
        match string(kind)? {
            "minecraft:constant" => anchor(get(v, "value")?, region),
            "minecraft:uniform" => inclusive(
                r,
                anchor(get(v, "min_inclusive")?, region)?,
                anchor(get(v, "max_inclusive")?, region)?,
            ),
            "minecraft:weighted_list" => {
                let chosen = weighted(r, array(get(v, "distribution")?)?)?;
                sample_height(r, chosen, region, depth + 1)
            }
            "minecraft:trapezoid" => {
                let lo = anchor(get(v, "min_inclusive")?, region)?;
                let hi = anchor(get(v, "max_inclusive")?, region)?;
                let plateau = int_field(v, "plateau", 0)?;
                let span = hi
                    .checked_sub(lo)
                    .filter(|&v| v >= 0)
                    .ok_or_else(|| invalid("height trapezoid interval"))?;
                if plateau < 0 {
                    return Err(invalid("height plateau"));
                }
                if plateau >= span {
                    return inclusive(r, lo, hi);
                }
                let a = (span - plateau) / 2;
                let b = span - a;
                Ok(lo + r.next_int(b + 1)? + r.next_int(a + 1)?)
            }
            ty => Err(missing(format!("height provider {ty}"))),
        }
    } else {
        anchor(v, region)
    }
}
pub(super) fn holder_matches(
    data: &OfficialFeatureData<'_>,
    id: u32,
    v: &Value,
) -> FeatureResult<bool> {
    if let Some(s) = v.as_str() {
        if s.starts_with('#') {
            return data.in_tag(id, s);
        }
        return Ok(data.state(id)?.name == s);
    }
    for k in array(v)? {
        if holder_matches(data, id, k)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn predicate(
    tx: &FeatureTxn<'_, '_>,
    v: &Value,
    origin: Pos,
    depth: usize,
) -> FeatureResult<bool> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("block predicate depth"));
    }
    let p = if let Some(o) = v.get("offset") {
        let a = array(o)?;
        if a.len() != 3 {
            return Err(invalid("predicate offset length"));
        }
        origin.offset(int(&a[0])?, int(&a[1])?, int(&a[2])?)?
    } else {
        origin
    };
    match string(get(v, "type")?)? {
        "minecraft:true" => Ok(true),
        "minecraft:inside_world_bounds" => {
            Ok(tx.region.in_height(p) && tx.region.chunks.contains_key(&p.chunk()))
        }
        "minecraft:matching_blocks" => holder_matches(tx.data, tx.read(p)?, get(v, "blocks")?),
        "minecraft:matching_block_tag" => tx.data.in_tag(tx.read(p)?, string(get(v, "tag")?)?),
        "minecraft:not" => Ok(!predicate(tx, get(v, "predicate")?, p, depth + 1)?),
        "minecraft:all_of" => {
            for node in array(get(v, "predicates")?)? {
                if !predicate(tx, node, p, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "minecraft:any_of" => {
            for node in array(get(v, "predicates")?)? {
                if predicate(tx, node, p, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "minecraft:matching_biomes" => {
            let b = tx.region.biome_at(p)?;
            let h = get(v, "biomes")?;
            if let Some(s) = h.as_str() {
                if s.starts_with('#') {
                    return Err(missing("biome tag predicate"));
                }
                return Ok(s == b);
            }
            Ok(array(h)?.iter().any(|v| v.as_str() == Some(b)))
        }
        "minecraft:would_survive" => {
            let state = tx.data.state_spec(get(v, "state")?)?;
            vegetation_survives(tx, p, state)
        }
        ty => Err(missing(format!(
            "block predicate {ty}; requires exact native state semantics"
        ))),
    }
}
pub(super) fn sample_state(
    tx: &FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    depth: usize,
) -> FeatureResult<Option<u32>> {
    if depth > MAX_RECURSION {
        return Err(FeatureError::Capacity("state provider recursion"));
    }
    if let Some(id) = v.as_str() {
        if let Some(provider) = tx
            .data
            .assets
            .registries
            .get("block_state_provider")
            .and_then(|r| r.get(id))
        {
            return sample_state(tx, r, provider, p, depth + 1);
        }
        return tx.data.state_spec(v).map(Some);
    }
    if v.get("type").is_none() {
        return tx.data.state_spec(v).map(Some);
    }
    match string(get(v, "type")?)? {
        "minecraft:simple" => tx.data.state_spec(get(v, "state")?).map(Some),
        "minecraft:weighted" => tx
            .data
            .state_spec(weighted(r, array(get(v, "entries")?)?)?)
            .map(Some),
        "minecraft:random_block" => {
            let b = get(v, "blocks")?;
            let members = if let Some(id) = b.as_str() {
                if let Some(tag) = id.strip_prefix('#') {
                    tx.data
                        .tag_order
                        .get(tag)
                        .cloned()
                        .ok_or_else(|| invalid(format!("unknown ordered tag {tag}")))?
                } else {
                    vec![id.to_owned()]
                }
            } else {
                array(b)?
                    .iter()
                    .map(|v| Ok(string(v)?.to_owned()))
                    .collect::<FeatureResult<Vec<_>>>()?
            };
            if members.is_empty() {
                return Ok(None);
            }
            let len = i32::try_from(members.len()).map_err(|_| invalid("block holder size"))?;
            tx.data
                .default(&members[r.next_int(len)? as usize])
                .map(Some)
        }
        "minecraft:copy_properties" => {
            let Some(mut id) = sample_state(tx, r, get(v, "source")?, p, depth + 1)? else {
                return Ok(None);
            };
            let old = tx.read(p)?;
            let base = tx.data.state(id)?;
            let current = tx.data.state(old)?;
            if base.name == current.name {
                return Ok(Some(old));
            }
            let base_domain = &tx.data.domains[&base.name];
            let source_domain = &tx.data.domains[&current.name];
            for (name, value) in &current.properties {
                let Some(target_values) = base_domain.get(name) else {
                    continue;
                };
                let Some(source_values) = source_domain.get(name) else {
                    continue;
                };
                if target_values != source_values {
                    continue;
                }
                let bools = target_values.len() == 2
                    && target_values.contains("true")
                    && target_values.contains("false");
                let integers = target_values.iter().all(|v| v.parse::<i32>().is_ok());
                // Property.equals includes Java value class; equal textual
                // enum domains alone cannot prove shared cross-block identity.
                if !bools && !integers {
                    return Err(missing(format!(
                        "copy-properties enum class identity {name}"
                    )));
                }
                id = tx.data.property(id, name, value)?;
            }
            Ok(Some(id))
        }
        "minecraft:noise" | "minecraft:noise_threshold" | "minecraft:dual_noise" => {
            noise_provider(tx.data, r, v, p, string(get(v, "type")?)?).map(Some)
        }
        "minecraft:rotated" => {
            // RotatedBlockProvider samples Direction.values() first, then
            // its nested provider, then uses axis/facing/horizontal_facing.
            let face = match v.get("direction") {
                Some(d) => Face::parse(string(d)?)?,
                None => SIX[r.next_int(6)? as usize],
            };
            let Some(mut id) = sample_state(tx, r, get(v, "state")?, p, depth + 1)? else {
                return Ok(None);
            };
            if tx.data.state(id)?.properties.contains_key("axis") {
                id = tx.data.property(id, "axis", face.axis())?;
            }
            if tx.data.state(id)?.properties.contains_key("facing") {
                let state = tx.data.state(id)?.clone();
                // trySetValue only changes the concrete property's accepted enum.
                let mut candidate = state;
                candidate
                    .properties
                    .insert("facing".into(), face.key().into());
                if let Some(known) = tx.data.assets.transforms.resolve_exact(&candidate) {
                    id = known;
                }
            }
            Ok(Some(id))
        }
        "minecraft:randomized_int" => {
            let Some(id) = sample_state(tx, r, get(v, "source")?, p, depth + 1)? else {
                return Ok(None);
            };
            let prop = string(get(v, "property")?)?;
            if !tx
                .data
                .state(id)?
                .properties
                .get(prop)
                .is_some_and(|v| v.parse::<i32>().is_ok())
            {
                return Ok(Some(id));
            }
            let value = sample_int(r, get(v, "values")?, depth + 1)?;
            tx.data.property(id, prop, &value.to_string()).map(Some)
        }
        "minecraft:rule_based" => {
            for rule in array(get(v, "rules")?)? {
                if predicate(tx, get(rule, "if_true")?, p, 0)? {
                    return sample_state(tx, r, get(rule, "then")?, p, depth + 1);
                }
            }
            match v.get("fallback") {
                Some(f) => sample_state(tx, r, f, p, depth + 1),
                None => Ok(None),
            }
        }
        ty => Err(missing(format!("state provider {ty}"))),
    }
}
// DoublePlantBlock and its ordinary tall flower/grass subclasses use
// VegetationBlock::mayPlaceOn (the official supports_vegetation tag).
// Special aquatic/dripleaf/pitcher and other custom survival rules are not
// inferred from a name suffix or from the mere presence of half=lower.
pub(super) fn ordinary_double_plant(name: &str) -> bool {
    matches!(
        name,
        "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
    )
}
pub(super) fn ordinary_vegetation(name: &str) -> bool {
    ordinary_double_plant(name)
        || matches!(
            name,
            "minecraft:short_grass"
                | "minecraft:fern"
                | "minecraft:oak_sapling"
                | "minecraft:birch_sapling"
                | "minecraft:spruce_sapling"
                | "minecraft:jungle_sapling"
                | "minecraft:acacia_sapling"
                | "minecraft:dark_oak_sapling"
                | "minecraft:cherry_sapling"
                | "minecraft:pale_oak_sapling"
                | "minecraft:dandelion"
                | "minecraft:poppy"
                | "minecraft:azure_bluet"
                | "minecraft:oxeye_daisy"
                | "minecraft:cornflower"
                | "minecraft:allium"
                | "minecraft:red_tulip"
                | "minecraft:orange_tulip"
                | "minecraft:white_tulip"
                | "minecraft:pink_tulip"
        )
}
pub(super) fn vegetation_survives(tx: &FeatureTxn<'_, '_>, p: Pos, id: u32) -> FeatureResult<bool> {
    let state = tx.data.state(id)?;
    if !ordinary_vegetation(&state.name) {
        return Err(missing(format!("survival rule for {}", state.name)));
    }
    let below = tx.read(Face::Down.offset(p)?)?;
    if ordinary_double_plant(&state.name)
        && state.properties.get("half").is_some_and(|v| v == "upper")
    {
        let b = tx.data.state(below)?;
        return Ok(b.name == state.name && b.properties.get("half").is_some_and(|v| v == "lower"));
    }
    tx.data.in_tag(below, "minecraft:supports_vegetation")
}
pub(super) fn simple_block(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
) -> FeatureResult<bool> {
    let Some(id) = sample_state(tx, r, get(v, "to_place")?, p, 0)? else {
        return Ok(false);
    };
    let state = tx.data.state(id)?;
    if matches!(
        state.name.as_str(),
        "minecraft:sea_pickle" | "minecraft:seagrass" | "minecraft:tall_seagrass"
    ) {
        let plan = crate::worldgen_features_ext::stage_aquatic(
            tx.data.assets,
            &*tx.region,
            &tx.writes,
            &mut r.source,
            v,
            [p.x, p.y, p.z],
            id,
        )
        .map_err(|e| missing(e.to_string()))?;
        return apply_extended(tx, plan);
    }
    if !vegetation_survives(tx, p, id)? {
        return Ok(false);
    }
    if bool_field(v, "schedule_tick", false)? {
        return Err(missing("simple block scheduled tick publication"));
    }
    if ordinary_double_plant(&state.name) {
        // Java SimpleBlockFeature checks upper cell before DoublePlantBlock
        // places both halves. Ordinary dry plants have no matching non-air
        // fluid exception supported here, so only air is accepted above.
        let above = Face::Up.offset(p)?;
        if !tx.region.in_height(above) {
            return Ok(false);
        }
        let upper_old = tx.read(above)?;
        if !tx.data.air(upper_old)? {
            return Err(missing("double plant non-air upper replacement semantics"));
        }
        let lower = tx.data.property(id, "half", "lower")?;
        let upper = tx.data.property(id, "half", "upper")?;
        tx.write(p, lower)?;
        tx.write(above, upper)?;
        Ok(true)
    } else {
        tx.write(p, id)?;
        Ok(true)
    }
}

pub(super) const HORIZONTAL: [Face; 4] = [Face::North, Face::East, Face::South, Face::West];
pub(super) fn water_source(data: &OfficialFeatureData<'_>, id: u32) -> FeatureResult<bool> {
    let s = data.state(id)?;
    Ok(
        (s.name == "minecraft:water" && s.properties.get("level").is_some_and(|v| v == "0"))
            || s.properties.get("waterlogged").is_some_and(|v| v == "true")
            || matches!(
                s.name.as_str(),
                "minecraft:seagrass"
                    | "minecraft:tall_seagrass"
                    | "minecraft:kelp"
                    | "minecraft:kelp_plant"
                    | "minecraft:bubble_column"
            ),
    )
}
/// Six-neighbor propagation through actual leaf states, seeded by the
/// official prevents_nearby_leaf_decay tag (which itself references logs).
/// The newly placed leaves are reset to the shortest distance or 7; existing
/// leaves may only be brought closer to new support, not made persistent.
pub(super) fn update_leaf_distance(
    tx: &mut FeatureTxn<'_, '_>,
    logs: &BTreeSet<Pos>,
    leaves: &BTreeSet<Pos>,
) -> FeatureResult<()> {
    let mut discovered = BTreeSet::new();
    let mut frontier = VecDeque::new();
    let mut supports = logs.clone();
    for &p in leaves {
        if discovered.insert(p) {
            frontier.push_back((p, 0u8));
        }
    }
    while let Some((p, d)) = frontier.pop_front() {
        if discovered.len() > MAX_ATTEMPT_WRITES {
            return Err(FeatureError::Capacity("leaf neighborhood"));
        }
        for face in SIX {
            let q = face.offset(p)?;
            if !tx.region.in_height(q) {
                continue;
            }
            let id = tx.read(q)?;
            if tx.data.in_tag(id, "minecraft:prevents_nearby_leaf_decay")? {
                supports.insert(q);
            } else if d < 5
                && tx.data.state(id)?.properties.contains_key("distance")
                && discovered.insert(q)
            {
                frontier.push_back((q, d + 1));
            }
        }
    }
    let mut distances = BTreeMap::new();
    let mut bfs = VecDeque::new();
    for p in supports {
        distances.insert(p, 0u8);
        bfs.push_back(p);
    }
    while let Some(p) = bfs.pop_front() {
        let d = distances[&p];
        if d >= 6 {
            continue;
        }
        for face in SIX {
            let q = face.offset(p)?;
            if !discovered.contains(&q) || distances.contains_key(&q) {
                continue;
            }
            distances.insert(q, d + 1);
            bfs.push_back(q);
        }
    }
    for p in discovered {
        let id = tx.read(p)?;
        let current = tx.data.state(id)?;
        let prior = current
            .properties
            .get("distance")
            .and_then(|v| v.parse::<u8>().ok())
            .ok_or_else(|| invalid("leaf distance property"))?;
        if !(1..=7).contains(&prior) {
            return Err(invalid("leaf distance bound"));
        }
        let distance = distances.get(&p).copied().unwrap_or(7);
        let is_new = leaves.contains(&p);
        let distance = if is_new {
            distance
        } else {
            distance.min(prior)
        };
        let mut after = tx.data.property(id, "distance", &distance.to_string())?;
        if is_new {
            after = tx.data.property(after, "persistent", "false")?;
        }
        tx.write(p, after)?;
    }
    Ok(())
}
pub(super) fn vine_side(
    tx: &mut FeatureTxn<'_, '_>,
    support: Pos,
    outward: Face,
    hanging: bool,
) -> FeatureResult<bool> {
    let p = outward.offset(support)?;
    if !tx.region.in_height(p) {
        return Ok(false);
    }
    if !tx.data.air(tx.read(p)?)? {
        return Ok(false);
    }
    // Direction property names point FROM vine TO adjacent supporting
    // block. West of a trunk means EAST=true; start a leaf vine on the
    // leaf's side, not the cell directly under the leaf.
    let vine = tx.data.property(
        tx.data.default("minecraft:vine")?,
        outward.opposite().key(),
        "true",
    )?;
    tx.write(p, vine)?;
    if hanging {
        let mut q = p;
        for _ in 0..4 {
            q = Face::Down.offset(q)?;
            if !tx.region.in_height(q) || !tx.data.air(tx.read(q)?)? {
                break;
            }
            tx.write(q, vine)?;
        }
    }
    Ok(true)
}
pub(super) fn tree_decorators(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    list: &[Value],
    logs: &BTreeSet<Pos>,
    leaves: &BTreeSet<Pos>,
) -> FeatureResult<()> {
    // Actual postimage coordinates, with deterministic Y order. Java's
    // same-Y HashSet tie iteration is not proven equivalent to this local
    // BTree order; directional state semantics are exact, not full RNG parity.
    let mut log_order = logs.iter().copied().collect::<Vec<_>>();
    log_order.sort_by_key(|p| (p.y, p.x, p.z));
    let mut leaf_order = leaves.iter().copied().collect::<Vec<_>>();
    leaf_order.sort_by_key(|p| (p.y, p.x, p.z));
    for d in list {
        match string(get(d, "type")?)? {
            "minecraft:trunk_vine" => {
                for &p in &log_order {
                    for face in TREE_VINES {
                        if r.next_int(3)? > 0 {
                            vine_side(tx, p, face, false)?;
                        }
                    }
                }
            }
            "minecraft:leave_vine" => {
                let chance = probability(get(d, "probability")?)?;
                for &p in &leaf_order {
                    for face in TREE_VINES {
                        if r.next_float() < chance {
                            vine_side(tx, p, face, true)?;
                        }
                    }
                }
            }
            "minecraft:cocoa" => {
                let chance = probability(get(d, "probability")?)?;
                if r.next_float() >= chance {
                    continue;
                }
                let Some(base) = log_order.first().map(|p| p.y) else {
                    continue;
                };
                for &log in &log_order {
                    if log.y - base > 2 {
                        continue;
                    }
                    if !tx.data.in_tag(tx.read(log)?, "minecraft:jungle_logs")? {
                        return Err(invalid("cocoa support is not jungle log"));
                    }
                    for face_toward_log in HORIZONTAL {
                        if r.next_float() > 0.25 {
                            continue;
                        }
                        let p = face_toward_log.opposite().offset(log)?;
                        if !tx.data.air(tx.read(p)?)? {
                            continue;
                        }
                        let age = r.next_int(3)?.to_string();
                        let id = tx.data.with_properties(
                            tx.data.default("minecraft:cocoa")?,
                            [
                                ("age".to_owned(), age),
                                ("facing".to_owned(), face_toward_log.key().to_owned()),
                            ],
                        )?;
                        tx.write(p, id)?;
                    }
                }
            }
            ty => {
                return Err(missing(format!(
                    "tree decorator {ty} (native block entity/other postimage required where applicable)"
                )));
            }
        }
    }
    Ok(())
}
/// FoliageAttachment's exact position, horizontal radius and foliage
/// height offsets and double-trunk normalization.
#[derive(Clone, Copy, Debug)]
pub(super) struct FoliageAttachment {
    pos: Pos,
    radius: i32,
    height: i32,
    double: bool,
}
impl FoliageAttachment {
    pub(super) fn new(pos: Pos, radius: i32, double: bool) -> Self {
        Self {
            pos,
            radius,
            height: 0,
            double,
        }
    }
}

pub(super) fn place_soil(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
) -> FeatureResult<()> {
    if let Some(id) = sample_state(tx, r, get(tree, "below_trunk_provider")?, p, 0)? {
        tx.write(p, id)?;
    }
    Ok(())
}
pub(super) fn place_log(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    axis: Option<Face>,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<bool> {
    if !tx.region.in_height(p) || !trunk_valid_pos(tx, tree, tx.read(p)?)? {
        return Ok(false);
    }
    let mut id = sample_state(tx, r, get(tree, "trunk_provider")?, p, 0)?
        .ok_or_else(|| invalid("trunk provider yielded no state"))?;
    if !tx.data.in_tag(id, "minecraft:logs")? {
        return Err(missing("non-log trunk state"));
    }
    // Vanilla TrunkPlacer.placeLog normally uses the provider unchanged.
    // Only sideways-state modifiers (e.g. Poplar) explicitly change AXIS.
    if let Some(dir) = axis {
        id = tx.data.property(id, "axis", dir.axis())?;
    }
    tx.write(p, id)?;
    logs.insert(p);
    Ok(true)
}
pub(super) fn giant_trunk(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    h: i32,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<Vec<FoliageAttachment>> {
    for (x, z) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        place_soil(tx, r, tree, p.offset(x, -1, z)?)?;
    }
    for y in 0..h {
        place_log(tx, r, tree, p.offset(0, y, 0)?, None, logs)?;
        if y < h - 1 {
            // GiantTrunkPlacer's order is E, SE, S after the NW column.
            for (x, z) in [(1, 0), (1, 1), (0, 1)] {
                place_log(tx, r, tree, p.offset(x, y, z)?, None, logs)?;
            }
        }
    }
    Ok(vec![FoliageAttachment::new(p.offset(0, h, 0)?, 0, true)])
}
/// MC 26.3 Mth.sin/cos index the 65536 Java Math.sin table. Compute that
/// exact source expression for a selected index; no continuous-angle trig
/// substitution. Cross-runtime table-bit parity still needs an oracle.
pub(super) fn feature_trig(angle: f32, cos: bool) -> f32 {
    const SCALE: f64 = 10430.378350470453;
    let index = ((f64::from(angle) * SCALE + if cos { 16384.0 } else { 0.0 }) as i64) & 65535;
    (index as f64 / SCALE).sin() as f32
}
pub(super) fn face_step(p: Pos, face: Face, n: i32) -> FeatureResult<Pos> {
    let (dx, dy, dz) = match face {
        Face::Up => (0, 1, 0),
        Face::Down => (0, -1, 0),
        Face::North => (0, 0, -1),
        Face::South => (0, 0, 1),
        Face::West => (-1, 0, 0),
        Face::East => (1, 0, 0),
    };
    p.offset(dx * n, dy * n, dz * n)
}
pub(super) fn manhattan(a: Pos, b: Pos) -> i64 {
    (i64::from(a.x) - i64::from(b.x)).abs()
        + (i64::from(a.y) - i64::from(b.y)).abs()
        + (i64::from(a.z) - i64::from(b.z)).abs()
}
pub(super) struct CherryBranchParams {
    p: Pos,
    h: i32,
    dir: Face,
    start: i32,
    above_trunk: bool,
}
pub(super) fn cherry_branch(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    cfg: &Value,
    branch: CherryBranchParams,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<FoliageAttachment> {
    let CherryBranchParams {
        p,
        h,
        dir,
        start,
        above_trunk,
    } = branch;
    let end_y = h - 1 + sample_int(r, get(cfg, "branch_end_offset_from_top")?, 0)?;
    let extra = above_trunk || end_y < start;
    let length = sample_int(r, get(cfg, "branch_horizontal_length")?, 0)? + i32::from(extra);
    let initial = if extra { 2 } else { 1 };
    if length < initial || length > 64 || !(-64..=128).contains(&end_y) {
        return Err(invalid("cherry branch range"));
    }
    let end = face_step(p, dir, length)?.offset(0, end_y, 0)?;
    let mut q = p.offset(0, start, 0)?;
    for _ in 0..initial {
        q = dir.offset(q)?;
        place_log(tx, r, tree, q, Some(dir), logs)?;
    }
    let vertical = if end.y > q.y { Face::Up } else { Face::Down };
    while q != end {
        let distance = manhattan(q, end);
        if distance > 128 {
            return Err(FeatureError::Capacity("cherry branch path"));
        }
        let dy = (i64::from(end.y) - i64::from(q.y)).abs() as f32;
        let move_vertically = r.next_float() < dy / distance as f32;
        q = if move_vertically {
            vertical.offset(q)?
        } else {
            dir.offset(q)?
        };
        place_log(
            tx,
            r,
            tree,
            q,
            if move_vertically { None } else { Some(dir) },
            logs,
        )?;
    }
    Ok(FoliageAttachment::new(end.offset(0, 1, 0)?, 0, false))
}
#[derive(Clone, Copy)]
pub(super) struct FoliageRow {
    a: FoliageAttachment,
    center: Pos,
    radius: i32,
    y: i32,
}
impl FoliageRow {
    pub(super) fn new(a: FoliageAttachment, center: Pos, radius: i32, y: i32) -> Self {
        Self {
            a,
            center,
            radius,
            y,
        }
    }
}
pub(super) fn cherry_row(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    cfg: &Value,
    row: FoliageRow,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    let FoliageRow {
        a,
        center,
        radius,
        y,
    } = row;
    if radius < 0 {
        return Ok(());
    }
    if radius > 64 {
        return Err(FeatureError::Capacity("cherry leaf radius"));
    }
    let wide = probability(get(cfg, "wide_bottom_layer_hole_chance")?)?;
    let corner_chance = probability(get(cfg, "corner_hole_chance")?)?;
    let d = i32::from(a.double);
    for dx in -radius..=radius + d {
        for dz in -radius..=radius + d {
            let x = if a.double {
                dx.abs().min((dx - 1).abs())
            } else {
                dx.abs()
            };
            let z = if a.double {
                dz.abs().min((dz - 1).abs())
            } else {
                dz.abs()
            };
            if y == -1 && (x == radius || z == radius) && r.next_float() < wide {
                continue;
            }
            let corner = x == radius && z == radius;
            let skip = if radius > 2 {
                corner || (x + z > 2 * radius - 2 && r.next_float() < corner_chance)
            } else {
                corner && r.next_float() < corner_chance
            };
            if !skip {
                try_leaf(tx, r, tree, center.offset(dx, y, dz)?, leaves)?;
            }
        }
    }
    Ok(())
}
pub(super) fn cherry_hanging_row(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    cfg: &Value,
    row: FoliageRow,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    cherry_row(tx, r, tree, cfg, row, leaves)?;
    let FoliageRow {
        a,
        center,
        radius,
        y,
    } = row;
    if radius < 0 {
        return Ok(());
    }
    let hanging = probability(get(cfg, "hanging_leaves_chance")?)?;
    let extension = probability(get(cfg, "hanging_leaves_extension_chance")?)?;
    let reference = Face::Down.offset(center)?;
    let d = i32::from(a.double);
    for (i, dir) in HORIZONTAL.into_iter().enumerate() {
        let clockwise = HORIZONTAL[(i + 1) % 4];
        let extent = if matches!(clockwise, Face::East | Face::South) {
            radius + d
        } else {
            radius
        };
        let mut q = face_step(
            face_step(center.offset(0, y - 1, 0)?, clockwise, extent)?,
            dir,
            -radius,
        )?;
        for _ in -radius..radius + d {
            let above = Face::Up.offset(q)?;
            if leaves.contains(&above)
                && manhattan(q, reference) < 7
                && r.next_float() <= hanging
                && try_leaf(tx, r, tree, q, leaves)?
            {
                let below = Face::Down.offset(q)?;
                if manhattan(below, reference) < 7 && r.next_float() <= extension {
                    try_leaf(tx, r, tree, below, leaves)?;
                }
            }
            q = dir.offset(q)?;
        }
    }
    Ok(())
}

/// Actual subtype override used by TrunkPlacer.validTreePos and isFree.
/// Mangrove's registered holder set is checked against the real staged
/// block state, never against broad collision or material heuristics.
pub(super) fn trunk_valid_pos(
    tx: &FeatureTxn<'_, '_>,
    tree: &Value,
    id: u32,
) -> FeatureResult<bool> {
    if tx.data.tree_replaceable(id)? {
        return Ok(true);
    }
    let cfg = get(tree, "trunk_placer")?;
    if string(get(cfg, "type")?)? == "minecraft:upwards_branching_trunk_placer" {
        return holder_matches(tx.data, id, get(cfg, "can_grow_through")?);
    }
    Ok(false)
}
pub(super) fn fancy_limb(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    from: Pos,
    to: Pos,
    place: bool,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<bool> {
    if !place && from == to {
        return Ok(true);
    }
    let delta = [
        to.x.checked_sub(from.x)
            .ok_or_else(|| invalid("limb x overflow"))?,
        to.y.checked_sub(from.y)
            .ok_or_else(|| invalid("limb y overflow"))?,
        to.z.checked_sub(from.z)
            .ok_or_else(|| invalid("limb z overflow"))?,
    ];
    let steps = delta
        .iter()
        .map(|v| v.unsigned_abs())
        .max()
        .ok_or_else(|| invalid("limb axes"))?;
    if steps > 256 {
        return Err(FeatureError::Capacity("fancy limb length"));
    }
    let stride = delta.map(|v| v as f32 / steps as f32);
    for i in 0..=steps {
        // Java Mth.floor(float) after 0.5f + i*stride. Java's floor(NaN)
        // narrows to zero for the degenerate placement-only limb.
        let d = stride.map(|v| (0.5 + i as f32 * v).floor() as i32);
        let q = from.offset(d[0], d[1], d[2])?;
        if place {
            let x = d[0].unsigned_abs();
            let z = d[2].unsigned_abs();
            let axis = if x.max(z) == 0 {
                Face::Up
            } else if x >= z {
                Face::East
            } else {
                Face::South
            };
            place_log(tx, r, tree, q, Some(axis), logs)?;
        } else {
            if !tx.region.in_height(q) {
                return Ok(false);
            }
            let id = tx.read(q)?;
            if !trunk_valid_pos(tx, tree, id)? && !tx.data.in_tag(id, "minecraft:logs")? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
pub(super) fn fancy_tree_shape(height: i32, layer: i32) -> f32 {
    if (layer as f32) < height as f32 * 0.3 {
        return -1.0;
    }
    let half = height as f32 / 2.0;
    let d = half - layer as f32;
    if d == 0.0 {
        return half * 0.5;
    }
    if d.abs() >= half {
        return 0.0;
    }
    (half * half - d * d).sqrt() * 0.5
}
pub(super) fn fancy_trunk(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    h: i32,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<Vec<FoliageAttachment>> {
    let total = h + 2;
    let trunk_height = (f64::from(total) * 0.618).floor() as i32;
    place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
    let clusters = 1.min((1.382 + (f64::from(total) / 13.0).powf(2.0)).floor() as i32);
    let trunk_top = p.offset(0, trunk_height, 0)?.y;
    let start = total - 5;
    let mut foliage = vec![(p.offset(0, start, 0)?, trunk_top)];
    for layer in (0..=start).rev() {
        let shape = fancy_tree_shape(total, layer);
        if shape < 0.0 {
            continue;
        }
        for _ in 0..clusters {
            let radius = f64::from(shape) * (f64::from(r.next_float()) + 0.328);
            let angle = f64::from(r.next_float() * 2.0) * std::f64::consts::PI;
            let dx = (radius * angle.sin() + 0.5).floor() as i32;
            let dz = (radius * angle.cos() + 0.5).floor() as i32;
            let candidate = p.offset(dx, layer - 1, dz)?;
            if !fancy_limb(
                tx,
                r,
                tree,
                candidate,
                candidate.offset(0, 5, 0)?,
                false,
                logs,
            )? {
                continue;
            }
            let projected = f64::from(candidate.y)
                - (f64::from(dx) * f64::from(dx) + f64::from(dz) * f64::from(dz)).sqrt() * 0.381;
            let y = if projected > f64::from(trunk_top) {
                trunk_top
            } else {
                projected as i32
            };
            let branch = Pos::new(p.x, y, p.z);
            if fancy_limb(tx, r, tree, branch, candidate, false, logs)? {
                foliage.push((candidate, y))
            }
        }
    }
    fancy_limb(tx, r, tree, p, p.offset(0, trunk_height, 0)?, true, logs)?;
    for &(at, y) in &foliage {
        let branch = Pos::new(p.x, y, p.z);
        if branch != at && f64::from(y - p.y) >= f64::from(total) * 0.2 {
            fancy_limb(tx, r, tree, branch, at, true, logs)?;
        }
    }
    Ok(foliage
        .into_iter()
        .filter(|(_, y)| f64::from(*y - p.y) >= f64::from(total) * 0.2)
        .map(|(at, _)| FoliageAttachment::new(at, 0, false))
        .collect())
}
pub(super) fn upwards_trunk(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    h: i32,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<Vec<FoliageAttachment>> {
    let cfg = get(tree, "trunk_placer")?;
    let chance = probability(get(cfg, "place_branch_per_log_probability")?)?;
    let mut out = Vec::new();
    // This subtype does NOT call placeBelowTrunkBlock. In a full mangrove
    // tree the separately configured root placer must have run first.
    for level in 0..h {
        let log = p.offset(0, level, 0)?;
        if place_log(tx, r, tree, log, None, logs)? && level < h - 1 && r.next_float() < chance {
            let dir = HORIZONTAL[r.next_int(4)? as usize];
            let length = sample_int(r, get(cfg, "extra_branch_length")?, 0)?;
            let second = sample_int(r, get(cfg, "extra_branch_length")?, 0)?;
            if !(0..=128).contains(&length) || !(0..=128).contains(&second) {
                return Err(FeatureError::Capacity("upwards trunk length"));
            }
            let start = (length - second - 1).max(0);
            let mut steps = sample_int(r, get(cfg, "extra_branch_steps")?, 0)?;
            if !(1..=128).contains(&steps) {
                return Err(FeatureError::Capacity("upwards trunk steps"));
            }
            let mut horizontal = log;
            let mut top = log.offset(0, start, 0)?.y;
            for offset in start..h {
                if steps <= 0 {
                    break;
                }
                if offset >= 1 {
                    horizontal = dir.offset(horizontal)?;
                    let q = Pos::new(horizontal.x, log.offset(0, offset, 0)?.y, horizontal.z);
                    top = q.y;
                    if place_log(tx, r, tree, q, None, logs)? {
                        top = q.offset(0, 1, 0)?.y;
                    }
                    out.push(FoliageAttachment::new(q, 0, false));
                }
                steps -= 1;
            }
            if top - log.y > 1 {
                let q = Pos::new(horizontal.x, top, horizontal.z);
                out.push(FoliageAttachment::new(q, 0, false));
                out.push(FoliageAttachment::new(q.offset(0, -2, 0)?, 0, false));
            }
        }
        if level == h - 1 {
            out.push(FoliageAttachment::new(log.offset(0, 1, 0)?, 0, false))
        }
    }
    Ok(out)
}

pub(super) fn place_trunk_family(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    h: i32,
    logs: &mut BTreeSet<Pos>,
) -> FeatureResult<Vec<FoliageAttachment>> {
    let cfg = get(tree, "trunk_placer")?;
    match string(get(cfg, "type")?)? {
        "minecraft:straight_trunk_placer" => {
            place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
            for y in 0..h {
                place_log(tx, r, tree, p.offset(0, y, 0)?, None, logs)?;
            }
            Ok(vec![FoliageAttachment::new(p.offset(0, h, 0)?, 0, false)])
        }
        "minecraft:giant_trunk_placer" => giant_trunk(tx, r, tree, p, h, logs),
        "minecraft:fancy_trunk_placer" => fancy_trunk(tx, r, tree, p, h, logs),
        "minecraft:upwards_branching_trunk_placer" => upwards_trunk(tx, r, tree, p, h, logs),
        "minecraft:forking_trunk_placer" => {
            place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
            let dir = HORIZONTAL[r.next_int(4)? as usize];
            let bend = h - r.next_int(4)? - 1;
            let mut steps = 3 - r.next_int(3)?;
            let mut horizontal = p;
            let mut top = None;
            let mut out = Vec::new();
            for y in 0..h {
                if y >= bend && steps > 0 {
                    horizontal = dir.offset(horizontal)?;
                    steps -= 1;
                }
                let q = Pos::new(horizontal.x, p.y + y, horizontal.z);
                if place_log(tx, r, tree, q, None, logs)? {
                    top = Some(q.y + 1);
                }
            }
            if let Some(y) = top {
                out.push(FoliageAttachment::new(
                    Pos::new(horizontal.x, y, horizontal.z),
                    1,
                    false,
                ));
            }
            let branch_dir = HORIZONTAL[r.next_int(4)? as usize];
            if branch_dir != dir {
                let mut y = bend - r.next_int(2)? - 1;
                let mut length = 1 + r.next_int(3)?;
                let mut horizontal = p;
                let mut top = None;
                while y < h && length > 0 {
                    if y >= 1 {
                        horizontal = branch_dir.offset(horizontal)?;
                        let q = Pos::new(horizontal.x, p.y + y, horizontal.z);
                        if place_log(tx, r, tree, q, None, logs)? {
                            top = Some(q.y + 1);
                        }
                    }
                    y += 1;
                    length -= 1;
                }
                if let Some(y) = top {
                    out.push(FoliageAttachment::new(
                        Pos::new(horizontal.x, y, horizontal.z),
                        0,
                        false,
                    ));
                }
            }
            Ok(out)
        }
        "minecraft:dark_oak_trunk_placer" => {
            for (x, z) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                place_soil(tx, r, tree, p.offset(x, -1, z)?)?;
            }
            let dir = HORIZONTAL[r.next_int(4)? as usize];
            let bend = h - r.next_int(4)?;
            let mut steps = 2 - r.next_int(3)?;
            let mut horizontal = p;
            let top = p.y + h - 1;
            for y in 0..h {
                if y >= bend && steps > 0 {
                    horizontal = dir.offset(horizontal)?;
                    steps -= 1;
                }
                let q = Pos::new(horizontal.x, p.y + y, horizontal.z);
                let old = tx.read(q)?;
                if tx.data.air(old)? || tx.data.in_tag(old, "minecraft:leaves")? {
                    for (x, z) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        place_log(tx, r, tree, q.offset(x, 0, z)?, None, logs)?;
                    }
                }
            }
            let mut out = vec![FoliageAttachment::new(
                Pos::new(horizontal.x, top, horizontal.z),
                0,
                true,
            )];
            for dx in -1..=2 {
                for dz in -1..=2 {
                    if (0..=1).contains(&dx) && (0..=1).contains(&dz) {
                        continue;
                    }
                    if r.next_int(3)? > 0 {
                        continue;
                    }
                    let len = 2 + r.next_int(3)?;
                    for y in 0..len {
                        place_log(
                            tx,
                            r,
                            tree,
                            p.offset(dx, top - p.y - y - 1, dz)?,
                            None,
                            logs,
                        )?;
                    }
                    out.push(FoliageAttachment::new(
                        p.offset(dx, top - p.y, dz)?,
                        0,
                        false,
                    ));
                }
            }
            Ok(out)
        }
        "minecraft:bending_trunk_placer" => {
            let dir = HORIZONTAL[r.next_int(4)? as usize];
            let last = h - 1;
            place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
            let minimum = int(get(cfg, "min_height_for_leaves")?)?;
            let mut q = p;
            let mut out = Vec::new();
            for i in 0..=last {
                if i + 1 >= last + r.next_int(2)? {
                    q = dir.offset(q)?;
                }
                place_log(tx, r, tree, q, None, logs)?;
                if i >= minimum {
                    out.push(FoliageAttachment::new(q, 0, false));
                }
                q = Face::Up.offset(q)?;
            }
            let length = sample_int(r, get(cfg, "bend_length")?, 0)?;
            if !(0..=64).contains(&length) {
                return Err(invalid("bend length bound"));
            }
            for _ in 0..=length {
                place_log(tx, r, tree, q, None, logs)?;
                out.push(FoliageAttachment::new(q, 0, false));
                q = dir.offset(q)?;
            }
            Ok(out)
        }
        "minecraft:poplar_trunk_placer" => {
            place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
            let branch_level = h - sample_int(r, get(cfg, "trunk_height_above_branches")?, 0)?;
            for y in 0..h {
                let q = p.offset(0, y, 0)?;
                place_log(tx, r, tree, q, None, logs)?;
                // Direction.allShuffled shuffles all SIX values with five
                // draws, THEN filters vertical directions, every trunk layer.
                let mut directions = SIX;
                for n in (2..=directions.len()).rev() {
                    directions.swap(n - 1, r.next_int(n as i32)? as usize);
                }
                if y == branch_level - 1 {
                    let count = sample_int(r, get(cfg, "branch_amount")?, 0)?;
                    if !(0..=4).contains(&count) {
                        return Err(invalid("poplar branch count"));
                    }
                    for dir in directions
                        .into_iter()
                        .filter(|d| !matches!(d, Face::Up | Face::Down))
                        .take(count as usize)
                    {
                        place_log(tx, r, tree, dir.offset(q)?, Some(dir), logs)?;
                    }
                }
            }
            Ok(vec![FoliageAttachment::new(
                p.offset(0, branch_level, 0)?,
                0,
                false,
            )])
        }
        "minecraft:mega_jungle_trunk_placer" => {
            let mut out = giant_trunk(tx, r, tree, p, h, logs)?;
            let mut y = h - 2 - r.next_int(4)?;
            while y > h / 2 {
                let angle = r.next_float() * std::f32::consts::TAU;
                let cosine = feature_trig(angle, true);
                let sine = feature_trig(angle, false);
                let mut x = 0;
                let mut z = 0;
                for i in 0..5 {
                    x = (1.5 + cosine * i as f32) as i32;
                    z = (1.5 + sine * i as f32) as i32;
                    place_log(tx, r, tree, p.offset(x, y - 3 + i / 2, z)?, None, logs)?;
                }
                out.push(FoliageAttachment::new(p.offset(x, y, z)?, -2, false));
                y -= 2 + r.next_int(4)?;
            }
            Ok(out)
        }
        "minecraft:cherry_trunk_placer" => {
            place_soil(tx, r, tree, p.offset(0, -1, 0)?)?;
            let start = get(cfg, "branch_start_offset_from_top")?;
            let min = int(get(start, "min_inclusive")?)?;
            let max = int(get(start, "max_inclusive")?)?;
            let first = (h - 1 + inclusive(r, min, max)?).max(0);
            let mut second = (h - 1 + inclusive(r, min, max - 1)?).max(0);
            if second >= first {
                second += 1;
            }
            let count = sample_int(r, get(cfg, "branch_count")?, 0)?;
            if !(1..=3).contains(&count) {
                return Err(invalid("cherry branch count"));
            }
            let trunk_height = if count == 3 {
                h
            } else if count >= 2 {
                first.max(second) + 1
            } else {
                first + 1
            };
            for y in 0..trunk_height {
                place_log(tx, r, tree, p.offset(0, y, 0)?, None, logs)?;
            }
            let mut out = Vec::new();
            if count == 3 {
                out.push(FoliageAttachment::new(
                    p.offset(0, trunk_height, 0)?,
                    0,
                    false,
                ));
            }
            let dir = HORIZONTAL[r.next_int(4)? as usize];
            out.push(cherry_branch(
                tx,
                r,
                tree,
                cfg,
                CherryBranchParams {
                    p,
                    h,
                    dir,
                    start: first,
                    above_trunk: first < trunk_height - 1,
                },
                logs,
            )?);
            if count >= 2 {
                out.push(cherry_branch(
                    tx,
                    r,
                    tree,
                    cfg,
                    CherryBranchParams {
                        p,
                        h,
                        dir: dir.opposite(),
                        start: second,
                        above_trunk: second < trunk_height - 1,
                    },
                    logs,
                )?);
            }
            Ok(out)
        }

        ty => Err(missing(format!("trunk placer {ty}"))),
    }
}
pub(super) fn try_leaf(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    p: Pos,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<bool> {
    if !tx.region.in_height(p) {
        return Ok(false);
    }
    let old = tx.read(p)?;
    if !tx.data.tree_replaceable(old)?
        || tx
            .data
            .state(old)?
            .properties
            .get("persistent")
            .is_some_and(|v| v == "true")
    {
        return Ok(false);
    }
    let id = sample_state(tx, r, get(tree, "foliage_provider")?, p, 0)?
        .ok_or_else(|| invalid("foliage provider yielded no state"))?;
    if !tx.data.in_tag(id, "minecraft:leaves")? {
        return Err(missing("non-leaf foliage state"));
    }
    let id = tx.data.property(id, "persistent", "false")?;
    let id = tx.data.property(id, "distance", "7")?;
    let id = if tx.data.state(id)?.properties.contains_key("waterlogged") {
        tx.data.property(
            id,
            "waterlogged",
            if water_source(tx.data, old)? {
                "true"
            } else {
                "false"
            },
        )?
    } else {
        id
    };
    tx.write(p, id)?;
    leaves.insert(p);
    Ok(true)
}
pub(super) fn foliage_height(r: &mut FeatureRandom, cfg: &Value, h: i32) -> FeatureResult<i32> {
    match string(get(cfg, "type")?)? {
        "minecraft:blob_foliage_placer"
        | "minecraft:bush_foliage_placer"
        | "minecraft:jungle_foliage_placer"
        | "minecraft:fancy_foliage_placer" => int(get(cfg, "height")?),
        "minecraft:acacia_foliage_placer" => Ok(0),
        "minecraft:dark_oak_foliage_placer" => Ok(4),
        "minecraft:spruce_foliage_placer" => {
            Ok(4.max(h - sample_int(r, get(cfg, "trunk_height")?, 0)?))
        }
        "minecraft:pine_foliage_placer"
        | "minecraft:poplar_foliage_placer"
        | "minecraft:cherry_foliage_placer" => sample_int(r, get(cfg, "height")?, 0),
        "minecraft:mega_pine_foliage_placer" => sample_int(r, get(cfg, "crown_height")?, 0),
        "minecraft:random_spread_foliage_placer" => sample_int(r, get(cfg, "foliage_height")?, 0),
        ty => Err(missing(format!("foliage placer {ty}"))),
    }
}
pub(super) fn foliage_radius(
    r: &mut FeatureRandom,
    cfg: &Value,
    trunk_below: i32,
) -> FeatureResult<i32> {
    let n = sample_int(r, get(cfg, "radius")?, 0)?;
    if string(get(cfg, "type")?)? == "minecraft:pine_foliage_placer" {
        Ok(n + r.next_int((trunk_below + 1).max(1))?)
    } else {
        Ok(n)
    }
}
pub(super) fn base_skip(
    r: &mut FeatureRandom,
    kind: &str,
    dx: i32,
    y: i32,
    dz: i32,
    radius: i32,
    double: bool,
) -> FeatureResult<bool> {
    // The base method normalizes signed coordinates against a 1x1 or
    // 2x2 trunk. Dark oak overrides an additional signed corner condition.
    if kind == "minecraft:dark_oak_foliage_placer"
        && y == 0
        && double
        && (dx == -radius || dx >= radius)
        && (dz == -radius || dz >= radius)
    {
        return Ok(true);
    }
    let x = if double {
        dx.abs().min((dx - 1).abs())
    } else {
        dx.abs()
    };
    let z = if double {
        dz.abs().min((dz - 1).abs())
    } else {
        dz.abs()
    };
    let corner = x == radius && z == radius;
    match kind {
        "minecraft:blob_foliage_placer" => Ok(corner && (r.next_int(2)? == 0 || y == 0)),
        "minecraft:bush_foliage_placer" => Ok(corner && r.next_int(2)? == 0),
        "minecraft:acacia_foliage_placer" => Ok(if y == 0 {
            (x > 1 || z > 1) && x != 0 && z != 0
        } else {
            corner && radius > 0
        }),
        "minecraft:spruce_foliage_placer" | "minecraft:pine_foliage_placer" => {
            Ok(corner && radius > 0)
        }
        "minecraft:mega_pine_foliage_placer" | "minecraft:jungle_foliage_placer" => {
            Ok(x + z >= 7 || x * x + z * z > radius * radius)
        }
        "minecraft:fancy_foliage_placer" => Ok((x as f32 + 0.5) * (x as f32 + 0.5)
            + (z as f32 + 0.5) * (z as f32 + 0.5)
            > (radius * radius) as f32),
        "minecraft:dark_oak_foliage_placer" => Ok(if y == -1 && !double {
            corner
        } else if y == 1 {
            x + z > radius * 2 - 2
        } else {
            false
        }),
        ty => Err(missing(format!("foliage row predicate {ty}"))),
    }
}
pub(super) fn leaf_row(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    kind: &str,
    row: FoliageRow,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    let FoliageRow {
        a,
        center,
        radius,
        y,
    } = row;
    if radius < 0 {
        return Ok(());
    }
    if radius > 64 {
        return Err(FeatureError::Capacity("foliage radius"));
    }
    let d = i32::from(a.double);
    for dx in -radius..=radius + d {
        for dz in -radius..=radius + d {
            if !base_skip(r, kind, dx, y, dz, radius, a.double)? {
                try_leaf(tx, r, tree, center.offset(dx, y, dz)?, leaves)?;
            }
        }
    }
    Ok(())
}
pub(super) fn poplar_corner_cut(dx: i32, dz: i32, radius: i32, partial: bool, flip: bool) -> i32 {
    let chosen = if flip {
        (dx > 0 && dz > 0) || (dx < 0 && dz < 0)
    } else {
        (dx > 0 && dz < 0) || (dx < 0 && dz > 0)
    };
    if chosen {
        radius - 1
    } else if partial {
        radius + 1
    } else {
        radius
    }
}
#[derive(Clone, Copy)]
pub(super) struct PoplarGeometry {
    row: FoliageRow,
    height: i32,
    flip: bool,
}
pub(super) fn poplar_row(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    geometry: PoplarGeometry,
    chance: f32,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    let PoplarGeometry { row, height, flip } = geometry;
    let FoliageRow {
        a,
        center,
        radius,
        y,
    } = row;
    if radius < 0 {
        return Ok(());
    }
    if radius > 64 {
        return Err(FeatureError::Capacity("poplar radius"));
    }
    let d = i32::from(a.double);
    let partial = y == height - 1 || y == height - 2;
    for dx in -radius..=radius + d {
        for dz in -radius..=radius + d {
            let x = dx.abs();
            let z = dz.abs();
            let cut = poplar_corner_cut(dx, dz, radius, partial, flip);
            if partial && (x == radius || z == radius) {
                continue;
            }
            let hole = i32::from(r.next_float() <= chance);
            if x + z <= 2 * radius - cut - hole {
                try_leaf(tx, r, tree, center.offset(dx, y, dz)?, leaves)?;
            }
        }
    }
    Ok(())
}
pub(super) fn poplar_replace_logs(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    geometry: PoplarGeometry,
    logs: &mut BTreeSet<Pos>,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    let PoplarGeometry { row, height, flip } = geometry;
    let FoliageRow {
        a,
        center,
        radius,
        y,
    } = row;
    let d = i32::from(a.double);
    let partial = y == height - 1 || y == height - 2;
    for dx in -radius..=radius + d {
        for dz in -radius..=radius + d {
            let x = dx.abs();
            let z = dz.abs();
            let cut = poplar_corner_cut(dx, dz, radius, partial, flip);
            if x + z > 2 * radius - cut - 2
                || !((z == 0 && radius - x >= 4) || (x == 0 && radius - z >= 4))
            {
                continue;
            }
            let q = center.offset(dx, y, dz)?;
            let expected = sample_state(tx, r, get(tree, "foliage_provider")?, q, 0)?
                .ok_or_else(|| invalid("poplar foliage provider yielded no state"))?;
            // The official tryPlaceLog compares current state to a fresh foliage
            // provider draw. It does not replace arbitrary nearby trees.
            if tx.read(q)? != expected {
                continue;
            }
            let id = sample_state(tx, r, get(tree, "trunk_provider")?, q, 0)?
                .ok_or_else(|| invalid("poplar trunk provider yielded no state"))?;
            let id = tx
                .data
                .property(id, "axis", if z == 0 { "x" } else { "z" })?;
            if !tx.data.in_tag(id, "minecraft:logs")? {
                return Err(missing("poplar non-log provider"));
            }
            tx.write(q, id)?;
            logs.insert(q);
            // FoliageSetter tracks this position even when its new state is log.
            leaves.insert(q);
        }
    }
    Ok(())
}
pub(super) struct FoliageDimensions {
    foliage_height: i32,
    radius: i32,
}
pub(super) fn place_foliage_family(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    tree: &Value,
    a: FoliageAttachment,
    dimensions: FoliageDimensions,
    logs: &mut BTreeSet<Pos>,
    leaves: &mut BTreeSet<Pos>,
) -> FeatureResult<()> {
    let FoliageDimensions {
        foliage_height,
        radius,
    } = dimensions;
    let cfg = get(tree, "foliage_placer")?;
    let kind = string(get(cfg, "type")?)?;
    let offset = sample_int(r, get(cfg, "offset")?, 0)?;
    let h = foliage_height + a.height;
    let rad = radius + a.radius;
    if !(-32..=32).contains(&offset) || !(0..=96).contains(&h) || !(-16..=64).contains(&rad) {
        return Err(invalid("foliage attachment bounds"));
    }
    match kind {
        "minecraft:blob_foliage_placer" | "minecraft:bush_foliage_placer" => {
            for y in (offset - h..=offset).rev() {
                let row = if kind == "minecraft:blob_foliage_placer" {
                    (rad - 1 - y / 2).max(0)
                } else {
                    rad - 1 - y
                };
                leaf_row(tx, r, tree, kind, FoliageRow::new(a, a.pos, row, y), leaves)?;
            }
        }
        "minecraft:acacia_foliage_placer" => {
            let center = a.pos.offset(0, offset, 0)?;
            leaf_row(
                tx,
                r,
                tree,
                kind,
                FoliageRow::new(a, center, rad, -1 - h),
                leaves,
            )?;
            leaf_row(
                tx,
                r,
                tree,
                kind,
                FoliageRow::new(a, center, radius - 1, -h),
                leaves,
            )?;
            leaf_row(
                tx,
                r,
                tree,
                kind,
                FoliageRow::new(a, center, rad - 1, 0),
                leaves,
            )?;
        }
        "minecraft:spruce_foliage_placer" => {
            let mut row = r.next_int(2)?;
            let mut target = 1;
            let mut previous = 0;
            for y in (-h..=offset).rev() {
                leaf_row(tx, r, tree, kind, FoliageRow::new(a, a.pos, row, y), leaves)?;
                if row >= target {
                    row = previous;
                    previous = 1;
                    target = (target + 1).min(rad);
                } else {
                    row += 1;
                }
            }
        }
        "minecraft:pine_foliage_placer" => {
            let mut row = 0;
            for y in (offset - h..=offset).rev() {
                leaf_row(tx, r, tree, kind, FoliageRow::new(a, a.pos, row, y), leaves)?;
                if row >= 1 && y == offset - h + 1 {
                    row -= 1;
                } else if row < rad {
                    row += 1;
                }
            }
        }
        "minecraft:mega_pine_foliage_placer" => {
            if h == 0 {
                return Err(invalid("zero mega pine crown"));
            }
            let mut previous = 0;
            for dy in offset - h..=offset {
                let raw = rad + (((-dy) as f32 / h as f32) * 3.5).floor() as i32;
                let center = a.pos.offset(0, dy, 0)?;
                let row = if -dy > 0 && raw == previous && center.y & 1 == 0 {
                    raw + 1
                } else {
                    raw
                };
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, row, 0),
                    leaves,
                )?;
                previous = raw;
            }
        }
        "minecraft:dark_oak_foliage_placer" => {
            let center = a.pos.offset(0, offset, 0)?;
            if a.double {
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, radius + 2, -1),
                    leaves,
                )?;
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, radius + 3, 0),
                    leaves,
                )?;
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, radius + 2, 1),
                    leaves,
                )?;
                if r.bits(1) != 0 {
                    leaf_row(
                        tx,
                        r,
                        tree,
                        kind,
                        FoliageRow::new(a, center, radius, 2),
                        leaves,
                    )?;
                }
            } else {
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, radius + 2, -1),
                    leaves,
                )?;
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, center, radius + 1, 0),
                    leaves,
                )?;
            }
        }
        "minecraft:random_spread_foliage_placer" => {
            let attempts = int(get(cfg, "leaf_placement_attempts")?)?;
            if !(0..=4096).contains(&attempts) || radius <= 0 || foliage_height <= 0 {
                return Err(invalid("random spread foliage bounds"));
            }
            for _ in 0..attempts {
                let dx = r.next_int(radius)? - r.next_int(radius)?;
                let dy = r.next_int(foliage_height)? - r.next_int(foliage_height)?;
                let dz = r.next_int(radius)? - r.next_int(radius)?;
                try_leaf(tx, r, tree, a.pos.offset(dx, dy, dz)?, leaves)?;
            }
        }
        "minecraft:poplar_foliage_placer" => {
            let center = a.pos.offset(0, offset, 0)?;
            let radius = rad - 1;
            let flip = r.bits(1) != 0;
            let chance = probability(get(cfg, "side_hole_chance")?)?;
            poplar_row(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, radius - 2, h - 1),
                    height: h,
                    flip,
                },
                chance,
                leaves,
            )?;
            poplar_row(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, radius - 1, h - 2),
                    height: h,
                    flip,
                },
                chance,
                leaves,
            )?;
            poplar_row(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, radius - 1, h - 3),
                    height: h,
                    flip,
                },
                chance,
                leaves,
            )?;
            for y in (1..=h - 4).rev() {
                poplar_row(
                    tx,
                    r,
                    tree,
                    PoplarGeometry {
                        row: FoliageRow::new(a, center, radius, y),
                        height: h,
                        flip,
                    },
                    chance,
                    leaves,
                )?;
            }
            poplar_replace_logs(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, radius, h - 4),
                    height: h,
                    flip,
                },
                logs,
                leaves,
            )?;
            poplar_row(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, radius - 1, 0),
                    height: h,
                    flip,
                },
                chance,
                leaves,
            )?;
            poplar_row(
                tx,
                r,
                tree,
                PoplarGeometry {
                    row: FoliageRow::new(a, center, (radius - 2).clamp(1, 2), -1),
                    height: h,
                    flip,
                },
                chance,
                leaves,
            )?;
        }
        "minecraft:jungle_foliage_placer" => {
            let depth = if a.double {
                foliage_height
            } else {
                1 + r.next_int(2)?
            } + a.height;
            for y in (offset - depth..=offset).rev() {
                leaf_row(
                    tx,
                    r,
                    tree,
                    kind,
                    FoliageRow::new(a, a.pos, rad + 1 - y, y),
                    leaves,
                )?;
            }
        }
        "minecraft:fancy_foliage_placer" => {
            for y in (offset - foliage_height..=offset).rev() {
                let row = radius + i32::from(y != offset && y != offset - foliage_height);
                leaf_row(tx, r, tree, kind, FoliageRow::new(a, a.pos, row, y), leaves)?;
            }
        }
        "minecraft:cherry_foliage_placer" => {
            let center = a.pos.offset(0, offset, 0)?;
            let rad = rad - 1;
            cherry_row(
                tx,
                r,
                tree,
                cfg,
                FoliageRow::new(a, center, rad - 2, h - 3),
                leaves,
            )?;
            cherry_row(
                tx,
                r,
                tree,
                cfg,
                FoliageRow::new(a, center, rad - 1, h - 4),
                leaves,
            )?;
            for y in (0..=h - 5).rev() {
                cherry_row(tx, r, tree, cfg, FoliageRow::new(a, center, rad, y), leaves)?;
            }
            cherry_hanging_row(
                tx,
                r,
                tree,
                cfg,
                FoliageRow::new(a, center, rad, -1),
                leaves,
            )?;
            cherry_hanging_row(
                tx,
                r,
                tree,
                cfg,
                FoliageRow::new(a, center, rad - 1, -2),
                leaves,
            )?;
        }

        ty => return Err(missing(format!("foliage placer {ty}"))),
    }
    Ok(())
}
/// Actual selected trunk/foliage algorithms, sampled independently from
/// loaded 26.3 configuration. Arbitrary root placers and unported branches
/// remain errors, not generic substitute shapes.
pub(super) fn tree_feature(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    origin: Pos,
) -> FeatureResult<bool> {
    let trunk = get(v, "trunk_placer")?;
    let foliage = get(v, "foliage_placer")?;
    let size = get(v, "minimum_size")?;
    if v.get("root_placer").is_some() {
        return Err(missing("root placer"));
    }
    let s = string(get(size, "type")?)?;
    if !matches!(
        s,
        "minecraft:two_layers_feature_size" | "minecraft:three_layers_feature_size"
    ) {
        return Err(missing(format!("feature size {s}")));
    }
    let base = int(get(trunk, "base_height")?)?;
    let a = int(get(trunk, "height_rand_a")?)?;
    let b = int(get(trunk, "height_rand_b")?)?;
    if !(0..=32).contains(&a) || !(0..=32).contains(&b) || !(0..=32).contains(&base) {
        return Err(invalid("trunk codec bounds"));
    }
    let height = base + r.next_int(a + 1)? + r.next_int(b + 1)?;
    let foliage_height = foliage_height(r, foliage, height)?;
    let radius = foliage_radius(r, foliage, height - foliage_height)?;
    let limit = int_field(size, "limit", 1)?;
    let lower = int_field(size, "lower_size", 0)?;
    let upper = int_field(size, "upper_size", 1)?;
    let upper_limit = int_field(size, "upper_limit", 1)?;
    let middle = int_field(size, "middle_size", 1)?;
    if !(0..=64).contains(&radius)
        || !(0..=96).contains(&foliage_height)
        || !(0..=81).contains(&limit)
        || !(0..=81).contains(&upper_limit)
        || !(0..=16).contains(&lower)
        || !(0..=16).contains(&middle)
        || !(0..=16).contains(&upper)
    {
        return Err(invalid("tree size bound"));
    }
    if origin.y < tx.region.build_height.start + 1
        || origin
            .y
            .checked_add(height + 1)
            .is_none_or(|y| y > tx.region.build_height.end)
    {
        return Ok(false);
    }
    let ignore_vines = bool_field(v, "ignore_vines", false)?;
    let mut free_height = height;
    'clearance: for dy in 0..=height + 1 {
        let reach = if dy < limit {
            lower
        } else if s == "minecraft:three_layers_feature_size" && dy < height - upper_limit {
            middle
        } else {
            upper
        };
        for dx in -reach..=reach {
            for dz in -reach..=reach {
                let p = origin.offset(dx, dy, dz)?;
                if !tx.region.in_height(p) {
                    free_height = dy - 2;
                    break 'clearance;
                }
                let id = tx.read(p)?;
                let is_free =
                    trunk_valid_pos(tx, v, id)? || tx.data.in_tag(id, "minecraft:logs")?;
                if !is_free || (!ignore_vines && tx.data.state(id)?.name == "minecraft:vine") {
                    free_height = dy - 2;
                    break 'clearance;
                }
            }
        }
    }
    if free_height < height
        && size
            .get("min_clipped_height")
            .map(int)
            .transpose()?
            .is_none_or(|min| free_height < min)
    {
        return Ok(false);
    }
    if free_height <= 0 {
        return Ok(false);
    }
    let mut logs = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    let attachments = place_trunk_family(tx, r, v, origin, free_height, &mut logs)?;
    for a in attachments {
        place_foliage_family(
            tx,
            r,
            v,
            a,
            FoliageDimensions {
                foliage_height,
                radius,
            },
            &mut logs,
            &mut leaves,
        )?;
    }
    if logs.is_empty() && leaves.is_empty() {
        return Ok(false);
    }
    tree_decorators(tx, r, array(get(v, "decorators")?)?, &logs, &leaves)?;
    // Poplar's foliage setter also tracks logs placed through the leaf row
    // path; actual final states determine BFS leaf vertices.
    let mut actual_leaves = BTreeSet::new();
    for p in leaves {
        if tx.data.in_tag(tx.read(p)?, "minecraft:leaves")? {
            actual_leaves.insert(p);
        }
    }
    update_leaf_distance(tx, &logs, &actual_leaves)?;
    Ok(true)
}

pub(super) fn disk(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
) -> FeatureResult<bool> {
    let half = int(get(v, "half_height")?)?;
    let radius = sample_int(r, get(v, "radius")?, 0)?;
    if !(0..=16).contains(&half) || !(0..=64).contains(&radius) {
        return Err(invalid("disk bound"));
    }
    let mut placed = false;
    // BlockPos.betweenClosed iterates X first, then Y, then Z;
    // the horizontal disk therefore scans Z outer / X inner.
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            if dx * dx + dz * dz > radius * radius {
                continue;
            }
            let mut in_column = false;
            for dy in (-half..=half).rev() {
                let q = p.offset(dx, dy, dz)?;
                if !tx.region.in_height(q) {
                    continue;
                }
                if predicate(tx, get(v, "target")?, q, 0)? {
                    if let Some(id) = sample_state(tx, r, get(v, "state_provider")?, q, 0)? {
                        tx.write(q, id)?;
                        if !in_column {
                            let mut above = q;
                            for _ in 0..2 {
                                above = Face::Up.offset(above)?;
                                if !tx.region.in_height(above) || tx.data.air(tx.read(above)?)? {
                                    break;
                                }
                                tx.mark_postprocess(above)?;
                            }
                        }
                        in_column = true;
                        placed = true;
                    }
                } else {
                    in_column = false;
                }
            }
        }
    }
    Ok(placed)
}
pub(super) fn ore_target(
    tx: &FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    id: u32,
) -> FeatureResult<bool> {
    match string(get(v, "predicate_type")?)? {
        "minecraft:tag_match" => tx.data.in_tag(id, string(get(v, "tag")?)?),
        "minecraft:block_match" => Ok(tx.data.state(id)?.name == string(get(v, "block")?)?),
        "minecraft:blockstate_match" => Ok(id == tx.data.state_spec(get(v, "block_state")?)?),
        "minecraft:random_block_match" => Ok(tx.data.state(id)?.name == string(get(v, "block")?)?
            && r.next_float() < probability(get(v, "probability")?)?),
        ty => Err(missing(format!("ore target predicate {ty}"))),
    }
}
pub(super) fn scattered_ore(
    tx: &mut FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
) -> FeatureResult<bool> {
    let size = int(get(v, "size")?)?;
    if !(0..=64).contains(&size) {
        return Err(invalid("scattered ore size"));
    }
    let chance = v
        .get("discard_chance_on_air_exposure")
        .map_or(Ok(0.0), probability)?;
    let count = r.next_int(size + 1)?;
    for i in 0..count {
        let spread = i.min(7) as f32;
        let draw = |r: &mut FeatureRandom| {
            (((r.next_float() - r.next_float()) * spread + 0.5).floor()) as i32
        };
        let q = p.offset(draw(r), draw(r), draw(r))?;
        if !tx.region.in_height(q) {
            continue;
        }
        let previous = tx.read(q)?;
        for target in array(get(v, "targets")?)? {
            if !ore_target(tx, r, get(target, "target")?, previous)? {
                continue;
            }
            let skip_air = if chance <= 0.0 {
                true
            } else if chance >= 1.0 {
                false
            } else {
                r.next_float() >= chance
            };
            if !skip_air {
                let mut exposed = false;
                for face in SIX {
                    let neighbor = face.offset(q)?;
                    if !tx.region.in_height(neighbor) || tx.data.air(tx.read(neighbor)?)? {
                        exposed = true;
                        break;
                    }
                }
                if exposed {
                    continue;
                }
            }
            tx.write(q, tx.data.state_spec(get(target, "state")?)?)?;
            break;
        }
    }
    // Official scattered ore returns true even with zero replacements; the
    // separate report counts actual local changed blocks, not that boolean.
    Ok(true)
}

pub(super) fn height_at(tx: &FeatureTxn<'_, '_>, p: Pos, kind: &str) -> FeatureResult<i32> {
    // The integrated pinned 35,723-state LUT supplies these exact vanilla
    // heightmap predicates. Scan the same staged postimage as the feature.
    let kind =
        HeightmapKind::from_name(kind).ok_or_else(|| missing(format!("heightmap {kind}")))?;
    for y in tx.region.build_height.clone().rev() {
        let id = tx.read(Pos::new(p.x, y, p.z))?;
        if kind
            .matches_state(id)
            .ok_or_else(|| missing(format!("heightmap state {id}")))?
        {
            return Ok(y + 1);
        }
    }
    Ok(tx.region.build_height.start)
}

pub(super) fn biome_allows(
    tx: &FeatureTxn<'_, '_>,
    p: Pos,
    top: Option<&str>,
) -> FeatureResult<bool> {
    let id = top.ok_or_else(|| invalid("biome filter without top-level placed feature"))?;
    let biome = tx.region.biome_at(p)?;
    let def = tx.data.assets.registries["biome"]
        .get(biome)
        .ok_or_else(|| invalid(format!("unknown generated biome {biome}")))?;
    for holder in array(get(def, "features")?)? {
        // The pinned MC 26.3 biome files contain actual direct holder lists
        // (697 lists across 67 biomes). Do not infer a biome feature tag.
        if let Some(tag) = holder.as_str() {
            return Err(missing(format!("placed feature biome tag {tag}")));
        }
        if array(holder)?.iter().any(|v| v.as_str() == Some(id)) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn modifier_positions(
    tx: &FeatureTxn<'_, '_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    top: Option<&str>,
) -> FeatureResult<Vec<Pos>> {
    match string(get(v, "type")?)? {
        "minecraft:count" => {
            let n = sample_int(r, get(v, "count")?, 0)?;
            if !(0..=4096).contains(&n) {
                return Err(FeatureError::Capacity("placement count"));
            }
            Ok(vec![p; n as usize])
        }
        "minecraft:in_square" => Ok(vec![p.offset(r.next_int(16)?, 0, r.next_int(16)?)?]),
        "minecraft:rarity_filter" => {
            let chance = int(get(v, "chance")?)?;
            if chance <= 0 {
                return Err(invalid("rarity chance"));
            }
            Ok(if r.next_float() < 1.0 / chance as f32 {
                vec![p]
            } else {
                vec![]
            })
        }
        "minecraft:random_chance" => Ok(if r.next_float() < probability(get(v, "chance")?)? {
            vec![p]
        } else {
            vec![]
        }),
        "minecraft:noise_based_count" => {
            let factor = finite_f64(get(v, "noise_factor")?)?;
            if factor <= 0.0 {
                return Err(invalid("noise factor"));
            }
            let offset = v.get("noise_offset").map_or(Ok(0.0), finite_f64)?;
            let ratio = int(get(v, "noise_to_count_ratio")?)?;
            let value = f64::from(biome_info_noise(
                tx.data,
                f64::from(p.x) / factor,
                f64::from(p.z) / factor,
            ));
            let n = ((value + offset) * f64::from(ratio)).ceil() as i32;
            if n > 4096 {
                return Err(FeatureError::Capacity("noise count"));
            }
            Ok(vec![p; n.max(0) as usize])
        }
        "minecraft:noise_threshold_count" => {
            let value = f64::from(biome_info_noise(
                tx.data,
                f64::from(p.x) / 200.0,
                f64::from(p.z) / 200.0,
            ));
            let key = if value < finite_f64(get(v, "noise_level")?)? {
                "below_noise"
            } else {
                "above_noise"
            };
            let n = int(get(v, key)?)?;
            if n > 4096 {
                return Err(FeatureError::Capacity("noise threshold count"));
            }
            Ok(vec![p; n.max(0) as usize])
        }
        "minecraft:fixed_placement" => {
            let mut out = Vec::new();
            for v in array(get(v, "positions")?)? {
                let coords = array(v)?;
                if coords.len() != 3 {
                    return Err(invalid("fixed placement position"));
                }
                let q = Pos::new(int(&coords[0])?, int(&coords[1])?, int(&coords[2])?);
                if q.chunk() == p.chunk() {
                    out.push(q);
                }
            }
            Ok(out)
        }
        "minecraft:height_range" => {
            let height = if let Some(h) = v.get("height") {
                sample_height(r, h, tx.region, 0)?
            } else {
                // In 26.3 the uniform-height alternative is represented
                // directly on HeightRangePlacement rather than nested.
                let uniform = serde_json::json!({"type":"minecraft:uniform","min_inclusive":get(v,"min_inclusive")?,"max_inclusive":get(v,"max_inclusive")?});
                sample_height(r, &uniform, tx.region, 0)?
            };
            Ok(vec![Pos::new(p.x, height, p.z)])
        }
        "minecraft:heightmap" => {
            let y = height_at(tx, p, string(get(v, "heightmap")?)?)?;
            Ok(vec![Pos::new(p.x, y, p.z)])
        }
        "minecraft:offset" => {
            let dx = sample_int(r, get(v, "x")?, 0)?;
            let dy = sample_int(r, get(v, "y")?, 0)?;
            let dz = sample_int(r, get(v, "z")?, 0)?;
            Ok(vec![p.offset(dx, dy, dz)?])
        }
        "minecraft:block_predicate_filter" => Ok(if predicate(tx, get(v, "predicate")?, p, 0)? {
            vec![p]
        } else {
            vec![]
        }),
        "minecraft:biome" => Ok(if biome_allows(tx, p, top)? {
            vec![p]
        } else {
            vec![]
        }),
        "minecraft:environment_scan" => {
            let dir = Face::parse(string(get(v, "direction_of_search")?)?)?;
            let limit = int(get(v, "max_steps")?)?;
            if !(1..=64).contains(&limit) {
                return Err(invalid("environment scan steps"));
            }
            let allowed = |q| {
                v.get("allowed_search_condition")
                    .map_or(Ok(true), |c| predicate(tx, c, q, 0))
            };
            let target = get(v, "target_condition")?;
            let mut q = p;
            if !allowed(q)? {
                return Ok(vec![]);
            }
            for _ in 0..limit {
                if predicate(tx, target, q, 0)? {
                    return Ok(vec![q]);
                }
                q = dir.offset(q)?;
                if !tx.region.in_height(q) {
                    return Ok(vec![]);
                }
                if !allowed(q)? {
                    break;
                }
            }
            Ok(if predicate(tx, target, q, 0)? {
                vec![q]
            } else {
                vec![]
            })
        }
        "minecraft:surface_relative_threshold_filter" => {
            let surface = height_at(tx, p, string(get(v, "heightmap")?)?)?;
            let lo = int_field(v, "min_inclusive", i32::MIN)?;
            let hi = int_field(v, "max_inclusive", i32::MAX)?;
            let delta = i64::from(p.y) - i64::from(surface);
            Ok(if (i64::from(lo)..=i64::from(hi)).contains(&delta) {
                vec![p]
            } else {
                vec![]
            })
        }
        ty => Err(missing(format!("placement modifier {ty}"))),
    }
}
