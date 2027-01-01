//! Persistence completion handling. Disk I/O remains in the persist worker.

mod dispatch;
mod queue;
mod queue_index;
mod queue_payload;
mod shutdown;

use arrow_game::types::{ChunkPos, DeterministicRng, EntityKey, PlayerId};
use thiserror::Error;

use crate::flow::PostCommitDispatcher;
use crate::official::OfficialData;
use crate::persist::PersistError;
use crate::state::shared::StoreError;

use super::ingress::CursorReturnError;

pub(super) use queue::PersistenceQueue;
pub(super) use shutdown::load_startup_drops;

#[derive(Debug, Error)]
pub(super) enum PersistQueueError {
    #[error(transparent)]
    Persist(#[from] PersistError),
    #[error("state owner save snapshot: {0:?}")]
    Store(StoreError),
    #[error("pending persistence command queue closed")]
    Closed,
    #[error("save generation exhausted")]
    GenerationExhausted,
    #[error("final-save generation fence or owned record mismatch")]
    FinalSaveFenceMismatch,
    #[error("dirty chunk {0:?} has no cumulative block overlay")]
    MissingChunkOverlay(ChunkPos),
    #[error("player {0:?} has a cursor item not representable by persistence v1")]
    UnrepresentableCursor(PlayerId),
    #[error("drop {0:?} has an unresolved owner or noncanonical age")]
    UnrepresentableDrop(EntityKey),
}

#[derive(Debug, Error)]
pub(super) enum FinalSaveError {
    #[error(transparent)]
    CursorReturn(#[from] CursorReturnError),
    #[error(transparent)]
    Snapshot(#[from] PersistQueueError),
}

/// Temporary actual transaction-owner borrows for a disconnected or
/// shutting-down session's final save; no state or receipt is duplicated.
pub(super) struct FinalSaveFlow<'a, H> {
    pub(super) official: &'a OfficialData,
    pub(super) dispatcher: &'a mut PostCommitDispatcher,
    pub(super) rng: &'a mut DeterministicRng,
    pub(super) hooks: &'a mut H,
}
