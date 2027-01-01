//! Fresh solid-voxel item-drop motion through the sealed transaction owner.

use arrow_game::change::{
    MutationCause, PlannedTxBuilder, Precondition, Reject, RejectCode, StateOp,
};
use arrow_game::types::EntityKey;

use crate::flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook};
use crate::official::OfficialData;

use super::tick::{DropTickInterruption, DropTickReport, local_drop_rejection};
use super::{DropMotionPlan, WorldCollisionRead, plan_drop_motion};

fn observed_postimage(executor: &CommitExecutor<'_>, plan: &DropMotionPlan) -> bool {
    executor.entities().get(plan.entity).is_some_and(|drop| {
        drop.pos == plan.after.pos
            && drop.velocity == plan.after.velocity
            && drop.on_ground == plan.after.on_ground
    })
}

/// The tick thread owns the entire read-plan-commit interval. No event or
/// await intervenes in this plan, and EntityAlive fences the exact generation.
pub(super) fn apply_drop_motion<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    keys: &[EntityKey],
    official: &OfficialData,
    hooks: &mut H,
    report: &mut DropTickReport,
) -> Result<(), DropTickInterruption> {
    for &key in keys {
        if report.is_isolated(key) {
            continue;
        }
        let Some(drop) = executor.entities().get(key) else {
            continue;
        };
        let collision = WorldCollisionRead::from_official(executor.world(), official);
        // All supported ordinary item drops have gravity, and ground
        // contact is rederived after restore against the actual voxel world.
        let plan = match plan_drop_motion(&collision, drop, drop.on_ground, true) {
            Ok(Some(plan)) => plan,
            Ok(None) => continue,
            Err(error) => {
                report.isolate_rejected_drop(
                    key,
                    Reject::new(RejectCode::InvalidInput, error.to_string(), None),
                );
                continue;
            }
        };
        let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
        tx.require(Precondition::EntityAlive {
            entity: plan.entity,
        });
        if let Err(reject) = tx.push(StateOp::SetDropMotion {
            entity: plan.entity,
            position: plan.after.pos,
            velocity: plan.after.velocity,
            on_ground: plan.after.on_ground,
        }) {
            if local_drop_rejection(&reject) {
                report.isolate_rejected_drop(key, reject);
                continue;
            }
            return Err(DropTickInterruption::Plan(reject));
        }
        match FlowRunner::run(executor, Ok(tx.build()), hooks) {
            FlowOutcome::Applied(applied) => {
                if applied.cause() != MutationCause::Tick
                    || applied.footprint().entities().len() != 1
                    || !applied.footprint().contains_entity(key.id)
                    || !observed_postimage(executor, &plan)
                {
                    return Err(DropTickInterruption::InvalidCommittedMotion);
                }
                report.motion_updates += 1;
            }
            FlowOutcome::Unchanged(_) => {
                if !observed_postimage(executor, &plan) {
                    return Err(DropTickInterruption::InvalidCommittedMotion);
                }
            }
            FlowOutcome::Rejected(reject) if local_drop_rejection(&reject) => {
                report.isolate_rejected_drop(key, reject);
            }
            outcome => return Err(DropTickInterruption::Flow(Box::new(outcome))),
        }
    }
    Ok(())
}
