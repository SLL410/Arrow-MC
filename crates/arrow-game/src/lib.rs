//! Arrow v5 pure, deterministic game rules and typestate change transactions (`arrow-game`).
//!
//! Enforces R2 (zero locks/interior mutability), R4 (zero I/O, net, threads, clock, or engine deps),
//! R5 (distinct integer newtype IDs), R7 (deterministic ordered collections & seeded RNG),
//! and R14 (illegal states unrepresentable + typestate transactions).

#![forbid(unsafe_code)]
#![deny(clippy::too_many_lines)]
#![deny(clippy::disallowed_types, clippy::disallowed_methods)]

pub mod change;
pub mod command;
pub mod container;
pub mod drops;
pub mod effects;
pub mod flight;
pub mod item;
pub mod mining;
pub mod movement;
pub mod neighbor;
pub mod test_support;
pub mod types;
