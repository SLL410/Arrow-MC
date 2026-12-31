use crate::types::MobEffectId;

/// A finite-duration active effect. The authoritative owner supplies and retains
/// the list; these rules never keep a second copy of player effect state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveEffect {
    pub effect: MobEffectId,
    pub amplifier: u8,
    pub remaining_ticks: u32,
}

/// Advance one logical tick, removing effects when their remaining time ends.
/// Stable retention preserves the input effect ordering without interior mutation.
pub fn tick_effects(effects: &mut Vec<ActiveEffect>) {
    for effect in effects.iter_mut() {
        effect.remaining_ticks = effect.remaining_ticks.saturating_sub(1);
    }
    effects.retain(|effect| effect.remaining_ticks != 0);
}

/// Apply the actual 26.3 effect factors to a base mining speed, preserving the
/// order of the float multiplications. Haste/Conduit effective amplification is
/// resolved by the authoritative caller; an absent effect leaves speed unchanged.
pub fn apply_mining_speed_multiplier(
    mut speed: f32,
    haste_amp: Option<u8>,
    fatigue_amp: Option<u8>,
) -> f32 {
    if let Some(amp) = haste_amp {
        speed *= 1.0 + 0.2 * f32::from(u16::from(amp) + 1);
    }
    if let Some(amp) = fatigue_amp {
        // Pinned Player.getDestroySpeed invokes Math.pow(double 0.3, amp+1),
        // casts to float, then multiplies. There is no amplifier cap in 26.3.
        speed *= 0.3_f64.powi(i32::from(amp) + 1) as f32;
    }
    speed
}

/// Convenience factor for an initial speed of exactly one.
pub fn mining_speed_multiplier(haste_amp: Option<u8>, fatigue_amp: Option<u8>) -> f32 {
    apply_mining_speed_multiplier(1.0, haste_amp, fatigue_amp)
}
