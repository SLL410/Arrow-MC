use super::super::*;
use super::sampling::*;
use super::trunk::*;
use super::txn::FeatureTxn;
use serde_json::Value;
use std::collections::BTreeSet;

pub(in crate::worldgen_features) struct CherryBranchParams {
    pub(super) p: Pos,
    pub(super) h: i32,
    pub(super) dir: Face,
    pub(super) start: i32,
    pub(super) above_trunk: bool,
}
pub(in crate::worldgen_features) fn cherry_branch(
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
pub(in crate::worldgen_features) struct FoliageRow {
    a: FoliageAttachment,
    center: Pos,
    pub(super) radius: i32,
    y: i32,
}
impl FoliageRow {
    pub(in crate::worldgen_features) fn new(
        a: FoliageAttachment,
        center: Pos,
        radius: i32,
        y: i32,
    ) -> Self {
        Self {
            a,
            center,
            radius,
            y,
        }
    }
}
pub(in crate::worldgen_features) fn cherry_row(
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
pub(in crate::worldgen_features) fn cherry_hang_row(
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

pub(in crate::worldgen_features) fn try_leaf(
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
pub(in crate::worldgen_features) fn foliage_height(
    r: &mut FeatureRandom,
    cfg: &Value,
    h: i32,
) -> FeatureResult<i32> {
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
pub(in crate::worldgen_features) fn foliage_radius(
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
pub(in crate::worldgen_features) fn base_skip(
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
pub(in crate::worldgen_features) fn leaf_row(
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
pub(in crate::worldgen_features) fn poplar_corner_cut(
    dx: i32,
    dz: i32,
    radius: i32,
    partial: bool,
    flip: bool,
) -> i32 {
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
pub(in crate::worldgen_features) struct PoplarGeometry {
    row: FoliageRow,
    height: i32,
    flip: bool,
}
pub(in crate::worldgen_features) fn poplar_row(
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
pub(in crate::worldgen_features) fn poplar_logs(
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
pub(in crate::worldgen_features) struct FoliageDimensions {
    pub(super) foliage_height: i32,
    pub(super) radius: i32,
}
pub(in crate::worldgen_features) fn place_foliage(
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
            poplar_logs(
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
            cherry_hang_row(
                tx,
                r,
                tree,
                cfg,
                FoliageRow::new(a, center, rad, -1),
                leaves,
            )?;
            cherry_hang_row(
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
