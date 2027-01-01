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

fn arw_be_measurement_chest() -> PersistedBlockEntity {
    use arrow_game::{
        item::{EnchantmentLevels, TextComponent},
        types::{BlockEntityGen, EnchantId},
    };
    use arrow_world::nbt::{TypedNbtCompound, TypedNbtValue};

    let plain = ItemStack::new(ItemId(17), 2);
    let mut rich = stack();
    rich.components.max_damage = ComponentPatchEntry::Add(u32::MAX);
    rich.components.unbreakable = ComponentPatchEntry::Add(false);
    rich.components.custom_name = ComponentPatchEntry::Add(TextComponent::Plain("named 🧱".into()));
    rich.components.enchantments = ComponentPatchEntry::Add(EnchantmentLevels(BTreeMap::from([
        (EnchantId(1), 3),
        (EnchantId(u16::MAX), u16::MAX),
    ])));
    let mut nested = ItemStack::new(ItemId(42), 1);
    nested.components.custom_name = ComponentPatchEntry::Add(TextComponent::Json(json!({
        "text": "outer", "extra": [{"text": "inner", "bold": true}], "color": "gold"
    })));
    nested.components.unknown_raw.insert(
        "minecraft:container".into(),
        json!([
            {"slot": 0, "item": {"id": "minecraft:stone", "count": 2,
                "components": {"minecraft:custom_name": {"text": "inner"}}}},
            {"slot": 1, "item": {"id": "minecraft:shulker_box", "count": 1,
                "components": {"minecraft:container": [{"slot": 0, "item": {
                    "id": "minecraft:diamond", "count": 1}}]}}}
        ]),
    );
    nested.components.unknown_raw.insert(
        "test:numbers".into(),
        json!([
            i64::MIN,
            u64::MAX,
            0,
            -1,
            1.25,
            -0.0,
            0.0,
            true,
            false,
            null,
            "x",
            [],
            {}
        ]),
    );
    nested.components.damage = ComponentPatchEntry::Remove;
    nested.components.enchantments = ComponentPatchEntry::Remove;

    let mut nbt = TypedNbtCompound::new();
    nbt.insert("Lock", TypedNbtValue::String("keep".into()));
    PersistedBlockEntity {
        kind: "minecraft:chest".into(),
        generation: BlockEntityGen(1),
        nbt,
        container_rev: 3,
        container: Some(PersistedContainer {
            capacity: 27,
            revision: 3,
            slots: (0..27)
                .map(|i| (i, (*[&plain, &rich, &nested][i % 3]).clone()))
                .collect(),
        }),
    }
}

fn arw_be_legacy_fixture() -> (PersistedBlockEntity, Vec<u8>) {
    let plain = ItemStack::new(ItemId(17), 2);
    // A frozen v1 one-slot example independent of the new encoder. Empty
    // typed named NBT is tag 10, u16 zero root name and end (4 bytes).
    let mut fixture = Vec::new();
    fixture.extend_from_slice(&15u32.to_le_bytes());
    fixture.extend_from_slice(b"minecraft:chest");
    fixture.extend_from_slice(&1u64.to_le_bytes());
    fixture.extend_from_slice(&0u64.to_le_bytes());
    fixture.extend_from_slice(&4u32.to_le_bytes());
    fixture.extend_from_slice(&[10, 0, 0, 0, 1]);
    fixture.extend_from_slice(&27u16.to_le_bytes());
    fixture.extend_from_slice(&0u64.to_le_bytes());
    fixture.extend_from_slice(&1u16.to_le_bytes());
    fixture.extend_from_slice(&0u16.to_le_bytes());
    let legacy_item = br#"{"item":17,"count":2,"components":{"damage":"Inherit","max_damage":"Inherit","unbreakable":"Inherit","custom_name":"Inherit","enchantments":"Inherit","unknown_raw":{}}}"#;
    assert_eq!(legacy_item.len(), 168);
    fixture.extend_from_slice(&168u32.to_le_bytes());
    fixture.extend_from_slice(legacy_item);
    let legacy = PersistedBlockEntity::decode_payload(1, &fixture).unwrap();
    assert_eq!(legacy.container.as_ref().unwrap().slots[&0], plain);
    assert_eq!(legacy.encode_payload_version(1).unwrap(), fixture);
    let plain_v2 = legacy.encode_payload().unwrap();
    assert_eq!(
        PersistedBlockEntity::decode_payload(2, &plain_v2).unwrap(),
        legacy
    );

    (legacy, plain_v2)
}

fn check_arw_be_version(chest: &PersistedBlockEntity, version: u16) {
    use arrow_world::arw::wal::MAX_PAYLOAD;
    let bytes = chest.encode_payload_version(version).unwrap();
    let restored = PersistedBlockEntity::decode_payload(version, &bytes).unwrap();
    assert_eq!(&restored, chest);
    assert_eq!(restored.encode_payload_version(version).unwrap(), bytes);
    let numbers = &restored.container.as_ref().unwrap().slots[&2]
        .components
        .unknown_raw["test:numbers"];
    assert_eq!(numbers[5].as_f64().unwrap().to_bits(), (-0.0f64).to_bits());
    assert_eq!(numbers[6].as_f64().unwrap().to_bits(), 0.0f64.to_bits());

    assert!(PersistedBlockEntity::decode_payload(version, &bytes[..bytes.len() - 1]).is_err());
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(PersistedBlockEntity::decode_payload(version, &trailing).is_err());
    let mut duplicate = bytes.clone();
    let first = 4
        + chest.kind.len()
        + 8
        + 8
        + 4
        + chest.nbt.encode_named("").unwrap().len()
        + 1
        + 2
        + 8
        + 2;
    let len = u32::from_le_bytes(duplicate[first + 2..first + 6].try_into().unwrap()) as usize;
    let second = first + 6 + len;
    duplicate[second..second + 2].copy_from_slice(&0u16.to_le_bytes());
    assert!(PersistedBlockEntity::decode_payload(version, &duplicate).is_err());
    let mut oversized_blob = bytes.clone();
    oversized_blob[first + 2..first + 6].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(PersistedBlockEntity::decode_payload(version, &oversized_blob).is_err());
    assert!(PersistedBlockEntity::decode_payload(version, &vec![0; MAX_PAYLOAD + 1]).is_err());

    // Measured codec operations on the identical complete 27-slot value;
    // no timing thresholds and no unrelated I/O in the measured loops.
    const N: u32 = 256;
    let began = Instant::now();
    for _ in 0..N {
        std::hint::black_box(chest.encode_payload_version(version).unwrap());
    }
    let encode = began.elapsed();
    let began = Instant::now();
    for _ in 0..N {
        std::hint::black_box(PersistedBlockEntity::decode_payload(version, &bytes).unwrap());
    }
    let decode = began.elapsed();
    eprintln!(
        "ARW_BE_CODEC_MEASURE version={version} slots=27 bytes={} iterations={N} encode_ns={} decode_ns={}",
        bytes.len(),
        encode.as_nanos(),
        decode.as_nanos()
    );
}

#[test]
fn arw_be_binary_v2_roundtrip_legacy_malformed_and_measurement() {
    let chest = arw_be_measurement_chest();
    let (legacy, plain_v2) = arw_be_legacy_fixture();
    for version in [1, 2] {
        check_arw_be_version(&chest, version);
    }
    assert!(PersistedBlockEntity::decode_payload(3, &plain_v2).is_err());
    let mut bad_kind = plain_v2;
    let first = 4 + legacy.kind.len() + 8 + 8 + 4 + 4 + 1 + 2 + 8 + 2;
    // v2 id17/count2 are each one-byte canonical varints, then patch kind.
    bad_kind[first + 6 + 2] = 255;
    assert!(PersistedBlockEntity::decode_payload(2, &bad_kind).is_err());
    let mut deep = chest;
    let mut value = json!(null);
    for _ in 0..120 {
        value = json!([value]);
    }
    deep.container
        .as_mut()
        .unwrap()
        .slots
        .get_mut(&0)
        .unwrap()
        .components
        .unknown_raw
        .insert("test:too_deep".into(), value);
    assert!(deep.encode_payload_version(1).is_err());
    assert!(deep.encode_payload().is_err());
}

// Construct the historical ARWCPW01 fixture bytes directly, not with the
// new writer. Production recovery validates the exact CRC and tag12 receipt.
fn legacy_be_intent_frame(payload: &[u8], tx_id: u64) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb88320 } else { 0 };
            }
        }
        !crc
    }
    let mut out = b"ARWCPW01".to_vec();
    out.extend_from_slice(&tx_id.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.push(b'E');
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(payload);
    let crc = crc32(&out);
    out.extend_from_slice(b"COMMIT01");
    out.extend_from_slice(&tx_id.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

struct LegacyBeRecoveryFixture {
    schema: arrow_world::arw::wal::WalSchemaBinding,
    store: std::sync::Arc<region_store::ArwV2RegionStore>,
    world: WorldStorageKey,
    chunk: ChunkPos,
    region: arrow_world::arw::wal::RegionCoord,
    local: LocalPos,
    later_local: LocalPos,
    state: BlockStateId,
    be: PersistedBlockEntity,
    record: ArwChunkDeltaRecord,
    bytes: Vec<u8>,
    hash: [u8; 32],
    canonical: String,
    edits: Vec<arrow_world::arw::wal::WalBlockEdit>,
    changes: Vec<arrow_world::arw::wal::WalBlockEntityChange>,
    old_op: arrow_world::arw::wal::WalOp,
    baseline: LegacyBeBaseline,
}

type LegacyBeBaseline = BTreeMap<
    (WorldStorageKey, arrow_world::arw::wal::RegionCoord),
    arrow_world::arw::v2::ArwV2ArchiveInput,
>;

fn legacy_be_baseline(
    world: &WorldStorageKey,
    region: arrow_world::arw::wal::RegionCoord,
    schema: arrow_world::arw::wal::WalSchemaBinding,
) -> LegacyBeBaseline {
    use arrow_world::{
        arw::v2::{ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes},
        types::BIOME_SECTION_VOLUME,
    };
    use std::sync::Arc;
    let air = Arc::new(CompactSection::Uniform(0));
    BTreeMap::from([(
        (world.clone(), region),
        ArwV2ArchiveInput {
            region,
            grid: BucketGrid::Grid4x4,
            data_version: schema.data_version,
            section_min_y: -4,
            section_count: 24,
            palettes: GlobalPalettes {
                blocks: vec!["minecraft:air".into()],
                biomes: vec!["minecraft:plains".into()],
            },
            chunks: vec![ArwV2ChunkInput {
                cx: 0,
                cz: 0,
                block_sections: vec![air; 24],
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: Vec::new(),
                wire_cache: None,
            }],
        },
    )])
}

fn legacy_be_recovery_fixture() -> LegacyBeRecoveryFixture {
    use crate::official::OfficialData;
    use arrow_game::types::{BlockEntityGen, ItemRead};
    use arrow_world::{
        arw::{
            v2::ZlibCompressor,
            wal::{
                RegionCoord, WalBlockEdit, WalBlockEntityChange, WalBlockEntityRecord, WalOp,
                WalSchemaBinding,
            },
        },
        nbt::TypedNbtCompound,
        types::DATA_VERSION_26_3,
    };
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .expect("pinned official data");
    let official = Arc::new(OfficialData::load(generated).unwrap());
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let store = Arc::new(
        region_store::ArwV2RegionStore::new(
            Arc::clone(&official),
            schema,
            Arc::new(ZlibCompressor::default()),
        )
        .unwrap(),
    );
    let world = WorldStorageKey::new("minecraft:overworld").unwrap();
    let chunk = ChunkPos::new(0, 0);
    let region = RegionCoord::from_chunk(0, 0);
    let local = LocalPos::new(2, 65, 2).unwrap();
    let later_local = LocalPos::new(3, 65, 2).unwrap();
    let state = official.block_state_by_name("minecraft:chest").unwrap();
    let name = official
        .block_name(official.block_id(state).unwrap())
        .unwrap();
    let props = official.block_state_properties(state).unwrap();
    let canonical = if props.is_empty() {
        name.to_owned()
    } else {
        format!(
            "{name}[{}]",
            props
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let kind = official
        .block_entity_type_name(official.block_entity_type_for_state(state).unwrap())
        .unwrap()
        .to_owned();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let be = PersistedBlockEntity {
        kind: kind.clone(),
        generation: BlockEntityGen(1),
        nbt: TypedNbtCompound::new(),
        container: Some(PersistedContainer {
            capacity: 27,
            revision: 0,
            slots: BTreeMap::from([(0, ItemStack::new(stone, 2))]),
        }),
        container_rev: 0,
    };
    let record = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk,
        save_gen: SaveGen(1),
        blocks: BTreeMap::from([(local, state)]),
        block_entities: BTreeMap::from([(local, Some(be.clone()))]),
    };
    let bytes = be.encode_payload_version(1).unwrap();
    // Independently construct the exact old digest for the immutable fixture.
    let mut digest = Sha256::new();
    digest.update(b"ARW-CHUNK-INPUT-v1\0");
    digest.update(PERSIST_SCHEMA_VERSION.to_le_bytes());
    digest.update(chunk.x.to_le_bytes());
    digest.update(chunk.z.to_le_bytes());
    digest.update(1u64.to_le_bytes());
    digest.update(1u32.to_le_bytes());
    digest.update([local.x]);
    digest.update(local.y.to_le_bytes());
    digest.update([local.z]);
    digest.update(state.0.to_le_bytes());
    digest.update(1u32.to_le_bytes());
    digest.update([local.x]);
    digest.update(local.y.to_le_bytes());
    digest.update([local.z]);
    digest.update([1]);
    digest.update((bytes.len() as u32).to_le_bytes());
    digest.update(&bytes);
    let hash: [u8; 32] = digest.finalize().into();
    assert_eq!(record.content_hash().unwrap(), hash);
    let edits = vec![WalBlockEdit {
        x: local.x,
        y: local.y,
        z: local.z,
        palette_index: 0,
    }];
    let changes = vec![WalBlockEntityChange {
        x: local.x,
        y: local.y,
        z: local.z,
        expected_gen: None,
        postimage: Some(WalBlockEntityRecord {
            kind: kind.clone(),
            generation: 1,
            payload_version: 1,
            payload_bytes: bytes.clone(),
        }),
    }];
    let old_op = WalOp::CommitChunkDelta {
        cx: chunk.x,
        cz: chunk.z,
        save_gen: 1,
        content_hash: hash,
        block_palette: vec![canonical.clone()],
        block_edits: edits.clone(),
        be_changes: changes.clone(),
    };
    let baseline = legacy_be_baseline(&world, region, schema);
    LegacyBeRecoveryFixture {
        schema,
        store,
        world,
        chunk,
        region,
        local,
        later_local,
        state,
        be,
        record,
        bytes,
        hash,
        canonical,
        edits,
        changes,
        old_op,
        baseline,
    }
}

impl LegacyBeRecoveryFixture {
    fn open(&self, scratch: &TestStorage) -> PersistHandle {
        use arrow_world::arw::wal::StdDirectorySync;
        use std::sync::Arc;
        PersistHandle::open_or_bootstrap_arw_v2(
            scratch.0.clone(),
            16,
            self.schema,
            Arc::clone(&self.store),
            Arc::new(StdDirectorySync),
            self.baseline.clone(),
        )
        .unwrap()
    }

    fn open_writer(&self, scratch: &TestStorage) -> arrow_world::arw::wal::RegionWalWriter {
        use arrow_world::arw::wal::{StdDirectorySync, open_region_v2};
        use std::sync::Arc;
        let region_dir = scratch
            .0
            .join("worlds")
            .join(self.world.directory_name())
            .join("region_wal");
        open_region_v2(
            &region_dir,
            self.region,
            self.schema,
            self.store.durable_writer_validator(),
            Arc::new(StdDirectorySync),
        )
        .unwrap()
        .0
    }
}
fn recover_legacy_be_cut(
    fixture: &LegacyBeRecoveryFixture,
    scratch: &TestStorage,
    acknowledged: bool,
) {
    use arrow_world::arw::wal::{DirectorySync, StdDirectorySync};
    use std::io::Write;
    let LegacyBeRecoveryFixture {
        schema,
        world,
        chunk,
        region,
        local,
        state,
        be,
        record,
        bytes,
        hash,
        canonical,
        edits,
        changes,
        old_op,
        ..
    } = fixture;
    let open = || fixture.open(scratch);
    let open_writer = || fixture.open_writer(scratch);
    let mut first = open();
    assert!(
        first.read_arw_region(world.clone(), *region).unwrap()[0]
            .block_entities
            .is_empty()
    );
    assert_eq!(
        first
            .shutdown_and_drain(SHUTDOWN_TIMEOUT)
            .unwrap()
            .metrics
            .failed,
        0
    );
    let mut writer = open_writer();
    assert_eq!(writer.last_seq(), 0);
    let generation = writer.generation();

    let payload = serde_json::to_vec(&json!({
        "op": {"ArwChunk": {"world": world.as_str(), "record": {
            "schema_version": PERSIST_SCHEMA_VERSION, "chunk": chunk, "save_gen": 1,
            "blocks": [[local, state]], "block_entities": [[local, [1, hex::encode(bytes)]]]
        }}},
        "wal": {"schema": schema, "generation": generation, "seq": 1},
        "delta": {"cx": 0, "cz": 0, "save_gen": 1, "content_hash": hash,
            "block_palette": [canonical], "block_edits": edits, "be_changes": changes}
    }))
    .unwrap();
    let frame = legacy_be_intent_frame(&payload, 1);
    let journal = scratch.0.join("coupled.wal");
    let mut file = fs::File::create(&journal).unwrap();
    file.write_all(&frame).unwrap();
    file.sync_all().unwrap();
    StdDirectorySync.sync_dir(&scratch.0).unwrap();
    drop(file);
    // Both crash cuts are real disk shapes. The acknowledged case uses
    // the real validator, writer, fsync and ACK path; no fake receipt.
    if acknowledged {
        assert_eq!(writer.append(old_op.clone()).unwrap(), 1);
    }
    drop(writer);

    let mut restored = open();
    assert_eq!(fs::metadata(&journal).unwrap().len(), 0);
    let chunks = restored.read_arw_region(world.clone(), *region).unwrap();
    assert_eq!(chunks[0].durability.save_gen, 1);
    assert_eq!(chunks[0].durability.last_input_sha256, *hash);
    assert_eq!(
        PersistedBlockEntity::from_live(&chunks[0].block_entities[local]).unwrap(),
        *be
    );
    restored
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 2,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: world.clone(),
                record: record.clone(),
            }],
        })
        .unwrap();
    let report = restored.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(report.metrics.failed, 0);
    assert!(
        report
            .events
            .iter()
            .any(|event| matches!(event, PersistEvent::CoupledSaved { tx_id: 2, .. }))
    );
    let writer = open_writer();
    assert_eq!(writer.last_seq(), 1, "same SaveGen replay must not append");
    assert_eq!(
        writer.overlay().ordered_records[0].op,
        *old_op,
        "old receipt is byte-exact"
    );
    drop(writer);
}

fn advance_legacy_be_generations(fixture: &LegacyBeRecoveryFixture, scratch: &TestStorage) {
    use arrow_game::types::BlockEntityGen;
    use arrow_world::arw::wal::WalOp;
    let LegacyBeRecoveryFixture {
        world,
        chunk,
        region,
        local,
        later_local,
        state,
        be,
        record,
        old_op,
        ..
    } = fixture;
    let open = || fixture.open(scratch);
    let open_writer = || fixture.open_writer(scratch);
    let mut unchanged = (*record).clone();
    unchanged.save_gen = SaveGen(2);
    let mut new_be = (*be).clone();
    new_be.generation = BlockEntityGen(2);
    let later = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: *chunk,
        save_gen: SaveGen(3),
        blocks: BTreeMap::from([(*later_local, *state)]),
        block_entities: BTreeMap::from([(*later_local, Some(new_be.clone()))]),
    };
    let mut handle = open();
    for (tx_id, record) in [(3, unchanged), (4, later.clone())] {
        handle
            .try_submit(PersistCommand::SaveCoupled {
                tx_id,
                ops: vec![CoupledSaveOp::ArwChunk {
                    world: world.clone(),
                    record,
                }],
            })
            .unwrap();
    }
    let report = handle.shutdown_and_drain(SHUTDOWN_TIMEOUT).unwrap();
    assert_eq!(report.metrics.failed, 0);
    assert_eq!(report.metrics.unresolved_failed_saves, 0);
    for id in [3, 4] {
        assert!(
            report.events.iter().any(
                |event| matches!(event, PersistEvent::CoupledSaved {tx_id, ..} if *tx_id == id)
            )
        );
    }
    let writer = open_writer();
    assert_eq!(writer.last_seq(), 3);
    let records = &writer.overlay().ordered_records;
    assert_eq!(records[0].op, *old_op);
    assert!(
        matches!(&records[1].op, WalOp::CommitChunkDelta {be_changes, ..} if be_changes.is_empty())
    );
    assert!(
        matches!(&records[2].op, WalOp::CommitChunkDelta {be_changes, ..}
        if be_changes.len()==1 && be_changes[0].postimage.as_ref().is_some_and(|be| be.payload_version==2))
    );
    drop(writer);

    let mut both = open();
    let chunks = both.read_arw_region(world.clone(), *region).unwrap();
    assert_eq!(chunks[0].durability.save_gen, 3);
    assert_eq!(
        chunks[0].durability.last_input_sha256,
        later.content_hash().unwrap()
    );
    assert_eq!(chunks[0].block_entities.len(), 2);
    assert_eq!(
        PersistedBlockEntity::from_live(&chunks[0].block_entities[local]).unwrap(),
        *be
    );
    assert_eq!(
        PersistedBlockEntity::from_live(&chunks[0].block_entities[later_local]).unwrap(),
        new_be
    );
    assert_eq!(
        both.shutdown_and_drain(SHUTDOWN_TIMEOUT)
            .unwrap()
            .metrics
            .failed,
        0
    );
}

#[test]
fn arw_be_v1_intents_recover_replay_and_mixed_versions() {
    let fixture = legacy_be_recovery_fixture();
    for acknowledged in [false, true] {
        let scratch = TestStorage::new();
        recover_legacy_be_cut(&fixture, &scratch, acknowledged);
        advance_legacy_be_generations(&fixture, &scratch);
    }
}

// A real chunk with eight MiB of legal item component text distributed
// over actual chest slots. The old coupled journal serializes the same
// changed BE bytes both as hex and JSON byte lists.
fn journal_large_container_record(
    fixture: &LegacyBeRecoveryFixture,
    chests: usize,
) -> ArwChunkDeltaRecord {
    use arrow_game::{item::TextComponent, types::BlockEntityGen};
    let mut record = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: fixture.chunk,
        save_gen: SaveGen(2),
        blocks: BTreeMap::new(),
        block_entities: BTreeMap::new(),
    };
    let stone = fixture.be.container.as_ref().unwrap().slots[&0].item;
    for i in 0..chests {
        let local = LocalPos::new(
            u8::try_from(i % 16).unwrap(),
            66 + i16::try_from(i / 16).unwrap(),
            3,
        )
        .unwrap();
        let mut be = fixture.be.clone();
        be.generation = BlockEntityGen(u64::try_from(i).unwrap() + 2);
        let container = be.container.as_mut().unwrap();
        container.slots.clear();
        for slot in 0..16 {
            let mut item = ItemStack::new(stone, 1);
            let text = format!("{i:04x}{slot:04x}").repeat(2048);
            assert_eq!(text.len(), 16 * 1024);
            item.components.custom_name = ComponentPatchEntry::Add(TextComponent::Plain(text));
            container.slots.insert(slot, item);
        }
        assert!(record.blocks.insert(local, fixture.state).is_none());
        assert!(record.block_entities.insert(local, Some(be)).is_none());
    }
    // Include explicit original no-op inputs that tag 12 omits.
    assert_eq!(fixture.store.state_name(0).unwrap(), "minecraft:air");
    let air = LocalPos::new(0, 65, 0).unwrap();
    record.blocks.insert(air, BlockStateId(0));
    record.block_entities.insert(air, None);
    record.blocks.insert(fixture.local, fixture.state);
    record
        .block_entities
        .insert(fixture.local, Some(fixture.be.clone()));
    record
}

// The actual journal file has been written and fsync'ed before this
// directory barrier. Refuse only that barrier, leaving recoverable bytes.
struct FailNewJournalBarrier(PathBuf);
impl arrow_world::arw::wal::DirectorySync for FailNewJournalBarrier {
    fn sync_dir(&self, dir: &std::path::Path) -> arrow_world::arw::wal::WalResult<()> {
        use arrow_world::arw::wal::{StdDirectorySync, WalError};
        if dir == self.0 && fs::metadata(dir.join("coupled.wal")).is_ok_and(|m| m.len() != 0) {
            return Err(WalError::Io(std::io::Error::other(
                "injected coupled journal directory barrier",
            )));
        }
        StdDirectorySync.sync_dir(dir)
    }
}

fn journal_seed_existing_chest(fixture: &LegacyBeRecoveryFixture, scratch: &TestStorage) {
    let mut first = fixture.open(scratch);
    first
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: fixture.world.clone(),
                record: fixture.record.clone(),
            }],
        })
        .unwrap();
    let report = first.shutdown_and_drain(Duration::from_secs(60)).unwrap();
    assert!(
        report
            .events
            .iter()
            .any(|event| matches!(event, PersistEvent::CoupledSaved { tx_id: 1, .. }))
    );
}

#[test]
fn arw_journal_eight_mib_container_epoch_roundtrip() {
    use std::sync::Arc;
    let fixture = legacy_be_recovery_fixture();
    let scratch = TestStorage::new();
    journal_seed_existing_chest(&fixture, &scratch);
    let record = journal_large_container_record(&fixture, 32);
    let changed_bytes: usize = record
        .block_entities
        .iter()
        .filter(|(pos, _)| **pos != fixture.local)
        .filter_map(|(_, be)| be.as_ref())
        .map(|be| be.encode_payload().unwrap().len())
        .sum();
    assert!(changed_bytes >= 8 * 1024 * 1024);
    let hash = record.content_hash().unwrap();
    let mut worker = PersistHandle::open_or_bootstrap_arw_v2(
        scratch.0.clone(),
        16,
        fixture.schema,
        Arc::clone(&fixture.store),
        Arc::new(FailNewJournalBarrier(scratch.0.clone())),
        fixture.baseline.clone(),
    )
    .unwrap();
    worker
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 2,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: fixture.world.clone(),
                record: record.clone(),
            }],
        })
        .unwrap();
    let Err(PersistError::ShutdownFailed(report)) =
        worker.shutdown_and_drain(Duration::from_secs(120))
    else {
        panic!("expected actual refused post-intent directory barrier");
    };
    assert_eq!(report.metrics.written, 0);
    assert_eq!(report.metrics.unresolved_failed_saves, 1);
    let (_, error) = report
        .events
        .iter()
        .find_map(|event| match event {
            PersistEvent::Failed {
                command: PersistCommand::SaveCoupled { tx_id: 2, ops },
                error,
            } => Some((ops, error)),
            _ => None,
        })
        .unwrap();
    let journal = scratch.0.join("coupled.wal");
    let durable_bytes = fs::metadata(&journal).map_or(0, |m| m.len());
    eprintln!(
        "ARW_JOURNAL_EIGHT_MIB changed_payload_bytes={changed_bytes} journal_bytes={durable_bytes} error={error}"
    );
    assert!(
        matches!(error, PersistError::JournalUncertain),
        "expected sealed intent and refused barrier, got {error}"
    );
    assert!(durable_bytes > changed_bytes as u64 && durable_bytes < 16 * 1024 * 1024);
    let sealed = fs::read(&journal).unwrap();
    // Independently locate the tag12 blob inside actual durable bytes:
    // transaction Begin20, entry envelope13, magic8, world blob, schema,
    // generation and sequence. Compare it to the actual region receipt below.
    let mut cursor = 20 + 13;
    assert_eq!(&sealed[cursor..cursor + 8], b"ARWCPD02");
    cursor += 8;
    let world_len = u32::from_le_bytes(sealed[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4 + world_len + 4 + 4 + 32 + 8 + 8;
    let tag12_len = u32::from_le_bytes(sealed[cursor..cursor + 4].try_into().unwrap()) as usize;
    let stored_tag12 = &sealed[cursor + 4..cursor + 4 + tag12_len];
    let before = fixture.open_writer(&scratch);
    assert_eq!(before.last_seq(), 1, "no new region append before recovery");
    drop(before);

    let mut restored = fixture.open(&scratch);
    assert_eq!(fs::metadata(&journal).unwrap().len(), 0);
    let rows = restored
        .read_arw_region(fixture.world.clone(), fixture.region)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].durability.save_gen, 2);
    assert_eq!(rows[0].durability.last_input_sha256, hash);
    assert_eq!(rows[0].block_entities.len(), 33);
    for (pos, desired) in &record.block_entities {
        assert_eq!(
            rows[0]
                .block_entities
                .get(pos)
                .map(|be| PersistedBlockEntity::from_live(be).unwrap()),
            *desired
        );
    }
    for (pos, desired) in &record.blocks {
        assert_eq!(
            rows[0].sections[pos.section_index().unwrap()].get(pos.section_block_index().unwrap()),
            *desired
        );
    }
    restored
        .shutdown_and_drain(Duration::from_secs(120))
        .unwrap();
    let writer = fixture.open_writer(&scratch);
    assert_eq!(writer.last_seq(), 2);
    let actual_tag12 = arrow_world::arw::wal::encode_commit_chunk_delta_payload(
        &writer.overlay().ordered_records[1].op,
    )
    .unwrap();
    assert_eq!(stored_tag12, actual_tag12);
    eprintln!("ARW_JOURNAL_EIGHT_MIB exact_tag12_bytes={tag12_len}");
    drop(writer);

    // A separate normal large save returns a real coupled receipt and
    // clears intent, not merely a recovery after the injected barrier.
    let clean = TestStorage::new();
    journal_seed_existing_chest(&fixture, &clean);
    let mut normal = fixture.open(&clean);
    normal
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 2,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: fixture.world.clone(),
                record: record.clone(),
            }],
        })
        .unwrap();
    let report = normal.shutdown_and_drain(Duration::from_secs(120)).unwrap();
    assert!(report.events.iter().any(|event| matches!(event,
        PersistEvent::CoupledSaved { tx_id: 2, generations }
        if generations.as_slice() == [(PersistKey::Chunk {
            world: fixture.world.clone(), chunk: fixture.chunk,
        }, SaveGen(2))])));
    assert_eq!(fs::metadata(clean.0.join("coupled.wal")).unwrap().len(), 0);
    let mut restarted = fixture.open(&clean);
    let rows = restarted
        .read_arw_region(fixture.world.clone(), fixture.region)
        .unwrap();
    assert_eq!(rows[0].durability.last_input_sha256, hash);
    for (pos, desired) in &record.block_entities {
        assert_eq!(
            rows[0]
                .block_entities
                .get(pos)
                .map(|be| PersistedBlockEntity::from_live(be).unwrap()),
            *desired
        );
    }
    restarted
        .shutdown_and_drain(Duration::from_secs(120))
        .unwrap();
}

#[test]
fn arw_journal_legacy_json_recovery_and_corrupt_refusal() {
    use arrow_world::arw::wal::{DirectorySync, StdDirectorySync};
    use std::{io::Write, sync::Arc};
    let fixture = legacy_be_recovery_fixture();
    // Frozen old JSON/tag12 version-1 payload, both unappended and
    // already-acknowledged disk cuts. Existing helpers are unchanged.
    for acknowledged in [false, true] {
        let scratch = TestStorage::new();
        recover_legacy_be_cut(&fixture, &scratch, acknowledged);
    }

    // A committed old entry with valid external CRC but bad JSON cannot
    // be ignored or treated as a harmless torn transaction.
    let scratch = TestStorage::new();
    journal_seed_existing_chest(&fixture, &scratch);
    let frame = legacy_be_intent_frame(br#"{"op":null,"wal":null}"#, 9);
    let path = scratch.0.join("coupled.wal");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(&frame).unwrap();
    file.sync_all().unwrap();
    StdDirectorySync.sync_dir(&scratch.0).unwrap();
    drop(file);

    let opened = PersistHandle::open_or_bootstrap_arw_v2(
        scratch.0.clone(),
        16,
        fixture.schema,
        Arc::clone(&fixture.store),
        Arc::new(StdDirectorySync),
        fixture.baseline.clone(),
    );
    let Err(PersistError::InvalidFormat(message)) = opened else {
        panic!("bad committed old JSON must refuse startup");
    };
    assert!(message.contains("MC-N3-FIX-ARW-JOURNAL-BYTES"));
    assert_eq!(fs::read(&path).unwrap(), frame);
    let writer = fixture.open_writer(&scratch);
    assert_eq!(writer.last_seq(), 1, "failed recovery must not append");
}

#[test]
fn arw_journal_oversize_retains_whole_epoch_without_partial_publish() {
    let mut fixture = legacy_be_recovery_fixture();
    let baseline = fixture
        .baseline
        .get_mut(&(fixture.world.clone(), fixture.region))
        .unwrap();
    let mut other = baseline.chunks[0].clone();
    other.cx = 1;
    let other_chunk = ChunkPos::new(1, 0);
    baseline.chunks.push(other);
    let scratch = TestStorage::new();
    journal_seed_existing_chest(&fixture, &scratch);

    // The original BE input and exact tag12 remain within 16 MiB;
    // original-only explicit no-op block positions push the total
    // journal entry over the bound. No fake payload or limit override.
    let mut oversized = journal_large_container_record(&fixture, 62);
    for y in -64..320 {
        for x in 0..16 {
            for z in 0..16 {
                oversized
                    .blocks
                    .entry(LocalPos::new(x, y, z).unwrap())
                    .or_insert(BlockStateId(0));
            }
        }
    }
    assert_eq!(oversized.blocks.len(), 98_304);
    assert!(
        oversized.content_hash().is_ok(),
        "valid original input under its own bound"
    );
    let healthy = ArwChunkDeltaRecord {
        chunk: other_chunk,
        save_gen: SaveGen(1),
        ..fixture.record.clone()
    };
    let uuid = Uuid::new_v4();
    let ops = vec![
        CoupledSaveOp::Player(player(uuid, 1)),
        CoupledSaveOp::ArwChunk {
            world: fixture.world.clone(),
            record: healthy,
        },
        CoupledSaveOp::ArwChunk {
            world: fixture.world.clone(),
            record: oversized,
        },
    ];
    let mut worker = fixture.open(&scratch);
    worker
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 2,
            ops: ops.clone(),
        })
        .unwrap();
    let Err(PersistError::ShutdownFailed(report)) =
        worker.shutdown_and_drain(Duration::from_secs(120))
    else {
        panic!("oversize epoch must fail before publication");
    };
    assert_eq!(report.metrics.written, 0);
    assert_eq!(report.metrics.unresolved_failed_saves, 3);
    let [
        PersistEvent::Failed {
            command:
                PersistCommand::SaveCoupled {
                    tx_id,
                    ops: retained,
                },
            error,
        },
    ] = report.events.as_slice()
    else {
        panic!("one exact failed epoch, no partial receipt");
    };
    assert_eq!(*tx_id, 2);
    assert_eq!(retained, &ops);
    let message = error.to_string();
    assert!(message.contains("ARW chunk (0,0)"), "{message}");
    assert!(
        message.contains("coupled WAL entry limit 16777216 bytes"),
        "{message}"
    );
    assert!(message.contains("whole epoch retained"), "{message}");
    eprintln!(
        "ARW_JOURNAL_OVERSIZE retained_keys={} error={message}",
        retained.len()
    );

    // The file was originally cleared by the legitimate seed checkpoint.
    // Neither other chunk nor player may be published independently.
    assert_eq!(
        fs::metadata(scratch.0.join("coupled.wal")).unwrap().len(),
        0
    );
    assert!(!PersistKey::Player(uuid).path(&scratch.0).exists());
    let writer = fixture.open_writer(&scratch);
    assert_eq!(writer.last_seq(), 1);
    drop(writer);
    let mut restored = fixture.open(&scratch);
    let rows = restored
        .read_arw_region(fixture.world.clone(), fixture.region)
        .unwrap();
    assert_eq!(rows.len(), 2);
    let before = rows.iter().find(|row| row.pos == fixture.chunk).unwrap();
    let untouched = rows.iter().find(|row| row.pos == other_chunk).unwrap();
    assert_eq!(before.durability.save_gen, 1);
    assert_eq!(before.block_entities.len(), 1);
    assert_eq!(
        PersistedBlockEntity::from_live(&before.block_entities[&fixture.local]).unwrap(),
        fixture.be
    );
    assert_eq!(untouched.durability.save_gen, 0);
    assert!(untouched.block_entities.is_empty());
    restored
        .shutdown_and_drain(Duration::from_secs(120))
        .unwrap();
}
