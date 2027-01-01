//! Persistence completion handling. Disk I/O remains in the persist worker.

mod dispatch;
mod queue;
mod queue_index;
mod queue_payload;
mod shutdown;

use arrow_game::types::{ChunkPos, DeterministicRng, EntityKey};
use thiserror::Error;

use crate::flow::PostCommitDispatcher;
use crate::official::OfficialData;
use crate::persist::PersistError;
use crate::state::shared::StoreError;

use super::ingress::CursorReturnError;

pub use queue::CheckpointStats;
pub(super) use queue::PersistenceQueue;
pub(super) use shutdown::load_startup_drops;

#[derive(Debug, Error)]
pub(super) enum PersistQueueError {
    #[error("checkpoint delayed: {0:?}")]
    Deferred(CheckpointDelay),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckpointDelay {
    OutstandingOwners,
    QueueFull,
    EpochTooLarge { count: usize, limit: usize },
}

#[derive(Debug)]
pub(super) enum CheckpointFailure {
    Deferred(CheckpointDelay),
    Fatal(PersistQueueError),
}

impl PersistQueueError {
    // New errors must make an explicit choice here. A deferred checkpoint
    // has issued no generation and still owns every dirty key. Transient
    // queue/owner pressure can clear, but an oversized whole epoch cannot
    // shrink without saving it; do not let gameplay continue silently.
    pub(super) fn classify(self) -> CheckpointFailure {
        match self {
            Self::Deferred(
                reason @ (CheckpointDelay::OutstandingOwners | CheckpointDelay::QueueFull),
            ) => CheckpointFailure::Deferred(reason),
            Self::Deferred(CheckpointDelay::EpochTooLarge { .. })
            | Self::Persist(_)
            | Self::Store(_)
            | Self::Closed
            | Self::GenerationExhausted
            | Self::FinalSaveFenceMismatch
            | Self::MissingChunkOverlay(_)
            | Self::UnrepresentableDrop(_) => CheckpointFailure::Fatal(self),
        }
    }
}
