use super::{CommitMint, PreconditionVerifier, PreparedTx, PublishHint, Reject};
use crate::types::{ChunkPos, EntityKey, Footprint, PlayerId};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservationRequest {
    pub neighbor_slots: usize,
    pub drop_slots: usize,
}

/// Move-only grant from the real queue/entity allocator. The backend owns its
/// allocation ledger; the ticket must identify that particular grant.
#[derive(Debug)]
pub struct Reservations {
    request: ReservationRequest,
    ticket: u64,
}

impl Reservations {
    pub fn new(request: ReservationRequest, ticket: u64) -> Self {
        Self { request, ticket }
    }
    pub fn request(&self) -> ReservationRequest {
        self.request
    }
    pub fn ticket(&self) -> u64 {
        self.ticket
    }
}

/// Return the still-owned grant on mismatch. Manual preparation callers must
/// release it using its original allocator; prepare_with does this automatically.
#[derive(Debug)]
pub struct PrepareError {
    pub reject: Reject,
    pub reservations: Reservations,
}

/// Dynamic writes resolved by the actual executing owner, not inferred by a
/// planner. In particular, allocated entity keys and removed/modified drops'
/// real owner chunks are only known during staged application.
#[derive(Debug, Default)]
pub struct ActualCommitWork {
    pub footprint: Footprint,
    pub dirty_chunks: BTreeSet<ChunkPos>,
    pub dirty_players: BTreeSet<PlayerId>,
    pub packet_hints: Vec<PublishHint>,
}

impl ActualCommitWork {
    /// Record live entity allocation, removal, or update and its actual chunk.
    /// For moves across chunks, call once for each affected chunk.
    pub fn record_entity_change(&mut self, entity: EntityKey, chunk: ChunkPos) {
        self.footprint.record_entity(entity.id);
        self.footprint.record_chunk(chunk);
        self.dirty_chunks.insert(chunk);
        self.packet_hints.push(PublishHint::Entity(entity));
    }
}

/// Report from the executing state owner, never a commit receipt. Applied
/// requires an actual atomic mutation, Unchanged actual evidence of the
/// requested state, and Scheduled/Indeterminate must refer to real tickets.
#[derive(Debug)]
pub enum BackendOutcome {
    Applied(ActualCommitWork),
    Unchanged,
    Scheduled(u64),
    Rejected(Reject),
    Indeterminate(u64),
}

pub trait TransactionBackend: PreconditionVerifier {
    /// Reserve all queue and entity slots or leave state unchanged on failure.
    fn reserve(&mut self, request: ReservationRequest) -> Result<Reservations, Reject>;

    /// Release only the unused allocation from the specific grant, including
    /// aborted work. A successfully consumed neighbor or entity slot stays owned
    /// by its destination; release must not undo an applied mutation.
    fn release(&mut self, reservations: Reservations);

    /// Use the live preimages and reservation grant, stage changes together,
    /// then publish state atomically. A rollback failure must return a real
    /// isolation ticket (Indeterminate), never success or a retryable rejection.
    /// The Applied report must include actual entity allocation/change/removal
    /// keys and all dynamically affected owner chunks. No packet/event/neighbor
    /// dispatch here. Only a commit can supply mint.
    fn apply(&mut self, tx: &PreparedTx, mint: &CommitMint) -> BackendOutcome;
}
