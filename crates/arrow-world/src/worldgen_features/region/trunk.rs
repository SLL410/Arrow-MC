use super::super::*;
use super::foliage::*;
use super::sampling::*;
use super::txn::FeatureTxn;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(in crate::worldgen_features) const HORIZONTAL: [Face; 4] =
    [Face::North, Face::East, Face::South, Face::West];
pub(in crate::worldgen_features) fn water_source(
    data: &OfficialFeatureData<'_>,
    id: u32,
) -> FeatureResult<bool> {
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
pub(in crate::worldgen_features) fn update_leaves(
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
pub(in crate::worldgen_features) fn vine_side(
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
pub(in crate::worldgen_features) fn tree_decorators(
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
pub(in crate::worldgen_features) struct FoliageAttachment {
    pub(super) pos: Pos,
    pub(super) radius: i32,
    pub(super) height: i32,
    pub(super) double: bool,
}
impl FoliageAttachment {
    pub(in crate::worldgen_features) fn new(pos: Pos, radius: i32, double: bool) -> Self {
        Self {
            pos,
            radius,
            height: 0,
            double,
        }
    }
}

pub(in crate::worldgen_features) fn place_soil(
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
pub(in crate::worldgen_features) fn place_log(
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
pub(in crate::worldgen_features) fn giant_trunk(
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
pub(in crate::worldgen_features) fn trig(angle: f32, cos: bool) -> f32 {
    const SCALE: f64 = 10430.378350470453;
    let index = ((f64::from(angle) * SCALE + if cos { 16384.0 } else { 0.0 }) as i64) & 65535;
    (index as f64 / SCALE).sin() as f32
}
pub(in crate::worldgen_features) fn face_step(p: Pos, face: Face, n: i32) -> FeatureResult<Pos> {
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
pub(in crate::worldgen_features) fn manhattan(a: Pos, b: Pos) -> i64 {
    (i64::from(a.x) - i64::from(b.x)).abs()
        + (i64::from(a.y) - i64::from(b.y)).abs()
        + (i64::from(a.z) - i64::from(b.z)).abs()
}

/// Actual subtype override used by TrunkPlacer.validTreePos and isFree.
/// Mangrove's registered holder set is checked against the real staged
/// block state, never against broad collision or material heuristics.
pub(in crate::worldgen_features) fn trunk_valid_pos(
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
pub(in crate::worldgen_features) fn fancy_limb(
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
pub(in crate::worldgen_features) fn fancy_shape(height: i32, layer: i32) -> f32 {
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
pub(in crate::worldgen_features) fn fancy_trunk(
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
        let shape = fancy_shape(total, layer);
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
pub(in crate::worldgen_features) fn upwards_trunk(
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

pub(in crate::worldgen_features) fn place_trunk(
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
                let cosine = trig(angle, true);
                let sine = trig(angle, false);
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
