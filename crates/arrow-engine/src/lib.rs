//! Arrow v5 single-owner Minecraft 26.3 server engine (`arrow-engine`).
//!
//! Architecture follows `docs/ARROW_ARCHITECTURE_V5.ko.md` (R1–R20):
//! single tick-thread state ownership, CoW chunks, generic `flow/` pipeline,
//! per-connection FIFO `net/` inbox, non-blocking `persist/`, and Vertical Slice `features/`.

#![deny(clippy::too_many_lines)]
#![deny(clippy::disallowed_types, clippy::disallowed_methods)]

/// Canonical engine identifier reported by `--engine-id` and verified by T3 contracts (§2.1).
pub const ENGINE_ID: &str = "arrow-engine";

pub mod net;
pub mod official;
pub mod persist;
pub mod state;

pub mod flow;
pub mod publish;
pub mod sdk;
pub mod tick;

pub mod config;
pub mod config_packets;
pub mod engine;
pub mod features;
