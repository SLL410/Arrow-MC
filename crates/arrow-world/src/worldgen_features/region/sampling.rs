use super::super::*;
use super::txn::FeatureTxn;
use serde_json::Value;

impl Face {
    pub(in crate::worldgen_features) fn parse(v: &str) -> FeatureResult<Self> {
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
    pub(super) fn axis(self) -> &'static str {
        match self {
            Self::Up | Self::Down => "y",
            Self::North | Self::South => "z",
            Self::West | Self::East => "x",
        }
    }
}
pub(in crate::worldgen_features) fn inclusive(
    r: &mut FeatureRandom,
    min: i32,
    max: i32,
) -> FeatureResult<i32> {
    let bound = max
        .checked_sub(min)
        .and_then(|v| v.checked_add(1))
        .filter(|&v| v > 0)
        .ok_or_else(|| invalid("integer provider interval"))?;
    min.checked_add(r.next_int(bound)?)
        .ok_or_else(|| invalid("integer provider overflow"))
}
pub(in crate::worldgen_features) fn weighted<'a>(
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
pub(in crate::worldgen_features) fn sample_int(
    r: &mut FeatureRandom,
    v: &Value,
    depth: usize,
) -> FeatureResult<i32> {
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
        "minecraft:clamped_normal" => {
            let lo = int(get(v, "min_inclusive")?)?;
            let hi = int(get(v, "max_inclusive")?)?;
            if lo > hi {
                return Err(invalid("clamped normal interval"));
            }
            let mean = finite_f64(get(v, "mean")?)? as f32;
            let deviation = finite_f64(get(v, "deviation")?)? as f32;
            let value = mean + r.next_gaussian() as f32 * deviation;
            Ok(value.clamp(lo as f32, hi as f32) as i32)
        }
        ty => Err(missing(format!("integer provider {ty}"))),
    }
}
/// `Mth.nextInt`: an empty range returns `lo` without drawing.
fn mth_next_int(r: &mut FeatureRandom, lo: i32, hi: i32) -> FeatureResult<i32> {
    if lo >= hi {
        Ok(lo)
    } else {
        inclusive(r, lo, hi)
    }
}
pub(in crate::worldgen_features) fn sample_height(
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
            "minecraft:very_biased_to_bottom" => {
                let lo = anchor(get(v, "min_inclusive")?, region)?;
                let hi = anchor(get(v, "max_inclusive")?, region)?;
                let inner = int_field(v, "inner", 1)?;
                if inner < 1 {
                    return Err(invalid("height inner"));
                }
                if hi - lo - inner < 0 {
                    return Ok(lo);
                }
                let top = mth_next_int(r, lo + inner, hi)?;
                let top = mth_next_int(r, lo, top - 1)?;
                mth_next_int(r, lo, top - 1 + inner)
            }
            ty => Err(missing(format!("height provider {ty}"))),
        }
    } else {
        anchor(v, region)
    }
}
pub(in crate::worldgen_features) fn holder_matches(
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
pub(in crate::worldgen_features) fn predicate(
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
        "minecraft:has_sturdy_face" => {
            let face = match Face::parse(string(get(v, "direction")?)?)? {
                Face::Down => crate::block_props::SturdyFace263::Down,
                Face::Up => crate::block_props::SturdyFace263::Up,
                Face::North => crate::block_props::SturdyFace263::North,
                Face::South => crate::block_props::SturdyFace263::South,
                Face::West => crate::block_props::SturdyFace263::West,
                Face::East => crate::block_props::SturdyFace263::East,
            };
            let state_id = tx.read(p)?;
            let phys = crate::block_props::official_block_physics_26_3(state_id)
                .ok_or_else(|| invalid("unknown state in has_sturdy_face"))?;
            match phys.sturdy_face(face, crate::block_props::SturdySupport263::Full) {
                Some(v) => Ok(v),
                None => Err(missing(format!(
                    "uncached sturdy face support for state {state_id}"
                ))),
            }
        }
        "minecraft:solid" => {
            let state_id = tx.read(p)?;
            let phys = crate::block_props::official_block_physics_26_3(state_id)
                .ok_or_else(|| invalid("unknown state in solid predicate"))?;
            Ok(phys.blocks_motion())
        }
        "minecraft:matching_fluids" => {
            let state_id = tx.read(p)?;
            let fluid_id = block_fluid_id(tx.data, state_id)?;
            let fluids = get(v, "fluids")?;
            if let Some(s) = fluids.as_str() {
                if s.starts_with('#') {
                    return Err(missing("fluid tag in matching_fluids"));
                }
                return Ok(s == fluid_id);
            }
            for item in array(fluids)? {
                let s = string(item)?;
                if s.starts_with('#') {
                    return Err(missing("fluid tag in matching_fluids"));
                }
                if s == fluid_id {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        ty => Err(missing(format!(
            "block predicate {ty}; requires exact native state semantics"
        ))),
    }
}
pub(in crate::worldgen_features) fn sample_state(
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
pub(in crate::worldgen_features) fn is_double_plant(name: &str) -> bool {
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
pub(in crate::worldgen_features) fn is_vegetation(name: &str) -> bool {
    is_double_plant(name)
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
                | "minecraft:lily_of_the_valley"
                | "minecraft:wildflowers"
                | "minecraft:sweet_berry_bush"
        )
}
pub(in crate::worldgen_features) fn vegetation_survives(
    tx: &FeatureTxn<'_, '_>,
    p: Pos,
    id: u32,
) -> FeatureResult<bool> {
    let state = tx.data.state(id)?;
    let name = state.name.as_str();
    if is_vegetation(name) || matches!(name, "minecraft:bush" | "minecraft:firefly_bush") {
        let below = tx.read(Face::Down.offset(p)?)?;
        if is_double_plant(name) && state.properties.get("half").is_some_and(|v| v == "upper") {
            let b = tx.data.state(below)?;
            return Ok(
                b.name == state.name && b.properties.get("half").is_some_and(|v| v == "lower")
            );
        }
        return tx.data.in_tag(below, "minecraft:supports_vegetation");
    }
    match name {
        "minecraft:pumpkin" => Ok(true),
        // MushroomBlock also accepts a solid block in light below 13. Chunks
        // have no light data while features run, and vanilla then reads 15.
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => {
            let below = tx.read(Face::Down.offset(p)?)?;
            tx.data
                .in_tag(below, "minecraft:overrides_mushroom_light_requirement")
        }
        "minecraft:dead_bush" | "minecraft:short_dry_grass" | "minecraft:tall_dry_grass" => {
            let below = tx.read(Face::Down.offset(p)?)?;
            tx.data.in_tag(below, "minecraft:supports_dry_vegetation")
        }
        "minecraft:azalea" | "minecraft:flowering_azalea" => {
            let below = tx.read(Face::Down.offset(p)?)?;
            tx.data.in_tag(below, "minecraft:supports_azalea")
        }
        "minecraft:moss_carpet" => {
            let below = tx.read(Face::Down.offset(p)?)?;
            Ok(!tx.data.air(below)?)
        }
        "minecraft:leaf_litter" => {
            let below = tx.read(Face::Down.offset(p)?)?;
            let phys = crate::block_props::official_block_physics_26_3(below)
                .ok_or_else(|| invalid("unknown state below leaf_litter"))?;
            match phys.sturdy_face(
                crate::block_props::SturdyFace263::Up,
                crate::block_props::SturdySupport263::Full,
            ) {
                Some(v) => Ok(v),
                None => Err(missing(format!(
                    "uncached sturdy face below leaf_litter ({below})"
                ))),
            }
        }
        "minecraft:spore_blossom" => {
            let cur = tx.read(p)?;
            let cur_phys = crate::block_props::official_block_physics_26_3(cur)
                .ok_or_else(|| invalid("unknown state at spore_blossom"))?;
            if cur_phys.has_water() {
                return Ok(false);
            }
            let above_pos = Face::Up.offset(p)?;
            if !tx.region.in_height(above_pos) {
                return Ok(false);
            }
            let above = tx.read(above_pos)?;
            let phys = crate::block_props::official_block_physics_26_3(above)
                .ok_or_else(|| invalid("unknown state above spore_blossom"))?;
            match phys.sturdy_face(
                crate::block_props::SturdyFace263::Down,
                crate::block_props::SturdySupport263::Full,
            ) {
                Some(v) => Ok(v),
                None => Err(missing(format!(
                    "uncached sturdy face above spore_blossom ({above})"
                ))),
            }
        }
        "minecraft:sugar_cane" => {
            let below_pos = Face::Down.offset(p)?;
            let below = tx.read(below_pos)?;
            if tx.data.state(below)?.name == "minecraft:sugar_cane" {
                return Ok(true);
            }
            if !tx.data.in_tag(below, "minecraft:supports_sugar_cane")? {
                return Ok(false);
            }
            for face in [Face::North, Face::South, Face::East, Face::West] {
                let adj_pos = face.offset(below_pos)?;
                let adj = tx.read(adj_pos)?;
                let phys = crate::block_props::official_block_physics_26_3(adj)
                    .ok_or_else(|| invalid("unknown state adjacent to sugar_cane"))?;
                if phys.has_water()
                    || tx
                        .data
                        .in_tag(adj, "minecraft:supports_sugar_cane_adjacently")?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "minecraft:cactus" => {
            for face in [Face::North, Face::South, Face::East, Face::West] {
                let adj = tx.read(face.offset(p)?)?;
                let phys = crate::block_props::official_block_physics_26_3(adj)
                    .ok_or_else(|| invalid("unknown state adjacent to cactus"))?;
                if phys.blocks_motion() || phys.has_lava() {
                    return Ok(false);
                }
            }
            let below = tx.read(Face::Down.offset(p)?)?;
            let below_ok = tx.data.state(below)?.name == "minecraft:cactus"
                || tx.data.in_tag(below, "minecraft:supports_cactus")?;
            if !below_ok {
                return Ok(false);
            }
            let cur_phys = crate::block_props::official_block_physics_26_3(tx.read(p)?)
                .ok_or_else(|| invalid("unknown state at cactus"))?;
            Ok(!cur_phys.is_liquid())
        }
        _ => Err(missing(format!("survival rule for {}", state.name))),
    }
}
pub(in crate::worldgen_features) fn simple_block(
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
    if is_double_plant(&state.name) {
        // Java SimpleBlockFeature checks upper cell before DoublePlantBlock
        // places both halves: air, or a replaceable block with the same fluid.
        // These plants are dry, so that means a replaceable block without one.
        let above = Face::Up.offset(p)?;
        if !tx.region.in_height(above) {
            return Ok(false);
        }
        let upper_old = tx.read(above)?;
        let upper_phys = crate::block_props::official_block_physics_26_3(upper_old)
            .ok_or_else(|| invalid("unknown state above double plant"))?;
        if !upper_phys.is_air() && (upper_phys.has_fluid() || !upper_phys.is_replaceable()) {
            return Ok(false);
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

fn block_fluid_id(data: &OfficialFeatureData, state_id: u32) -> FeatureResult<&'static str> {
    let phys = crate::block_props::official_block_physics_26_3(state_id)
        .ok_or_else(|| invalid("unknown state in matching_fluids"))?;
    if !phys.has_fluid() {
        return Ok("minecraft:empty");
    }
    let state = data.state(state_id)?;
    match state.name.as_str() {
        "minecraft:water" => {
            let level = state
                .properties
                .get("level")
                .and_then(|v| v.parse::<u8>().ok())
                .ok_or_else(|| invalid("water level"))?;
            Ok(if level == 0 {
                "minecraft:water"
            } else {
                "minecraft:flowing_water"
            })
        }
        "minecraft:lava" => {
            let level = state
                .properties
                .get("level")
                .and_then(|v| v.parse::<u8>().ok())
                .ok_or_else(|| invalid("lava level"))?;
            Ok(if level == 0 {
                "minecraft:lava"
            } else {
                "minecraft:flowing_lava"
            })
        }
        _ if phys.has_water() => Ok("minecraft:water"),
        name => Err(missing(format!("exact fluid state for {name}"))),
    }
}
