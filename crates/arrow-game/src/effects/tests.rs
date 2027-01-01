use super::{ActiveEffect, apply_mining_speed_multiplier, mining_speed_multiplier, tick_effects};
use crate::types::MobEffectId;

#[test]
fn finite_effect_timers_expire_once_and_preserve_survivor_order() {
    let mut effects = vec![
        ActiveEffect {
            effect: MobEffectId(2),
            amplifier: 1,
            remaining_ticks: 3,
        },
        ActiveEffect {
            effect: MobEffectId(1),
            amplifier: 0,
            remaining_ticks: 1,
        },
        ActiveEffect {
            effect: MobEffectId(3),
            amplifier: 0,
            remaining_ticks: 2,
        },
    ];
    tick_effects(&mut effects);
    assert_eq!(
        effects,
        vec![
            ActiveEffect {
                effect: MobEffectId(2),
                amplifier: 1,
                remaining_ticks: 2
            },
            ActiveEffect {
                effect: MobEffectId(3),
                amplifier: 0,
                remaining_ticks: 1
            },
        ]
    );
    tick_effects(&mut effects);
    assert_eq!(
        effects,
        vec![ActiveEffect {
            effect: MobEffectId(2),
            amplifier: 1,
            remaining_ticks: 1,
        }]
    );
    tick_effects(&mut effects);
    assert!(effects.is_empty());
    tick_effects(&mut effects);
    assert!(effects.is_empty());
}

#[test]
fn haste_levels_i_and_ii_apply_zero_based_amplification() {
    assert_eq!(mining_speed_multiplier(None, None), 1.0);
    assert_eq!(mining_speed_multiplier(Some(0), None), 1.2);
    assert_eq!(mining_speed_multiplier(Some(1), None), 1.4);
}

#[test]
fn fatigue_uses_uncapped_26_3_exponent_including_high_amplifiers() {
    // Pinned Player.getDestroySpeed bytecode uses double 0.3^(amp+1), not a
    // legacy hardcoded lookup table or level-IV cap.
    for (amp, expected) in [
        (0, 0.3_f32),
        (1, 0.09),
        (2, 0.027),
        (3, 0.0081),
        (4, 0.00243),
    ] {
        assert_eq!(mining_speed_multiplier(None, Some(amp)), expected);
    }
    assert_eq!(mining_speed_multiplier(None, Some(255)), 0.0);
    assert!(mining_speed_multiplier(None, Some(4)) < mining_speed_multiplier(None, Some(3)));
}

#[test]
fn combined_speed_applies_haste_then_fatigue_to_current_speed() {
    let expected = (7.1_f32 * 1.4_f32) * 0.027_f32;
    assert_eq!(
        apply_mining_speed_multiplier(7.1, Some(1), Some(2)),
        expected
    );
    assert_eq!(
        mining_speed_multiplier(Some(1), Some(2)),
        1.4_f32 * 0.027_f32
    );
}
