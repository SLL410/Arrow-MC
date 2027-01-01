//! Scheduled container owner: plan current indexed BEs and execute each
//! through the existing single-owner transaction/receipt pipeline.

use std::collections::BTreeMap;

use arrow_game::{
    change::{MutationCause, PlannedTx, Precondition, Reject, RejectCode, StateOp},
    container::FurnaceKind,
    item::ItemStack,
    types::{BlockEntityGen, BlockPos, BlockRead, BlockStateId, EntityKey},
};
use arrow_world::nbt::TypedNbtValue;

use crate::{
    features::container::{plan_furnace_tick_tx, plan_hopper_tick_tx},
    flow::{CommitExecutor, FlowOutcome, FlowRunner, PostCommitDispatcher},
    official::OfficialData,
    state::{
        entity::{DropEntityRecord, EntityStore},
        world::WorldState,
    },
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

struct BeforeDrop {
    key: EntityKey,
    expected: Option<DropEntityRecord>,
}

#[derive(Default)]
struct BeforeScheduled {
    containers: BTreeMap<BlockPos, BeforeContainer>,
    drop: Option<BeforeDrop>,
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

fn capture_drop_write(
    entities: &EntityStore,
    plan: &PlannedTx,
    op: &StateOp,
) -> Result<Option<BeforeDrop>, Reject> {
    let (key, remainder) = match op {
        StateOp::DespawnEntity { entity } => (*entity, None),
        StateOp::SetDropStack {
            entity,
            item,
            pickup_delay_ticks: None,
            age_ticks: None,
        } => (*entity, Some(item)),
        StateOp::SetDropStack { .. } => {
            return Err(Reject::new(
                RejectCode::InternalInvariant,
                "hopper pickup must preserve drop timers",
                None,
            ));
        }
        _ => return Ok(None),
    };
    let current = entities.get(key).ok_or_else(|| {
        Reject::new(
            RejectCode::StalePrecondition,
            "scheduled pickup entity unavailable",
            None,
        )
    })?;
    if !plan
        .preconditions()
        .iter()
        .any(|p| matches!(p, Precondition::EntityAlive { entity } if *entity == key))
        || !plan.preconditions().iter().any(|p| {
            matches!(p, Precondition::DropStackIs { entity, expected }
            if *entity == key && expected == &current.stack)
        })
    {
        return Err(Reject::new(
            RejectCode::StalePrecondition,
            "scheduled pickup missing current entity/stack fence",
            None,
        ));
    }
    let expected = match remainder {
        None => None,
        Some(item) => {
            if item.count == 0
                || item.count >= current.stack.count
                || item.item != current.stack.item
                || item.components != current.stack.components
            {
                return Err(Reject::new(
                    RejectCode::InternalInvariant,
                    "invalid scheduled pickup remainder",
                    None,
                ));
            }
            let mut expected = (*current).clone();
            expected.stack = item.clone();
            Some(expected)
        }
    };
    Ok(Some(BeforeDrop { key, expected }))
}

/// Capture only actual candidate write positions, not read-only footprint
/// positions, and clone only touched slots/fields from their current owner.
/// The actual transaction rechecks its own preconditions before installation.
fn capture_writes(
    world: &WorldState,
    entities: &EntityStore,
    plan: &PlannedTx,
) -> Result<BeforeScheduled, Reject> {
    if plan.cause() != MutationCause::Tick {
        return Err(Reject::new(
            RejectCode::InternalInvariant,
            "non-tick scheduled container plan",
            None,
        ));
    }
    let mut before = BeforeScheduled::default();
    for op in plan.operations() {
        if let Some(drop) = capture_drop_write(entities, plan, op)? {
            if before.drop.replace(drop).is_some() {
                return Err(Reject::new(
                    RejectCode::InternalInvariant,
                    "more than one scheduled pickup entity",
                    None,
                ));
            }
            continue;
        }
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
        let item = before
            .containers
            .entry(pos)
            .or_insert_with(|| BeforeContainer {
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

/// Applied owner observations share the same fail-closed disposition.
/// The caller supplies the exact checked postimage and its owner-specific
/// diagnostic; None is never interpreted as a successful observation.
fn require_applied_postimage<T>(
    observed: Option<T>,
    mismatch: impl FnOnce() -> String,
) -> Result<T, EngineFault> {
    observed.ok_or_else(|| invariant(mismatch()))
}

/// Called only after FlowRunner consumed a real Applied receipt. An
/// unexpected missing/replaced owner now is an invariant fault, never
/// a fabricated delivery or a successful empty result.
fn observe_applied(
    world: &WorldState,
    entities: &EntityStore,
    before: BeforeScheduled,
    changes: &mut BTreeMap<BlockPos, ContainerTickChange>,
) -> Result<(), EngineFault> {
    if let Some(drop) = before.drop {
        let valid = match &drop.expected {
            Some(expected) => entities.get(drop.key) == Some(expected),
            None => entities.get_record(drop.key).is_none(),
        };
        require_applied_postimage(valid.then_some(()), || {
            format!(
                "applied scheduled pickup postimage mismatch for {:?}",
                drop.key
            )
        })?;
        // The actual executor minted Entity(drop.key) on the same receipt;
        // its normal sink marks aggregate drops dirty and publishes the stack
        // update or despawn. Never emit a second publication here.
    }
    for (pos, preimage) in before.containers {
        let be = require_applied_postimage(
            world
                .block_entity(pos)
                .filter(|be| be.r#gen == preimage.generation),
            || format!("applied scheduled container owner replaced at {pos:?}"),
        )?;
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
                    FurnaceKind::from_block_name(&be.kind).is_some() && public_furnace_field(&key);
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
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
                plan_furnace_tick_tx(&state.world, official, pos)
            }
            "minecraft:hopper" => plan_hopper_tick_tx(&state.world, official, pos, &state.entities),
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
        let before = match capture_writes(&state.world, &state.entities, &plan) {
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
            FlowOutcome::Applied(_) => {
                observe_applied(&state.world, &state.entities, before, &mut changes)?
            }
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

#[cfg(test)]
mod hopper_pickup_tests {
    use super::*;
    use crate::state::{
        player::PlayerStore,
        shared::SharedStore,
        world::{
            BlockEntityData, Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME,
            WorldIncarnationAllocator,
        },
    };
    use arrow_game::{
        change::PlannedTxBuilder,
        item::SlotBox,
        types::{EntityId, ItemId, ItemRead, Vec3d},
    };
    use arrow_world::nbt::TypedNbtCompound;
    use std::{num::NonZeroU64, path::Path, sync::Arc};

    const HOPPERS: [BlockPos; 9] = [
        BlockPos { x: 2, y: 64, z: 2 },
        BlockPos { x: 5, y: 64, z: 2 },
        BlockPos { x: 8, y: 64, z: 2 },
        BlockPos { x: 11, y: 64, z: 2 },
        BlockPos { x: 2, y: 64, z: 5 },
        BlockPos { x: 5, y: 64, z: 5 },
        BlockPos { x: 8, y: 64, z: 5 },
        BlockPos { x: 11, y: 64, z: 5 },
        BlockPos { x: 12, y: 64, z: 5 },
    ];

    fn fixture(official: &OfficialData, item: ItemId, max: u16) -> (EngineState, BlockPos) {
        let air = official.block_state_by_name("minecraft:air").unwrap();
        let local = HOPPERS[0].local_pos().unwrap();
        let section = local.section_index().unwrap();
        let mut dense = Box::new([air; SECTION_VOLUME]);
        let mut records = BTreeMap::new();
        let mut generation = 1;
        let source = HOPPERS[4].offset(0, 1, 0).unwrap();
        {
            let mut place = |pos: BlockPos, name: &str, slots: Option<SlotBox>| {
                let state = official.block_state_by_name(name).unwrap();
                let local = pos.local_pos().unwrap();
                assert_eq!(local.section_index(), Some(section));
                dense[local.section_block_index().unwrap()] = state;
                if let Some(slots) = slots {
                    let kind = official
                        .block_entity_type_for_state(state)
                        .and_then(|id| official.block_entity_type_name(id))
                        .unwrap();
                    let record = BlockEntityData::with_container(
                        kind.to_owned(),
                        BlockEntityGen(generation),
                        TypedNbtCompound::new(),
                        slots,
                    );
                    generation += 1;
                    assert!(records.insert(local, record).is_none());
                }
            };
            for (i, pos) in HOPPERS.into_iter().enumerate() {
                let mut slots = SlotBox::new(5).unwrap();
                if i == 0 {
                    // Earlier empty slot must win over a later compatible stack.
                    assert!(
                        slots
                            .set_slot(1, Some(ItemStack::new(item, max - 1)))
                            .unwrap()
                    );
                } else if i == 1 || i == 2 {
                    for slot in 0..5 {
                        let count = if i == 1 && slot == 0 { max - 2 } else { max };
                        assert!(
                            slots
                                .set_slot(slot, Some(ItemStack::new(item, count)))
                                .unwrap()
                        );
                    }
                }
                let name = if i == 3 {
                    "minecraft:hopper[facing=down,enabled=false]"
                } else {
                    "minecraft:hopper[facing=down,enabled=true]"
                };
                place(pos, name, Some(slots));
            }
            let mut chest = SlotBox::new(27).unwrap();
            assert!(chest.set_slot(0, Some(ItemStack::new(item, 1))).unwrap());
            place(
                source,
                "minecraft:chest[facing=north,type=single]",
                Some(chest),
            );
            place(HOPPERS[6].offset(0, 1, 0).unwrap(), "minecraft:stone", None);
        }
        let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
        let mut world = allocator.create_world(4).unwrap();
        let empty = Arc::new(ChunkSection::filled(air));
        let mut sections = vec![empty; SECTION_COUNT];
        sections[section] = Arc::new(ChunkSection::from_blocks(dense));
        world
            .insert_chunk(
                HOPPERS[0].chunk_pos(),
                Chunk::new(sections.into_boxed_slice(), records).unwrap(),
            )
            .unwrap();
        world.finish_startup_restore();
        (
            EngineState {
                world,
                players: PlayerStore::new(),
                entities: EntityStore::new(EntityId(1)),
                shared: SharedStore::new(),
            },
            source,
        )
    }

    fn spawn(
        state: &mut EngineState,
        dispatcher: &mut PostCommitDispatcher,
        official: &OfficialData,
        item: ItemId,
        count: u16,
        position: Vec3d,
    ) -> EntityKey {
        let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
        plan.push(StateOp::SpawnItemDrop {
            position,
            velocity: Vec3d::new(0.0, 0.0, 0.0),
            item: ItemStack::new(item, count),
            pickup_delay_ticks: 40,
            pickup_owner: None,
        })
        .unwrap();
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
            FlowRunner::run(&mut executor, Ok(plan.build()), &mut hooks)
        };
        assert!(matches!(outcome, FlowOutcome::Applied(_)));
        assert!(hooks.into_fault().is_none());
        state
            .entities
            .iter()
            .find(|drop| drop.pos == position)
            .unwrap()
            .key
    }

    fn foot(pos: BlockPos) -> Vec3d {
        Vec3d::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 1.0,
            f64::from(pos.z) + 0.5,
        )
    }

    fn slots(state: &EngineState, pos: BlockPos) -> &SlotBox {
        state.world.block_entity(pos).unwrap().container().unwrap()
    }

    fn cooldown(state: &EngineState, pos: BlockPos) -> Option<i32> {
        match state
            .world
            .block_entity(pos)
            .unwrap()
            .nbt
            .get("TransferCooldown")
        {
            Some(TypedNbtValue::Int(value)) => Some(*value),
            _ => None,
        }
    }

    fn conserved_total(state: &EngineState, source: BlockPos, item: ItemId) -> u32 {
        HOPPERS
            .into_iter()
            .chain([source])
            .map(|pos| slots(state, pos).count_item(item))
            .sum::<u32>()
            + state
                .entities
                .iter()
                .filter(|drop| drop.stack.item == item)
                .map(|drop| u32::from(drop.stack.count))
                .sum::<u32>()
    }

    #[test]
    fn hopper_pickup_scheduler_conserves_partial_and_competing_drops() {
        let official = OfficialData::load_from_env_or_root(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        )
        .unwrap();
        let item = official.item_by_name("minecraft:stone").unwrap();
        let max = official.max_stack_size(item).unwrap();
        assert!(max >= 5);
        let (mut state, source) = fixture(&official, item, max);
        let mut dispatcher = PostCommitDispatcher::new(128);
        let mut keys = Vec::new();
        for (i, pos) in HOPPERS.into_iter().take(8).enumerate() {
            let mut position = foot(pos);
            if i == 5 {
                position.x = f64::from(pos.x) + 1.126;
            }
            if i == 7 {
                position.x = f64::from(HOPPERS[8].x);
            }
            keys.push(spawn(
                &mut state,
                &mut dispatcher,
                &official,
                item,
                5,
                position,
            ));
        }
        let mut partial = (*state.entities.get(keys[1]).unwrap()).clone();
        partial.stack.count = 3;
        let total = conserved_total(&state, source, item);
        let changes = run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
        assert!(
            changes
                .iter()
                .any(|change| change.pos == HOPPERS[0] && change.changed_slots == [0])
        );
        assert!(state.entities.get(keys[0]).is_none());
        assert_eq!(slots(&state, HOPPERS[0]).slot(0).unwrap().count, 5);
        assert_eq!(slots(&state, HOPPERS[0]).slot(1).unwrap().count, max - 1);
        assert_eq!(state.entities.get(keys[1]), Some(&partial));
        assert_eq!(slots(&state, HOPPERS[1]).slot(0).unwrap().count, max);
        assert_eq!(
            slots(&state, HOPPERS[2]).count_item(item),
            u32::from(max) * 5
        );
        assert!(slots(&state, HOPPERS[3]).iter().next().is_none());
        assert_eq!(slots(&state, HOPPERS[4]).count_item(item), 1);
        assert!(slots(&state, source).iter().next().is_none());
        for i in [2, 3, 4, 5, 6] {
            assert_eq!(state.entities.get(keys[i]).unwrap().stack.count, 5);
        }
        assert!(slots(&state, HOPPERS[5]).iter().next().is_none());
        assert!(slots(&state, HOPPERS[6]).iter().next().is_none());
        // Both hopper AABBs intersect this item. The sorted scheduler's first
        // owner consumes it, the other plans fresh against its absent key.
        assert!(state.entities.get(keys[7]).is_none());
        assert_eq!(slots(&state, HOPPERS[7]).count_item(item), 5);
        assert_eq!(slots(&state, HOPPERS[8]).count_item(item), 0);
        assert_eq!(conserved_total(&state, source, item), total);
        for i in [0, 1, 4, 7] {
            assert_eq!(cooldown(&state, HOPPERS[i]), Some(8));
        }
        let second = spawn(
            &mut state,
            &mut dispatcher,
            &official,
            item,
            1,
            foot(HOPPERS[0]),
        );
        for remaining in (1..8).rev() {
            run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
            assert_eq!(cooldown(&state, HOPPERS[0]), Some(remaining));
            assert!(state.entities.get(second).is_some());
            assert_eq!(state.entities.get(keys[4]).unwrap().stack.count, 5);
        }
        run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
        assert!(state.entities.get(second).is_none());
        assert_eq!(cooldown(&state, HOPPERS[0]), Some(8));
        assert_eq!(conserved_total(&state, source, item), total + 1);
    }
}

#[cfg(all(test, unix))]
#[path = "container_tick_family_tests.rs"]
mod furnace_family_tests;
