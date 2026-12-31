use super::input::{MiningActor, MiningSpeedInput};
use crate::effects::apply_mining_speed_multiplier;
use crate::types::BlockPos;

/// Current vanilla destroy speed. Invalid/non-finite official observations are
/// rejected rather than interpreted as an instant break.
pub fn destroy_speed(input: MiningSpeedInput) -> Option<f32> {
    let checked = [
        input.tool_speed,
        input.mining_efficiency,
        input.block_break_speed,
        input.submerged_mining_speed,
    ];
    if checked.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let mut speed = input.tool_speed;
    if speed > 1.0 {
        speed += input.mining_efficiency;
    }
    speed = apply_mining_speed_multiplier(speed, input.haste_amp, input.fatigue_amp);
    speed *= input.block_break_speed;
    if input.eyes_underwater {
        speed *= input.submerged_mining_speed;
    }
    if !input.on_ground {
        speed /= 5.0;
    }
    speed.is_finite().then_some(speed)
}

/// Pinned BlockBehaviour.getDestroyProgress: speed / hardness / 30 for a
/// harvest-eligible block; /100 otherwise. Zero hardness allows an instant
/// break only at positive speed.
pub fn destroy_progress(input: MiningSpeedInput) -> Option<f32> {
    if !input.hardness.is_finite() {
        return None;
    }
    if input.hardness < 0.0 {
        return Some(0.0);
    }
    let speed = destroy_speed(input)?;
    if input.hardness == 0.0 {
        return (speed > 0.0).then_some(f32::INFINITY);
    }
    let divisor = if input.correct_for_drops { 30.0 } else { 100.0 };
    Some(speed / input.hardness / divisor)
}

/// Distance from the authoritative eye position to the nearest point of the
/// target unit block box. Looking, turning and jumping are not cancellation
/// conditions; only actual reach, world state and tool identity matter.
pub fn within_reach(actor: MiningActor, target: BlockPos) -> bool {
    if !actor.eye.is_finite() || !actor.reach.is_finite() || actor.reach < 0.0 {
        return false;
    }
    let x = f64::from(target.x);
    let y = f64::from(target.y);
    let z = f64::from(target.z);
    let dx = actor.eye.x - actor.eye.x.clamp(x, x + 1.0);
    let dy = actor.eye.y - actor.eye.y.clamp(y, y + 1.0);
    let dz = actor.eye.z - actor.eye.z.clamp(z, z + 1.0);
    dx * dx + dy * dy + dz * dz < actor.reach * actor.reach
}

/// Current per-tick delta multiplied by elapsed ticks (including the start
/// tick), as in ServerPlayerGameMode.incrementDestroyProgress.
pub fn progress_at_tick(input: MiningSpeedInput, start_tick: u64, tick: u64) -> Option<f32> {
    let elapsed = tick.checked_sub(start_tick)?.checked_add(1)?;
    let delta = destroy_progress(input)?;
    Some(delta * elapsed as f32)
}
