//! Asynchronous, generation-fenced player/world persistence (v5 §4.4, R9, R10).
//!
//! The tick owner submits snapshots, polls bounded completions, and retains any
//! command returned on backpressure. Only the single background worker touches
//! disk. Startup-only synchronous queries also go through this same worker.
//! Each file is individually committed; cross-file WAL is not implemented
//! by this N1 foundation. Shutdown drains accepted commands, not commands still
//! held by the caller after backpressure.

mod format;
mod worker;

pub use format::{
    ChunkDeltaRecord, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistedDrop, PlayerSaveRecord,
    SavedEffect, WorldDeltaRecord, WorldStorageKey,
};
pub use worker::{
    PersistCommand, PersistError, PersistEvent, PersistHandle, PersistKey, PersistMetrics,
    PersistRecord, ShutdownReport, SubmitError,
};

#[cfg(test)]
mod tests;
