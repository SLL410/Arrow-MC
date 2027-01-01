#![forbid(unsafe_code)]
//! Compact `.arw` (Arrow World) compressed container, WAL, migration, display scene,
//! auto-compaction, CLI/bench harness, and runtime bridge modules.

pub mod container;
pub(crate) mod crc;
pub mod display_scene;
pub mod section_codec;
pub mod v2;
pub mod wal;
