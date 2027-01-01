use super::{CommitExecutor, FlowReadView, PostEventHook, PostEventReport};
use arrow_game::change::{
    CommitOutcome, IndeterminateTicket, MutationCause, PlannedTx, PreEventDecision, PreEventSpec,
    Reject, RejectCode, ResyncHint, ScheduleTicket, UnchangedEvidence,
};
use arrow_game::types::Footprint;

/// The adapter owns the immutable event input and invokes actual subscribers.
/// Only the declared pre-event is called; no feature logic is in this runner.
pub trait PreEventHook {
    fn pre_event(
        &mut self,
        event: &PreEventSpec,
        plan: Option<&PlannedTx>,
        view: FlowReadView<'_>,
    ) -> PreEventDecision;
}

/// Observations derived from one consumed sealed receipt. The receipt is not
/// cloned or recreated after the separated publication work is transferred.
#[derive(Debug)]
pub struct FlowApplied {
    cause: MutationCause,
    footprint: Footprint,
    post_events: PostEventReport,
}

impl FlowApplied {
    pub fn cause(&self) -> MutationCause {
        self.cause
    }

    pub fn footprint(&self) -> &Footprint {
        &self.footprint
    }

    pub fn post_events(&self) -> &PostEventReport {
        &self.post_events
    }
}

#[derive(Debug)]
pub enum FlowOutcome {
    Applied(FlowApplied),
    Unchanged(UnchangedEvidence),
    Scheduled(ScheduleTicket),
    Rejected(Reject),
    Indeterminate(IndeterminateTicket),
}

pub struct FlowRunner;

impl FlowRunner {
    /// All packet- and tick-originating plans enter the same sequence.
    /// A rejected plan is resynced even when there was no Plan to approve.
    pub fn run<H: PreEventHook + PostEventHook>(
        executor: &mut CommitExecutor<'_>,
        plan: Result<PlannedTx, Reject>,
        hooks: &mut H,
    ) -> FlowOutcome {
        let plan = match plan {
            Ok(plan) => plan,
            Err(reject) => return Self::reject(executor, reject),
        };
        let decision = match plan.pre_event() {
            Some(event) => hooks.pre_event(event, Some(&plan), executor.read()),
            None => PreEventDecision::Continue,
        };
        let approved = match plan.approve(decision) {
            Ok(approved) => approved,
            Err(reject) => return Self::reject(executor, reject),
        };
        let validated = match approved.validate(executor) {
            Ok(validated) => validated,
            Err(reject) => return Self::reject(executor, reject),
        };
        // prepare_with returns/relinquishes the actual mismatched grant.
        let prepared = match validated.prepare_with(executor) {
            Ok(prepared) => prepared,
            Err(reject) => return Self::reject(executor, reject),
        };
        match prepared.commit(executor) {
            CommitOutcome::Applied(receipt) => {
                let cause = receipt.cause();
                let footprint = receipt.footprint().clone();
                let post_events = executor.accept_receipt(receipt, hooks);
                FlowOutcome::Applied(FlowApplied {
                    cause,
                    footprint,
                    post_events,
                })
            }
            CommitOutcome::Unchanged(evidence) => FlowOutcome::Unchanged(evidence),
            CommitOutcome::Scheduled(ticket) => FlowOutcome::Scheduled(ticket),
            CommitOutcome::Rejected(reject) => Self::reject(executor, reject),
            // The backend owns the isolation ticket. Never re-enter approval
            // or retry an operation with an uncertain result.
            CommitOutcome::Indeterminate(ticket) => FlowOutcome::Indeterminate(ticket),
        }
    }

    /// A chained interaction pre-event may reject before the feature builds
    /// its final plan. The next planner is called exactly once on acceptance;
    /// that resulting plan has its own (optional) one-shot pre-event.
    pub fn run_chained<H, P>(
        executor: &mut CommitExecutor<'_>,
        first_event: &PreEventSpec,
        first_resync: Option<ResyncHint>,
        plan_next: P,
        hooks: &mut H,
    ) -> FlowOutcome
    where
        H: PreEventHook + PostEventHook,
        P: FnOnce(PreEventDecision, FlowReadView<'_>) -> Result<PlannedTx, Reject>,
    {
        let decision = hooks.pre_event(first_event, None, executor.read());
        if decision == PreEventDecision::Cancel {
            return Self::reject(
                executor,
                Reject::new(
                    RejectCode::Cancelled,
                    "chained pre-event cancelled",
                    first_resync,
                ),
            );
        }
        let result = plan_next(decision, executor.read());
        match Self::run(executor, result, hooks) {
            FlowOutcome::Rejected(mut reject) if reject.resync.is_none() => {
                reject.resync = first_resync;
                Self::reject(executor, reject)
            }
            outcome => outcome,
        }
    }

    fn reject(executor: &mut CommitExecutor<'_>, reject: Reject) -> FlowOutcome {
        if let Some(hint) = reject.resync.as_ref() {
            executor.queue_resync(hint.clone());
        }
        FlowOutcome::Rejected(reject)
    }
}
