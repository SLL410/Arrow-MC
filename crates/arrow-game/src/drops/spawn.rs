use crate::item::ItemStack;
use crate::types::{DeterministicRng, EntityKey, Rotation, Vec3d};

/// Read-only item entity snapshot; never retained by the rules layer as game state.
#[derive(Clone, Debug, PartialEq)]
pub struct DropEntitySnapshot {
    pub entity: EntityKey,
    pub stack: ItemStack,
    pub position: Vec3d,
    pub velocity: Vec3d,
    pub pickup_delay: u16,
    pub age: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropSpawnKind {
    BlockBreak,
    PlayerToss { rotation: Rotation },
}

/// Produce a drop snapshot for a reserved entity key. The caller must resolve the
/// effective item limit from official data before passing the stack here.
/// The seeded RNG is borrowed so random draws remain deterministic and ordered.
pub fn plan_drop_spawn(
    entity: EntityKey,
    stack: ItemStack,
    position: Vec3d,
    kind: DropSpawnKind,
    max_stack: u16,
    rng: &mut DeterministicRng,
) -> Option<DropEntitySnapshot> {
    if !position.is_finite() || stack.count == 0 || stack.count > max_stack {
        return None;
    }
    let (velocity, pickup_delay) = match kind {
        DropSpawnKind::BlockBreak => (block_drop_velocity(rng), 10),
        DropSpawnKind::PlayerToss { rotation } => (player_toss_velocity(rotation, rng)?, 40),
    };
    Some(DropEntitySnapshot {
        entity,
        stack,
        position,
        velocity,
        pickup_delay,
        age: 0,
    })
}

/// Sample the pinned ItemEntity(Level, DDD, ItemStack) default scatter velocity
/// before reserving an entity ID. The caller resolves the actual spawn position.
pub fn block_drop_velocity(rng: &mut DeterministicRng) -> Vec3d {
    // The official constructor draws doubles. Preserve 53 bits of uniform
    // resolution using the shared deterministic RNG, not Java's RNG stream.
    const UNIT_53: f64 = 1.0 / ((1_u64 << 53) as f64);
    let draw = |rng: &mut DeterministicRng| (rng.next_u64() >> 11) as f64 * UNIT_53;
    Vec3d::new(draw(rng) * 0.2 - 0.1, 0.2, draw(rng) * 0.2 - 0.1)
}

/// Pinned LivingEntity.createItemStackToDrop non-random toss path: facing
/// velocity of 0.3 plus 0.1 upward bias and seeded angular/jitter perturbation.
/// The source position is provided by the caller (eye Y minus 0.3 for a toss).
/// Invalid rotations fail without consuming random draws. Callers set the real
/// purpose-specific pickup delay and owner through the authoritative transaction.
pub fn player_toss_velocity(rotation: Rotation, rng: &mut DeterministicRng) -> Option<Vec3d> {
    if !rotation.yaw.is_finite() || !rotation.pitch.is_finite() {
        return None;
    }
    let (sin_pitch, cos_pitch) = rotation.pitch.to_radians().sin_cos();
    let (sin_yaw, cos_yaw) = rotation.yaw.to_radians().sin_cos();
    let angle = f64::from(rng.next_f32() * std::f32::consts::TAU);
    let spread = f64::from(rng.next_f32() * 0.02);
    let jitter = (rng.next_f32() - rng.next_f32()) * 0.1;
    Some(Vec3d::new(
        f64::from(-sin_yaw * cos_pitch * 0.3) + angle.cos() * spread,
        f64::from(-sin_pitch * 0.3 + 0.1 + jitter),
        f64::from(cos_yaw * cos_pitch * 0.3) + angle.sin() * spread,
    ))
}
