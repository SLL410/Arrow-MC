//! SDK mining dispatch at the actual typed owner boundary (D-006/D-008/R-232/R-233).
//!
//! The action owner must supply actual live world identity, W8 XP metadata
//! and held-stack projection before calling this boundary. This module does
//! not mint a WorldRef, assume event numeric fields or construct a synthetic
//! stack. Only the generic receipt-driven hook invokes the post event.

use arrow_game::{
    change::{
        PlannedTx, PostEventSpec, PreEventDecision, PreEventSpec, Precondition, Reject, StateOp,
    },
    types::{BlockPos, BlockStateId},
};
use arrow_protocol::packets::play::{BlockFace, InteractionHand};
use arrow_sdk::HostEvent;
use thiserror::Error;

use super::events::world_incarnation_matches;
use crate::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostEventDelivery, PostEventHook,
        PreEventHook,
    },
    sdk::{
        ConnDeliveryRead, INTERACT_ACTION_RIGHT_CLICK_BLOCK, PlayerSnapshotSource, SdkDispatch,
        SdkHost, SdkHostError,
    },
    state::shared::GameRuleValue,
};

#[derive(Debug, Error)]
pub enum MiningSdkError {
    #[error("mining SDK event did not match the actual planned pre-event")]
    PreEventMismatch,
    #[error("missing typed mining owner payload")]
    MissingPayload,
    #[error("mining event world incarnation does not match the real live world")]
    WorldIncarnationMismatch,
    #[error("mining SDK post-event was not BlockBreak")]
    PostEventMismatch,
    #[error("authoritative minecraft:block_drops gamerule is missing or not boolean")]
    MissingBlockDropsRule,
    #[error("block-break payload claims drops while the actual gamerule disables them")]
    DropRuleMismatch,
    #[error("mining SDK dispatch failed: {0:?}")]
    Host(SdkHostError),
}

pub struct MiningPreDispatch {
    pub decision: PreEventDecision,
    // Preserve actual callback results/command batches for the action owner.
    pub dispatch: SdkDispatch,
}

pub struct MiningPostDispatch {
    pub delivery: PostEventDelivery,
    pub dispatch: SdkDispatch,
}

/// Only invoke with a typed event constructed from the actual owner facts.
/// W4 emits a single PlayerInteract pre-event for a right-click transform
/// (R-194); that event must not be invoked twice with run_chained.
///
/// W6 seq203 implements actual PlayerInteract pre-admission, R274 action
/// constants and ItemStackSpec projection (R301); the mining event adapter
/// uses that exact owner converter. Never fabricate local cancellation.
pub fn dispatch_planned_pre_event(
    host: &mut SdkHost,
    delivery: &dyn ConnDeliveryRead,
    view: FlowReadView<'_>,
    spec: &PreEventSpec,
    plan: &PlannedTx,
    payload: &HostEvent,
) -> Result<MiningPreDispatch, MiningSdkError> {
    if !plan
        .pre_event()
        .is_some_and(|event| event.name == spec.name)
    {
        return Err(MiningSdkError::PreEventMismatch);
    }
    let matches = matches!(
        (spec.name.as_str(), payload),
        ("BlockBreak", HostEvent::BlockBreakEvent(_))
            | ("PlayerInteract", HostEvent::PlayerInteractEvent(_))
    );
    if !matches || !payload_matches_plan(plan, payload, view) {
        return Err(MiningSdkError::PreEventMismatch);
    }
    let world = match payload {
        HostEvent::BlockBreakEvent(event) => event.world,
        HostEvent::PlayerInteractEvent(event) => event.world,
        _ => return Err(MiningSdkError::PreEventMismatch),
    };
    if !world_incarnation_matches(view, world) {
        return Err(MiningSdkError::WorldIncarnationMismatch);
    }
    // D006, W1 seq158 actual SharedStore owner. A disabled rule suppresses
    // the W4 planner's explicitly overridable drop ops through approval,
    // independently of whether there are any eligible plugin subscribers.
    let suppress_drops = match payload {
        HostEvent::BlockBreakEvent(event) => match view.shared.game_rule("minecraft:block_drops") {
            Some(GameRuleValue::Bool(false)) if event.drop_items => {
                return Err(MiningSdkError::DropRuleMismatch);
            }
            Some(GameRuleValue::Bool(enabled)) => !enabled,
            _ => return Err(MiningSdkError::MissingBlockDropsRule),
        },
        _ => false,
    };
    // A real PlayerSnapshotSource uses current owner reads. Missing flushed
    // system-chat count is explicit None / GetPlayer ARROW_ERR_REFUSED,
    // never a fabricated zero. The host decides whether capture is needed.
    let snapshot = PlayerSnapshotSource::new(view.players, delivery);
    let dispatch = host
        .dispatch_pre_event(payload, &snapshot)
        .map_err(MiningSdkError::Host)?;
    let decision = match dispatch.pre_event_decision() {
        PreEventDecision::Continue if suppress_drops => PreEventDecision::OverrideDrop(false),
        decision => decision,
    };
    Ok(MiningPreDispatch { decision, dispatch })
}

/// Check the actual W4 plan's fenced player/target/state against the typed
/// owner payload. World incarnation and interaction item projection are
/// still the responsibility of the live owner, not fabricated here.
fn payload_matches_plan(plan: &PlannedTx, payload: &HostEvent, view: FlowReadView<'_>) -> bool {
    let (pos, player, break_state) = match payload {
        HostEvent::BlockBreakEvent(event) if event.exp_to_drop == 0 => {
            (event.pos, event.player, Some(BlockStateId(event.state_id)))
        }
        HostEvent::PlayerInteractEvent(event)
            if event.action == INTERACT_ACTION_RIGHT_CLICK_BLOCK
                && event.hand == InteractionHand::MainHand as u8
                && BlockFace::try_from(event.block_face).is_ok() =>
        {
            (event.clicked_block, event.player, None)
        }
        _ => return false,
    };
    let target = BlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    };
    let actor = plan.preconditions().iter().any(|condition| {
        let Precondition::ConnGenIs {
            player: id,
            expected,
        } = condition
        else {
            return false;
        };
        expected.0 == player.generation()
            && view.players.get(*id).is_some_and(|record| {
                record.conn_gen() == *expected && *record.uuid().as_bytes() == player.uuid()
            })
    });
    let preimage = plan.preconditions().iter().any(|condition| {
        matches!(condition, Precondition::BlockStateIs { pos, expected }
            if *pos == target && break_state.is_none_or(|state| state == *expected))
    });
    let write = plan.operations().iter().any(|op| {
        matches!(op, StateOp::SetBlock { pos, state }
            if *pos == target && (break_state.is_none() || *state == BlockStateId::AIR))
            || matches!(op, StateOp::RemoveBlockEntity { pos, new_state }
                if *pos == target && break_state.is_some() && *new_state == BlockStateId::AIR)
    });
    actor && preimage && write
}

/// Invoke only from FlowRunner's actual receipt-owned post hook, with its
/// fresh FlowReadView and the actual committed action's typed break payload.
/// The pre-event snapshot is never reused. Return actual dispatch, preserving
/// faults, commands and exact callback-attempt count for the owner.
pub fn dispatch_committed_break_post_event(
    host: &mut SdkHost,
    delivery: &dyn ConnDeliveryRead,
    view: FlowReadView<'_>,
    spec: &PostEventSpec,
    payload: &HostEvent,
) -> Result<MiningPostDispatch, MiningSdkError> {
    let HostEvent::BlockBreakEvent(event) = payload else {
        return Err(MiningSdkError::PostEventMismatch);
    };
    if spec.name != "BlockBreak" {
        return Err(MiningSdkError::PostEventMismatch);
    }
    if !world_incarnation_matches(view, event.world) {
        return Err(MiningSdkError::WorldIncarnationMismatch);
    }
    let snapshot = PlayerSnapshotSource::new(view.players, delivery);
    let dispatch = host
        .dispatch_post_event(payload, &snapshot)
        .map_err(MiningSdkError::Host)?;
    // W6 explicitly counts attempted callbacks including faults; a dispatched
    // fault must never be retried as though the callback were uninvoked.
    let delivery = if dispatch.invoked_callbacks == 0 {
        PostEventDelivery::NotInvoked
    } else {
        PostEventDelivery::Invoked
    };
    Ok(MiningPostDispatch { delivery, dispatch })
}

/// Exact result of one generic FlowRunner invocation. Callback batches and
/// errors remain distinct from transaction acceptance; the feature cannot
/// silently discard callbacks or manufacture a successful receipt.
pub struct MiningFlowDispatch {
    pub outcome: FlowOutcome,
    pub pre: Option<Result<MiningPreDispatch, MiningSdkError>>,
    pub post: Option<Result<MiningPostDispatch, MiningSdkError>>,
}

struct MiningSdkHooks<'a> {
    host: &'a mut SdkHost,
    delivery: &'a dyn ConnDeliveryRead,
    payload: Option<&'a HostEvent>,
    pre: Option<Result<MiningPreDispatch, MiningSdkError>>,
    post: Option<Result<MiningPostDispatch, MiningSdkError>>,
}

impl PreEventHook for MiningSdkHooks<'_> {
    fn pre_event(
        &mut self,
        event: &PreEventSpec,
        plan: Option<&PlannedTx>,
        view: FlowReadView<'_>,
    ) -> PreEventDecision {
        // Single FlowRunner::run only; never invoke a repeated pre callback.
        if self.pre.is_some() {
            return PreEventDecision::Cancel;
        }
        let result = match (plan, self.payload) {
            (Some(plan), Some(payload)) => {
                dispatch_planned_pre_event(self.host, self.delivery, view, event, plan, payload)
            }
            (None, _) => Err(MiningSdkError::PreEventMismatch),
            (_, None) => Err(MiningSdkError::MissingPayload),
        };
        let decision = result
            .as_ref()
            .map_or(PreEventDecision::Cancel, |dispatch| dispatch.decision);
        self.pre = Some(result);
        decision
    }
}

impl PostEventHook for MiningSdkHooks<'_> {
    fn post_event(&mut self, event: &PostEventSpec, view: FlowReadView<'_>) -> PostEventDelivery {
        // Never retry a post callback whose dispatch was already attempted.
        if self.post.is_some() {
            return PostEventDelivery::Indeterminate;
        }
        let result = match (self.pre.as_ref(), self.payload) {
            (Some(Ok(_)), Some(payload)) => {
                dispatch_committed_break_post_event(self.host, self.delivery, view, event, payload)
            }
            _ => Err(MiningSdkError::MissingPayload),
        };
        // W6 host errors occur before subscriber invocation; attempted
        // callbacks (including faults) are returned on the Ok dispatch path.
        let delivery = result
            .as_ref()
            .map_or(PostEventDelivery::NotInvoked, |dispatch| dispatch.delivery);
        self.post = Some(result);
        delivery
    }
}

/// The actual W2 single generic runner, not a second commit pipeline. A
/// missing/invalid typed owner payload rejects before mutation when a plan
/// declares a pre-event. Event-free progress plans need no payload. The
/// runtime owner must supply the real transaction executor and publish its
/// outcome/dispatch batches; this helper does not register ingress or ticks.
pub fn run_mining_plan(
    executor: &mut CommitExecutor<'_>,
    plan: Result<PlannedTx, Reject>,
    host: &mut SdkHost,
    delivery: &dyn ConnDeliveryRead,
    payload: Option<&HostEvent>,
) -> MiningFlowDispatch {
    let mut hooks = MiningSdkHooks {
        host,
        delivery,
        payload,
        pre: None,
        post: None,
    };
    let outcome = FlowRunner::run(executor, plan, &mut hooks);
    MiningFlowDispatch {
        outcome,
        pre: hooks.pre,
        post: hooks.post,
    }
}
