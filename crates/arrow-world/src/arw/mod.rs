#![forbid(unsafe_code)]
//! Compact `.arw` (Arrow World) compressed container, WAL, migration, display scene,
//! auto-compaction, CLI/bench harness, and runtime bridge modules.

pub mod auto_compact;
pub mod cli_bench;
pub mod container;
pub(crate) mod crc;
pub mod display_scene;
pub mod migrate;
pub mod runtime_bridge;
pub mod section_codec;
pub mod wal;
pub mod v2;
