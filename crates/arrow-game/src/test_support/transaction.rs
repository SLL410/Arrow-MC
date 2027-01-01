//! Small real memory backend for the shared change contract. Only touched
//! records are staged; failure drops scratch state before any publication.

use std::collections::{BTreeMap, BTreeSet};

use crate::change::{
    ActualCommitWork, BackendOutcome, CommitMint, CommitOutcome, MutationCause, PlannedTx,
    PreEventDecision, Precondition, PreconditionVerifier, PreparedTx, Reject, RejectCode,
    ReservationRequest, Reservations, ResyncHint, StateOp, TransactionBackend,
};
use crate::item::{InventoryContractStore, InventoryRead, SlotIndex};
use crate::types::{
    BlockPos, BlockRead, BlockStateId, ChunkPos, CountingBlockRead, EntityGen, EntityId, EntityKey,
    Footprint, GameMode, PlayerId,
};

use super::entity::{MemoryDrop, MemoryEntityStore};
use super::player::{MemoryMiningSession, MemoryPlayer, MemoryPlayers};
use super::world::MemoryWorld;

pub struct MemoryTxRunner {
    pub world: MemoryWorld,
    pub players: MemoryPlayers,
    pub entities: MemoryEntityStore,
    grants: BTreeMap<u64, ReservationRequest>,
    next_ticket: u64,
    neighbor_capacity: usize,
    drop_capacity: usize,
}

impl Default for MemoryTxRunner {
    fn default() -> Self {
        Self::new(
            MemoryWorld::new(),
            MemoryPlayers::new(),
            MemoryEntityStore::new(),
        )
    }
}

impl MemoryTxRunner {
    pub fn new(world: MemoryWorld, players: MemoryPlayers, entities: MemoryEntityStore) -> Self {
        Self {
            world,
            players,
            entities,
            grants: BTreeMap::new(),
            next_ticket: 1,
            neighbor_capacity: 4096,
            drop_capacity: 4096,
        }
    }

    pub fn with_capacities(mut self, neighbor_slots: usize, live_drops: usize) -> Self {
        self.neighbor_capacity = neighbor_slots;
        self.drop_capacity = live_drops;
        self
    }

    /// The actual W3 pipeline produces its own sealed outcome. This adapter
    /// neither constructs receipts nor calls a parallel commit implementation.
    pub fn run(&mut self, plan: PlannedTx, decision: PreEventDecision) -> CommitOutcome {
        let approved = match plan.approve(decision) {
            Ok(tx) => tx,
            Err(reject) => return CommitOutcome::Rejected(reject),
        };
        let validated = match approved.validate(self) {
            Ok(tx) => tx,
            Err(reject) => return CommitOutcome::Rejected(reject),
        };
        let prepared = match validated.prepare_with(self) {
            Ok(tx) => tx,
            Err(reject) => return CommitOutcome::Rejected(reject),
        };
        prepared.commit(self)
    }

    /// The same preflight is entered by real TransactionBackend::apply. The
    /// footprint test exercises it with a deliberately underdeclared footprint,
    /// not a forged prepared transaction or fabricated receipt.
    #[expect(
        clippy::too_many_lines,
        reason = "legacy scenario keeps the full assertion sequence together"
    )]
    fn apply_operations(
        &mut self,
        cause: MutationCause,
        ops: &[StateOp],
        footprint: &Footprint,
        grant: ReservationRequest,
    ) -> Result<Option<ActualCommitWork>, Reject> {
        if ops.iter().any(|op| !op.fits_footprint(footprint)) {
            return Err(Reject::new(
                RejectCode::RuleViolation,
                "write outside declared footprint",
                None,
            ));
        }
        let neighbor_sources: BTreeSet<_> = ops
            .iter()
            .filter_map(|op| match op {
                StateOp::SetBlock { pos, .. }
                | StateOp::UpdateBlockEntityState { pos, .. }
                | StateOp::RemoveBlockEntity { pos, .. } => Some(*pos),
                _ => None,
            })
            .collect();
        let drop_slots = ops
            .iter()
            .filter(|op| matches!(op, StateOp::SpawnItemDrop { .. }))
            .count();
        if neighbor_sources.len() != grant.neighbor_slots || drop_slots != grant.drop_slots {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "operation count does not match grant",
                None,
            ));
        }

        let mut blocks: BTreeMap<BlockPos, BlockStateId> = BTreeMap::new();
        let mut players: BTreeMap<PlayerId, MemoryPlayer> = BTreeMap::new();
        let mut drops: BTreeMap<EntityId, Option<MemoryDrop>> = BTreeMap::new();
        let mut next_id = self.entities.next_id();

        for op in ops {
            match op {
                StateOp::SetBlock { pos, state } => {
                    let current = blocks
                        .get(pos)
                        .copied()
                        .or_else(|| self.world.block_state(*pos))
                        .ok_or_else(|| backend_reject("block is not loaded"))?;
                    if current != *state && self.world.block_entity_generation(*pos).is_some() {
                        return Err(backend_reject("block entity disposition must be explicit"));
                    }
                    blocks.insert(*pos, *state);
                }
                StateOp::SetPlayerSlot { player, slot, item } => {
                    stage_player(&self.players, &mut players, *player)?
                        .inventory
                        .set_slot(*slot, item.clone())
                        .map_err(inventory_reject)?;
                }
                StateOp::SelectPlayerHotbar { player, slot } => {
                    stage_player(&self.players, &mut players, *player)?
                        .inventory
                        .select_hotbar(SlotIndex(*slot))
                        .map_err(inventory_reject)?;
                }
                StateOp::SetPlayerCursor { player, item } => {
                    if item.as_ref().is_some_and(|stack| stack.count == 0) {
                        return Err(backend_reject("empty carried stack must be None"));
                    }
                    stage_player(&self.players, &mut players, *player)?.cursor_item = item.clone();
                }
                StateOp::DamagePlayerHeldTool {
                    player,
                    delta,
                    max_damage,
                } => {
                    stage_player(&self.players, &mut players, *player)?
                        .inventory
                        .damage_held_tool(*delta, *max_damage)
                        .map_err(inventory_reject)?;
                }
                StateOp::GivePlayerItem {
                    player,
                    item,
                    max_stack,
                } => {
                    let leftover = stage_player(&self.players, &mut players, *player)?
                        .inventory
                        .give_item(item.clone(), *max_stack)
                        .map_err(inventory_reject)?;
                    if leftover.is_some() {
                        return Err(backend_reject("unhandled inventory remainder"));
                    }
                }
                StateOp::ClearPlayerInventory { player } => {
                    stage_player(&self.players, &mut players, *player)?
                        .inventory
                        .clear()
                        .map_err(inventory_reject)?;
                }
                StateOp::SpawnItemDrop {
                    position,
                    velocity,
                    item,
                    pickup_delay_ticks,
                    pickup_owner,
                } => {
                    if !position.is_finite() || !velocity.is_finite() || item.count == 0 {
                        return Err(backend_reject("invalid drop record"));
                    }
                    let id = EntityId(next_id);
                    next_id = next_id
                        .checked_add(1)
                        .ok_or_else(|| backend_reject("entity IDs exhausted"))?;
                    if drops.contains_key(&id) || self.entities.live_drop(id).is_some() {
                        return Err(backend_reject("reserved entity ID already occupied"));
                    }
                    drops.insert(
                        id,
                        Some(MemoryDrop {
                            entity: EntityKey {
                                id,
                                r#gen: EntityGen(0),
                            },
                            item: item.clone(),
                            position: *position,
                            velocity: *velocity,
                            pickup_delay_ticks: *pickup_delay_ticks,
                            age_ticks: 0,
                            pickup_owner: *pickup_owner,
                        }),
                    );
                }
                StateOp::DespawnEntity { entity } => {
                    // Validate the exact generation before recording deletion.
                    stage_drop(&self.entities, &mut drops, *entity)?;
                    drops.insert(entity.id, None);
                }
                StateOp::SetDropStack {
                    entity,
                    item,
                    pickup_delay_ticks,
                    age_ticks,
                } => {
                    if item.count == 0 {
                        return Err(backend_reject("empty drop must be despawned"));
                    }
                    let drop = stage_drop(&self.entities, &mut drops, *entity)?;
                    drop.item = item.clone();
                    if let Some(delay) = pickup_delay_ticks {
                        drop.pickup_delay_ticks = u32::from(*delay);
                    }
                    if let Some(age) = age_ticks {
                        drop.age_ticks = *age;
                    }
                }
                StateOp::TickDropTimers {
                    entity,
                    age_ticks,
                    pickup_delay_ticks,
                } => {
                    let drop = stage_drop(&self.entities, &mut drops, *entity)?;
                    drop.age_ticks = *age_ticks;
                    drop.pickup_delay_ticks = u32::from(*pickup_delay_ticks);
                }
                StateOp::SetPlayerPosition {
                    player,
                    position,
                    rotation,
                    on_ground,
                } => {
                    if !position.is_finite()
                        || !rotation.yaw.is_finite()
                        || !rotation.pitch.is_finite()
                    {
                        return Err(backend_reject("non-finite movement"));
                    }
                    let state = stage_player(&self.players, &mut players, *player)?;
                    state.position = *position;
                    state.rotation = *rotation;
                    if let Some(on_ground) = on_ground {
                        state.on_ground = *on_ground;
                    }
                }
                StateOp::SetPlayerGameMode { player, mode } => {
                    stage_player(&self.players, &mut players, *player)?.mode = *mode;
                }
                StateOp::SetPlayerFlight {
                    player,
                    allow_flight,
                    flying,
                } => {
                    let state = stage_player(&self.players, &mut players, *player)?;
                    // A client toggle cannot change its own permission, even
                    // if a permission change raced the plan in one connection.
                    if cause == MutationCause::PlayerAction
                        && (*allow_flight != state.allow_flight
                            || (*flying
                                && !state.allow_flight
                                && !matches!(state.mode, GameMode::Creative | GameMode::Spectator)))
                    {
                        return Err(Reject::new(
                            RejectCode::PermissionDenied,
                            "stale or unauthorized flight permission",
                            Some(ResyncHint::PlayerAbilities(*player)),
                        ));
                    }
                    state.allow_flight = *allow_flight;
                    state.flying = *flying;
                }
                StateOp::ApplyMobEffect {
                    player,
                    effect,
                    amplifier,
                    duration_ticks,
                } => {
                    if *duration_ticks == 0 {
                        return Err(backend_reject("effect duration must be positive"));
                    }
                    stage_player(&self.players, &mut players, *player)?
                        .effects
                        .insert(*effect, (*amplifier, *duration_ticks));
                }
                StateOp::RemoveMobEffect { player, effect } => {
                    let state = stage_player(&self.players, &mut players, *player)?;
                    if let Some(effect) = effect {
                        state.effects.remove(effect);
                    } else {
                        state.effects.clear();
                    }
                }
                StateOp::BeginMining {
                    player,
                    target,
                    expected_state,
                    start_tick,
                    held_slot,
                    tool_epoch,
                    progress,
                } => {
                    let state = stage_player(&self.players, &mut players, *player)?;
                    let current = blocks
                        .get(target)
                        .copied()
                        .or_else(|| self.world.block_state(*target));
                    if current != Some(*expected_state)
                        || state.inventory.held_slot() != *held_slot
                        || state.inventory.tool_swap_epoch() != *tool_epoch
                    {
                        return Err(Reject::new(
                            RejectCode::StalePrecondition,
                            "mining target or tool changed",
                            Some(ResyncHint::Block(*target)),
                        ));
                    }
                    set_mining(
                        state,
                        Some(MemoryMiningSession {
                            target: *target,
                            expected_state: *expected_state,
                            start_tick: *start_tick,
                            held_slot: *held_slot,
                            tool_epoch: *tool_epoch,
                            progress: *progress,
                            delayed: false,
                        }),
                    )?;
                }
                StateOp::UpdateMiningProgress {
                    player,
                    progress,
                    delayed,
                } => {
                    let state = stage_player(&self.players, &mut players, *player)?;
                    let mut session = state
                        .mining_session
                        .ok_or_else(|| backend_reject("no active mining session"))?;
                    session.progress = *progress;
                    session.delayed = *delayed;
                    set_mining(state, Some(session))?;
                }
                StateOp::ClearMining { player } => {
                    set_mining(stage_player(&self.players, &mut players, *player)?, None)?;
                }
                StateOp::SetContainerSlot { .. }
                | StateOp::SetBlockEntityField { .. }
                | StateOp::PlaceBlockEntity { .. }
                | StateOp::UpdateBlockEntityState { .. }
                | StateOp::RemoveBlockEntity { .. }
                | StateOp::SetDropMotion { .. } => {
                    return Err(backend_reject(
                        "memory backend has no container or drop-motion authority",
                    ));
                }
            }
        }

        // Eliminate only true no-ops, not just empty plans. The real inventory
        // contents, revision and swap epoch preserve observable changes.
        blocks.retain(|pos, state| self.world.block_state(*pos) != Some(*state));
        players.retain(|id, state| {
            self.players
                .get(*id)
                .is_none_or(|old| !state.same_state(old))
        });
        drops.retain(|id, state| state.as_ref() != self.entities.live_drop(*id));
        let changed = !blocks.is_empty()
            || !players.is_empty()
            || !drops.is_empty()
            || next_id != self.entities.next_id();
        if !changed {
            return Ok(None);
        }

        // Actual dynamically resolved writes, including allocated entity keys
        // and the real owner chunk of a removed or updated drop. Resolve all
        // chunks before publication so invalid records cannot half-commit.
        let mut actual = ActualCommitWork::default();
        for (id, update) in &drops {
            let old = self.entities.live_drop(*id);
            let old_chunk = old.map(drop_chunk).transpose()?;
            if let (Some(old), Some(chunk)) = (old, old_chunk) {
                let timer_only = update.as_ref().is_some_and(|new| {
                    old.entity == new.entity
                        && old.item == new.item
                        && old.position == new.position
                        && old.velocity == new.velocity
                        && old.pickup_owner == new.pickup_owner
                });
                if timer_only {
                    // Persist actual timer changes without a spurious entity
                    // packet for metadata the client does not observe.
                    actual.footprint.record_entity(old.entity.id);
                    actual.footprint.record_chunk(chunk);
                    actual.dirty_chunks.insert(chunk);
                } else {
                    actual.record_entity_change(old.entity, chunk);
                }
            }
            if let Some(new) = update {
                let chunk = drop_chunk(new)?;
                if old_chunk != Some(chunk) || old.is_none_or(|old| old.entity != new.entity) {
                    actual.record_entity_change(new.entity, chunk);
                }
            }
        }

        // Publish only after every operation and reservation has succeeded in
        // scratch. This exclusive state owner cannot change during staging.
        for (pos, state) in blocks {
            self.world.put_block(pos, state);
        }
        for (id, state) in players {
            self.players.insert(id, state);
        }
        self.entities.commit_updates(drops, next_id);
        Ok(Some(actual))
    }
}

impl PreconditionVerifier for MemoryTxRunner {
    fn matches(&self, precondition: &Precondition) -> bool {
        match precondition {
            Precondition::BlockStateIs { pos, expected } => {
                self.world.block_state(*pos) == Some(*expected)
            }
            Precondition::BlockEntityGenIs { pos, expected } => {
                self.world.block_entity_generation(*pos) == Some(*expected)
            }
            Precondition::ContainerRevIs { .. }
            | Precondition::ContainerSlotIs { .. }
            | Precondition::BlockEntityFieldIs { .. } => false,
            Precondition::InventoryRevIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|state| state.inventory.revision() == *expected),
            Precondition::ToolEpochIs {
                player,
                slot,
                expected,
            } => self.players.get(*player).is_some_and(|state| {
                state.inventory.held_slot() == *slot
                    && state.inventory.tool_swap_epoch() == *expected
            }),
            Precondition::ConnGenIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|state| state.conn_gen == *expected),
            Precondition::EntityAlive { entity } => self.entities.drop(*entity).is_some(),
            Precondition::DropStackIs { entity, expected } => self
                .entities
                .drop(*entity)
                .is_some_and(|drop| drop.item == *expected),
            Precondition::MiningSessionIs {
                player,
                expected_epoch,
            } => self
                .players
                .get(*player)
                .is_some_and(|state| state.mining_epoch == *expected_epoch),
            Precondition::PlayerAbilitiesAre {
                player,
                mode,
                allow_flight,
            } => self
                .players
                .get(*player)
                .is_some_and(|state| state.mode == *mode && state.allow_flight == *allow_flight),
            Precondition::PlayerCursorIs { player, expected } => self
                .players
                .get(*player)
                .is_some_and(|state| state.cursor_item.as_ref() == expected.as_ref()),
        }
    }
}

impl TransactionBackend for MemoryTxRunner {
    fn reserve(&mut self, request: ReservationRequest) -> Result<Reservations, Reject> {
        let reserved =
            self.grants
                .values()
                .try_fold((0usize, 0usize), |(neighbors, drops), grant| {
                    Some((
                        neighbors.checked_add(grant.neighbor_slots)?,
                        drops.checked_add(grant.drop_slots)?,
                    ))
                });
        let Some((neighbors, drops)) = reserved else {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "reservation count overflow",
                None,
            ));
        };
        let neighbors = neighbors.checked_add(request.neighbor_slots);
        let reserved_drops = drops.checked_add(request.drop_slots);
        let drops = reserved_drops.and_then(|slots| slots.checked_add(self.entities.live_count()));
        let ids_fit = reserved_drops
            .and_then(|slots| u64::try_from(slots).ok())
            .and_then(|slots| self.entities.next_id().checked_add(slots))
            .is_some();
        if neighbors.is_none_or(|used| used > self.neighbor_capacity)
            || drops.is_none_or(|used| used > self.drop_capacity)
            || !ids_fit
        {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "memory reservation at capacity",
                None,
            ));
        }
        let ticket = self.next_ticket;
        self.next_ticket = ticket.checked_add(1).ok_or_else(|| {
            Reject::new(
                RejectCode::ReservationFailed,
                "reservation tickets exhausted",
                None,
            )
        })?;
        self.grants.insert(ticket, request);
        Ok(Reservations::new(request, ticket))
    }

    fn release(&mut self, reservations: Reservations) {
        if self.grants.get(&reservations.ticket()) == Some(&reservations.request()) {
            self.grants.remove(&reservations.ticket());
        }
    }

    // CommitMint is the sealed authorization: a backend cannot construct one.
    fn apply(&mut self, tx: &PreparedTx, _mint: &CommitMint) -> BackendOutcome {
        let grant = tx.reservations();
        if self.grants.get(&grant.ticket()) != Some(&grant.request()) {
            return BackendOutcome::Rejected(Reject::new(
                RejectCode::ReservationFailed,
                "unknown reservation",
                None,
            ));
        }
        match self.apply_operations(tx.cause(), tx.operations(), tx.footprint(), grant.request()) {
            Ok(Some(actual)) => BackendOutcome::Applied(actual),
            Ok(None) => BackendOutcome::Unchanged,
            Err(reject) => BackendOutcome::Rejected(reject),
        }
    }
}

fn stage_player<'a>(
    original: &MemoryPlayers,
    changes: &'a mut BTreeMap<PlayerId, MemoryPlayer>,
    id: PlayerId,
) -> Result<&'a mut MemoryPlayer, Reject> {
    use std::collections::btree_map::Entry;
    match changes.entry(id) {
        Entry::Occupied(entry) => Ok(entry.into_mut()),
        Entry::Vacant(entry) => original
            .get(id)
            .map(|player| entry.insert(player.stage_copy()))
            .ok_or_else(|| backend_reject("player does not exist")),
    }
}

fn stage_drop<'a>(
    original: &MemoryEntityStore,
    changes: &'a mut BTreeMap<EntityId, Option<MemoryDrop>>,
    key: EntityKey,
) -> Result<&'a mut MemoryDrop, Reject> {
    let staged = changes
        .entry(key.id)
        .or_insert_with(|| original.drop(key).cloned());
    staged
        .as_mut()
        .filter(|drop| drop.entity == key)
        .ok_or_else(|| backend_reject("drop generation is stale"))
}

fn set_mining(
    state: &mut MemoryPlayer,
    session: Option<MemoryMiningSession>,
) -> Result<(), Reject> {
    if session.is_some_and(|session| !session.progress.is_finite() || session.progress < 0.0) {
        return Err(backend_reject("invalid mining progress"));
    }
    if state.mining_session != session {
        state.mining_epoch = state
            .mining_epoch
            .checked_add(1)
            .ok_or_else(|| backend_reject("mining session epoch exhausted"))?;
        state.mining_session = session;
    }
    Ok(())
}

fn drop_chunk(drop: &MemoryDrop) -> Result<ChunkPos, Reject> {
    let x = drop.position.x.floor();
    let z = drop.position.z.floor();
    if !drop.position.is_finite()
        || x < f64::from(i32::MIN)
        || x > f64::from(i32::MAX)
        || z < f64::from(i32::MIN)
        || z > f64::from(i32::MAX)
    {
        return Err(backend_reject(
            "drop owner position outside coordinate range",
        ));
    }
    Ok(BlockPos::new(x as i32, 0, z as i32).chunk_pos())
}

fn backend_reject(message: impl Into<String>) -> Reject {
    Reject::new(RejectCode::BackendRejected, message, None)
}

fn inventory_reject(error: crate::item::InventoryError) -> Reject {
    backend_reject(error.to_string())
}

/// Execute actual metered lookups at three scales. Both tenfold increases
/// must stay within 15x, and a zero-lookup workload is not evidence.
pub fn assert_linear_scaling<B: BlockRead>(
    mut world_for: impl FnMut(usize) -> B,
    mut workload: impl FnMut(&mut CountingBlockRead<'_, B>, usize),
) -> [usize; 3] {
    let mut counts = [0; 3];
    for (index, size) in [10, 100, 1000].into_iter().enumerate() {
        let world = world_for(size);
        let mut counting = CountingBlockRead::new(&world);
        workload(&mut counting, size);
        counts[index] = counting.lookups();
        assert!(counts[index] > 0, "empty workload at scale {size}");
    }
    for pair in counts.windows(2) {
        assert!(
            pair[1] <= pair[0].checked_mul(15).expect("lookup count overflow"),
            "lookup scaling exceeded 15x: {counts:?}"
        );
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::PlannedTxBuilder;

    #[test]
    fn write_outside_footprint_rejected_without_mutation() {
        let mut runner = MemoryTxRunner::default();
        let pos = BlockPos::new(20, 64, -1);
        let stone = BlockStateId(1);
        runner.world.put_block(pos, stone);
        let op = StateOp::SetBlock {
            pos,
            state: BlockStateId::AIR,
        };
        let mut underdeclared = Footprint::new();
        underdeclared.record_chunk(pos.chunk_pos());
        let reject = runner
            .apply_operations(
                MutationCause::PlayerAction,
                std::slice::from_ref(&op),
                &underdeclared,
                ReservationRequest {
                    neighbor_slots: 1,
                    drop_slots: 0,
                },
            )
            .expect_err("exact block write must be declared");
        assert_eq!(reject.code, RejectCode::RuleViolation);
        assert_eq!(runner.world.block_state(pos), Some(stone));
        // A real builder supplies the exact footprint and the real sealed
        // executor then applies this action once.
        let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
        builder.require(Precondition::BlockStateIs {
            pos,
            expected: stone,
        });
        builder.push(op).expect("valid operation");
        let CommitOutcome::Applied(receipt) =
            runner.run(builder.build(), PreEventDecision::Continue)
        else {
            panic!("properly declared real transaction failed");
        };
        assert!(receipt.footprint().contains_block(pos));
        assert_eq!(runner.world.block_state(pos), Some(BlockStateId::AIR));
    }

    #[test]
    fn counting_block_view_scales_linearly() {
        let counts = assert_linear_scaling(
            |size| {
                let mut world = MemoryWorld::new();
                for x in 0..size {
                    world.put_block(
                        BlockPos::new(i32::try_from(x).expect("fixture coordinate"), 64, 0),
                        BlockStateId(1),
                    );
                }
                world
            },
            |counting, size| {
                for x in 0..size {
                    let pos = BlockPos::new(i32::try_from(x).expect("fixture coordinate"), 64, 0);
                    assert_eq!(counting.block_state(pos), Some(BlockStateId(1)));
                }
            },
        );
        assert_eq!(counts, [10, 100, 1000]);
    }
}
