use super::{DeterministicRng, Rotation, Vec3d};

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
