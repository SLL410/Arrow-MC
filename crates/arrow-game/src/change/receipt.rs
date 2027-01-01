use super::{MutationCause, PostCommitWork, Reject};
use crate::types::Footprint;

/// Unforgeable authorization for backend apply: only the transaction executor
/// can construct it. It cannot be copied, cloned, or used to construct receipts.
pub struct CommitMint {
    _sealed: (),
}

impl CommitMint {
    pub(super) fn new() -> Self {
        Self { _sealed: () }
    }
}

/// Single-use report of actual committed state. Publication work is consumed,
/// not cloned, to avoid accidentally replaying neighbors or post events.
#[derive(Debug)]
pub struct CommitReceipt {
    cause: MutationCause,
    footprint: Footprint,
    work: PostCommitWork,
    _sealed: (),
}

impl CommitReceipt {
    pub(super) fn mint(
        cause: MutationCause,
        footprint: Footprint,
        work: PostCommitWork,
        _: &CommitMint,
    ) -> Self {
        Self {
            cause,
            footprint,
            work,
            _sealed: (),
        }
    }
    pub fn cause(&self) -> MutationCause {
        self.cause
    }
    pub fn footprint(&self) -> &Footprint {
        &self.footprint
    }
    pub fn into_post_commit(self) -> PostCommitWork {
        self.work
    }
}

#[derive(Debug)]
pub struct UnchangedEvidence {
    footprint: Footprint,
    _sealed: (),
}
impl UnchangedEvidence {
    pub(super) fn mint(footprint: Footprint, _: &CommitMint) -> Self {
        Self {
            footprint,
            _sealed: (),
        }
    }
    pub fn footprint(&self) -> &Footprint {
        &self.footprint
    }
}

#[derive(Debug)]
pub struct ScheduleTicket {
    id: u64,
    _sealed: (),
}
impl ScheduleTicket {
    pub(super) fn mint(id: u64, _: &CommitMint) -> Self {
        Self { id, _sealed: () }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}

#[derive(Debug)]
pub struct IndeterminateTicket {
    id: u64,
    _sealed: (),
}
impl IndeterminateTicket {
    pub(super) fn mint(id: u64, _: &CommitMint) -> Self {
        Self { id, _sealed: () }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}

#[derive(Debug)]
pub enum CommitOutcome {
    Applied(CommitReceipt),
    Unchanged(UnchangedEvidence),
    Scheduled(ScheduleTicket),
    Rejected(Reject),
    Indeterminate(IndeterminateTicket),
}
