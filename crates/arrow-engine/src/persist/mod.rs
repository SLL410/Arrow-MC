//! Asynchronous, generation-fenced player/world persistence (v5 §4.4, R9, R10).
//!
//! The tick owner submits snapshots, polls bounded completions, and retains any
//! command returned on backpressure. Only the single background worker touches
//! disk. Startup-only synchronous queries also go through this same worker.
//! Legacy individual snapshots remain supported; coupled saves use a durable
//! intent journal, with opt-in real ARWWAL02 chunk persistence. Shutdown drains
//! accepted commands, not commands still
//! held by the caller after backpressure.

mod arw_wal;
mod arw_be_codec;
pub mod region_store;
mod format;
mod worker;

pub use format::{
    ArwChunkDeltaRecord, PersistedBlockEntity, PersistedContainer, ChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistedDrop, PlayerSaveRecord,
    SavedEffect, WorldDeltaRecord, WorldStorageKey,
};
pub(crate) use arw_wal::MAX_OPS;
pub use arw_wal::PersistWalConfig;
pub use arw_wal::RegionArchiveCodec;
pub use region_store::{ArwRestoredChunk,RestoredRegionChunk};
pub use worker::{
    PersistCommand, PersistError, PersistEvent, PersistHandle, PersistKey, PersistMetrics,
    PersistRecord, ShutdownReport, SubmitError,
};

#[cfg(test)]
mod tests;
