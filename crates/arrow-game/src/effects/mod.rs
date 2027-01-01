//! Pure effect timer and mining-speed rules.

pub mod mining_speed;

pub use mining_speed::{
    ActiveEffect, apply_mining_speed_multiplier, mining_speed_multiplier, tick_effects,
};

#[cfg(test)]
mod tests;
