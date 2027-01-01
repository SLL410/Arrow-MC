//! Scheduled container owner: plan current indexed BEs and execute each
//! through the existing single-owner transaction/receipt pipeline.

use std::collections::BTreeMap;

use arrow_game::{
    change::{MutationCause, PlannedTx, Reject, RejectCode, StateOp},
    item::ItemStack,
    types::{BlockEntityGen, BlockPos, BlockRead, BlockStateId},
};
use arrow_world::nbt::TypedNbtValue;

use crate::{
    features::container::{plan_furnace_tick_tx, plan_hopper_tick_tx},
    flow::{CommitExecutor, FlowOutcome, FlowRunner, PostCommitDispatcher},
    official::OfficialData,
    state::world::WorldState,
};

use super::{ArrowEngine, EngineFault, EngineState, packets::EventFreeHooks};

/// Sorted, observed installed changes only. No plan/receipt or preimage
/// crosses into the delivery owner; it rereads the actual live postimage.
pub(in crate::engine) struct ContainerTickChange {
    pub(in crate::engine) pos: BlockPos,
    pub(in crate::engine) generation: BlockEntityGen,
    pub(in crate::engine) changed_slots: Vec<usize>,
    pub(in crate::engine) furnace_data_changed: bool,
    pub(in crate::engine) block_state_changed: bool,
}

struct BeforeContainer {
    generation: BlockEntityGen,
    container_rev: u64,
    slots: BTreeMap<usize, Option<ItemStack>>,
    fields: BTreeMap<String, Option<TypedNbtValue>>,
    block_state: Option<BlockStateId>,
}

fn stale_owner(pos: BlockPos) -> Reject {
    Reject::new(
        RejectCode::StalePrecondition,
        format!("scheduled container owner unavailable at {pos:?}"),
        None,
    )
}

fn invariant(message: impl Into<String>) -> EngineFault {
    EngineFault::InvariantFault(message.into())
}

/// Capture only actual candidate write positions, not read-only footprint
/// positions, and clone only touched slots/fields from their current owner.
/// The actual transaction rechecks its own preconditions before installation.
fn capture_writes(
    world: &WorldState,
    plan: &PlannedTx,
) -> Result<BTreeMap<BlockPos, BeforeContainer>, Reject> {
    if plan.cause() != MutationCause::Tick {
        return Err(Reject::new(
            RejectCode::InternalInvariant,
            "non-tick scheduled container plan",
            None,
        ));
    }
    let mut before = BTreeMap::new();
    for op in plan.operations() {
        let pos = match op {
            StateOp::SetContainerSlot { pos, .. }
            | StateOp::SetBlockEntityField { pos, .. }
            | StateOp::UpdateBlockEntityState { pos, .. } => *pos,
            _ => {
                return Err(Reject::new(
                    RejectCode::InternalInvariant,
                    "unexpected scheduled container operation",
                    None,
                ));
            }
        };
        let be = world.block_entity(pos).ok_or_else(|| stale_owner(pos))?;
        let item = before.entry(pos).or_insert_with(|| BeforeContainer {
            generation: be.r#gen,
            container_rev: be.container_rev(),
            slots: BTreeMap::new(),
            fields: BTreeMap::new(),
            block_state: None,
        });
        match op {
            StateOp::SetContainerSlot { slot, .. } => {
                let stack = be
                    .container()
                    .and_then(|slots| slots.get(*slot).ok())
                    .ok_or_else(|| stale_owner(pos))?;
                item.slots.entry(*slot).or_insert_with(|| stack.cloned());
            }
            StateOp::SetBlockEntityField { key, .. } => {
                item.fields
                    .entry(key.clone())
                    .or_insert_with(|| be.nbt.get(key).cloned());
            }
            StateOp::UpdateBlockEntityState { .. } => {
                item.block_state = Some(world.block_state(pos).ok_or_else(|| stale_owner(pos))?);
            }
            _ => {
                return Err(Reject::new(
                    RejectCode::InternalInvariant,
                    "unexpected scheduled write capture",
                    None,
                ));
            }
        }
    }
    Ok(before)
}

fn public_furnace_field(key: &str) -> bool {
    matches!(
        key,
        "cooking_time_spent" | "cooking_total_time" | "lit_time_remaining" | "lit_total_time"
    )
}

/// Called only after FlowRunner consumed a real Applied receipt. An
/// unexpected missing/replaced owner now is an invariant fault, never
/// a fabricated delivery or a successful empty result.
fn observe_applied(
    world: &WorldState,
    before: BTreeMap<BlockPos, BeforeContainer>,
    changes: &mut BTreeMap<BlockPos, ContainerTickChange>,
) -> Result<(), EngineFault> {
    for (pos, preimage) in before {
        let be = world
            .block_entity(pos)
            .filter(|be| be.r#gen == preimage.generation)
            .ok_or_else(|| {
                invariant(format!(
                    "applied scheduled container owner replaced at {pos:?}"
                ))
            })?;
        let mut changed_slots = Vec::new();
        for (slot, previous) in preimage.slots {
            let actual = be
                .container()
                .and_then(|items| items.get(slot).ok())
                .ok_or_else(|| {
                    invariant(format!(
                        "applied scheduled container slot unavailable at {pos:?}:{slot}"
                    ))
                })?;
            if actual != previous.as_ref() {
                changed_slots.push(slot);
            }
        }
        let mut fields_changed = false;
        let mut furnace_data_changed = false;
        for (key, previous) in preimage.fields {
            if be.nbt.get(&key) != previous.as_ref() {
                fields_changed = true;
                furnace_data_changed |=
                    be.kind == "minecraft:furnace" && public_furnace_field(&key);
            }
        }
        let block_state_changed = match preimage.block_state {
            Some(previous) => {
                world.block_state(pos).ok_or_else(|| {
                    invariant(format!(
                        "applied scheduled container state unavailable at {pos:?}"
                    ))
                })? != previous
            }
            None => false,
        };
        if changed_slots.is_empty()
            && !fields_changed
            && !block_state_changed
            && be.container_rev() == preimage.container_rev
        {
            continue;
        }
        let change = changes.entry(pos).or_insert_with(|| ContainerTickChange {
            pos,
            generation: be.r#gen,
            changed_slots: Vec::new(),
            furnace_data_changed: false,
            block_state_changed: false,
        });
        if change.generation != be.r#gen {
            return Err(invariant(format!(
                "scheduled container generation changed within phase at {pos:?}"
            )));
        }
        change.changed_slots.extend(changed_slots);
        change.furnace_data_changed |= furnace_data_changed;
        change.block_state_changed |= block_state_changed;
    }
    Ok(())
}

fn run_scheduled(
    state: &mut EngineState,
    dispatcher: &mut PostCommitDispatcher,
    official: &OfficialData,
) -> Result<Vec<ContainerTickChange>, EngineFault> {
    if !state.world.has_timed_block_entities() {
        return Ok(Vec::new());
    }
    // The structural loaded-machine index, not loaded chunks or all BEs.
    // Snapshot only positions and actual generations in deterministic order
    // because the owner will be borrowed mutably for each commit.
    let scheduled: Vec<_> = state
        .world
        .timed_block_entities()
        .iter()
        .filter_map(|&pos| match state.world.block_entity(pos) {
            Some(be) => Some((pos, be.r#gen)),
            None => {
                tracing::warn!(?pos, "timed BE index has no current owner; skipped");
                None
            }
        })
        .collect();
    let mut changes = BTreeMap::new();
    for (pos, generation) in scheduled {
        if dispatcher.reservation_faults() != 0 {
            return Err(invariant("commit reservation ledger corrupted"));
        }
        if dispatcher.is_chunk_isolated(pos.chunk_pos()) {
            continue;
        }
        let Some(be) = state
            .world
            .block_entity(pos)
            .filter(|be| be.r#gen == generation)
        else {
            tracing::warn!(
                ?pos,
                ?generation,
                "stale scheduled container owner; skipped"
            );
            continue;
        };
        // Plan each owner fresh: a preceding hopper may have changed this
        // furnace or its neighbor. R509 allows one hopper action per tick.
        let plan = match be.kind.as_str() {
            "minecraft:furnace" => plan_furnace_tick_tx(&state.world, official, pos),
            "minecraft:hopper" => plan_hopper_tick_tx(&state.world, official, pos),
            _ => {
                tracing::warn!(?pos, ?generation, kind = %be.kind, "unsupported timed BE index member; skipped");
                continue;
            }
        };
        let plan = match plan {
            Ok(Some(plan)) => plan,
            Ok(None) => continue,
            Err(error) => {
                if matches!(&error, crate::features::container::ContainerFeatureError::Transaction(reject)
                    if reject.code == RejectCode::InternalInvariant)
                {
                    return Err(invariant(error.to_string()));
                }
                tracing::warn!(?pos, ?generation, %error, "scheduled container planner rejected; skipped");
                continue;
            }
        };
        if dispatcher.is_footprint_isolated(plan.footprint()) {
            continue;
        }
        let before = match capture_writes(&state.world, &plan) {
            Ok(before) => before,
            Err(reject) if reject.code == RejectCode::InternalInvariant => {
                return Err(invariant(reject.message));
            }
            Err(reject) => {
                tracing::warn!(
                    ?pos,
                    ?generation,
                    ?reject,
                    "scheduled container preimage unavailable; skipped"
                );
                continue;
            }
        };
        let mut hooks = EventFreeHooks::default();
        let outcome = {
            let mut executor = CommitExecutor::new_with_official(
                &mut state.world,
                &mut state.players,
                &mut state.entities,
                &mut state.shared,
                dispatcher,
                official,
            );
            FlowRunner::run(&mut executor, Ok(plan), &mut hooks)
        };
        if let Some(fault) = hooks.into_fault() {
            return Err(invariant(fault));
        }
        if dispatcher.reservation_faults() != 0 {
            return Err(invariant("commit reservation ledger corrupted"));
        }
        match outcome {
            FlowOutcome::Applied(_) => observe_applied(&state.world, before, &mut changes)?,
            FlowOutcome::Unchanged(_) => {}
            FlowOutcome::Rejected(reject) if reject.code == RejectCode::InternalInvariant => {
                return Err(invariant(reject.message));
            }
            FlowOutcome::Rejected(reject) => {
                tracing::debug!(
                    ?pos,
                    ?generation,
                    ?reject,
                    "scheduled container transaction rejected; no application"
                );
            }
            FlowOutcome::Indeterminate(ticket)
                if dispatcher.isolated_plan(ticket.id()).is_some() =>
            {
                tracing::warn!(
                    ?pos,
                    ?generation,
                    ?ticket,
                    "scheduled container commit isolated; no retry or publication"
                );
            }
            FlowOutcome::Indeterminate(ticket) => {
                return Err(invariant(format!(
                    "scheduled indeterminate ticket {} lacks its isolated plan",
                    ticket.id()
                )));
            }
            FlowOutcome::Scheduled(ticket) => {
                return Err(invariant(format!(
                    "scheduled container transaction has no deferred owner for ticket {}",
                    ticket.id()
                )));
            }
        }
    }
    // A later indeterminate transaction may have quarantined a previously
    // changed endpoint. Do not publish any uncertain final owner image.
    Ok(changes
        .into_values()
        .filter_map(|mut change| {
            if dispatcher.is_chunk_isolated(change.pos.chunk_pos()) {
                return None;
            }
            change.changed_slots.sort_unstable();
            change.changed_slots.dedup();
            Some(change)
        })
        .collect())
}

impl ArrowEngine {
    pub(super) fn tick_containers(&mut self) -> Result<(), EngineFault> {
        // R510: the structural index alone does not authorize live
        // BE-only mutations on a legacy JSON persistence owner.
        if !self.state.world.has_timed_block_entities() || !self.persistence.arw_only() {
            return Ok(());
        }
        let incarnation = self.state.world.world_incarnation().ok_or_else(|| {
            invariant("scheduled containers require a registered world incarnation")
        })?;
        let changes = run_scheduled(&mut self.state, &mut self.post_commit, &self.official)?;
        if !changes.is_empty() {
            self.publish_scheduled_container_changes(incarnation, &changes)?;
        }
        Ok(())
    }
}
