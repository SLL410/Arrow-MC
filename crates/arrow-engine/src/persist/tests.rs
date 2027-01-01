use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use arrow_game::{
    item::{ComponentPatchEntry, ItemStack},
    types::{
        BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey, GameMode, ItemId, LocalPos,
        MobEffectId, Rotation, SaveGen, Vec3d,
    },
};
use serde_json::json;
use uuid::Uuid;

use super::*;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

// Unique, actual on-disk store; cleanup never targets a shared or production root.
struct TestStorage(PathBuf);

impl TestStorage {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-v5-persist-test-{}", Uuid::new_v4()));
        fs::create_dir(&root).expect("create exclusive temporary storage");
        Self(root)
    }

    fn start(&self, capacity: usize) -> PersistHandle {
        PersistHandle::start(self.0.clone(), capacity).expect("start actual persistence worker")
    }
}

impl Drop for TestStorage {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("temporary persistence store cleanup failed: {error}");
        }
    }
}

fn stack() -> ItemStack {
    // T2 storage fixture, not an official registry or gameplay-parity assertion.
    let mut item = ItemStack::new(ItemId(17), 2);
    item.components.damage = ComponentPatchEntry::Add(3);
    item.components.max_damage = ComponentPatchEntry::Inherit;
    item.components.unbreakable = ComponentPatchEntry::Remove;
    item.components.unknown_raw.insert(
        "test:unrecognized_component".to_owned(),
        json!({"opaque": ["a", {"preserve": true}, null], "revision": 7}),
    );
    item
}

fn player(uuid: Uuid, generation: u64) -> PlayerSaveRecord {
    PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid,
        save_gen: SaveGen(generation),
        pos: Vec3d {
            x: -28.125,
            y: 72.0,
            z: 101.5,
        },
        rot: Rotation {
            yaw: 125.5,
            pitch: -18.25,
        },
        gamemode: GameMode::Creative,
        allow_flight: true,
        flying: true,
        held_slot: 3,
        cursor_item: None,
        slots: BTreeMap::from([(3, stack()), (40, ItemStack::new(ItemId(27), 1))]),
        effects: vec![SavedEffect {
            effect: MobEffectId(2),
            amplifier: 1,
            remaining_ticks: 600,
        }],
    }
}

fn load_player(report: ShutdownReport, uuid: Uuid) -> PlayerSaveRecord {
    assert_eq!(report.metrics.pending_commands, 0);
    assert_eq!(report.metrics.failed, 0);
    assert_eq!(report.events.len(), 1);
    match report.events.into_iter().next().expect("one completion") {
        PersistEvent::Loaded {
            key: PersistKey::Player(actual_uuid),
            record: Some(PersistRecord::Player(record)),
        } => {
            assert_eq!(actual_uuid, uuid);
            record
        }
        event => panic!("expected real player load, got {event:?}"),
    }
}

#[test]
fn player_position_gamemode_inventory_flight_roundtrip_across_restart() {
    let storage = TestStorage::new();
    let uuid = Uuid::from_u128(0xabc);
    let expected = player(uuid, 1);

    let mut first = storage.start(4);
    first
        .try_submit(PersistCommand::SavePlayer(expected.clone()))
        .unwrap();
    let saved = first.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(saved.metrics.written, 1);
    assert_eq!(saved.metrics.pending_saves, 0);
    assert!(matches!(
        saved.events.as_slice(),
        [PersistEvent::Saved { key: PersistKey::Player(id), generation: SaveGen(1) }] if *id == uuid
    ));
    drop(first);

    let mut second = storage.start(4);
    second
        .try_submit(PersistCommand::Load(PersistKey::Player(uuid)))
        .unwrap();
    let actual = load_player(second.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap(), uuid);
    // Includes every stored field and the nested opaque component value.
    assert_eq!(actual, expected);
    assert!(actual.flying && actual.allow_flight);
    assert_eq!(actual.gamemode, GameMode::Creative);
    assert_eq!(
        actual
            .slots
            .get(&3)
            .unwrap()
            .components
            .unknown_raw
            .get("test:unrecognized_component"),
        expected
            .slots
            .get(&3)
            .unwrap()
            .components
            .unknown_raw
            .get("test:unrecognized_component")
    );
}

// The coupled WAL requires durable directory sync.
#[cfg(unix)]
#[test]
fn coupled_worker_three_hundred_player_snapshots_roundtrip() {
    let storage = TestStorage::new();
    let expected: Vec<_> = (1..=300_u128)
        .map(|n| {
            let mut record = player(Uuid::from_u128(n), 1);
            record.pos.x = n as f64;
            if n == 1 {
                record.cursor_item = Some(Box::new(stack()));
                record.schema_version = PlayerSaveRecord::CURSOR_VERSION;
            }
            record
        })
        .collect();
    let generations: Vec<_> = expected
        .iter()
        .map(|record| (PersistKey::Player(record.uuid), record.save_gen))
        .collect();
    let ops = expected
        .iter()
        .cloned()
        .map(CoupledSaveOp::Player)
        .collect();

    let mut first = storage.start(4);
    first
        .try_submit(PersistCommand::SaveCoupled { tx_id: 1, ops })
        .unwrap();
    let report = first.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(report.metrics.accepted, 1);
    assert_eq!(report.metrics.completed, 1);
    assert_eq!(report.metrics.failed, 0);
    assert_eq!(report.metrics.pending_commands, 0);
    assert_eq!(report.metrics.pending_saves, 0);
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::CoupledSaved { tx_id: 1, generations: actual }]
            if actual == &generations));
    drop(first);

    // The command bound is independent of the 300 owners in one epoch.
    // On restart, load and compare every owner, not merely a receipt count.
    let mut restarted = storage.start(300);
    for record in &expected {
        restarted
            .try_submit(PersistCommand::Load(PersistKey::Player(record.uuid)))
            .unwrap();
    }
    let restored = restarted.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(restored.metrics.loaded, 300);
    assert_eq!(restored.metrics.failed, 0);
    assert_eq!(restored.metrics.pending_commands, 0);
    assert_eq!(restored.events.len(), expected.len());
    for (event, wanted) in restored.events.into_iter().zip(expected) {
        match event {
            PersistEvent::Loaded {
                key: PersistKey::Player(uuid),
                record: Some(PersistRecord::Player(actual)),
            } => {
                assert_eq!(uuid, wanted.uuid);
                assert_eq!(actual, wanted);
            }
            other => panic!("missing exact coupled checkpoint owner: {other:?}"),
        }
    }
}

#[test]
fn cursor_checkpoint_roundtrip_restores_owner_and_fences_stale_generation() {
    use crate::state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        world::SpatialCellGrid,
    };
    use arrow_game::{
        item::{InventoryRead, SlotIndex},
        types::{ConnGen, PlayerId},
    };

    let storage = TestStorage::new();
    let uuid = Uuid::from_u128(0xc0ffee);
    let mut cursor = stack();
    cursor.item = ItemId(71);
    cursor.count = 7;
    let mut expected = player(uuid, 5);
    expected.schema_version = PlayerSaveRecord::CURSOR_VERSION;
    expected.cursor_item = Some(Box::new(cursor.clone()));

    // Existing schema records without the new optional property remain readable.
    let mut legacy = serde_json::to_value(player(uuid, 1)).unwrap();
    legacy.as_object_mut().unwrap().remove("cursor_item");
    let legacy: PlayerSaveRecord = serde_json::from_value(legacy).unwrap();
    assert!(legacy.cursor_item.is_none());
    let mut malformed = expected.clone();
    malformed.cursor_item.as_mut().unwrap().count = 0;
    assert!(
        malformed.validate().is_err(),
        "zero-count cursor is not an empty cursor"
    );

    let mut first = storage.start(4);
    first
        .try_submit(PersistCommand::SavePlayer(expected.clone()))
        .unwrap();
    let saved = first.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(saved.metrics.failed, 0);
    assert_eq!(saved.metrics.written, 1);
    assert!(matches!(saved.events.as_slice(),
        [PersistEvent::Saved { key: PersistKey::Player(id), generation: SaveGen(5) }]
            if *id == uuid));
    drop(first);

    let mut stale = player(uuid, 3);
    stale.slots.clear();
    let mut restarted = storage.start(4);
    restarted
        .try_submit(PersistCommand::SavePlayer(stale))
        .unwrap();
    restarted
        .try_submit(PersistCommand::Load(PersistKey::Player(uuid)))
        .unwrap();
    let result = restarted.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(result.metrics.failed, 0);
    assert_eq!(
        (
            result.metrics.written,
            result.metrics.stale,
            result.metrics.loaded
        ),
        (0, 1, 1)
    );
    let [stale_event, loaded_event]: [PersistEvent; 2] = result.events.try_into().unwrap();
    assert!(matches!(stale_event, PersistEvent::Stale {
        key: PersistKey::Player(id), generation: SaveGen(3), newest_seen: SaveGen(5)
    } if id == uuid));
    let actual = match loaded_event {
        PersistEvent::Loaded {
            key: PersistKey::Player(id),
            record: Some(PersistRecord::Player(record)),
        } => {
            assert_eq!(id, uuid);
            record
        }
        other => panic!("expected actual cursor checkpoint: {other:?}"),
    };
    assert_eq!(actual, expected);

    // Restore the real loaded record into the actual owner at its saved pose.
    let player_id = PlayerId(17);
    let generation = ConnGen(9);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut spatial = SpatialCellGrid::new();
    let wire = entities.alloc_entity_id().unwrap();
    let admitted = PlayerRecord::new(
        uuid,
        "CursorCheckpoint".into(),
        wire,
        actual.pos,
        actual.rot,
        generation,
    )
    .unwrap();
    players
        .admit_for_restore(player_id, admitted, &mut spatial)
        .unwrap();
    assert!(players.restore_from_record(&actual, ConnGen(8)).is_err());
    assert_eq!(
        players.restore_from_record(&actual, generation).unwrap(),
        player_id
    );
    let restored = players.get(player_id).unwrap();
    assert_eq!(restored.cursor_item(), Some(&cursor));
    for index in 0..=40_u8 {
        assert_eq!(
            restored.inventory().slot(SlotIndex(index)),
            actual.slots.get(&index)
        );
    }
    assert_eq!(restored.save_gen(), SaveGen(5));
    assert_eq!(
        players.next_save_gen(player_id, generation).unwrap(),
        SaveGen(6)
    );
}

#[test]
fn block_deltas_and_ground_drops_roundtrip_across_restart() {
    let storage = TestStorage::new();
    let world = WorldStorageKey::new("minecraft:overworld").unwrap();
    let chunk = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: ChunkPos { x: -5, z: 8 },
        save_gen: SaveGen(7),
        blocks: BTreeMap::from([
            (
                LocalPos {
                    x: 0,
                    y: -64,
                    z: 15,
                },
                BlockStateId(0),
            ),
            (LocalPos { x: 14, y: 73, z: 3 }, BlockStateId(42)),
        ]),
    };
    let drops = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(11),
        drops: vec![PersistedDrop {
            entity: EntityKey {
                id: EntityId(31),
                r#gen: EntityGen(2),
            },
            pos: Vec3d {
                x: -71.75,
                y: 74.0,
                z: 132.5,
            },
            velocity: Vec3d {
                x: 0.125,
                y: -0.25,
                z: 0.0,
            },
            item: stack(),
            age_ticks: 49,
            pickup_delay_ticks: 5,
            pickup_owner: None,
            infinite_age: false,
        }],
    };

    let mut first = storage.start(4);
    first
        .try_submit(PersistCommand::SaveWorld {
            world: world.clone(),
            delta: WorldDeltaRecord::Chunk(chunk.clone()),
        })
        .unwrap();
    first
        .try_submit(PersistCommand::SaveWorld {
            world: world.clone(),
            delta: WorldDeltaRecord::Drops(drops.clone()),
        })
        .unwrap();
    let saved = first.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(saved.metrics.written, 2);
    assert_eq!(saved.metrics.pending_saves, 0);
    drop(first);

    let chunk_key = PersistKey::Chunk {
        world: world.clone(),
        chunk: chunk.chunk,
    };
    let drops_key = PersistKey::Drops {
        world: world.clone(),
    };
    let other_key = PersistKey::Chunk {
        world: WorldStorageKey::new("minecraft:the_nether").unwrap(),
        chunk: chunk.chunk,
    };
    let mut second = storage.start(4);
    second
        .try_submit(PersistCommand::Load(chunk_key.clone()))
        .unwrap();
    second
        .try_submit(PersistCommand::Load(drops_key.clone()))
        .unwrap();
    second
        .try_submit(PersistCommand::Load(other_key.clone()))
        .unwrap();
    let loaded = second.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(loaded.metrics.loaded, 3);
    let [chunk_event, drop_event, other_event]: [PersistEvent; 3] = loaded
        .events
        .try_into()
        .expect("three ordered load completions");
    match chunk_event {
        PersistEvent::Loaded {
            key,
            record: Some(PersistRecord::Chunk(actual)),
        } => {
            assert_eq!(key, chunk_key);
            assert_eq!(actual, chunk);
        }
        event => panic!("expected chunk record, got {event:?}"),
    }
    match drop_event {
        PersistEvent::Loaded {
            key,
            record: Some(PersistRecord::Drops(actual)),
        } => {
            assert_eq!(key, drops_key);
            assert_eq!(actual, drops);
        }
        event => panic!("expected drop record, got {event:?}"),
    }
    assert!(matches!(other_event, PersistEvent::Loaded { key, record: None } if key == other_key));
}

#[test]
fn out_of_order_savegen_never_overwrites_newer_snapshot_even_after_restart() {
    let storage = TestStorage::new();
    let uuid = Uuid::from_u128(0xdef);
    let newest = player(uuid, 5);
    let mut stale = player(uuid, 3);
    stale.pos.x = 9999.0; // visible difference if the stale save overwrites.
    stale.slots.clear();

    let mut first = storage.start(4);
    first
        .try_submit(PersistCommand::SavePlayer(newest.clone()))
        .unwrap();
    first
        .try_submit(PersistCommand::SavePlayer(stale.clone()))
        .unwrap();
    let saved = first.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!((saved.metrics.written, saved.metrics.stale), (1, 1));
    assert!(matches!(
        saved.events.as_slice(),
        [
            PersistEvent::Saved {
                generation: SaveGen(5),
                ..
            },
            PersistEvent::Stale {
                generation: SaveGen(3),
                newest_seen: SaveGen(5),
                ..
            },
        ]
    ));
    drop(first);

    // No in-memory watermark survives this restart. Disk must enforce generation 5.
    let mut second = storage.start(4);
    second
        .try_submit(PersistCommand::SavePlayer(stale))
        .unwrap();
    second
        .try_submit(PersistCommand::Load(PersistKey::Player(uuid)))
        .unwrap();
    let verified = second.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(
        (
            verified.metrics.written,
            verified.metrics.stale,
            verified.metrics.loaded
        ),
        (0, 1, 1)
    );
    let [stale_event, load_event]: [PersistEvent; 2] = verified.events.try_into().unwrap();
    assert!(matches!(
        stale_event,
        PersistEvent::Stale {
            generation: SaveGen(3),
            newest_seen: SaveGen(5),
            ..
        }
    ));
    assert!(
        matches!(load_event, PersistEvent::Loaded { record: Some(PersistRecord::Player(actual)), .. } if actual == newest)
    );
}

#[test]
fn shutdown_drains_all_pending_writes_with_bounded_full_completion_queue() {
    let storage = TestStorage::new();
    let mut handle = storage.start(1);
    let players = [
        player(Uuid::from_u128(1), 1),
        player(Uuid::from_u128(2), 1),
        player(Uuid::from_u128(3), 1),
    ];

    // Never drain completions during submission. The first result fills the
    // bounded completion channel, the second write can then wait behind it,
    // and the third occupies the command queue. Shutdown must drain both sides.
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    for record in &players {
        let mut cmd = PersistCommand::SavePlayer(record.clone());
        loop {
            match handle.try_submit(cmd) {
                Ok(()) => break,
                Err(SubmitError::Full(returned)) => {
                    cmd = *returned;
                    assert!(Instant::now() < deadline, "bounded queue made no progress");
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("unexpected command rejection: {error}"),
            }
        }
    }
    assert_eq!(handle.metrics().pending_saves, 3);
    let rejected = player(Uuid::from_u128(4), 1);
    assert!(matches!(
        handle.try_submit(PersistCommand::SavePlayer(rejected.clone())),
        Err(SubmitError::Full(command)) if matches!(command.as_ref(), PersistCommand::SavePlayer(actual) if actual == &rejected)
    ));
    let report = handle.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(report.metrics.accepted, 3);
    assert_eq!(report.metrics.completed, 3);
    assert_eq!(report.metrics.written, 3);
    assert_eq!(report.metrics.pending_saves, 0);
    assert_eq!(report.metrics.pending_commands, 0);
    assert!(report.metrics.queue_full > 0);
    assert_eq!(report.events.len(), 3);
    assert!(
        report
            .events
            .iter()
            .all(|event| matches!(event, PersistEvent::Saved { .. }))
    );

    let mut restarted = storage.start(4);
    for record in &players {
        restarted
            .try_submit(PersistCommand::Load(PersistKey::Player(record.uuid)))
            .unwrap();
    }
    restarted
        .try_submit(PersistCommand::Load(PersistKey::Player(rejected.uuid)))
        .unwrap();
    let restored = restarted.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(restored.metrics.loaded, 4);
    let mut events = restored.events.into_iter();
    for expected in players {
        assert!(matches!(events.next(), Some(PersistEvent::Loaded {
            record: Some(PersistRecord::Player(actual)), ..
        }) if actual == expected));
    }
    assert!(matches!(
        events.next(),
        Some(PersistEvent::Loaded { record: None, .. })
    ));
    assert!(events.next().is_none());
}

#[test]
fn persist_world_incarnation_is_monotonic_across_restarts() {
    let storage = TestStorage::new();
    let counter = storage.0.join("world_incarnation.json");
    let temp = counter.with_extension("json.tmp");
    for expected in 1..=3u64 {
        let mut handle = storage.start(4);
        assert_eq!(
            handle.load_and_bump_world_incarnation().unwrap().get(),
            expected
        );
        let durable: serde_json::Value =
            serde_json::from_slice(&fs::read(&counter).unwrap()).unwrap();
        assert_eq!(
            durable,
            json!({"schema_version": PERSIST_SCHEMA_VERSION, "world_incarnation": expected})
        );
        assert!(!temp.exists());
        let report = handle.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
        assert_eq!(report.metrics.accepted, 0);
        assert!(report.events.is_empty());
        drop(handle);
    }

    // An interrupted, unacknowledged temp snapshot must not be mistaken for
    // a committed allocation. The existing durable counter still determines next.
    fs::write(&temp, b"interrupted temp").unwrap();
    let mut restarted = storage.start(4);
    assert_eq!(
        restarted.load_and_bump_world_incarnation().unwrap().get(),
        4
    );
    assert!(!temp.exists());
    restarted.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    drop(restarted);

    // Corrupt/zero/unknown schema/overflow records must fail without replacing
    // the committed bytes or resetting to the initial incarnation.
    let bad = [
        b"{".to_vec(),
        serde_json::to_vec(
            &json!({"schema_version": PERSIST_SCHEMA_VERSION, "world_incarnation": 0}),
        )
        .unwrap(),
        serde_json::to_vec(
            &json!({"schema_version": PERSIST_SCHEMA_VERSION + 1, "world_incarnation": 4}),
        )
        .unwrap(),
        serde_json::to_vec(
            &json!({"schema_version": PERSIST_SCHEMA_VERSION, "world_incarnation": u64::MAX}),
        )
        .unwrap(),
    ];
    for invalid in bad {
        fs::write(&counter, &invalid).unwrap();
        let mut handle = storage.start(4);
        assert!(handle.load_and_bump_world_incarnation().is_err());
        assert_eq!(fs::read(&counter).unwrap(), invalid);
        assert!(!temp.exists());
        handle.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    }
}

#[test]
fn persist_list_chunk_deltas_returns_all_saved_overlays_deterministically() {
    let storage = TestStorage::new();
    let world = WorldStorageKey::new("minecraft:overworld").unwrap();
    let other_world = WorldStorageKey::new("minecraft:the_nether").unwrap();
    let mut handle = storage.start(8);
    assert!(handle.list_chunk_deltas().unwrap().is_empty());

    // Deliberately submit nonlexicographic coordinates and unique overlays
    // through the real normal worker save path.
    let coordinates = [(10, 0), (2, 10), (-3, 9), (2, -5)];
    let mut expected = Vec::new();
    for (index, (x, z)) in coordinates.into_iter().enumerate() {
        let record = ChunkDeltaRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            chunk: ChunkPos { x, z },
            save_gen: SaveGen(u64::try_from(index).unwrap() + 1),
            blocks: BTreeMap::from([
                (
                    LocalPos { x: 1, y: 64, z: 3 },
                    BlockStateId(u32::try_from(index).unwrap() + 1),
                ),
                (
                    LocalPos {
                        x: 15,
                        y: -64,
                        z: 0,
                    },
                    BlockStateId::AIR,
                ),
            ]),
        };
        handle
            .try_submit(PersistCommand::SaveWorld {
                world: world.clone(),
                delta: WorldDeltaRecord::Chunk(record.clone()),
            })
            .unwrap();
        expected.push(record);
    }
    // The N2 primary-world records carry no world identity, so other-world
    // overlays must not be flattened into the primary restore list.
    let mut other = expected[0].clone();
    other.blocks.clear();
    handle
        .try_submit(PersistCommand::SaveWorld {
            world: other_world,
            delta: WorldDeltaRecord::Chunk(other),
        })
        .unwrap();
    assert!(handle.list_chunk_deltas().is_err());
    let written = handle.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(written.metrics.written, 5);
    drop(handle);

    let directory = storage
        .0
        .join("worlds")
        .join(world.directory_name())
        .join("chunks");
    fs::write(directory.join("99_99.json.tmp"), b"uncommitted").unwrap();
    expected.sort_by_key(|record| record.chunk);
    let mut restored = storage.start(4);
    assert_eq!(restored.list_chunk_deltas().unwrap(), expected);
    assert_eq!(restored.list_chunk_deltas().unwrap(), expected);
    assert_eq!(
        restored
            .shutdown_and_drain(SHUTDOWN_TIMEOUT)
            .unwrap()
            .metrics
            .accepted,
        0
    );
    drop(restored);

    // Every committed .json is validated; corrupt content, inconsistent
    // filename/record position and a noncanonical alias must all fail closed.
    let bad_cases = [
        ("1_1.json", b"{".to_vec()),
        ("99_99.json", serde_json::to_vec(&expected[0]).unwrap()),
        ("02_-5.json", serde_json::to_vec(&expected[1]).unwrap()),
        ("malformed.json", serde_json::to_vec(&expected[0]).unwrap()),
    ];
    for (name, bytes) in bad_cases {
        let path = directory.join(name);
        fs::write(&path, &bytes).unwrap();
        let mut rejected = storage.start(4);
        assert!(rejected.list_chunk_deltas().is_err(), "{name}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        rejected.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
        fs::remove_file(path).unwrap();
    }
    let mut clean = storage.start(4);
    assert_eq!(clean.list_chunk_deltas().unwrap(), expected);
    clean.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
}
