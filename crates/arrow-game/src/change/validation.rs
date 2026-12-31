use super::{Precondition, Reject, RejectCode, ResyncHint};

/// Only the actual state owner (or a pure read view of it) can verify a
/// precondition. Missing targets, unloaded blocks and stale generations are false.
pub trait PreconditionVerifier {
    fn matches(&self, precondition: &Precondition) -> bool;
}

pub(super) fn verify(
    preconditions: &[Precondition],
    verifier: &dyn PreconditionVerifier,
    resync: Option<&ResyncHint>,
) -> Result<(), Reject> {
    for condition in preconditions {
        if !verifier.matches(condition) {
            return Err(Reject::new(
                RejectCode::StalePrecondition,
                format!("precondition no longer holds: {condition:?}"),
                resync.cloned(),
            ));
        }
    }
    Ok(())
}
