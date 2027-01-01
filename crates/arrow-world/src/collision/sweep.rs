use super::*;

/// Lightweight block-state read abstraction shared by both immutable [`WorldCollisionGrid`]
/// and mutable [`crate::mutable::MutableDimensionLayer`] overlays (zero heap overhead on
/// the immutable fast path).
pub trait BlockStateRead {
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32;
}

impl BlockStateRead for WorldCollisionGrid {
    #[inline]
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        WorldCollisionGrid::get_block_state(self, x, y, z)
    }
}

/// Returns true if the block at `(x, y, z)` in `source` has non-empty solid collision geometry.
#[inline]
#[must_use]
pub fn is_solid_in<S: BlockStateRead + ?Sized>(source: &S, x: i32, y: i32, z: i32) -> bool {
    let id = source.get_block_state(x, y, z);
    let shape = block_meta(id).shape;
    // Official WallBlock.makeShapes starts with an empty shape if UP
    // is false, including the isolated (all side states NONE) registry state.
    if matches!(
        shape,
        BlockCollisionShape::Wall {
            up: false,
            north: false,
            south: false,
            east: false,
            west: false
        }
    ) {
        return false;
    }
    id != 0 && shape.is_solid()
}

/// Appends all solid world-space collision AABBs for the block at `(x, y, z)` in `source`.
#[inline]
pub fn block_aabbs_in<S: BlockStateRead + ?Sized>(
    source: &S,
    x: i32,
    y: i32,
    z: i32,
    out: &mut Vec<WorldAabb>,
) {
    let id = source.get_block_state(x, y, z);
    if id == 0 {
        return;
    }
    // HoneyBlock.<clinit>: Block.column(14, 0, 15), i.e. one pixel
    // inset on each horizontal side and 15/16 height. Its legacy
    // BlockMeta uses FullCube; distinguish the exact registry state here
    // where both physical sweep and raycast read the actual block ID.
    static HONEY_STATE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    if *HONEY_STATE
        .get_or_init(|| crate::block_props::resolve_block_state_id("minecraft:honey_block", &[]))
        == Some(id)
    {
        push_px_box(out, x, y, z, 1.0, 0.0, 1.0, 15.0, 15.0, 15.0);
    } else {
        push_shape_aabbs(x, y, z, block_meta(id).shape, out);
    }
}

pub(super) fn collect_colliders_in_region<S: BlockStateRead + ?Sized>(
    source: &S,
    min: DVec3,
    max: DVec3,
    out: &mut Vec<WorldAabb>,
) {
    let min_x = min.x.floor() as i32;
    let max_x = max.x.floor() as i32;
    let min_y = (min.y.floor() as i32).max(MIN_Y);
    let max_y = (max.y.floor() as i32).min(MAX_Y);
    let min_z = min.z.floor() as i32;
    let max_z = max.z.floor() as i32;

    for by in min_y..=max_y {
        for bz in min_z..=max_z {
            for bx in min_x..=max_x {
                block_aabbs_in(source, bx, by, bz, out);
            }
        }
    }
}

/// Sweeps `aabb` by `delta` with optional automatic step-up up to `step_height` blocks against `source`.
#[must_use]
pub fn move_aabb_in<S: BlockStateRead + ?Sized>(
    source: &S,
    aabb: WorldAabb,
    delta: DVec3,
    step_height: f64,
) -> MoveOutcome {
    let step_h = step_height.max(0.0);

    // Collect all solid colliders covering the swept volume + step_height margin + 1 block below
    // (extra -1 in Y captures 1.5-tall fences/walls rooted in the block underneath!).
    let swept_min = aabb.min.min(aabb.min + delta) - DVec3::new(0.05, 1.05, 0.05);
    let swept_max = aabb.max.max(aabb.max + delta) + DVec3::new(0.05, step_h + 0.05, 0.05);
    thread_local! {
        static COLLIDER_SCRATCH: std::cell::RefCell<Vec<WorldAabb>> =
            std::cell::RefCell::new(Vec::with_capacity(64));
    }
    COLLIDER_SCRATCH.with(|cell| {
        if let Ok(mut borrowed) = cell.try_borrow_mut() {
            borrowed.clear();
            collect_colliders_in_region(source, swept_min, swept_max, &mut borrowed);
            let outcome = move_aabb_with_colliders(aabb, delta, step_h, &borrowed);
            if borrowed.capacity() > 512 {
                borrowed.clear();
                borrowed.shrink_to(64);
            }
            outcome
        } else {
            let mut colliders = Vec::with_capacity(64);
            collect_colliders_in_region(source, swept_min, swept_max, &mut colliders);
            move_aabb_with_colliders(aabb, delta, step_h, &colliders)
        }
    })
}

pub(super) fn move_aabb_with_colliders(
    aabb: WorldAabb,
    delta: DVec3,
    step_h: f64,
    colliders: &[WorldAabb],
) -> MoveOutcome {
    let initial_foot = aabb.foot_position();

    // Primary axis-separated sweep: Y -> horizontal (largest axis first, matching vanilla MC).
    let norm = sweep_axes(aabb, delta, colliders);
    let norm_on_ground = (norm.collided_y && delta.y < 0.0)
        || (delta.y <= 0.0 && is_resting_on_ground(aabb.translated(norm.delta), colliders));

    // Attempt step-up if horizontally blocked while grounded (probe pre-move ground lazily).
    let horiz_blocked = norm.collided_x || norm.collided_z;
    if step_h > 0.0
        && horiz_blocked
        && (norm_on_ground || clip_y(aabb, -1e-3, colliders).abs() < 1e-4)
        && let Some(stepped) = try_step_up(aabb, delta, step_h, colliders)
    {
        let norm_horiz_sq = norm.delta.x * norm.delta.x + norm.delta.z * norm.delta.z;
        let step_horiz_sq = stepped.delta.x * stepped.delta.x + stepped.delta.z * stepped.delta.z;
        if step_horiz_sq > norm_horiz_sq + 1e-9 {
            let final_box = aabb.translated(stepped.delta);
            let on_ground = stepped.collided_y || is_resting_on_ground(final_box, colliders);
            return MoveOutcome {
                position: initial_foot + stepped.delta,
                delta_applied: stepped.delta,
                on_ground,
                collided_x: stepped.collided_x,
                collided_y: stepped.collided_y,
                collided_z: stepped.collided_z,
                stepped_up: true,
            };
        }
    }

    MoveOutcome {
        position: initial_foot + norm.delta,
        delta_applied: norm.delta,
        on_ground: norm_on_ground,
        collided_x: norm.collided_x,
        collided_y: norm.collided_y,
        collided_z: norm.collided_z,
        stepped_up: false,
    }
}

/// Checks whether `aabb` intersects water (including waterlogged blocks) or lava in `source`.
#[must_use]
pub fn check_fluid_contacts_in<S: BlockStateRead + ?Sized>(
    source: &S,
    aabb: WorldAabb,
) -> FluidContacts {
    let shrunk = aabb.deflated(1e-3);
    if shrunk.min.x >= shrunk.max.x || shrunk.min.y >= shrunk.max.y || shrunk.min.z >= shrunk.max.z
    {
        return FluidContacts::default();
    }

    let min_x = shrunk.min.x.floor() as i32;
    let max_x = shrunk.max.x.floor() as i32;
    let min_y = (shrunk.min.y.floor() as i32).max(MIN_Y);
    let max_y = (shrunk.max.y.floor() as i32).min(MAX_Y);
    let min_z = shrunk.min.z.floor() as i32;
    let max_z = shrunk.max.z.floor() as i32;

    let mut contacts = FluidContacts::default();
    for by in min_y..=max_y {
        for bz in min_z..=max_z {
            for bx in min_x..=max_x {
                let id = source.get_block_state(bx, by, bz);
                if id == 0 {
                    continue;
                }
                let meta = block_meta(id);
                if !meta.has_fluid() {
                    continue;
                }
                let fluid_top = f64::from(by) + fluid_height_for_level(meta.fluid_level);
                if shrunk.min.y < fluid_top && shrunk.max.y > f64::from(by) {
                    if meta.has_water() {
                        contacts.in_water = true;
                    }
                    if meta.is_lava() {
                        contacts.in_lava = true;
                    }
                    if contacts.in_water && contacts.in_lava {
                        return contacts;
                    }
                }
            }
        }
    }
    contacts
}

/// Casts a line-of-sight segment from `origin` to `target` using 3D voxel DDA and exact
/// per-block AABB intersection against `source`.
#[must_use]
pub fn raycast_los_in<S: BlockStateRead + ?Sized>(
    source: &S,
    origin: DVec3,
    target: DVec3,
) -> Option<RaycastHit> {
    // Reject non-finite/out-of-i32-block-range endpoints before casting.
    // A cast otherwise saturates and can alias a different queried voxel.
    let within = |p: DVec3| {
        p.is_finite()
            && p.min_element() >= f64::from(i32::MIN)
            && p.max_element() < f64::from(i32::MAX) + 1.0
    };
    if !within(origin) || !within(target) {
        return None;
    }
    let diff = target - origin;
    let total_dist = diff.length();
    if !total_dist.is_finite() || total_dist <= 1e-9 {
        return None;
    }
    let dir = diff / total_dist;

    let mut vx = origin.x.floor() as i32;
    let mut vy = origin.y.floor() as i32;
    let mut vz = origin.z.floor() as i32;

    let end_x = target.x.floor() as i32;
    let end_y = target.y.floor() as i32;
    let end_z = target.z.floor() as i32;

    let (step_x, mut t_max_x, t_delta_x) = dda_axis(origin.x, dir.x, vx);
    let (step_y, mut t_max_y, t_delta_y) = dda_axis(origin.y, dir.y, vy);
    let (step_z, mut t_max_z, t_delta_z) = dda_axis(origin.z, dir.z, vz);

    let mut aabbs = Vec::with_capacity(8);
    let mut best_hit: Option<RaycastHit> = None;

    // Guard against pathological infinite rays (max steps bounded by Manhattan voxel distance + 4).
    let max_steps = usize::try_from(
        i64::from(end_x).abs_diff(i64::from(vx))
            + i64::from(end_y).abs_diff(i64::from(vy))
            + i64::from(end_z).abs_diff(i64::from(vz))
            + 4,
    )
    .ok()?;

    for _ in 0..=max_steps {
        // Test current voxel and the voxel directly below (for 1.5-tall walls/fences).
        let mut hit_in_voxel = |bx: i32, by: i32, bz: i32| {
            aabbs.clear();
            block_aabbs_in(source, bx, by, bz, &mut aabbs);
            for b in &aabbs {
                if let Some((t, normal)) = ray_aabb_intersect(origin, dir, b, total_dist) {
                    let is_closer = best_hit.is_none_or(|prev| t < prev.distance);
                    if is_closer {
                        best_hit = Some(RaycastHit {
                            distance: t,
                            pos: origin + dir * t,
                            block: (bx, by, bz),
                            normal,
                        });
                    }
                }
            }
        };

        hit_in_voxel(vx, vy, vz);
        if vy > MIN_Y {
            let below_id = source.get_block_state(vx, vy - 1, vz);
            if below_id != 0 && block_meta(below_id).shape.is_tall_over_one_block() {
                hit_in_voxel(vx, vy - 1, vz);
            }
        }

        let next_t = t_max_x.min(t_max_y).min(t_max_z);
        if let Some(hit) = best_hit
            && hit.distance <= next_t + 1e-9
        {
            return Some(hit);
        }
        if next_t > total_dist || (vx == end_x && vy == end_y && vz == end_z) {
            break;
        }

        if t_max_x <= t_max_y && t_max_x <= t_max_z {
            vx = vx.checked_add(step_x)?;
            t_max_x += t_delta_x;
        } else if t_max_y <= t_max_z {
            vy = vy.checked_add(step_y)?;
            t_max_y += t_delta_y;
        } else {
            vz = vz.checked_add(step_z)?;
            t_max_z += t_delta_z;
        }
    }

    best_hit
}

// ============================================================================
// Sweep & Step-Up Math
// ============================================================================

pub(super) struct SweepResult {
    delta: DVec3,
    collided_x: bool,
    collided_y: bool,
    collided_z: bool,
}

pub(super) fn sweep_axes(aabb: WorldAabb, delta: DVec3, colliders: &[WorldAabb]) -> SweepResult {
    let mut cur = aabb;

    let dy = clip_y(cur, delta.y, colliders);
    cur = cur.translated(DVec3::new(0.0, dy, 0.0));

    let (dx, dz) = if delta.x.abs() >= delta.z.abs() {
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        let dz = clip_z(cur, delta.z, colliders);
        (dx, dz)
    } else {
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        let dx = clip_x(cur, delta.x, colliders);
        (dx, dz)
    };

    SweepResult {
        delta: DVec3::new(dx, dy, dz),
        collided_x: (dx - delta.x).abs() > COLLISION_EPS,
        collided_y: (dy - delta.y).abs() > COLLISION_EPS,
        collided_z: (dz - delta.z).abs() > COLLISION_EPS,
    }
}

pub(super) fn try_step_up(
    aabb: WorldAabb,
    delta: DVec3,
    step_height: f64,
    colliders: &[WorldAabb],
) -> Option<SweepResult> {
    let mut cur = aabb;

    // 1. Lift upward up to `step_height` (respecting ceilings).
    let up = clip_y(cur, step_height, colliders);
    if up <= COLLISION_EPS {
        return None;
    }
    cur = cur.translated(DVec3::new(0.0, up, 0.0));

    // 2. Sweep horizontally at elevated height.
    let (dx, dz) = if delta.x.abs() >= delta.z.abs() {
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        (dx, dz)
    } else {
        let dz = clip_z(cur, delta.z, colliders);
        cur = cur.translated(DVec3::new(0.0, 0.0, dz));
        let dx = clip_x(cur, delta.x, colliders);
        cur = cur.translated(DVec3::new(dx, 0.0, 0.0));
        (dx, dz)
    };

    // 3. Settle back down onto the new step surface.
    let drop_target = -(up + (-delta.y).max(0.0));
    let down = clip_y(cur, drop_target, colliders);
    let total_dy = up + down;

    Some(SweepResult {
        delta: DVec3::new(dx, total_dy, dz),
        collided_x: (dx - delta.x).abs() > COLLISION_EPS,
        collided_y: (down - drop_target).abs() > COLLISION_EPS,
        collided_z: (dz - delta.z).abs() > COLLISION_EPS,
    })
}

pub(super) fn is_resting_on_ground(aabb: WorldAabb, colliders: &[WorldAabb]) -> bool {
    let probe = clip_y(aabb, -1e-3, colliders);
    probe.abs() < 1e-4
}

pub(super) fn clip_y(aabb: WorldAabb, mut dy: f64, colliders: &[WorldAabb]) -> f64 {
    if dy.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.x <= aabb.min.x + COLLISION_EPS || b.min.x >= aabb.max.x - COLLISION_EPS {
            continue;
        }
        if b.max.z <= aabb.min.z + COLLISION_EPS || b.min.z >= aabb.max.z - COLLISION_EPS {
            continue;
        }
        if dy > 0.0 && b.min.y >= aabb.max.y - COLLISION_EPS {
            let max_move = b.min.y - aabb.max.y;
            if max_move < dy {
                dy = max_move.max(0.0);
            }
        } else if dy < 0.0 && b.max.y <= aabb.min.y + COLLISION_EPS {
            let max_move = b.max.y - aabb.min.y;
            if max_move > dy {
                dy = max_move.min(0.0);
            }
        }
    }
    dy
}

pub(super) fn clip_x(aabb: WorldAabb, mut dx: f64, colliders: &[WorldAabb]) -> f64 {
    if dx.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.y <= aabb.min.y + COLLISION_EPS || b.min.y >= aabb.max.y - COLLISION_EPS {
            continue;
        }
        if b.max.z <= aabb.min.z + COLLISION_EPS || b.min.z >= aabb.max.z - COLLISION_EPS {
            continue;
        }
        if dx > 0.0 && b.min.x >= aabb.max.x - COLLISION_EPS {
            let max_move = b.min.x - aabb.max.x;
            if max_move < dx {
                dx = max_move.max(0.0);
            }
        } else if dx < 0.0 && b.max.x <= aabb.min.x + COLLISION_EPS {
            let max_move = b.max.x - aabb.min.x;
            if max_move > dx {
                dx = max_move.min(0.0);
            }
        }
    }
    dx
}

pub(super) fn clip_z(aabb: WorldAabb, mut dz: f64, colliders: &[WorldAabb]) -> f64 {
    if dz.abs() < 1e-12 {
        return 0.0;
    }
    for b in colliders {
        if b.max.x <= aabb.min.x + COLLISION_EPS || b.min.x >= aabb.max.x - COLLISION_EPS {
            continue;
        }
        if b.max.y <= aabb.min.y + COLLISION_EPS || b.min.y >= aabb.max.y - COLLISION_EPS {
            continue;
        }
        if dz > 0.0 && b.min.z >= aabb.max.z - COLLISION_EPS {
            let max_move = b.min.z - aabb.max.z;
            if max_move < dz {
                dz = max_move.max(0.0);
            }
        } else if dz < 0.0 && b.max.z <= aabb.min.z + COLLISION_EPS {
            let max_move = b.max.z - aabb.min.z;
            if max_move > dz {
                dz = max_move.min(0.0);
            }
        }
    }
    dz
}

#[inline]
pub(super) fn fluid_height_for_level(level: u8) -> f64 {
    if level == 0 || level >= 8 {
        8.0 / 9.0
    } else {
        f64::from(8 - level) / 9.0
    }
}

// ============================================================================
// 3D Raycast DDA & Slab-Method Intersection
// ============================================================================

#[inline]
pub(super) fn dda_axis(origin: f64, dir: f64, voxel: i32) -> (i32, f64, f64) {
    if dir > 1e-12 {
        let next_boundary = f64::from(voxel) + 1.0;
        (1, (next_boundary - origin) / dir, 1.0 / dir)
    } else if dir < -1e-12 {
        let next_boundary = f64::from(voxel);
        (-1, (next_boundary - origin) / dir, -1.0 / dir)
    } else {
        (0, f64::INFINITY, f64::INFINITY)
    }
}

pub(super) fn ray_aabb_intersect(
    origin: DVec3,
    dir: DVec3,
    aabb: &WorldAabb,
    max_t: f64,
) -> Option<(f64, IVec3)> {
    let mut t_min = 0.0f64;
    let mut t_max = max_t;
    let mut hit_normal = IVec3::ZERO;

    let axes = [
        (origin.x, dir.x, aabb.min.x, aabb.max.x, IVec3::X),
        (origin.y, dir.y, aabb.min.y, aabb.max.y, IVec3::Y),
        (origin.z, dir.z, aabb.min.z, aabb.max.z, IVec3::Z),
    ];

    for (o, d, bmin, bmax, axis_normal) in axes {
        if d.abs() < 1e-12 {
            if o < bmin || o > bmax {
                return None;
            }
            continue;
        }
        let inv_d = 1.0 / d;
        let mut t1 = (bmin - o) * inv_d;
        let mut t2 = (bmax - o) * inv_d;
        let mut n = -axis_normal;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            n = axis_normal;
        }
        if t1 > t_min {
            t_min = t1;
            hit_normal = n;
        }
        t_max = t_max.min(t2);
        if t_min > t_max {
            return None;
        }
    }

    if t_min <= max_t && t_max >= 0.0 {
        Some((t_min, hit_normal))
    } else {
        None
    }
}

// ============================================================================
// Exact Minecraft 26.3 Per-Block AABB Shape Expansion
// ============================================================================
