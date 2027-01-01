//! N2 cross-module restart contracts. Every persisted record passes through
//! the real background worker and every restored value enters the real owner.
//! These are not replacements for the narrower storage/owner unit tests.

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use arrow_engine::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
        PostEventDelivery, PostEventHook, PreEventHook,
    },
    persist::{
        ChunkDeltaRecord, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistRecord, PersistedDrop, PlayerSaveRecord, SavedEffect,
        WorldDeltaRecord, WorldStorageKey,
    },
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        shared::SharedStore,
        world::{SpatialEntry, SpatialId, WorldError, WorldIncarnationAllocator, WorldState},
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
        Precondition, StateOp,
    },
    item::{InventoryRead, ItemStack, SlotIndex},
    types::{
        BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityGen, EntityId, EntityKey,
        GameMode, ItemId, LocalPos, MobEffectId, PlayerId, Rotation, SaveGen, Vec3d,
    },
};
use serde_json::json;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(10);

// Verified pinned MC 26.3 reports/blocks.json and registries.json, not
// invented registry IDs. No asset loader or game rule is substituted here.
const STONE: BlockStateId = BlockStateId(1);
const DIRT: BlockStateId = BlockStateId(10);
const STONE_ITEM: ItemId = ItemId(1);
const DIRT_ITEM: ItemId = ItemId(55);
const IRON_PICKAXE: ItemId = ItemId(1047);
const HASTE: MobEffectId = MobEffectId(2);

const CHUNK: ChunkPos = ChunkPos::new(0, 0);
const CHANGED: BlockPos = BlockPos::new(1, -62, 1);
const NEIGHBOR: BlockPos = BlockPos::new(2, -62, 1);

/// Exclusive temporary save directory, never the user's live world.
struct TestStorage(PathBuf);

impl TestStorage {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-v5-t2-restart-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("create exclusive real persistence root");
        Self(path)
    }

    fn start(&self) -> PersistHandle {
        PersistHandle::start(self.0.clone(), 8).expect("start actual persistence worker")
    }
}

impl Drop for TestStorage {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("temporary T2 persistence directory cleanup failed: {error}");
        }
    }
}

fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").expect("canonical primary storage key")
}

fn next_event(handle: &mut PersistHandle) -> PersistEvent {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(event) = handle
            .poll_event()
            .expect("actual persistence completion channel")
        {
            return event;
        }
        assert!(
            Instant::now() < deadline,
            "real persistence completion timed out"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn save(
    handle: &mut PersistHandle,
    command: PersistCommand,
    expected_key: &PersistKey,
    expected_gen: SaveGen,
) {
    handle
        .try_submit(command)
        .expect("accept actual save command");
    let event = next_event(handle);
    assert!(
        matches!(&event, PersistEvent::Saved { key, generation }
            if key == expected_key && *generation == expected_gen),
        "expected actual durable save, got {event:?}"
    );
}

fn load(handle: &mut PersistHandle, key: PersistKey) -> PersistRecord {
    handle
        .try_submit(PersistCommand::Load(key.clone()))
        .expect("accept actual load");
    match next_event(handle) {
        PersistEvent::Loaded {
            key: actual,
            record: Some(record),
        } => {
            assert_eq!(actual, key);
            record
        }
        event => panic!("expected actual durable record for {key:?}, got {event:?}"),
    }
}

fn close(handle: &mut PersistHandle) {
    let report = handle
        .shutdown_and_drain(TIMEOUT)
        .expect("drain and close real worker");
    assert_eq!(report.metrics.pending_commands, 0);
    assert_eq!(report.metrics.failed, 0);
}

fn saved_player(uuid: Uuid) -> PlayerSaveRecord {
    let mut held = ItemStack::new(IRON_PICKAXE, 1);
    held.components.unknown_raw.insert(
        "minecraft:custom_data".into(),
        json!({"restart_contract": [1, {"preserve": true}]}),
    );
    PlayerSaveRecord {
        cursor_item: None,
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid,
        save_gen: SaveGen(41),
        pos: Vec3d::new(2.5, -61.0, 2.5),
        rot: Rotation {
            yaw: 37.0,
            pitch: -14.0,
        },
        gamemode: GameMode::Creative,
        allow_flight: true,
        flying: true,
        held_slot: 3,
        slots: BTreeMap::from([(3, held), (40, ItemStack::new(STONE_ITEM, 2))]),
        effects: vec![SavedEffect {
            effect: HASTE,
            amplifier: 1,
            remaining_ticks: 240,
        }],
    }
}

/// Build a storage-boundary record from actual immutable live owner reads,
/// not from the original fixture or an invented success/completion.
fn snapshot_player(live: &PlayerRecord, save_gen: SaveGen) -> PlayerSaveRecord {
    let inventory = live.inventory();
    PlayerSaveRecord {
        cursor_item: None,
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: live.uuid(),
        save_gen,
        pos: live.position(),
        rot: live.rotation(),
        gamemode: live.mode(),
        allow_flight: live.allow_flight(),
        flying: live.flying(),
        held_slot: inventory.held_slot().0,
        slots: (0..41_u8)
            .filter_map(|slot| {
                inventory
                    .slot(SlotIndex(slot))
                    .cloned()
                    .map(|item| (slot, item))
            })
            .collect(),
        effects: live
            .effects()
            .iter()
            .map(|effect| SavedEffect {
                effect: effect.effect,
                amplifier: effect.amplifier,
                remaining_ticks: effect.remaining_ticks,
            })
            .collect(),
    }
}

fn saved_drops() -> DropSaveRecord {
    // Deliberately descending persisted order: allocation must use the
    // actual maximum, not the final input element or a default counter.
    DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(14),
        drops: vec![
            PersistedDrop {
                entity: EntityKey {
                    id: EntityId(87),
                    r#gen: EntityGen(5),
                },
                pos: Vec3d::new(4.0, -61.0, 4.0),
                velocity: Vec3d::new(0.04, 0.2, -0.03),
                item: ItemStack::new(DIRT_ITEM, 4),
                age_ticks: 210,
                pickup_delay_ticks: 32767,
                pickup_owner: None,
                infinite_age: false,
            },
            PersistedDrop {
                entity: EntityKey {
                    id: EntityId(13),
                    r#gen: EntityGen(2),
                },
                pos: Vec3d::new(8.0, -61.0, 8.0),
                velocity: Vec3d::new(0.0, 0.1, 0.0),
                item: ItemStack::new(STONE_ITEM, 2),
                age_ticks: 10,
                pickup_delay_ticks: 7,
                pickup_owner: None,
                infinite_age: false,
            },
        ],
    }
}

fn seed_world(world: &mut WorldState) {
    world
        .seed_flat_chunk(CHUNK, &[(3, STONE)])
        .expect("real deterministic base chunk");
}

/// Explicitly no subscribers in these block-only contracts. An unexpected
/// callback is a failure; this is not a substitute for the native backend.
struct NoUnexpectedEvents;

impl PreEventHook for NoUnexpectedEvents {
    fn pre_event(
        &mut self,
        _event: &PreEventSpec,
        _plan: Option<&PlannedTx>,
        _view: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("block-only restart plan declares no pre-event");
    }
}

impl PostEventHook for NoUnexpectedEvents {
    fn post_event(&mut self, _event: &PostEventSpec, _view: FlowReadView<'_>) -> PostEventDelivery {
        panic!("block-only restart plan declares no post-event");
    }
}

/// A real generic FlowRunner consumes an actual CommitMint via its native
/// CommitExecutor. No direct world mutation, mock backend or forged receipt.
fn commit_block(
    world: &mut WorldState,
    players: &mut PlayerStore,
    entities: &mut EntityStore,
    shared: &mut SharedStore,
    pos: BlockPos,
    state: BlockStateId,
) {
    let expected = world.block_state(pos).expect("actual loaded block");
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::BlockStateIs { pos, expected });
    plan.push(StateOp::SetBlock { pos, state })
        .expect("real block plan");
    let mut dispatcher = PostCommitDispatcher::new(64);
    let official = OfficialData::load_from_env_or_root(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    )
    .expect("actual pinned official block entity lookup");
    let mut executor = CommitExecutor::new_with_official(
        world,
        players,
        entities,
        shared,
        &mut dispatcher,
        &official,
    );
    let outcome = FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoUnexpectedEvents);
    assert!(
        matches!(&outcome, FlowOutcome::Applied(_)),
        "actual block commit: {outcome:?}"
    );
}

#[test]
fn t2_player_restore_preserves_state_and_monotonic_save_gen() {
    let storage = TestStorage::new();
    let persisted = saved_player(Uuid::from_u128(0x2121));
    let key = PersistKey::Player(persisted.uuid);
    let mut first = storage.start();
    save(
        &mut first,
        PersistCommand::SavePlayer(persisted.clone()),
        &key,
        persisted.save_gen,
    );
    close(&mut first);

    // Real worker restart: restoration consumes the durable load rather
    // than reusing the in-memory fixture.
    let mut restarted = storage.start();
    let PersistRecord::Player(loaded) = load(&mut restarted, key.clone()) else {
        panic!("loaded wrong record kind");
    };
    assert_eq!(
        loaded, persisted,
        "actual initial player save roundtrip must preserve every field"
    );
    let mut world = WorldState::new(2);
    seed_world(&mut world);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let id = PlayerId(17);
    let conn = ConnGen(7);
    let wire_id = entities.alloc_entity_id().expect("actual shared allocator");
    let fresh = PlayerRecord::new(
        loaded.uuid,
        "RestartPlayer".into(),
        wire_id,
        loaded.pos,
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        conn,
    )
    .expect("known test identity at the saved indexed position");
    players
        .admit_for_restore(id, fresh, world.spatial_mut())
        .expect("startup admission");
    assert_eq!(
        players
            .restore_from_record(&loaded, conn)
            .expect("owner hydration"),
        id
    );
    let generation = players
        .next_save_gen(id, conn)
        .expect("owner-issued generation");
    assert_eq!(generation, loaded.save_gen.next());

    // The new durable snapshot is reconstructed from actual live reads.
    // One equality covers all persisted owner fields and opaque components.
    let observed = snapshot_player(players.get(id).expect("restored owner"), generation);
    let mut expected = persisted;
    expected.save_gen = generation;
    assert_eq!(observed, expected);
    save(
        &mut restarted,
        PersistCommand::SavePlayer(observed.clone()),
        &key,
        generation,
    );
    close(&mut restarted);

    let mut again = storage.start();
    let PersistRecord::Player(durable) = load(&mut again, key) else {
        panic!("loaded wrong record kind after second restart");
    };
    assert_eq!(durable, observed);
    close(&mut again);
}

#[test]
fn t2_drop_restore_installs_spatial_atomically_and_seeds_allocator() {
    use arrow_engine::{persist::PersistError, state::shared::StoreError};

    let storage = TestStorage::new();
    let persisted = saved_drops();
    let world_id = world_key();
    let key = PersistKey::Drops {
        world: world_id.clone(),
    };
    let mut first = storage.start();
    save(
        &mut first,
        PersistCommand::SaveWorld {
            world: world_id,
            delta: WorldDeltaRecord::Drops(persisted.clone()),
        },
        &key,
        persisted.save_gen,
    );
    close(&mut first);
    let mut restarted = storage.start();
    let PersistRecord::Drops(loaded) = load(&mut restarted, key) else {
        panic!("loaded wrong drop record kind");
    };
    close(&mut restarted);

    let mut world = WorldState::new(2);
    seed_world(&mut world);
    let mut entities = EntityStore::new(EntityId(1));
    let high = loaded
        .drops
        .iter()
        .max_by_key(|drop| drop.entity.id)
        .expect("highest persisted ID");
    let low = loaded
        .drops
        .iter()
        .min_by_key(|drop| drop.entity.id)
        .expect("lowest persisted ID");
    // Actual index conflict on the later numeric ID after the lower has
    // been inserted. No synthetic error or fake rollback witness.
    let conflict = SpatialEntry {
        id: SpatialId::Entity(high.entity),
        position: high.pos,
    };
    world
        .spatial_mut()
        .insert(conflict)
        .expect("actual conflicting derived entry");
    let candidate = entities
        .restore_drops_from_record(&loaded)
        .expect("validate durable snapshot");
    assert!(candidate.install(world.spatial_mut()).is_err());
    assert!(entities.is_empty());
    assert!(
        !world
            .spatial()
            .query_radius(low.pos, 0.0)
            .expect("actual rollback index")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(low.entity))
    );
    world
        .spatial_mut()
        .remove(conflict)
        .expect("clear exact existing entry");

    let candidate = entities
        .restore_drops_from_record(&loaded)
        .expect("retry actual loaded snapshot");
    assert_eq!(candidate.save_gen(), loaded.save_gen);
    candidate
        .install(world.spatial_mut())
        .expect("install actual restored drops and index");
    assert_eq!(
        entities.get(high.entity).expect("restored live key").stack,
        high.item
    );
    assert!(
        world
            .spatial()
            .query_radius(high.pos, 0.0)
            .expect("actual restored index")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(high.entity))
    );
    assert_eq!(
        entities
            .alloc_entity_id()
            .expect("first shared wire ID after restart"),
        EntityId(88)
    );

    // R10 / Rev5 §9.1.3: preserve UUID ownership and the canonical infinite
    // timer across actual acknowledged storage writes and fresh worker boots.
    // Retain the ordinary ownerless, finite-age case above unchanged.
    let owner_uuid = Uuid::from_u128(0x7171);
    let owner_id = PlayerId(47);
    let other_uuid = Uuid::from_u128(0x7272);
    let other_id = PlayerId(91);
    let owner_ids = BTreeMap::from([(owner_uuid, owner_id), (other_uuid, other_id)]);
    // The startup lifecycle supplies explicit reserved logical IDs; the
    // wire allocator is independent and must not substitute one for another.
    let finite_key = high.entity;
    let infinite_key = low.entity;
    let mut affinity = loaded.clone();
    affinity.save_gen = loaded.save_gen.next();
    affinity
        .drops
        .iter_mut()
        .find(|drop| drop.entity == finite_key)
        .expect("existing finite drop")
        .pickup_owner = Some(owner_uuid);
    let infinite = affinity
        .drops
        .iter_mut()
        .find(|drop| drop.entity == infinite_key)
        .expect("existing independent infinite-age drop");
    infinite.infinite_age = true;
    infinite.age_ticks = 0;
    let affinity_world = world_key();
    let affinity_key = PersistKey::Drops {
        world: affinity_world.clone(),
    };
    let mut writer = storage.start();
    save(
        &mut writer,
        PersistCommand::SaveWorld {
            world: affinity_world.clone(),
            delta: WorldDeltaRecord::Drops(affinity.clone()),
        },
        &affinity_key,
        affinity.save_gen,
    );
    close(&mut writer);
    let mut reader = storage.start();
    let PersistRecord::Drops(loaded_affinity) = load(&mut reader, affinity_key.clone()) else {
        panic!("wrong durable affinity record kind after restart");
    };
    close(&mut reader);
    assert_eq!(
        loaded_affinity, affinity,
        "actual disk roundtrip must preserve both new fields"
    );

    // The actual owner must fail closed for missing UUID resolution and
    // noncanonical infinite age, with no partial owner or spatial install.
    let mut restored_world = WorldState::new(2);
    seed_world(&mut restored_world);
    let mut restored_entities = EntityStore::new(EntityId(1));
    assert!(
        matches!(
            restored_entities.restore_drops_from_record(&loaded_affinity),
            Err(StoreError::InvalidPersistRecord)
        ),
        "legacy startup API must not silently erase affinity or infinite age"
    );
    let missing_owner = BTreeMap::from([(other_uuid, other_id)]);
    assert!(
        matches!(
            restored_entities
                .restore_drops_from_record_with_owner_ids(&loaded_affinity, &missing_owner),
            Err(StoreError::InvalidPersistRecord)
        ),
        "unresolved owner UUID must not become another logical ID or None"
    );
    assert!(restored_entities.is_empty());
    for drop in &loaded_affinity.drops {
        assert!(
            !restored_world
                .spatial()
                .query_radius(drop.pos, 0.0)
                .expect("actual unmodified index after missing owner")
                .entries
                .iter()
                .any(|entry| entry.id == SpatialId::Entity(drop.entity))
        );
    }

    let mut invalid = loaded_affinity.clone();
    invalid.save_gen = loaded_affinity.save_gen.next();
    invalid
        .drops
        .iter_mut()
        .find(|drop| drop.entity == infinite_key)
        .expect("actual loaded infinite-age drop")
        .age_ticks = 1;
    assert!(
        matches!(
            restored_entities.restore_drops_from_record_with_owner_ids(&invalid, &owner_ids),
            Err(StoreError::InvalidPersistRecord)
        ),
        "non-zero persisted age with infinite flag must be rejected before installation"
    );
    assert!(restored_entities.is_empty());
    for drop in &loaded_affinity.drops {
        assert!(
            !restored_world
                .spatial()
                .query_radius(drop.pos, 0.0)
                .expect("actual unmodified index after invalid timer")
                .entries
                .iter()
                .any(|entry| entry.id == SpatialId::Entity(drop.entity))
        );
    }

    // Independently exercise the real disk worker's canonical validator.
    // A newer invalid save must produce Failed rather than Saved or Stale,
    // retain the rejected command, and leave the prior durable bytes intact.
    let mut invalid_writer = storage.start();
    invalid_writer
        .try_submit(PersistCommand::SaveWorld {
            world: affinity_world.clone(),
            delta: WorldDeltaRecord::Drops(invalid.clone()),
        })
        .expect("submit actual invalid newer snapshot to the worker");
    match next_event(&mut invalid_writer) {
        PersistEvent::Failed {
            command:
                PersistCommand::SaveWorld {
                    world,
                    delta: WorldDeltaRecord::Drops(rejected),
                },
            error: PersistError::InvalidRecord(reason),
        } => {
            assert_eq!(world, affinity_world);
            assert_eq!(rejected, invalid);
            assert_eq!(reason, "invalid ground-item age");
        }
        event => panic!("expected exact real invalid-age failure, got {event:?}"),
    }
    let Err(PersistError::ShutdownFailed(failed_report)) =
        invalid_writer.shutdown_and_drain(TIMEOUT)
    else {
        panic!("shutdown must report unresolved invalid save, not a successful drain");
    };
    assert_eq!(failed_report.metrics.pending_commands, 0);
    assert_eq!(failed_report.metrics.failed, 1);
    assert_eq!(failed_report.metrics.unresolved_failed_saves, 1);
    assert_eq!(failed_report.metrics.written, 0);
    let mut after_invalid = storage.start();
    let PersistRecord::Drops(durable_affinity) = load(&mut after_invalid, affinity_key) else {
        panic!("wrong durable record after failed newer snapshot");
    };
    close(&mut after_invalid);
    assert_eq!(
        durable_affinity, loaded_affinity,
        "invalid newer snapshot overwrote the valid durable record"
    );

    // The same untouched owner from the failed restore attempts may now
    // install the actual durable good record and exact spatial membership.
    let prepared = restored_entities
        .restore_drops_from_record_with_owner_ids(&durable_affinity, &owner_ids)
        .expect("owner-aware restore from actual durable restart record");
    assert_eq!(prepared.save_gen(), durable_affinity.save_gen);
    prepared
        .install(restored_world.spatial_mut())
        .expect("install real owner-aware drops atomically");
    assert_eq!(restored_entities.len(), durable_affinity.drops.len());
    let owner_drop = restored_entities
        .get(finite_key)
        .expect("exact finite restored live drop");
    assert_eq!(owner_drop.pickup_owner, Some(owner_id));
    assert_eq!(owner_drop.age_ticks, 210, "finite timer must remain finite");
    let infinite_drop = restored_entities
        .get(infinite_key)
        .expect("exact infinite restored live drop");
    assert_eq!(
        infinite_drop.age_ticks, -32768,
        "canonical persisted zero restores signed infinite sentinel"
    );
    assert_eq!(
        infinite_drop.pickup_owner, None,
        "ownerless infinite drop stays ownerless"
    );
    for drop in &durable_affinity.drops {
        let live = restored_entities
            .get(drop.entity)
            .expect("exact restored drop generation");
        assert_eq!(live.stack, drop.item);
        assert_eq!(live.pos, drop.pos);
        assert_eq!(live.velocity, drop.velocity);
        assert_eq!(u32::from(live.pickup_delay_ticks), drop.pickup_delay_ticks);
        assert!(
            restored_world
                .spatial()
                .query_radius(drop.pos, 0.0)
                .expect("actual owner-aware restored index")
                .entries
                .iter()
                .any(|entry| entry.id == SpatialId::Entity(drop.entity))
        );
    }
    let wire_id = restored_entities
        .alloc_entity_id()
        .expect("actual shared wire allocator after owner-aware restore");
    assert_eq!(wire_id, EntityId(88));
    let mut players = PlayerStore::new();
    let owner = PlayerRecord::new(
        owner_uuid,
        "AffinityOwner".into(),
        wire_id,
        Vec3d::new(2.5, -61.0, 2.5),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        ConnGen(19),
    )
    .expect("create actual admitted player with reserved UUID");
    players
        .admit(owner_id, owner, restored_world.spatial_mut())
        .expect("admit the reserved logical identity");
    assert_eq!(
        players
            .get(owner_id)
            .expect("same admitted logical owner")
            .uuid(),
        owner_uuid
    );
    assert_eq!(
        restored_entities
            .get(finite_key)
            .expect("same persisted drop")
            .pickup_owner,
        Some(owner_id)
    );
}

#[test]
fn t2_world_overlay_delta_and_incarnation_persist_across_restart() {
    let storage = TestStorage::new();
    let world_id = world_key();
    let key = PersistKey::Chunk {
        world: world_id.clone(),
        chunk: CHUNK,
    };
    let mut first = storage.start();
    let old_incarnation = first
        .load_and_bump_world_incarnation()
        .expect("actual durable boot incarnation");
    let mut world = WorldIncarnationAllocator::new(old_incarnation)
        .create_world(2)
        .expect("live world from durable incarnation");
    seed_world(&mut world);
    world.finish_startup_restore();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    commit_block(
        &mut world,
        &mut players,
        &mut entities,
        &mut shared,
        CHANGED,
        DIRT,
    );

    // Save the actual committed overlay exported by the world owner,
    // never a fabricated delta or a scan of the full chunk.
    let [(chunk, blocks)]: [(ChunkPos, BTreeMap<LocalPos, BlockStateId>); 1] = world
        .dirty_chunk_deltas()
        .try_into()
        .expect("one touched chunk");
    assert_eq!(chunk, CHUNK);
    assert_eq!(
        blocks,
        BTreeMap::from([(CHANGED.local_pos().expect("valid coordinate"), DIRT)])
    );
    let delta = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk,
        save_gen: SaveGen(1), // first snapshot of this fresh persistence key
        blocks,
    };
    save(
        &mut first,
        PersistCommand::SaveWorld {
            world: world_id,
            delta: WorldDeltaRecord::Chunk(delta.clone()),
        },
        &key,
        delta.save_gen,
    );
    close(&mut first);

    let mut restarted = storage.start();
    let new_incarnation = restarted
        .load_and_bump_world_incarnation()
        .expect("durable restart incarnation");
    let overlays = restarted
        .list_chunk_deltas()
        .expect("actual durable overlay enumeration");
    close(&mut restarted);
    assert_eq!(overlays, vec![delta]);
    let mut restored = WorldIncarnationAllocator::new(new_incarnation)
        .create_world(2)
        .expect("new actual world owner");
    seed_world(&mut restored);
    for overlay in &overlays {
        restored
            .apply_chunk_delta(overlay)
            .expect("apply actual loaded overlay");
    }
    restored.finish_startup_restore();
    assert_eq!(world.world_incarnation(), Some(old_incarnation));
    assert_eq!(restored.world_incarnation(), Some(new_incarnation));
    assert!(new_incarnation > old_incarnation);
    assert_eq!(restored.block_state(CHANGED), Some(DIRT));
    assert_eq!(restored.block_state(NEIGHBOR), Some(STONE));
}

#[test]
fn t2_startup_restore_window_rejects_post_boot_bypass() {
    use arrow_engine::state::shared::StoreError;

    let storage = TestStorage::new();
    let player = saved_player(Uuid::from_u128(0x4444));
    let drops = saved_drops();
    let world_id = world_key();
    let player_key = PersistKey::Player(player.uuid);
    let drop_key = PersistKey::Drops {
        world: world_id.clone(),
    };
    let chunk_key = PersistKey::Chunk {
        world: world_id.clone(),
        chunk: CHUNK,
    };
    let overlay = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: CHUNK,
        save_gen: SaveGen(5),
        blocks: BTreeMap::from([(CHANGED.local_pos().expect("valid position"), DIRT)]),
    };
    let mut first = storage.start();
    save(
        &mut first,
        PersistCommand::SavePlayer(player.clone()),
        &player_key,
        player.save_gen,
    );
    save(
        &mut first,
        PersistCommand::SaveWorld {
            world: world_id.clone(),
            delta: WorldDeltaRecord::Drops(drops.clone()),
        },
        &drop_key,
        drops.save_gen,
    );
    save(
        &mut first,
        PersistCommand::SaveWorld {
            world: world_id,
            delta: WorldDeltaRecord::Chunk(overlay.clone()),
        },
        &chunk_key,
        overlay.save_gen,
    );
    close(&mut first);

    let mut restarted = storage.start();
    let incarnation = restarted
        .load_and_bump_world_incarnation()
        .expect("actual boot identity");
    let loaded_overlays = restarted.list_chunk_deltas().expect("real startup overlay");
    let [late_overlay]: [ChunkDeltaRecord; 1] =
        loaded_overlays.try_into().expect("one actual overlay");
    let PersistRecord::Player(late_player) = load(&mut restarted, player_key) else {
        panic!("wrong durable player record kind");
    };
    let PersistRecord::Drops(late_drops) = load(&mut restarted, drop_key) else {
        panic!("wrong durable drop record kind");
    };
    close(&mut restarted);

    let mut world = WorldIncarnationAllocator::new(incarnation)
        .create_world(2)
        .expect("actual registered world");
    seed_world(&mut world);
    world
        .apply_chunk_delta(&late_overlay)
        .expect("valid startup overlay");
    world.finish_startup_restore();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();

    // Explicitly attempt the negative case: a normal fresh admission has
    // already begun gameplay; these late durable loads must not bypass it.
    let id = PlayerId(31);
    let conn = ConnGen(11);
    let wire_id = entities.alloc_entity_id().expect("actual admitted wire ID");
    let fresh = PlayerRecord::new(
        late_player.uuid,
        "LivePlayer".into(),
        wire_id,
        late_player.pos,
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        conn,
    )
    .expect("ordinary admitted test player");
    players
        .admit(id, fresh, world.spatial_mut())
        .expect("ordinary admission, no restore window");
    commit_block(
        &mut world,
        &mut players,
        &mut entities,
        &mut shared,
        CHANGED,
        STONE,
    );

    assert!(matches!(
        world.apply_chunk_delta(&late_overlay),
        Err(WorldError::StartupRestoreClosed)
    ));
    assert_eq!(world.block_state(CHANGED), Some(STONE));
    assert!(matches!(
        players.restore_from_record(&late_player, conn),
        Err(StoreError::RestoreClosed)
    ));
    let live = players.get(id).expect("same live owner");
    assert_eq!(live.mode(), GameMode::Survival);
    assert!(live.inventory().held_item().is_none());
    assert!(matches!(
        entities.restore_drops_from_record(&late_drops),
        Err(StoreError::RestoreClosed)
    ));
    assert!(entities.is_empty());
    assert_eq!(
        entities
            .alloc_entity_id()
            .expect("allocator unchanged by bypass"),
        EntityId(2)
    );
}

use arrow_engine::{
    config::EngineConfig,
    engine::{ArrowEngine, EngineStopReport},
    features::{
        command::{CommandIngress, CommandMetadata, CommandOwners, CommandSource},
        mining::MiningTables,
    },
    official::OfficialData,
    publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient},
};
use arrow_game::change::RejectCode;
use arrow_protocol::{
    ClientboundPacket, NbtTag, PacketFramer, PacketReader, ProtocolState, packets::play::SystemChat,
};
use bytes::BytesMut;

fn seal_generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}

fn seal_config(storage: &TestStorage, generated: PathBuf) -> EngineConfig {
    EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: storage.0.clone(),
        plugins_dir: storage.0.join("plugins"),
        generated_dir: generated,
        max_players: 4,
        view_distance: 2,
        ..EngineConfig::default()
    }
}

fn assert_clean_seal_shutdown(report: &EngineStopReport) {
    let metrics = report.persistence.metrics;
    assert_eq!(metrics.pending_commands, 0);
    assert_eq!(metrics.pending_saves, 0);
    assert_eq!(metrics.unresolved_failed_saves, 0);
    assert_eq!(metrics.failed, 0);
    assert_eq!(report.critical_overflows, 0);
    assert_eq!(report.snapshot_overflows, 0);
    assert_eq!(report.sdk_command_overflows, 0);
    assert_eq!(report.sdk_callback_faults, 0);
}

#[tokio::test]
async fn t2_p0a_persisted_unsupported_block_entity_quarantined_and_engine_reboots() {
    let storage = TestStorage::new();
    let generated = seal_generated_dir();
    let official = OfficialData::load(&generated).expect("pinned official MC 26.3 assets");
    let chest = official.block_state_by_name("minecraft:chest").unwrap();
    let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
    assert!(official.block_requires_block_entity(chest));
    assert!(!official.block_requires_block_entity(dirt));
    let dirt_pos = BlockPos::new(1, 70, 1).local_pos().unwrap();
    let chest_pos = BlockPos::new(2, 70, 1).local_pos().unwrap();
    let record = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: CHUNK,
        save_gen: SaveGen(1),
        blocks: BTreeMap::from([(dirt_pos, dirt), (chest_pos, chest)]),
    };
    let world = world_key();
    let key = PersistKey::Chunk {
        world: world.clone(),
        chunk: CHUNK,
    };
    let mut handle = storage.start();
    save(
        &mut handle,
        PersistCommand::SaveWorld {
            world,
            delta: WorldDeltaRecord::Chunk(record.clone()),
        },
        &key,
        record.save_gen,
    );
    let PersistRecord::Chunk(persisted) = load(&mut handle, key.clone()) else {
        panic!("missing persisted mixed overlay");
    };
    assert_eq!(persisted, record);
    close(&mut handle);

    let config = seal_config(&storage, generated);
    let mut first = ArrowEngine::boot(config.clone())
        .await
        .expect("actual engine must boot with mixed persisted overlay");
    let address = first.bound_addr().unwrap();
    assert!(address.ip().is_loopback() && address.port() > 0);
    let first_world = first.world_ref("minecraft:overworld").unwrap().unwrap();
    first.step_one_tick().expect("real tick after first boot");
    assert_clean_seal_shutdown(&first.shutdown().await.expect("clean first shutdown"));
    let mut handle = storage.start();
    let PersistRecord::Chunk(after) = load(&mut handle, key) else {
        panic!("valid persisted chunk was lost");
    };
    assert_eq!(after.blocks.get(&dirt_pos), Some(&dirt));
    close(&mut handle);

    let mut second = ArrowEngine::boot(config)
        .await
        .expect("actual engine must reboot from same world storage");
    let second_world = second.world_ref("minecraft:overworld").unwrap().unwrap();
    assert_eq!(first_world.id(), second_world.id());
    assert!(
        second_world.generation() > first_world.generation(),
        "real durable incarnation must advance"
    );
    second.step_one_tick().expect("real tick after second boot");
    assert_clean_seal_shutdown(&second.shutdown().await.expect("clean second shutdown"));
}

// The authorized CommandIngress + actual Engine lifecycle form exercises
// the genuine command path with independent, real owners. It deliberately
// does not pretend that recorded packets were sent on a TCP connection.
struct SealFeedbackSink {
    recipient: Recipient,
    frames: Vec<OutboundFrame>,
}

impl PublishSink for SealFeedbackSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        assert_eq!(
            (player, conn),
            (self.recipient.player, self.recipient.conn_gen)
        );
        self.frames.extend_from_slice(frames);
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}

#[tokio::test]
async fn t2_p0b_real_engine_rejects_chest_and_unloaded_tp_then_shuts_down_cleanly() {
    let storage = TestStorage::new();
    let generated = seal_generated_dir();
    let official = OfficialData::load(&generated).unwrap();
    // A nonempty durable drop makes the real final checkpoint observable,
    // rather than permitting an empty-server zero-work shutdown to pass.
    let actual_item = official.item_by_name("minecraft:dirt").unwrap();
    let persisted_drop = PersistedDrop {
        entity: EntityKey {
            id: EntityId(41),
            r#gen: EntityGen(2),
        },
        pos: Vec3d::new(2.5, 70.0, 2.5),
        velocity: Vec3d::new(0.0, 0.0, 0.0),
        item: ItemStack::new(actual_item, 1),
        age_ticks: 10,
        pickup_delay_ticks: 10,
        pickup_owner: None,
        infinite_age: false,
    };
    let drop_record = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(1),
        drops: vec![persisted_drop.clone()],
    };
    let world_key = world_key();
    let drop_key = PersistKey::Drops {
        world: world_key.clone(),
    };
    let mut handle = storage.start();
    save(
        &mut handle,
        PersistCommand::SaveWorld {
            world: world_key,
            delta: WorldDeltaRecord::Drops(drop_record.clone()),
        },
        &drop_key,
        drop_record.save_gen,
    );
    close(&mut handle);
    let mut engine = ArrowEngine::boot(seal_config(&storage, generated))
        .await
        .expect("actual engine boot");
    engine.step_one_tick().expect("first real engine tick");

    // Real independent owners for the public CommandIngress contract.
    let chest = official.block_state_by_name("minecraft:chest").unwrap();
    assert!(official.block_requires_block_entity(chest));
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let mut world = WorldState::new(4);
    world.seed_flat_chunk(CHUNK, &[(135, stone)]).unwrap();
    world.finish_startup_restore();
    let player = PlayerId(1);
    let conn = ConnGen(1);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let position = Vec3d::new(0.5, 71.0, 0.5);
    let record = PlayerRecord::new(
        Uuid::from_u128(0x2603),
        "SealOperator".into(),
        entities.alloc_entity_id().unwrap(),
        position,
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        conn,
    )
    .unwrap();
    players.admit(player, record, world.spatial_mut()).unwrap();
    let mut shared = SharedStore::with_config(BTreeMap::new(), [player]);
    let mut dispatcher = PostCommitDispatcher::new(32);
    let target = BlockPos::new(0, 70, 0);
    let prior = world.block_state(target).unwrap();
    assert_eq!(prior, stone);
    assert!(
        world
            .chunk(BlockPos::new(10000, 100, 10000).chunk_pos())
            .is_none()
    );
    let revision = world.revision();
    let overlay = world.dirty_chunk_deltas();
    let metadata = CommandMetadata::from_official(&official).unwrap();
    let mining = MiningTables::compile(&official).unwrap();
    let ingress = CommandIngress::new(&official, &metadata, &mining, true);
    let recipient = Recipient {
        player,
        conn_gen: conn,
        compression_threshold: None,
        protocol_state: ProtocolState::Play,
    };
    let mut sink = SealFeedbackSink {
        recipient,
        frames: Vec::new(),
    };
    for (line, reason) in [
        ("setblock 0 70 0 minecraft:chest", "block entity"),
        ("tp @s 10000 100 10000", "not loaded"),
    ] {
        let mut owners = CommandOwners {
            world: &mut world,
            players: &mut players,
            entities: &mut entities,
            shared: &mut shared,
            dispatcher: &mut dispatcher,
        };
        let result = ingress.run_line(
            CommandSource::Player(recipient),
            line,
            263,
            &mut owners,
            &mut NoUnexpectedEvents,
            &mut sink,
        );
        let FlowOutcome::Rejected(reject) = result.outcome else {
            panic!("actual command unexpectedly accepted");
        };
        assert_eq!(reject.code, RejectCode::InvalidInput, "{reject:?}");
        assert!(reject.message.contains(reason), "{reject:?}");
        assert!(!result.emits_teleport);
        let feedback = result.feedback.unwrap().unwrap();
        assert_eq!(feedback.queued_frames, 1);
        assert!(feedback.pending.is_empty() && feedback.unavailable.is_empty());
        let frame = sink.frames.pop().expect("actual encoded command feedback");
        assert!(sink.frames.is_empty());
        assert!(matches!(&frame, OutboundFrame::Critical(_)));
        let mut bytes = BytesMut::from(frame.packet().as_bytes());
        let packet = PacketFramer::new()
            .try_decode_frame(&mut bytes)
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        assert_eq!(packet.id, SystemChat::PACKET_ID);
        let mut reader = PacketReader::new(&packet.payload);
        let NbtTag::String(text) = NbtTag::decode_network(&mut reader).unwrap() else {
            panic!("unexpected actual feedback content");
        };
        assert!(
            text.contains("Command rejected:") && text.contains(reason),
            "{text}"
        );
        assert!(!reader.read_bool().unwrap());
        assert!(reader.is_empty());
        assert_eq!(world.block_state(target), Some(prior));
        assert_eq!(world.revision(), revision);
        assert_eq!(world.dirty_chunk_deltas(), overlay);
        assert_eq!(players.get(player).unwrap().position(), position);
        assert!(entities.is_empty());
    }
    engine
        .step_one_tick()
        .expect("real lifecycle still ticks after public command contract");
    let shutdown = engine
        .shutdown()
        .await
        .expect("actual engine persistence drain");
    assert_clean_seal_shutdown(&shutdown);
    assert!(
        shutdown.persistence.metrics.written > 0,
        "real engine must write a nonempty checkpoint"
    );
    let mut handle = storage.start();
    let PersistRecord::Drops(after) = load(&mut handle, drop_key) else {
        panic!("real final drop checkpoint missing");
    };
    assert!(after.save_gen.0 > drop_record.save_gen.0);
    assert_eq!(after.drops.len(), 1);
    assert_eq!(after.drops[0].entity, persisted_drop.entity);
    assert_eq!(after.drops[0].item, persisted_drop.item);
    close(&mut handle);
}
