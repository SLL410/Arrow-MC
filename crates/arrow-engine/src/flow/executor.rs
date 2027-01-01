use super::post_commit::OwnerDirtyScope;
use super::{
    FlowReadView, PostCommitDispatcher, PostEventHook, PostEventReport, PreparedWorldSpatialCommit,
    WorldSpatialStage,
};
use crate::official::OfficialData;
use crate::state::entity::EntityStore;
use crate::state::player::PlayerStore;
use crate::state::shared::SharedStore;
use crate::state::world::{BlockEntityData, ChunkTickStager, StagedWorldChange, WorldState};
use arrow_game::change::{
    ActualCommitWork, BackendOutcome, CommitMint, CommitReceipt, Precondition,
    PreconditionVerifier, PreparedTx, PublishHint, Reject, RejectCode, ReservationRequest,
    Reservations, ResyncHint, StateOp, TransactionBackend,
};
use arrow_game::item::{InventoryRead, SlotBox};
use arrow_game::types::{
    BlockEntityGen, BlockPos, BlockRead, BlockStateId, ChunkPos, EntityKey, ItemRead, Vec3d,
};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrantState {
    Reserved,
    Applied,
    Indeterminate,
}

#[derive(Debug)]
struct Grant {
    ticket: u64,
    request: ReservationRequest,
    state: GrantState,
    dirty_scope: OwnerDirtyScope,
}

/// The engine's native transaction gateway. It borrows the sole live owners
/// for a synchronous pipeline, not an Engine or duplicate state authority.
pub struct CommitExecutor<'a> {
    world: &'a mut WorldState,
    players: &'a mut PlayerStore,
    entities: &'a mut EntityStore,
    shared: &'a mut SharedStore,
    dispatcher: &'a mut PostCommitDispatcher,
    official: Option<&'a OfficialData>,
    active: Option<Grant>,
    applied_neighbors: Option<(u64, usize, OwnerDirtyScope)>,
}

impl<'a> CommitExecutor<'a> {
    /// Non-block executor for callers which cannot issue any SetBlock op.
    /// Block writes fail closed without an explicit official lookup.
    pub fn new(
        world: &'a mut WorldState,
        players: &'a mut PlayerStore,
        entities: &'a mut EntityStore,
        shared: &'a mut SharedStore,
        dispatcher: &'a mut PostCommitDispatcher,
    ) -> Self {
        Self {
            world,
            players,
            entities,
            shared,
            dispatcher,
            official: None,
            active: None,
            applied_neighbors: None,
        }
    }

    /// Production gateway: borrow the existing immutable startup owner.
    pub fn new_with_official(
        world: &'a mut WorldState,
        players: &'a mut PlayerStore,
        entities: &'a mut EntityStore,
        shared: &'a mut SharedStore,
        dispatcher: &'a mut PostCommitDispatcher,
        official: &'a OfficialData,
    ) -> Self {
        let mut executor = Self::new(world, players, entities, shared, dispatcher);
        executor.official = Some(official);
        executor
    }

    pub fn world(&self) -> &WorldState {
        self.world
    }
    pub fn players(&self) -> &PlayerStore {
        self.players
    }
    pub fn entities(&self) -> &EntityStore {
        self.entities
    }
    pub fn shared(&self) -> &SharedStore {
        self.shared
    }
    pub fn read(&self) -> FlowReadView<'_> {
        FlowReadView {
            world: self.world,
            players: self.players,
            entities: self.entities,
            shared: self.shared,
        }
    }

    pub(super) fn queue_resync(&mut self, hint: ResyncHint) {
        self.dispatcher.queue_resync(hint, self.players);
    }

    pub(super) fn accept_receipt<H: PostEventHook>(
        &mut self,
        receipt: CommitReceipt,
        hooks: &mut H,
    ) -> PostEventReport {
        // Only the just-committed real grant can supply these pre-reserved
        // slots. A mismatch is explicitly recorded by the dispatcher.
        let applied = self.applied_neighbors.take();
        let (reserved, scope) = match applied.as_ref() {
            Some((_, count, dirty)) => (*count, Some(dirty)),
            None => {
                self.dispatcher.record_reservation_fault();
                (0, None)
            }
        };
        let view = FlowReadView {
            world: self.world,
            players: self.players,
            entities: self.entities,
            shared: self.shared,
        };
        self.dispatcher
            .accept_receipt(receipt, reserved, hooks, view, scope)
    }

    fn apply_single_move(
        &mut self,
        tx: &PreparedTx,
        mint: &CommitMint,
        player: arrow_game::types::PlayerId,
        move_edit: crate::state::player::PreparedPlayerMove,
    ) -> BackendOutcome {
        let relocate = if move_edit.from() != move_edit.to() {
            let from = crate::state::world::SpatialEntry {
                id: crate::state::world::SpatialId::Player(player),
                position: move_edit.from(),
            };
            match self
                .world
                .prepare_single_spatial_relocate(from, move_edit.to())
            {
                Ok(relocate) => Some(relocate),
                Err(error) => return BackendOutcome::Rejected(backend_reject(error)),
            }
        } else {
            None
        };
        let installed = catch_unwind(AssertUnwindSafe(|| {
            self.world.commit_single_spatial_relocate(relocate, mint);
            self.players.commit_single_move(move_edit, mint);
        }));
        let Some(grant) = self.active.as_mut() else {
            return BackendOutcome::Rejected(backend_reject("no active reservation"));
        };
        if installed.is_err() {
            let actual = ActualCommitWork::default();
            grant.state = GrantState::Indeterminate;
            self.dispatcher
                .isolate_transaction(grant.ticket, tx, &actual.footprint);
            return BackendOutcome::Indeterminate(grant.ticket);
        }
        grant.dirty_scope.players.insert(player);
        grant.state = GrantState::Applied;
        BackendOutcome::Applied(ActualCommitWork::default())
    }
}

impl Drop for CommitExecutor<'_> {
    fn drop(&mut self) {
        if let Some(grant) = self.active.take() {
            match grant.state {
                GrantState::Reserved => self
                    .dispatcher
                    .release_neighbors(grant.request.neighbor_slots),
                GrantState::Applied => {
                    self.dispatcher.isolate(grant.ticket);
                    self.dispatcher.record_reservation_fault();
                }
                GrantState::Indeterminate => self
                    .dispatcher
                    .release_neighbors(grant.request.neighbor_slots),
            }
        }
        if let Some((ticket, _, _)) = self.applied_neighbors.as_ref() {
            // A real receipt is still outstanding; keep its capacity isolated.
            self.dispatcher.isolate(*ticket);
            self.dispatcher.record_reservation_fault();
        }
    }
}

impl PreconditionVerifier for CommitExecutor<'_> {
    fn matches(&self, precondition: &Precondition) -> bool {
        match precondition {
            Precondition::BlockStateIs { pos, expected } => {
                self.world.block_state(*pos) == Some(*expected)
            }
            Precondition::BlockEntityGenIs { pos, expected } => self
                .world
                .chunk(pos.chunk_pos())
                .and_then(|chunk| chunk.block_entities().get(&pos.local_pos()?))
                .is_some_and(|data| data.r#gen == *expected),
            Precondition::BlockEntityFieldIs { pos, key, expected } => self
                .world
                .block_entity(*pos)
                .is_some_and(|be| be.nbt.get(key) == expected.as_ref()),
            Precondition::ContainerRevIs { pos, expected } => self
                .world
                .block_entity(*pos)
                .is_some_and(|be| be.container().is_some() && be.container_rev() == *expected),
            Precondition::ContainerSlotIs {
                pos,
                slot,
                expected,
            } => {
                self.world
                    .block_entity(*pos)
                    .and_then(|be| be.container())
                    .and_then(|container| container.get(*slot).ok())
                    == Some(expected.as_ref())
            }
            Precondition::InventoryRevIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|record| record.inventory().revision() == *expected),
            Precondition::PlayerCursorIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|record| record.cursor_item() == expected.as_ref()),
            Precondition::ToolEpochIs {
                player,
                slot,
                expected,
            } => self.players.get(*player).is_some_and(|record| {
                record.inventory().held_slot() == *slot
                    && record.inventory().tool_swap_epoch() == *expected
            }),
            Precondition::ConnGenIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|record| record.conn_gen() == *expected),
            Precondition::EntityAlive { entity } => self.entities.is_alive(*entity),
            Precondition::DropStackIs { entity, expected } => self
                .entities
                .get(*entity)
                .is_some_and(|record| record.stack == *expected),
            Precondition::MiningSessionIs {
                player,
                expected_epoch,
            } => self
                .players
                .get(*player)
                .is_some_and(|record| record.mining_session().epoch == *expected_epoch),
            Precondition::PlayerAbilitiesAre {
                player,
                mode,
                allow_flight,
            } => self.players.get(*player).is_some_and(|record| {
                record.mode() == *mode && record.allow_flight() == *allow_flight
            }),
        }
    }
}

fn require_owner_fence(present: bool) -> Result<(), Reject> {
    if present {
        Ok(())
    } else {
        Err(Reject::new(
            RejectCode::StalePrecondition,
            "required owner precondition missing",
            None,
        ))
    }
}

/// N3 is limited to containers whose owner capacities are explicitly bound.
/// The state-to-BE type registry check below is independent of the block name
/// lookup (for example, trapped chest may share the chest BE type).
fn n3_container_capacity(official: &OfficialData, state: BlockStateId) -> Option<usize> {
    match official
        .block_id(state)
        .and_then(|id| official.block_name(id))?
    {
        "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:barrel" => Some(27),
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => Some(3),
        "minecraft:hopper" => Some(5),
        _ => None,
    }
}

fn backend_reject(error: impl std::fmt::Debug) -> Reject {
    Reject::new(RejectCode::BackendRejected, format!("{error:?}"), None)
}

fn owner_chunk(pos: Vec3d) -> Result<ChunkPos, Reject> {
    let (x, z) = (pos.x.floor(), pos.z.floor());
    if !pos.is_finite()
        || x < f64::from(i32::MIN)
        || x > f64::from(i32::MAX)
        || z < f64::from(i32::MIN)
        || z > f64::from(i32::MAX)
    {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "drop owner chunk out of range",
            None,
        ));
    }
    Ok(BlockPos {
        x: x as i32,
        y: 0,
        z: z as i32,
    }
    .chunk_pos())
}

// Spatial owner evidence is not a chunk-overlay write. Structural drops
// still publish their actual entity hint; timer-only ticks publish none.
fn record_drop_change(actual: &mut ActualCommitWork, entity: EntityKey, chunk: ChunkPos) {
    actual.footprint.record_entity(entity.id);
    actual.footprint.record_chunk(chunk);
    actual.packet_hints.push(PublishHint::Entity(entity));
}

fn isolated_reject() -> Reject {
    Reject::new(
        RejectCode::IsolatedFootprint,
        "transaction footprint overlaps an isolated commit",
        None,
    )
}

/// Validated live block/BE preimages and lifecycle conflicts, captured before
/// any owner enters staging.
struct BlockLifecycle {
    block_preimages: BTreeMap<BlockPos, Option<BlockStateId>>,
    placements: BTreeSet<BlockPos>,
    updates: BTreeSet<BlockPos>,
    removals: BTreeSet<BlockPos>,
}

impl BlockLifecycle {
    fn validate(world: &WorldState, tx: &PreparedTx) -> Result<Self, Reject> {
        let mut block_preimages = BTreeMap::new();
        let mut placements = BTreeSet::new();
        let mut updates = BTreeSet::new();
        let mut removals = BTreeSet::new();
        for op in tx.operations() {
            match op {
                StateOp::SetBlock { pos, .. } => {
                    block_preimages
                        .entry(*pos)
                        .or_insert_with(|| world.block_state(*pos));
                }
                StateOp::PlaceBlockEntity { pos, .. } => {
                    if !placements.insert(*pos) {
                        return Err(backend_reject("duplicate block entity placement"));
                    }
                    block_preimages
                        .entry(*pos)
                        .or_insert_with(|| world.block_state(*pos));
                }
                StateOp::UpdateBlockEntityState { pos, .. } => {
                    updates.insert(*pos);
                    block_preimages
                        .entry(*pos)
                        .or_insert_with(|| world.block_state(*pos));
                }
                StateOp::RemoveBlockEntity { pos, .. } => {
                    if !removals.insert(*pos) {
                        return Err(backend_reject("duplicate block entity removal"));
                    }
                    block_preimages
                        .entry(*pos)
                        .or_insert_with(|| world.block_state(*pos));
                    // Until an atomic break-disposition contract links the
                    // actual initial items to their destination, a staged
                    // clear alone is not proof that the contents survived.
                    if world
                        .block_entity(*pos)
                        .and_then(BlockEntityData::container)
                        .is_some_and(|slots| slots.iter().next().is_some())
                    {
                        return Err(backend_reject(
                            "nonempty container requires explicit atomic break disposition",
                        ));
                    }
                }
                _ => {}
            }
        }
        if !placements.is_disjoint(&removals)
            || !placements.is_disjoint(&updates)
            || !removals.is_disjoint(&updates)
        {
            return Err(backend_reject(
                "conflicting block entity lifecycle operations",
            ));
        }
        Ok(Self {
            block_preimages,
            placements,
            updates,
            removals,
        })
    }
}

struct BlockFences<'a>(&'a [Precondition]);

impl BlockFences<'_> {
    fn generation(&self, pos: BlockPos) -> bool {
        self.0
            .iter()
            .any(|p| matches!(p,Precondition::BlockEntityGenIs{pos:checked,..} if *checked==pos))
    }
    fn container(&self, pos: BlockPos) -> bool {
        self.0
            .iter()
            .any(|p| matches!(p,Precondition::ContainerRevIs{pos:checked,..} if *checked==pos))
    }
    fn state(&self, pos: BlockPos) -> bool {
        self.0
            .iter()
            .any(|p| matches!(p,Precondition::BlockStateIs{pos:checked,..} if *checked==pos))
    }
}

fn stage_block_operation(
    world: &mut ChunkTickStager<'_>,
    op: &StateOp,
    official: Option<&OfficialData>,
    world_revision: u64,
    lifecycle: &BlockLifecycle,
    preconditions: &[Precondition],
) -> Result<(), Reject> {
    let BlockLifecycle {
        placements,
        updates,
        removals,
        ..
    } = lifecycle;
    let fences = BlockFences(preconditions);
    match op {
        StateOp::SetBlock { pos, state } => {
            let official = official.ok_or_else(|| {
                Reject::new(
                    RejectCode::InvalidInput,
                    "official block entity lookup required for block writes",
                    None,
                )
            })?;
            if official.block_requires_block_entity(*state) {
                return Err(Reject::new(
                    RejectCode::InvalidInput,
                    "unsupported block entity block state in N2",
                    None,
                ));
            }
            if placements.contains(pos)
                || removals.contains(pos)
                || updates.contains(pos)
                || world.block_entity(*pos).is_some()
            {
                return Err(Reject::new(
                    RejectCode::InvalidInput,
                    "block entity requires explicit lifecycle disposition",
                    None,
                ));
            }
            WorldSpatialStage::set_block(world, *pos, *state).map_err(backend_reject)?;
        }
        StateOp::SetContainerSlot { pos, slot, item } => {
            require_owner_fence(fences.generation(*pos) && fences.container(*pos))?;
            if placements.contains(pos)
                || (removals.contains(pos) && world.block_entity(*pos).is_none())
            {
                return Err(backend_reject(
                    "container write conflicts with placement or prior removal",
                ));
            }
            if let Some(stack) = item {
                let official =
                    official.ok_or_else(|| backend_reject("official item lookup required"))?;
                let limit = crate::features::inventory::effective_max_stack(stack, official)
                    .map_err(backend_reject)?;
                if stack.count == 0 || stack.count > limit {
                    return Err(backend_reject("container stack exceeds effective maximum"));
                }
            }
            world
                .set_container_slot(*pos, *slot, item.clone())
                .map_err(backend_reject)?;
            // Actual BE record changes enter the dirty scope after
            // commit; durable BE snapshots belong to persistence.
        }
        StateOp::SetBlockEntityField { pos, key, value } => {
            require_owner_fence(fences.generation(*pos))?;
            if placements.contains(pos)
                || (removals.contains(pos) && world.block_entity(*pos).is_none())
            {
                return Err(backend_reject(
                    "block entity field conflicts with placement or prior removal",
                ));
            }
            world
                .set_block_entity_field(*pos, key.clone(), value.clone())
                .map_err(backend_reject)?;
        }
        StateOp::PlaceBlockEntity { .. }
        | StateOp::UpdateBlockEntityState { .. }
        | StateOp::RemoveBlockEntity { .. } => {
            return stage_entity_lifecycle(world, op, official, world_revision, preconditions);
        }
        _ => {
            return Err(backend_reject(
                "non-block operation passed to block staging",
            ));
        }
    }
    Ok(())
}

fn stage_entity_lifecycle(
    world: &mut ChunkTickStager<'_>,
    op: &StateOp,
    official: Option<&OfficialData>,
    world_revision: u64,
    preconditions: &[Precondition],
) -> Result<(), Reject> {
    let fences = BlockFences(preconditions);
    match op {
        StateOp::PlaceBlockEntity {
            pos,
            state,
            kind,
            container_capacity,
            nbt,
        } => {
            require_owner_fence(fences.state(*pos))?;
            let official =
                official.ok_or_else(|| backend_reject("official block entity lookup required"))?;
            let actual_kind = official
                .block_entity_type_for_state(*state)
                .and_then(|id| official.block_entity_type_name(id));
            let capacity = n3_container_capacity(official, *state)
                .ok_or_else(|| backend_reject("unsupported container state"))?;
            if actual_kind != Some(kind.as_str()) || *container_capacity != Some(capacity) {
                return Err(backend_reject(
                    "unsupported block entity kind or container capacity",
                ));
            }
            let prior_gen = if let Some(previous) = world.block_entity(*pos) {
                require_owner_fence(fences.generation(*pos))?;
                if previous
                    .container()
                    .is_some_and(|slots| slots.iter().next().is_some())
                {
                    return Err(backend_reject("cannot replace a nonempty container"));
                }
                previous
                    .r#gen
                    .0
                    .checked_add(1)
                    .ok_or_else(|| backend_reject("block entity generation exhausted"))?
            } else {
                1
            };
            // Session-local revision floor; restart and imported
            // generation fences need the eventual durable BE owner.
            let next = world_revision
                .checked_add(1)
                .ok_or_else(|| backend_reject("world revision exhausted"))?;
            let generation = BlockEntityGen(next.max(prior_gen));
            let data = BlockEntityData::with_container(
                kind.clone(),
                generation,
                nbt.clone(),
                SlotBox::new(capacity).map_err(backend_reject)?,
            );
            WorldSpatialStage::set_block(world, *pos, *state).map_err(backend_reject)?;
            world
                .set_block_entity(*pos, Some(data))
                .map_err(backend_reject)?;
        }
        StateOp::UpdateBlockEntityState { pos, state } => {
            require_owner_fence(fences.state(*pos) && fences.generation(*pos))?;
            let official =
                official.ok_or_else(|| backend_reject("official block entity lookup required"))?;
            let current_state = world
                .block_state(*pos)
                .ok_or_else(|| backend_reject("missing block state for BE update"))?;
            let current = world
                .block_entity(*pos)
                .cloned()
                .ok_or_else(|| backend_reject("missing block entity for state update"))?;
            let kind = official
                .block_entity_type_for_state(*state)
                .and_then(|id| official.block_entity_type_name(id));
            let capacity = n3_container_capacity(official, *state)
                .ok_or_else(|| backend_reject("unsupported block entity state update"))?;
            if official.block_id(current_state) != official.block_id(*state)
                || kind != Some(current.kind.as_str())
                || current.container().map(SlotBox::capacity) != Some(capacity)
            {
                return Err(backend_reject(
                    "state update changes block identity, BE kind or container capacity",
                ));
            }
            // Clone the actual candidate, not the original live
            // record: prior staged slot and NBT edits survive.
            WorldSpatialStage::set_block(world, *pos, *state).map_err(backend_reject)?;
            world
                .set_block_entity(*pos, Some(current))
                .map_err(backend_reject)?;
        }
        StateOp::RemoveBlockEntity { pos, new_state } => {
            require_owner_fence(fences.state(*pos) && fences.generation(*pos))?;
            let official =
                official.ok_or_else(|| backend_reject("official block entity lookup required"))?;
            if official.block_id(*new_state).is_none()
                || official.block_requires_block_entity(*new_state)
            {
                return Err(backend_reject(
                    "removal target must be a registered non-BE block state",
                ));
            }
            let current_state = world
                .block_state(*pos)
                .ok_or_else(|| backend_reject("missing block state for BE removal"))?;
            let current = world
                .block_entity(*pos)
                .ok_or_else(|| backend_reject("missing block entity for removal"))?;
            let kind = official
                .block_entity_type_for_state(current_state)
                .and_then(|id| official.block_entity_type_name(id));
            // N3 owns only these supported typed container records;
            // arbitrary BE NBT has no certified item disposition.
            let capacity = n3_container_capacity(official, current_state)
                .ok_or_else(|| backend_reject("unsupported block entity removal"))?;
            let slots = current
                .container()
                .ok_or_else(|| backend_reject("missing container storage for removal"))?;
            if kind != Some(current.kind.as_str())
                || current.nbt.get("Items").is_some()
                || slots.capacity() != capacity
            {
                return Err(backend_reject(
                    "removal source has invalid kind or unsupported container storage",
                ));
            }
            require_owner_fence(fences.container(*pos))?;
            if slots.iter().next().is_some() {
                return Err(backend_reject("cannot remove a nonempty staged container"));
            }
            WorldSpatialStage::set_block(world, *pos, *new_state).map_err(backend_reject)?;
            world.set_block_entity(*pos, None).map_err(backend_reject)?;
        }
        _ => {
            return Err(backend_reject(
                "non-block operation passed to block staging",
            ));
        }
    }
    Ok(())
}

fn validate_final_block_entities(
    world: &ChunkTickStager<'_>,
    official: Option<&OfficialData>,
    lifecycle: &BlockLifecycle,
) -> Result<(), Reject> {
    let BlockLifecycle {
        placements,
        updates,
        removals,
        ..
    } = lifecycle;
    // Final candidate verification, not a check against the old live
    // block. Every placement and state update must retain the exact
    // registered kind and authoritative capacity through the plan.
    for pos in placements.iter().chain(updates) {
        let official =
            official.ok_or_else(|| backend_reject("official block entity lookup required"))?;
        let state = world
            .block_state(*pos)
            .ok_or_else(|| backend_reject("missing placed block state"))?;
        let data = world
            .block_entity(*pos)
            .ok_or_else(|| backend_reject("missing placed block entity"))?;
        let kind = official
            .block_entity_type_for_state(state)
            .and_then(|id| official.block_entity_type_name(id));
        let capacity = n3_container_capacity(official, state)
            .ok_or_else(|| backend_reject("unsupported final container state"))?;
        if kind != Some(data.kind.as_str())
            || data.container().map(SlotBox::capacity) != Some(capacity)
        {
            return Err(backend_reject(
                "final staged block entity does not match registered state",
            ));
        }
    }
    for pos in removals {
        let official =
            official.ok_or_else(|| backend_reject("official block entity lookup required"))?;
        let state = world
            .block_state(*pos)
            .ok_or_else(|| backend_reject("missing final removed block state"))?;
        if world.block_entity(*pos).is_some()
            || official.block_id(state).is_none()
            || official.block_requires_block_entity(state)
        {
            return Err(backend_reject(
                "final removal must retain a registered non-BE state",
            ));
        }
    }
    Ok(())
}

/// Temporary disjoint borrows of the existing owners, never a new owner.
struct GeneralOwnerBorrows<'a> {
    world: &'a mut WorldState,
    players: &'a mut PlayerStore,
    entities: &'a mut EntityStore,
    official: Option<&'a OfficialData>,
}

struct InstalledGeneral {
    actual: ActualCommitWork,
    dirty_scope: OwnerDirtyScope,
    owners_changed: bool,
    installed: std::thread::Result<StagedWorldChange>,
}

/// Fallible preparation only until every owner and both isolation checks pass.
/// The sealed mint is used only in the original guarded installation sequence.
fn stage_and_install_general(
    owners: GeneralOwnerBorrows<'_>,
    dispatcher: &PostCommitDispatcher,
    tx: &PreparedTx,
    mint: &CommitMint,
    lifecycle: &BlockLifecycle,
) -> Result<InstalledGeneral, Reject> {
    let GeneralOwnerBorrows {
        world,
        players,
        entities,
        official,
    } = owners;
    let world_revision = world.revision().0;

    // Every fallible operation below is against an owner's private touched
    // staging buffer. Dropping any candidate before installation leaves
    // all live owner values unchanged.
    let mut world = world.stage_tick();
    let mut players = players.stage();
    let mut entities = entities.stage();
    let mut actual = ActualCommitWork::default();
    let mut dirty_scope = OwnerDirtyScope::default();
    let preconditions = tx.preconditions();

    // Preserve supplied operation order, including cross-owner interleaving.
    for op in tx.operations() {
        match op {
            StateOp::SetBlock { .. }
            | StateOp::SetContainerSlot { .. }
            | StateOp::SetBlockEntityField { .. }
            | StateOp::PlaceBlockEntity { .. }
            | StateOp::UpdateBlockEntityState { .. }
            | StateOp::RemoveBlockEntity { .. } => {
                stage_block_operation(
                    &mut world,
                    op,
                    official,
                    world_revision,
                    lifecycle,
                    preconditions,
                )?;
            }
            StateOp::SpawnItemDrop {
                position,
                velocity,
                item,
                pickup_delay_ticks,
                pickup_owner,
            } => {
                let chunk = owner_chunk(*position)?;
                if !world.is_loaded(chunk) {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "drop chunk is not loaded",
                        None,
                    ));
                }
                let delay = u16::try_from(*pickup_delay_ticks).map_err(backend_reject)?;
                let key = entities
                    .spawn_drop(*position, *velocity, item.clone(), delay, *pickup_owner)
                    .map_err(backend_reject)?;
                record_drop_change(&mut actual, key, chunk);
            }
            StateOp::DespawnEntity { entity } => {
                let removed = entities.despawn(*entity).map_err(backend_reject)?;
                record_drop_change(&mut actual, *entity, owner_chunk(removed.pos)?);
            }
            StateOp::SetDropStack {
                entity,
                item,
                pickup_delay_ticks,
                age_ticks,
            } => {
                let record = entities
                    .get(*entity)
                    .ok_or_else(|| backend_reject("missing drop"))?;
                let chunk = owner_chunk(record.pos)?;
                if entities
                    .set_drop_stack(*entity, item.clone(), *pickup_delay_ticks, *age_ticks)
                    .map_err(backend_reject)?
                {
                    record_drop_change(&mut actual, *entity, chunk);
                }
            }
            StateOp::SetDropMotion { .. } => {
                stage_drop_motion(op, &world, &mut entities, preconditions, &mut actual)?
            }
            StateOp::TickDropTimers {
                entity,
                age_ticks,
                pickup_delay_ticks,
            } => {
                let record = entities
                    .get(*entity)
                    .ok_or_else(|| backend_reject("missing drop"))?;
                let chunk = owner_chunk(record.pos)?;
                if entities
                    .tick_drop_timers(*entity, *age_ticks, *pickup_delay_ticks)
                    .map_err(backend_reject)?
                {
                    // Routine timer updates are checkpointed at the
                    // periodic drop save, not dirty terrain or visuals.
                    actual.footprint.record_entity(entity.id);
                    actual.footprint.record_chunk(chunk);
                }
            }
            StateOp::SetPlayerSlot { player, .. }
            | StateOp::DamagePlayerHeldTool { player, .. }
            | StateOp::SelectPlayerHotbar { player, .. }
            | StateOp::SetPlayerCursor { player, .. }
            | StateOp::GivePlayerItem { player, .. }
            | StateOp::ClearPlayerInventory { player, .. }
            | StateOp::SetPlayerPosition { player, .. }
            | StateOp::SetPlayerGameMode { player, .. }
            | StateOp::SetPlayerFlight { player, .. }
            | StateOp::ApplyMobEffect { player, .. }
            | StateOp::RemoveMobEffect { player, .. } => {
                if players.apply(op, tx.cause()).map_err(backend_reject)? {
                    dirty_scope.players.insert(*player);
                }
            }
            StateOp::BeginMining { .. }
            | StateOp::UpdateMiningProgress { .. }
            | StateOp::ClearMining { .. } => {
                players.apply(op, tx.cause()).map_err(backend_reject)?;
            }
        }
    }
    validate_final_block_entities(&world, official, lifecycle)?;
    for edit in players
        .spatial_changes()
        .into_iter()
        .chain(entities.spatial_changes())
    {
        WorldSpatialStage::stage_spatial_change(&mut world, edit).map_err(backend_reject)?;
    }
    install_general(
        world,
        players,
        entities,
        dispatcher,
        actual,
        dirty_scope,
        mint,
    )
}

fn stage_drop_motion(
    op: &StateOp,
    world: &ChunkTickStager<'_>,
    entities: &mut crate::state::entity::EntityStage<'_>,
    preconditions: &[Precondition],
    actual: &mut ActualCommitWork,
) -> Result<(), Reject> {
    let StateOp::SetDropMotion {
        entity,
        position,
        velocity,
        on_ground,
    } = op
    else {
        return Err(backend_reject("expected drop motion"));
    };

    require_owner_fence(preconditions.iter().any(|p| {
        matches!(p,
                    Precondition::EntityAlive { entity: checked } if *checked == *entity)
    }))?;
    let record = entities
        .get(*entity)
        .ok_or_else(|| backend_reject("missing drop"))?;
    let old_chunk = owner_chunk(record.pos)?;
    let new_chunk = owner_chunk(*position)?;
    if !world.is_loaded(new_chunk) {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "drop motion target chunk is not loaded",
            None,
        ));
    }
    if entities
        .set_drop_motion(*entity, *position, *velocity, *on_ground)
        .map_err(backend_reject)?
    {
        record_drop_change(actual, *entity, old_chunk);
        actual.footprint.record_chunk(new_chunk);
    }
    Ok(())
}

fn install_general(
    world: ChunkTickStager<'_>,
    players: crate::state::player::PlayerStage<'_>,
    entities: crate::state::entity::EntityStage<'_>,
    dispatcher: &PostCommitDispatcher,
    actual: ActualCommitWork,
    mut dirty_scope: OwnerDirtyScope,
    mint: &CommitMint,
) -> Result<InstalledGeneral, Reject> {
    let prepared_world = WorldSpatialStage::prepare(world).map_err(backend_reject)?;
    if dispatcher.is_footprint_isolated(&actual.footprint) {
        return Err(isolated_reject());
    }
    let players_changed = players.has_changes();
    let owners_changed = players_changed || entities.has_changes();
    if !players_changed {
        dirty_scope.players.clear();
    }
    // All normal errors have already been resolved. Only the move-only
    // prepared owner stages and actual mint may install the changes.
    // An unexpected owner panic during installation is NOT retryable.
    let installed = catch_unwind(AssertUnwindSafe(|| {
        let world_change = PreparedWorldSpatialCommit::commit(prepared_world, mint);
        players.commit(mint);
        entities.commit(mint);
        world_change
    }));
    Ok(InstalledGeneral {
        actual,
        dirty_scope,
        owners_changed,
        installed,
    })
}

/// Finalize only observed installation work. A panic quarantines the same
/// original transaction and actual footprint; it cannot mint a success.
fn finish_general_commit(
    world: &WorldState,
    dispatcher: &mut PostCommitDispatcher,
    grant: &mut Grant,
    tx: &PreparedTx,
    block_preimages: BTreeMap<BlockPos, Option<BlockStateId>>,
    result: InstalledGeneral,
) -> BackendOutcome {
    let InstalledGeneral {
        mut actual,
        mut dirty_scope,
        owners_changed,
        installed,
    } = result;
    let world_change = match installed {
        Ok(change) => change,
        Err(_) => {
            grant.state = GrantState::Indeterminate;
            dispatcher.isolate_transaction(grant.ticket, tx, &actual.footprint);
            return BackendOutcome::Indeterminate(grant.ticket);
        }
    };
    if owners_changed
        || world_change.blocks_changed != 0
        || world_change.block_entities_changed != 0
    {
        // Check only actually touched block preimages against the
        // committed owner. Declared spawn/unchanged-block chunk work
        // must not become a terrain-overlay dirty save.
        for (pos, before) in block_preimages {
            if world.block_state(pos) != before {
                dirty_scope.chunks.insert(pos.chunk_pos());
            }
        }
        if world_change.block_entities_changed != 0 {
            dirty_scope.chunks.extend(
                world_change
                    .changed_block_entities
                    .iter()
                    .map(|pos| pos.chunk_pos()),
            );
        }
        actual
            .dirty_chunks
            .extend(dirty_scope.chunks.iter().copied());
        grant.dirty_scope = dirty_scope;
        grant.state = GrantState::Applied;
        BackendOutcome::Applied(actual)
    } else {
        BackendOutcome::Unchanged
    }
}

impl TransactionBackend for CommitExecutor<'_> {
    fn reserve(&mut self, request: ReservationRequest) -> Result<Reservations, Reject> {
        if self.active.is_some() || self.applied_neighbors.is_some() {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "previous grant or receipt still owned by executor",
                None,
            ));
        }
        self.entities
            .can_reserve_drops(request.drop_slots)
            .map_err(|error| {
                Reject::new(RejectCode::ReservationFailed, format!("{error:?}"), None)
            })?;
        // The single tick owner is exclusively borrowed from here through
        // prepared application; no other allocator can spend these entity IDs.
        let ticket = self.dispatcher.reserve_neighbors(request.neighbor_slots)?;
        self.active = Some(Grant {
            ticket,
            request,
            state: GrantState::Reserved,
            dirty_scope: OwnerDirtyScope::default(),
        });
        Ok(Reservations::new(request, ticket))
    }

    fn release(&mut self, reservations: Reservations) {
        if !self.active.as_ref().is_some_and(|grant| {
            grant.ticket == reservations.ticket() && grant.request == reservations.request()
        }) {
            // An unrecognized or forged grant must not release real capacity.
            return;
        }
        let Some(grant) = self.active.take() else {
            return;
        };
        match grant.state {
            GrantState::Reserved => self
                .dispatcher
                .release_neighbors(grant.request.neighbor_slots),
            GrantState::Applied => {
                // Ownership passes to the sealed receipt for immediate
                // transfer into the dispatcher. Never free it prematurely.
                self.applied_neighbors = Some((
                    grant.ticket,
                    grant.request.neighbor_slots,
                    grant.dirty_scope,
                ));
            }
            // No sealed receipt or neighbor work was issued for this
            // quarantined transaction. Retain its footprint, not queue capacity.
            GrantState::Indeterminate => self
                .dispatcher
                .release_neighbors(grant.request.neighbor_slots),
        }
    }

    fn apply(&mut self, tx: &PreparedTx, mint: &CommitMint) -> BackendOutcome {
        let Some(grant) = self.active.as_mut() else {
            return BackendOutcome::Rejected(backend_reject("no active reservation"));
        };
        if grant.ticket != tx.reservations().ticket()
            || grant.request != tx.reservations().request()
            || grant.state != GrantState::Reserved
        {
            return BackendOutcome::Rejected(backend_reject("stale or mismatched reservation"));
        }

        // ReservationRequest carries only counts. Check the declared
        // footprint here, then the actual owner additions before installation.
        if self.dispatcher.is_footprint_isolated(tx.footprint()) {
            return BackendOutcome::Rejected(isolated_reject());
        }
        if let [
            StateOp::SetPlayerPosition {
                player,
                position,
                rotation,
                on_ground,
            },
        ] = tx.operations()
        {
            match self
                .players
                .prepare_single_move(*player, *position, *rotation, *on_ground)
            {
                Ok(Some(edit)) => return self.apply_single_move(tx, mint, *player, edit),
                // Even an equal pose must install signed zero and close startup restore.
                Ok(None) => {}
                Err(error) => return BackendOutcome::Rejected(backend_reject(error)),
            }
        }
        let lifecycle = match BlockLifecycle::validate(self.world, tx) {
            Ok(lifecycle) => lifecycle,
            Err(reject) => return BackendOutcome::Rejected(reject),
        };
        let result = match stage_and_install_general(
            GeneralOwnerBorrows {
                world: &mut *self.world,
                players: &mut *self.players,
                entities: &mut *self.entities,
                official: self.official,
            },
            &*self.dispatcher,
            tx,
            mint,
            &lifecycle,
        ) {
            Ok(result) => result,
            Err(reject) => return BackendOutcome::Rejected(reject),
        };
        finish_general_commit(
            &*self.world,
            &mut *self.dispatcher,
            grant,
            tx,
            lifecycle.block_preimages,
            result,
        )
    }
}
