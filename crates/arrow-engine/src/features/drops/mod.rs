//! N2 drop timers, same-tick merge and player pickup through the common Flow.
mod tick;

pub use tick::{DropTickInterruption, DropTickReport, run_drop_tick};

#[cfg(test)]
mod tests;
