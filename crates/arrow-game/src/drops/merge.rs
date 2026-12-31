use super::DropEntitySnapshot;

/// Transient preimages and resulting snapshots. A plan is not a commit: the
/// state owner must validate both original entities before applying either change.
#[derive(Clone, Debug, PartialEq)]
pub struct DropMergePlan {
    pub survivor_before: DropEntitySnapshot,
    pub donor_before: DropEntitySnapshot,
    pub survivor_after: DropEntitySnapshot,
    pub donor_after: Option<DropEntitySnapshot>,
}

/// N2 deterministic merge policy: order-independent lowest-ID survivor, within
/// the requested half-block radius, with the actual effective item limit.
/// A nonempty donor remainder retains its identity. No state is changed here.
pub fn plan_drop_merge(
    first: &DropEntitySnapshot,
    second: &DropEntitySnapshot,
    max_stack: u16,
) -> Option<DropMergePlan> {
    if first.entity.id == second.entity.id
        || !first.position.is_finite()
        || !second.position.is_finite()
        || first.position.distance_sq(second.position) > 0.25
        || !first.stack.can_stack_with(&second.stack)
        || !eligible(first, max_stack)
        || !eligible(second, max_stack)
    {
        return None;
    }
    let (survivor, donor) = if first.entity.id < second.entity.id {
        (first, second)
    } else {
        (second, first)
    };
    let transferred = (max_stack - survivor.stack.count).min(donor.stack.count);
    if transferred == 0 {
        return None;
    }
    let mut survivor_after = survivor.clone();
    survivor_after.stack.count += transferred;
    survivor_after.pickup_delay = survivor.pickup_delay.max(donor.pickup_delay);
    survivor_after.age = survivor.age.min(donor.age);
    let remaining = donor.stack.count - transferred;
    let donor_after = if remaining == 0 {
        None
    } else {
        let mut snapshot = donor.clone();
        snapshot.stack.count = remaining;
        Some(snapshot)
    };
    Some(DropMergePlan {
        survivor_before: survivor.clone(),
        donor_before: donor.clone(),
        survivor_after,
        donor_after,
    })
}

// Ordinary N2 item entities only: expiration and the vanilla infinite-delay
// sentinel must not become eligible through a merge.
fn eligible(drop: &DropEntitySnapshot, max_stack: u16) -> bool {
    drop.stack.count > 0
        && drop.stack.count <= max_stack
        && drop.pickup_delay < 32767
        && drop.age < 6000
}
