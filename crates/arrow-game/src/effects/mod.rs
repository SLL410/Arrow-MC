//! Pure effect timer and mining-speed rules.

pub mod mining_speed;

pub use mining_speed::{
    apply_mining_speed_multiplier, mining_speed_multiplier, tick_effects, ActiveEffect,
};

#[cfg(test)]
mod tests;
