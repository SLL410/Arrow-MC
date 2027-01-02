use super::super::*;
use super::foliage::*;
use super::sampling::*;
use super::trunk::*;
use super::txn::{FeatureTxn, height_at};
use serde_json::Value;
use std::collections::BTreeSet;

/// Actual selected trunk/foliage algorithms, sampled independently from
/// loaded 26.3 configuration. Arbitrary root placers and unported branches
/// remain errors, not generic substitute shapes.
pub(in crate::worldgen_features) fn tree_feature(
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
    let attachments = place_trunk(tx, r, v, origin, free_height, &mut logs)?;
    for a in attachments {
        place_foliage(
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
    update_leaves(tx, &logs, &actual_leaves)?;
    Ok(true)
}

pub(in crate::worldgen_features) fn disk(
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
pub(in crate::worldgen_features) fn ore_target(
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
pub(in crate::worldgen_features) fn scattered_ore(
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

pub(in crate::worldgen_features) fn biome_allows(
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
pub(in crate::worldgen_features) fn modifier_positions(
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
            let value = f64::from(biome_noise(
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
            let value = f64::from(biome_noise(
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
        "minecraft:surface_water_depth_filter" => {
            let floor = height_at(tx, p, "OCEAN_FLOOR")?;
            let surface = height_at(tx, p, "WORLD_SURFACE")?;
            Ok(if surface - floor <= int(get(v, "max_water_depth")?)? {
                vec![p]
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
