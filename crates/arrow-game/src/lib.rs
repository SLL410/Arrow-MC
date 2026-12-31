//! Arrow v5 pure, deterministic game rules and typestate change transactions (`arrow-game`).
//!
//! Enforces R2 (zero locks/interior mutability), R4 (zero I/O, net, threads, clock, or engine deps),
//! R5 (distinct integer newtype IDs), R7 (deterministic ordered collections & seeded RNG),
//! and R14 (illegal states unrepresentable + typestate transactions).

#![forbid(unsafe_code)]
#![deny(clippy::disallowed_types, clippy::disallowed_methods)]

pub mod types;
pub mod item;
pub mod container;
pub mod change;
pub mod neighbor;
pub mod movement;
pub mod flight;
pub mod drops;
pub mod effects;
pub mod test_support;
pub mod mining;
pub mod command;
