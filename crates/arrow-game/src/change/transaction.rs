use super::ops::*;
use super::receipt::*;
use super::reservation::*;
use super::validation::{PreconditionVerifier, verify};
use crate::types::{BlockPos, Footprint};
use std::collections::BTreeSet;

/// A drop spawned on behalf of an event may be suppressed by its explicit
/// override. Ordinary spawn operations remain unaffected.
#[derive(Debug)]
struct PlanData {
    cause: MutationCause,
    operations: Vec<StateOp>,
    overridable_drops: BTreeSet<usize>,
    preconditions: Vec<Precondition>,
    footprint: Footprint,
    pre_event: Option<PreEventSpec>,
    resync: Option<ResyncHint>,
    feature_work: PostCommitWork,
    neighbor_sources: BTreeSet<BlockPos>,
    work: PostCommitWork,
}

impl PlanData {
    fn rebuild(&mut self) -> Result<(), Reject> {
        let mut footprint = Footprint::new();
        let mut work = PostCommitWork {
            packet_hints: self.feature_work.packet_hints.clone(),
            post_events: self.feature_work.post_events.clone(),
            ..PostCommitWork::default()
        };
        let mut neighbor_sources = BTreeSet::new();
        for condition in &self.preconditions {
            condition.record(&mut footprint);
        }
        for op in &self.operations {
            op.record(&mut footprint, &mut work, &mut neighbor_sources)?;
        }
        self.footprint = footprint;
        self.work = work;
        self.neighbor_sources = neighbor_sources;
        Ok(())
    }

    fn reservation_request(&self) -> ReservationRequest {
        ReservationRequest {
            neighbor_slots: self.work.neighbor_updates.len(),
            drop_slots: self
                .operations
                .iter()
                .filter(|op| matches!(op, StateOp::SpawnItemDrop { .. }))
                .count(),
        }
    }
}

#[derive(Debug)]
pub struct PlannedTxBuilder {
    data: PlanData,
}

impl PlannedTxBuilder {
    pub fn new(cause: MutationCause) -> Self {
        Self {
            data: PlanData {
                cause,
                operations: Vec::new(),
                overridable_drops: BTreeSet::new(),
                preconditions: Vec::new(),
                footprint: Footprint::new(),
                pre_event: None,
                resync: None,
                feature_work: PostCommitWork::default(),
                work: PostCommitWork::default(),
                neighbor_sources: BTreeSet::new(),
            },
        }
    }

    pub fn require(&mut self, condition: Precondition) -> &mut Self {
        condition.record(&mut self.data.footprint);
        self.data.preconditions.push(condition);
        self
    }

    pub fn push(&mut self, op: StateOp) -> Result<&mut Self, Reject> {
        self.push_inner(op, false)
    }

    pub fn push_drop(&mut self, op: StateOp) -> Result<&mut Self, Reject> {
        if !matches!(op, StateOp::SpawnItemDrop { .. }) {
            return Err(Reject::new(
                RejectCode::InvalidInput,
                "only spawn drops support drop override",
                self.data.resync.clone(),
            ));
        }
        self.push_inner(op, true)
    }

    fn push_inner(&mut self, op: StateOp, conditional: bool) -> Result<&mut Self, Reject> {
        op.record(
            &mut self.data.footprint,
            &mut self.data.work,
            &mut self.data.neighbor_sources,
        )
        .map_err(|mut reject| {
            if reject.resync.is_none() {
                reject.resync = self.data.resync.clone();
            }
            reject
        })?;
        if conditional {
            self.data
                .overridable_drops
                .insert(self.data.operations.len());
        }
        self.data.operations.push(op);
        Ok(self)
    }

    pub fn pre_event(&mut self, event: PreEventSpec) -> &mut Self {
        self.data.pre_event = Some(event);
        self
    }

    pub fn resync(&mut self, hint: ResyncHint) -> &mut Self {
        self.data.resync = Some(hint);
        self
    }

    pub fn post_event(&mut self, event: PostEventSpec) -> &mut Self {
        self.data.feature_work.post_events.push(event.clone());
        self.data.work.post_events.push(event);
        self
    }

    pub fn packet_hint(&mut self, hint: PublishHint) -> &mut Self {
        self.data.feature_work.packet_hints.push(hint.clone());
        self.data.work.packet_hints.push(hint);
        self
    }

    pub fn build(self) -> PlannedTx {
        PlannedTx { data: self.data }
    }
}

#[derive(Debug)]
pub struct PlannedTx {
    data: PlanData,
}

impl PlannedTx {
    pub fn cause(&self) -> MutationCause {
        self.data.cause
    }
    pub fn operations(&self) -> &[StateOp] {
        &self.data.operations
    }
    pub fn preconditions(&self) -> &[Precondition] {
        &self.data.preconditions
    }
    pub fn footprint(&self) -> &Footprint {
        &self.data.footprint
    }
    pub fn pre_event(&self) -> Option<&PreEventSpec> {
        self.data.pre_event.as_ref()
    }

    /// Replace one required operation before approval, retaining the other
    /// operations' event-override identity and exact declared feature work.
    /// The consumed plan is rebuilt through the same low-level validation;
    /// no approval, reservation or receipt is inherited.
    pub fn replace_required_operation(
        mut self,
        index: usize,
        replacements: Vec<StateOp>,
        preconditions: Vec<Precondition>,
    ) -> Result<Self, Reject> {
        let len = self.data.operations.len();
        let replacement_len = replacements.len();
        if index >= len
            || self.data.overridable_drops.contains(&index)
            || (len - 1).checked_add(replacement_len).is_none()
        {
            return Err(Reject::new(
                RejectCode::InvalidInput,
                "cannot replace missing or event-overridable operation",
                self.data.resync.clone(),
            ));
        }
        self.data.overridable_drops = self
            .data
            .overridable_drops
            .iter()
            .map(|&old| {
                if old < index {
                    old
                } else {
                    old - 1 + replacement_len
                }
            })
            .collect();
        drop(self.data.operations.splice(index..=index, replacements));
        self.data.preconditions.extend(preconditions);
        self.data.rebuild().map_err(|mut reject| {
            if reject.resync.is_none() {
                reject.resync = self.data.resync.clone();
            }
            reject
        })?;
        Ok(self)
    }

    /// The caller invokes the declared pre-event once, then consumes this plan.
    /// It cannot invoke it again through a later transaction stage.
    pub fn approve(mut self, decision: PreEventDecision) -> Result<ApprovedTx, Reject> {
        match decision {
            PreEventDecision::Continue => {}
            PreEventDecision::Cancel => {
                return Err(Reject::new(
                    RejectCode::Cancelled,
                    "pre-event cancelled",
                    self.data.resync,
                ));
            }
            PreEventDecision::OverrideDrop(keep) => {
                if self.data.pre_event.is_none() {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "drop override requires a pre-event",
                        self.data.resync,
                    ));
                }
                if !keep {
                    let mut index = 0;
                    let overridable = &self.data.overridable_drops;
                    self.data.operations.retain(|_| {
                        let keep = !overridable.contains(&index);
                        index += 1;
                        keep
                    });
                    self.data.overridable_drops.clear();
                    self.data.rebuild()?;
                }
            }
        }
        Ok(ApprovedTx { data: self.data })
    }
}

#[derive(Debug)]
pub struct ApprovedTx {
    data: PlanData,
}

impl ApprovedTx {
    pub fn validate(self, verifier: &dyn PreconditionVerifier) -> Result<ValidatedTx, Reject> {
        verify(
            &self.data.preconditions,
            verifier,
            self.data.resync.as_ref(),
        )?;
        Ok(ValidatedTx { data: self.data })
    }
}

#[derive(Debug)]
pub struct ValidatedTx {
    data: PlanData,
}

impl ValidatedTx {
    pub fn reservation_request(&self) -> ReservationRequest {
        self.data.reservation_request()
    }

    pub fn footprint(&self) -> &Footprint {
        &self.data.footprint
    }

    pub fn operations(&self) -> &[StateOp] {
        &self.data.operations
    }

    /// On mismatch return the actual still-owned grant; callers release it via
    /// the allocating backend. Prefer prepare_with for automatic release.
    pub fn prepare(self, reservations: Reservations) -> Result<PreparedTx, PrepareError> {
        if reservations.request() != self.reservation_request() {
            return Err(PrepareError {
                reject: self.reservation_reject(),
                reservations,
            });
        }
        Ok(PreparedTx {
            data: self.data,
            reservations,
        })
    }

    pub fn prepare_with<B: TransactionBackend>(
        self,
        backend: &mut B,
    ) -> Result<PreparedTx, Reject> {
        let request = self.reservation_request();
        let reservations = backend.reserve(request).map_err(|mut reject| {
            if reject.resync.is_none() {
                reject.resync = self.data.resync.clone();
            }
            reject
        })?;
        match self.prepare(reservations) {
            Ok(prepared) => Ok(prepared),
            Err(error) => {
                backend.release(error.reservations);
                Err(error.reject)
            }
        }
    }

    fn reservation_reject(&self) -> Reject {
        Reject::new(
            RejectCode::ReservationFailed,
            "reservation grant does not match plan",
            self.data.resync.clone(),
        )
    }
}

/// Strictly move-only. No public construction or alternate execution method.
#[derive(Debug)]
pub struct PreparedTx {
    data: PlanData,
    reservations: Reservations,
}

impl PreparedTx {
    pub fn operations(&self) -> &[StateOp] {
        &self.data.operations
    }
    pub fn preconditions(&self) -> &[Precondition] {
        &self.data.preconditions
    }
    pub fn footprint(&self) -> &Footprint {
        &self.data.footprint
    }
    pub fn cause(&self) -> MutationCause {
        self.data.cause
    }
    pub fn reservations(&self) -> &Reservations {
        &self.reservations
    }

    /// True only for an actual event-optional drop retained after approval.
    pub fn is_overridable_drop(&self, index: usize) -> bool {
        self.data.overridable_drops.contains(&index)
    }

    /// The only source of the commit authorization and sealed receipts.
    /// Recheck the live preimages after reservation; stale approval is never
    /// re-fired or applied. No retry is attempted on an uncertain outcome.
    pub fn commit<B: TransactionBackend>(self, backend: &mut B) -> CommitOutcome {
        if let Err(reject) = verify(&self.data.preconditions, backend, self.data.resync.as_ref()) {
            backend.release(self.reservations);
            return CommitOutcome::Rejected(reject);
        }
        if self
            .data
            .operations
            .iter()
            .any(|op| !op.fits_footprint(&self.data.footprint))
        {
            backend.release(self.reservations);
            return CommitOutcome::Rejected(Reject::new(
                RejectCode::RuleViolation,
                "operation outside declared footprint",
                self.data.resync,
            ));
        }
        let mint = CommitMint::new();
        let result = backend.apply(&self, &mint);
        backend.release(self.reservations);
        match result {
            BackendOutcome::Applied(actual) => {
                let mut footprint = self.data.footprint;
                footprint.merge(&actual.footprint);
                let mut work = self.data.work;
                work.dirty_chunks.extend(actual.dirty_chunks);
                work.dirty_players.extend(actual.dirty_players);
                work.packet_hints.extend(actual.packet_hints);
                let mut seen = BTreeSet::new();
                work.packet_hints.retain(|hint| seen.insert(hint.clone()));
                CommitOutcome::Applied(CommitReceipt::mint(self.data.cause, footprint, work, &mint))
            }
            BackendOutcome::Unchanged => {
                CommitOutcome::Unchanged(UnchangedEvidence::mint(self.data.footprint, &mint))
            }
            BackendOutcome::Scheduled(id) => {
                CommitOutcome::Scheduled(ScheduleTicket::mint(id, &mint))
            }
            BackendOutcome::Rejected(mut reject) => {
                if reject.resync.is_none() {
                    reject.resync = self.data.resync;
                }
                CommitOutcome::Rejected(reject)
            }
            BackendOutcome::Indeterminate(id) => {
                CommitOutcome::Indeterminate(IndeterminateTicket::mint(id, &mint))
            }
        }
    }
}
