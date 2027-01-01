//! Independent Batch 15 public behavior contracts. Persistence uses actual
//! ARWWLD02/ARWWAL02 disk owners, physics uses the actual world and drop
//! stores, and publication forwards frames into actual loopback socket queues.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use arrow_engine::{
    features::drops::{DropSlipperinessRead, WorldCollisionRead, plan_drop_motion},
    net::{
        ConfigurationPackets, ConnId, ConnectionIo, InboxMetrics, LifecycleEvent, ListenerConfig,
        LoginDecision, NetHandle, OutboundError, TcpServerListener,
    },
    official::OfficialData,
    persist::{
        ChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistCommand,
        PersistError, PersistEvent, PersistHandle, PersistKey, PersistRecord, PersistedDrop,
        PlayerSaveRecord, WorldStorageKey, region_store::ArwV2RegionStore,
    },
    publish::{
        DeliveryStop, EnqueueProgress, OutboundFrame, PublishError, PublishSink, Recipient,
        VISIBILITY_RADIUS, publish_drop_motion,
    },
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        world::{SpatialId, WorldState},
    },
};
use arrow_game::{
    drops::physics::{DropCollisionRead, DropPhysicsError},
    item::ItemStack,
    types::{
        BlockId, BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityGen, EntityId,
        EntityKey, GameMode, ItemRead, LocalPos, PlayerId, Rotation, SaveGen, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, Identifier, PacketFramer, PacketReader, ProtocolState, RawPacket,
    offline_player_uuid,
    packets::{
        display::TeleportEntity,
        play::{CommonPlayerSpawnInfo, PlayKeepAliveS2C, PlayLogin, PlayerPositionFlags},
    },
};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, ArwV2FileReader, BucketGrid, CompactSection,
            GlobalPalettes, RegionCoord, ZlibCompressor,
        },
        wal::{StdDirectorySync, WalError, WalSchemaBinding, open_region_v2},
    },
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3, SECTION_VOLUME},
};
use bytes::BytesMut;
use glam::DVec3;
use sha2::{Digest, Sha256};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(20);

fn official_assets() -> (PathBuf, Arc<OfficialData>) {
    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"));
    let official = Arc::new(OfficialData::load(&generated).expect("pinned official 26.3 assets"));
    (generated, official)
}

struct OwnedTemp(PathBuf);
impl OwnedTemp {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!("arrow-n3-49b-{}", Uuid::new_v4()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create owned contract directory: {error}"),
            }
        }
    }
}
impl Drop for OwnedTemp {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("remove owned persistence contract directory: {error}");
        }
    }
}

fn coupled_ops(
    world: &WorldStorageKey,
    chunk: &ChunkDeltaRecord,
    player: &PlayerSaveRecord,
    drops: &DropSaveRecord,
) -> Vec<CoupledSaveOp> {
    vec![
        CoupledSaveOp::Chunk {
            world: world.clone(),
            record: chunk.clone(),
        },
        CoupledSaveOp::Player(player.clone()),
        CoupledSaveOp::Drops {
            world: world.clone(),
            record: drops.clone(),
        },
    ]
}

fn expect_saved(event: PersistEvent, tx: u64, keys: &[PersistKey], generation: SaveGen) {
    let PersistEvent::CoupledSaved { tx_id, generations } = event else {
        panic!("expected actual coupled-save completion: {event:?}");
    };
    assert_eq!(tx_id, tx);
    assert_eq!(generations.len(), keys.len());
    assert_eq!(
        generations.into_iter().collect::<BTreeMap<_, _>>(),
        keys.iter()
            .cloned()
            .map(|key| (key, generation))
            .collect::<BTreeMap<_, _>>()
    );
}

fn submit_loads(handle: &mut PersistHandle, keys: &[PersistKey]) {
    for key in keys {
        handle
            .try_submit(PersistCommand::Load(key.clone()))
            .unwrap();
    }
}

fn expect_loaded(
    events: &mut impl Iterator<Item = PersistEvent>,
    keys: &[PersistKey],
    chunk: &ChunkDeltaRecord,
    player: &PlayerSaveRecord,
    drops: &DropSaveRecord,
) {
    for (key, expected) in keys.iter().zip([
        PersistRecord::Chunk(chunk.clone()),
        PersistRecord::Player(player.clone()),
        PersistRecord::Drops(drops.clone()),
    ]) {
        let event = events.next().expect("actual loaded completion");
        let PersistEvent::Loaded {
            key: actual,
            record,
        } = event
        else {
            panic!("expected actual load: {event:?}");
        };
        assert_eq!(&actual, key);
        assert_eq!(record, Some(expected));
    }
}

#[test]
fn t2_arw_v2_region_store_wal_codec_coupled_save_replay_and_compaction() {
    let (generated, official) = official_assets();
    // The loader already verified these exact pinned report bytes. The
    // ARWWAL02 binding is the global official ID lineage, not a local palette.
    let palette_hash =
        Sha256::digest(fs::read(generated.join("reports/blocks.json")).unwrap()).into();
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash,
    };
    let compressor = Arc::new(ZlibCompressor::default());
    let durability = Arc::new(StdDirectorySync);
    let store =
        Arc::new(ArwV2RegionStore::new(Arc::clone(&official), schema, compressor.clone()).unwrap());
    assert_eq!(store.schema_binding(), schema);

    let dir = OwnedTemp::new();
    let save_root = dir.0.join("save");
    let initial = dir.0.join("initial.arw");
    let region = RegionCoord::from_chunk(0, 0);
    let chunk = ChunkPos::new(0, 0);
    let world = WorldStorageKey::new("minecraft:overworld").unwrap();
    let a = LocalPos::new(1, 64, 1).unwrap();
    let b = LocalPos::new(2, 64, 1).unwrap();
    let untouched = LocalPos::new(4, 64, 4).unwrap();
    let air = official.block_state_by_name("minecraft:air").unwrap();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
    let cobble = official
        .block_state_by_name("minecraft:cobblestone")
        .unwrap();
    assert_eq!(air, BlockStateId::AIR);
    assert!(official.biome_by_name("minecraft:plains").is_some());

    let shared_uniform0 = Arc::new(CompactSection::Uniform(0));
    let mut sections = vec![shared_uniform0; 24];
    let mut witness = Box::new([0; SECTION_VOLUME]);
    witness[untouched.section_block_index().unwrap()] = 1;
    sections[untouched.section_index().unwrap()] = Arc::new(CompactSection::Dense(witness));
    let shared_uniform1 = Arc::new(CompactSection::Uniform(1));
    let archive = ArwV2ArchiveInput {
        region,
        grid: BucketGrid::Grid4x4,
        data_version: schema.data_version,
        section_min_y: -4,
        section_count: 24,
        palettes: GlobalPalettes {
            blocks: vec!["minecraft:air".into(), "minecraft:stone".into()],
            biomes: vec!["minecraft:plains".into()],
        },
        chunks: vec![
            ArwV2ChunkInput {
                cx: 0,
                cz: 0,
                block_sections: sections,
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: vec![],
                wire_cache: None,
            },
            ArwV2ChunkInput {
                cx: 1,
                cz: 0,
                block_sections: vec![shared_uniform1; 24],
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: vec![],
                wire_cache: None,
            },
        ],
    };
    store
        .write_region_snapshot(&initial, archive, durability.as_ref())
        .unwrap();
    let initial_regions = BTreeMap::from([((world.clone(), region), initial.clone())]);

    let item = official.item_by_name("minecraft:cobblestone").unwrap();
    let uuid = Uuid::new_v4();
    let first_chunk = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk,
        save_gen: SaveGen(1),
        blocks: BTreeMap::from([(a, dirt)]),
    };
    let first_player = PlayerSaveRecord {
        cursor_item: None,
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid,
        save_gen: SaveGen(1),
        pos: Vec3d::new(2.5, 65.0, 2.5),
        rot: Rotation {
            yaw: 12.0,
            pitch: -5.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots: BTreeMap::from([(0, ItemStack::new(item, 10))]),
        effects: vec![],
    };
    let first_drops = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(1),
        drops: vec![PersistedDrop {
            entity: EntityKey {
                id: EntityId(41),
                r#gen: EntityGen(3),
            },
            pos: Vec3d::new(3.5, 65.25, 3.5),
            velocity: Vec3d::new(0.125, -0.25, 0.0),
            item: ItemStack::new(item, 2),
            age_ticks: 0,
            pickup_delay_ticks: 32767,
            pickup_owner: Some(uuid),
            infinite_age: true,
        }],
    };
    let keys = [
        PersistKey::Chunk {
            world: world.clone(),
            chunk,
        },
        PersistKey::Player(uuid),
        PersistKey::Drops {
            world: world.clone(),
        },
    ];
    let open = || {
        PersistHandle::open_with_wal_codec(
            &save_root,
            16,
            schema,
            store.clone(),
            durability.clone(),
            initial_regions.clone(),
        )
        .expect("real persistence worker with region codec")
    };
    let mut handle = open();
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 101,
            ops: coupled_ops(&world, &first_chunk, &first_player, &first_drops),
        })
        .unwrap();
    let report = handle.shutdown_and_drain(WAIT).unwrap();
    let mut events = report.events.into_iter();
    expect_saved(events.next().unwrap(), 101, &keys, SaveGen(1));
    assert!(events.next().is_none());
    drop(handle);

    // Inspect the actual persisted region journal before compaction, not
    // merely the JSON snapshots. The public writer lease is released before
    // another PersistHandle opens the same root.
    let region_dir = save_root
        .join("worlds")
        .join(hex::encode(world.as_str().as_bytes()))
        .join("region_wal");
    let (writer, replay) = open_region_v2(
        &region_dir,
        region,
        schema,
        store.clone(),
        durability.clone(),
    )
    .unwrap();
    let first_generation = writer.generation();
    assert_eq!((replay.last_seq, replay.compacted_through_seq), (1, 0));
    assert_eq!(writer.overlay().pending_edit_count, 1);
    assert_eq!(
        writer.overlay().block_id_edits[&(0, 0)][&(a.x, a.y, a.z)],
        dirt.0
    );
    drop(writer);

    let mut wrong = schema;
    wrong.palette_hash[0] ^= 1;
    assert!(matches!(
        PersistHandle::open_with_wal_codec(
            &save_root,
            16,
            wrong,
            store.clone(),
            durability.clone(),
            initial_regions.clone(),
        ),
        Err(PersistError::Wal(WalError::Invalid(
            "ARWWAL02 schema mismatch"
        )))
    ));

    let second_chunk = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk,
        save_gen: SaveGen(2),
        blocks: BTreeMap::from([(a, cobble), (b, dirt)]),
    };
    let mut second_player = first_player.clone();
    second_player.save_gen = SaveGen(2);
    second_player.slots.insert(0, ItemStack::new(item, 7));
    let mut second_drops = first_drops.clone();
    second_drops.save_gen = SaveGen(2);
    second_drops.drops[0].item = ItemStack::new(item, 5);
    second_drops.drops[0].velocity = Vec3d::new(0.0, -0.125, 0.25);

    // Reopen with uncompacted WAL, prove all three coupled records survived,
    // then save the next cumulative transaction and compact through its cut.
    let mut handle = open();
    submit_loads(&mut handle, &keys);
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 102,
            ops: coupled_ops(&world, &second_chunk, &second_player, &second_drops),
        })
        .unwrap();
    handle
        .try_submit(PersistCommand::CompactRegionWal {
            world: world.clone(),
            region,
        })
        .unwrap();
    let mut events = handle.shutdown_and_drain(WAIT).unwrap().events.into_iter();
    expect_loaded(
        &mut events,
        &keys,
        &first_chunk,
        &first_player,
        &first_drops,
    );
    expect_saved(events.next().unwrap(), 102, &keys, SaveGen(2));
    assert!(
        matches!(events.next(), Some(PersistEvent::RegionWalCompacted { world: actual, region: r })
        if actual == world && r == region)
    );
    assert!(events.next().is_none());
    drop(handle);

    let (writer, replay) = open_region_v2(
        &region_dir,
        region,
        schema,
        store.clone(),
        durability.clone(),
    )
    .unwrap();
    assert_eq!(writer.generation(), first_generation + 1);
    assert_eq!((replay.last_seq, replay.compacted_through_seq), (2, 2));
    assert_eq!(writer.overlay().pending_edit_count, 0);
    assert!(!replay.corrupt_tail_detected);
    assert_eq!(replay.truncated_tail_bytes, 0);
    let mut reader = ArwV2FileReader::open(
        File::open(writer.active_base_path()).unwrap(),
        compressor.as_ref(),
    )
    .unwrap();
    assert_eq!(reader.header().region, region);
    assert_eq!(reader.header().chunk_count, 2);
    let palette = reader.palettes().blocks.clone();
    let bucket = reader.read_bucket(0, 0).unwrap().unwrap();
    let actual = bucket
        .chunks
        .iter()
        .find(|c| (c.cx, c.cz) == (0, 0))
        .unwrap();
    let state = |c: &arrow_world::arw::v2::DecodedChunk, cell: LocalPos| {
        let index = match c.block_sections[cell.section_index().unwrap()].as_ref() {
            CompactSection::Uniform(id) => *id,
            CompactSection::Dense(cells) => cells[cell.section_block_index().unwrap()],
        };
        official
            .block_state_by_name(&palette[usize::try_from(index).unwrap()])
            .unwrap()
    };
    assert_eq!(state(actual, a), cobble);
    assert_eq!(state(actual, b), dirt);
    assert_eq!(state(actual, untouched), stone);
    assert_eq!(state(actual, LocalPos::new(5, 64, 5).unwrap()), air);
    let neighbor = bucket
        .chunks
        .iter()
        .find(|c| (c.cx, c.cz) == (1, 0))
        .unwrap();
    assert_eq!(state(neighbor, a), stone);
    drop(reader);
    drop(writer);

    // Actual fresh handle after rotation, not cached records from a live one.
    let mut handle = open();
    submit_loads(&mut handle, &keys);
    let mut events = handle.shutdown_and_drain(WAIT).unwrap().events.into_iter();
    expect_loaded(
        &mut events,
        &keys,
        &second_chunk,
        &second_player,
        &second_drops,
    );
    assert!(events.next().is_none());
    assert_eq!(
        u32::from(second_player.slots[&0].count) + u32::from(second_drops.drops[0].item.count),
        12
    );
}

struct OfficialSlipperiness<'a>(&'a OfficialData);
impl DropSlipperinessRead for OfficialSlipperiness<'_> {
    fn slipperiness(&self, block: BlockId) -> Option<f64> {
        self.0.block_slipperiness(block)
    }
}

fn near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-7,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn t2_world_collision_read_and_plan_drop_motion_with_official_slipperiness() {
    let (_, official) = official_assets();
    let mut world = WorldState::new(8);
    let plains = u32::try_from(official.biome_by_name("minecraft:plains").unwrap()).unwrap();
    assert!(world.ensure_courtyard_chunks(&official, plains).unwrap() > 0);
    let loaded = world.loaded_chunk_positions();
    let chunk = loaded[0];
    let x = chunk.x.checked_mul(16).unwrap();
    let z = chunk.z.checked_mul(16).unwrap();
    let stone_pos = BlockPos::new(x + 3, 200, z + 3);
    let ice_pos = BlockPos::new(x + 10, 200, z + 10);
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let ice = official.block_state_by_name("minecraft:blue_ice").unwrap();
    // Real startup overlay on the actual courtyard, rather than a synthetic
    // collision provider. These elevated cells are isolated from its terrain.
    world
        .apply_chunk_delta(&ChunkDeltaRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            chunk,
            save_gen: SaveGen(1),
            blocks: BTreeMap::from([
                (stone_pos.local_pos().unwrap(), stone),
                (ice_pos.local_pos().unwrap(), ice),
            ]),
        })
        .unwrap();
    let edge = loaded.iter().max_by_key(|c| c.x).unwrap();
    let edge_x = edge.x.checked_add(1).unwrap().checked_mul(16).unwrap();
    let edge_z = edge.z.checked_mul(16).unwrap() + 8;
    assert!(world.chunk(ChunkPos::new(edge.x + 1, edge.z)).is_none());
    let item = official.item_by_name("minecraft:stone").unwrap();
    let positions = [
        Vec3d::new(f64::from(x) + 6.5, 205.0, f64::from(z) + 6.5),
        Vec3d::new(
            f64::from(stone_pos.x) + 0.5,
            201.0,
            f64::from(stone_pos.z) + 0.5,
        ),
        Vec3d::new(
            f64::from(ice_pos.x) + 0.5,
            201.0,
            f64::from(ice_pos.z) + 0.5,
        ),
        Vec3d::new(f64::from(edge_x), 205.0, f64::from(edge_z) + 0.5),
    ];
    let keys = [11, 12, 13, 14].map(|id| EntityKey {
        id: EntityId(id),
        r#gen: EntityGen(1),
    });
    let mut entities = EntityStore::new(EntityId(1));
    let record = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(1),
        drops: keys
            .iter()
            .zip(positions)
            .enumerate()
            .map(|(i, (&entity, pos))| PersistedDrop {
                entity,
                pos,
                velocity: if i == 1 || i == 2 {
                    Vec3d::new(0.2, 0.0, 0.0)
                } else {
                    Vec3d::new(0.0, 0.0, 0.0)
                },
                item: ItemStack::new(item, 1),
                age_ticks: 0,
                pickup_delay_ticks: 10,
                pickup_owner: None,
                infinite_age: false,
            })
            .collect(),
    };
    entities
        .restore_drops_from_record(&record)
        .unwrap()
        .install(world.spatial_mut())
        .unwrap();
    world.finish_startup_restore();
    let rev = world.revision();
    assert_eq!(world.block_state(stone_pos), Some(stone));
    assert_eq!(world.block_state(ice_pos), Some(ice));
    assert_eq!(
        world.block_state(stone_pos.offset(0, 1, 0).unwrap()),
        Some(BlockStateId::AIR)
    );
    assert_eq!(
        world.block_state(ice_pos.offset(0, 1, 0).unwrap()),
        Some(BlockStateId::AIR)
    );

    let friction = OfficialSlipperiness(&official);
    let collision = WorldCollisionRead::new(&world, &official, &friction);
    assert_eq!(collision.is_solid(stone_pos), Some(true));
    assert_eq!(collision.is_solid(ice_pos), Some(true));
    let stone_slip = official
        .block_slipperiness(official.block_id(stone).unwrap())
        .unwrap();
    let ice_slip = official
        .block_slipperiness(official.block_id(ice).unwrap())
        .unwrap();
    near(stone_slip, 0.6);
    near(ice_slip, 0.989);
    near(collision.block_slipperiness(stone_pos).unwrap(), stone_slip);
    near(collision.block_slipperiness(ice_pos).unwrap(), ice_slip);

    let falling = plan_drop_motion(&collision, entities.get(keys[0]).unwrap(), false, true)
        .unwrap()
        .unwrap();
    assert_eq!(falling.entity, keys[0]);
    assert_eq!(falling.before.pos, positions[0]);
    near(falling.after.pos.y, positions[0].y - 0.04);
    near(falling.after.velocity.y, -0.04 * 0.98);
    assert!(!falling.after.on_ground && falling.after.moved);
    let stone_step = plan_drop_motion(&collision, entities.get(keys[1]).unwrap(), true, true)
        .unwrap()
        .unwrap();
    let ice_step = plan_drop_motion(&collision, entities.get(keys[2]).unwrap(), true, true)
        .unwrap()
        .unwrap();
    for candidate in [stone_step, ice_step] {
        assert!(candidate.after.on_ground && candidate.after.moved);
        near(candidate.after.pos.y, 201.0);
        near(candidate.after.velocity.y, 0.0);
        near(candidate.after.pos.x, candidate.before.pos.x + 0.2);
    }
    near(stone_step.after.velocity.x, 0.2 * 0.98 * stone_slip);
    near(ice_step.after.velocity.x, 0.2 * 0.98 * ice_slip);
    assert!(stone_step.after.velocity.x < ice_step.after.velocity.x);

    // The last real owner record's half-open AABB crosses the loaded edge.
    assert_eq!(
        collision.is_solid(BlockPos::new(edge_x - 1, 205, edge_z)),
        Some(false)
    );
    assert_eq!(collision.is_solid(BlockPos::new(edge_x, 205, edge_z)), None);
    assert_eq!(
        plan_drop_motion(&collision, entities.get(keys[3]).unwrap(), false, true),
        Err(DropPhysicsError::UnloadedChunk)
    );
    // These public motion results are candidates, not a fabricated commit.
    for (key, pos) in keys.into_iter().zip(positions) {
        assert_eq!(entities.get(key).unwrap().pos, pos);
    }
    assert_eq!(world.revision(), rev);
}

async fn lifecycle(net: &NetHandle) -> LifecycleEvent {
    timeout(WAIT, async {
        loop {
            if let Ok(event) = net.try_recv_lifecycle() {
                return event;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual socket lifecycle")
}

struct MotionPeer {
    conn: ConnId,
    recipient: Recipient,
    uuid: Uuid,
    name: String,
    entity_id: EntityId,
    io: ConnectionIo,
    net: NetHandle,
    client: TestClient,
    shutdown: oneshot::Sender<()>,
    listener: JoinHandle<std::io::Result<()>>,
}

async fn motion_peer(
    official: &OfficialData,
    name: &str,
    player: PlayerId,
    entity_id: EntityId,
    compression: Option<usize>,
) -> MotionPeer {
    let config = ListenerConfig {
        max_connections: 1,
        packet_capacity: 16,
        critical_capacity: 16,
        visual_capacity: 4,
        negotiation_timeout: WAIT,
        compression_threshold: compression,
        offline_login: true,
    };
    let config_packets = ConfigurationPackets::new(
        official.config_registries().to_vec(),
        official.config_tags().clone(),
        official.enabled_features().clone(),
    )
    .unwrap();
    let (listener, net) = TcpServerListener::bind("127.0.0.1:0", config, config_packets)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, stop) = oneshot::channel();
    let listener = tokio::spawn(listener.run(stop));
    let username = name.to_owned();
    let client = tokio::spawn(async move { TestClient::connect_and_login(addr, &username).await });
    let LifecycleEvent::Connected { conn, peer, mut io } = lifecycle(&net).await else {
        panic!("Connected");
    };
    assert!(peer.ip().is_loopback());
    let LifecycleEvent::LoginRequested {
        conn: requested,
        username,
        uuid,
        respond,
    } = lifecycle(&net).await
    else {
        panic!("LoginRequested");
    };
    assert_eq!(
        (requested, username.as_str(), uuid),
        (conn, name, offline_player_uuid(name))
    );
    let generation = ConnGen(1);
    respond
        .send(LoginDecision::Accept {
            player_id: player,
            conn_gen: generation,
            session_id: Uuid::new_v4(),
        })
        .unwrap();
    let LifecycleEvent::LoginComplete {
        conn: login,
        username,
        uuid: admitted,
        player_id,
        conn_gen,
    } = lifecycle(&net).await
    else {
        panic!("LoginComplete");
    };
    assert_eq!(
        (login, username.as_str(), admitted, player_id, conn_gen),
        (conn, name, uuid, player, generation)
    );
    let LifecycleEvent::ConfigComplete {
        conn: configured,
        player_id,
        conn_gen,
        ..
    } = lifecycle(&net).await
    else {
        panic!("ConfigComplete");
    };
    assert_eq!(
        (configured, player_id, conn_gen),
        (conn, player, generation)
    );
    timeout(WAIT, async {
        while io
            .delivery_counter()
            .flushed_packet_count(conn, generation)
            .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual active Play endpoint");

    let dimension = Identifier::new("minecraft", "overworld").unwrap();
    let login = PlayLogin {
        entity_id: i32::try_from(entity_id.0).unwrap(),
        is_hardcore: false,
        dimension_names: vec![dimension.clone()],
        max_players: 4,
        view_distance: 2,
        simulation_distance: 2,
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        spawn_info: CommonPlayerSpawnInfo {
            dimension_type: official
                .dimension_type_by_name("minecraft:overworld")
                .unwrap(),
            dimension_name: dimension,
            hashed_seed: 0,
            game_mode: 0,
            previous_game_mode: None,
            is_debug: false,
            is_flat: false,
            death_location: None,
            portal_cooldown: 0,
            sea_level: official.overworld_sea_level(),
        },
        online_mode: false,
        enforces_secure_chat: false,
    };
    let frame = io.encode_play(&login).unwrap();
    io.try_send_critical(frame, &mut InboxMetrics::default())
        .unwrap();
    let mut client = timeout(WAIT, client).await.unwrap().unwrap().unwrap();
    assert_eq!(
        client.recv_packet_timeout(WAIT).await.unwrap().unwrap().id,
        PlayLogin::PACKET_ID
    );
    MotionPeer {
        conn,
        recipient: Recipient {
            player,
            conn_gen: generation,
            compression_threshold: compression,
            protocol_state: ProtocolState::Play,
        },
        uuid,
        name: name.to_owned(),
        entity_id,
        io,
        net,
        client,
        shutdown,
        listener,
    }
}

struct ForwardingSocketSink {
    peers: BTreeMap<PlayerId, MotionPeer>,
    observed: Vec<(PlayerId, OutboundFrame)>,
    metrics: InboxMetrics,
}

impl PublishSink for ForwardingSocketSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        let stopped = |reason| EnqueueProgress {
            consumed: 0,
            visual_dropped: 0,
            stop: Some(reason),
        };
        let Some(peer) = self.peers.get_mut(&player) else {
            return stopped(DeliveryStop::Closed);
        };
        if peer.recipient.conn_gen != conn_gen {
            return stopped(DeliveryStop::StaleConnection);
        }
        let mut result = EnqueueProgress {
            consumed: 0,
            visual_dropped: 0,
            stop: None,
        };
        for frame in frames {
            let OutboundFrame::Critical(packet) = frame else {
                panic!("drop motion is a real critical packet");
            };
            match peer.io.try_send_critical(packet.clone(), &mut self.metrics) {
                Ok(()) => {
                    result.consumed += 1;
                    self.observed.push((player, frame.clone()));
                }
                Err(OutboundError::CriticalFull(_)) => {
                    result.stop = Some(DeliveryStop::Backpressure);
                    break;
                }
                Err(OutboundError::Closed) => {
                    result.stop = Some(DeliveryStop::Closed);
                    break;
                }
                Err(_) => {
                    result.stop = Some(DeliveryStop::InvalidProgress);
                    break;
                }
            }
        }
        result
    }
}

fn assert_motion(raw: RawPacket, expected: &TeleportEntity) {
    assert_eq!(raw.id, TeleportEntity::PACKET_ID);
    let mut body = PacketReader::new(&raw.payload);
    assert_eq!(body.read_varint().unwrap(), expected.entity_id);
    assert_eq!(body.read_dvec3().unwrap(), expected.position);
    assert_eq!(body.read_dvec3().unwrap(), expected.delta_movement);
    assert_eq!(body.read_f32().unwrap(), expected.yaw);
    assert_eq!(body.read_f32().unwrap(), expected.pitch);
    assert_eq!(body.read_i32().unwrap(), expected.flags.bits());
    assert_eq!(body.read_bool().unwrap(), expected.on_ground);
    assert!(body.is_empty());
}

#[tokio::test]
async fn t2_publish_drop_motion_grouped_encoding_and_validation() {
    let (_, official) = official_assets();
    let mut world = WorldState::new(4);
    let mut entities = EntityStore::new(EntityId(1));
    let item = official.item_by_name("minecraft:stone").unwrap();
    let key = EntityKey {
        id: EntityId(90),
        r#gen: EntityGen(2),
    };
    let position = Vec3d::new(2.25, 65.5, -1.5);
    let velocity = Vec3d::new(0.125, -0.0392, 0.25);
    // Restore a real owner record and spatial entry. This is a chosen
    // committed snapshot for the publication helper, not a claim that the
    // current engine already commits motion candidates into that owner.
    entities
        .restore_drops_from_record(&DropSaveRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            save_gen: SaveGen(1),
            drops: vec![PersistedDrop {
                entity: key,
                pos: position,
                velocity,
                item: ItemStack::new(item, 1),
                age_ticks: 1,
                pickup_delay_ticks: 10,
                pickup_owner: None,
                infinite_age: false,
            }],
        })
        .unwrap()
        .install(world.spatial_mut())
        .unwrap();
    // Allocate the exact owner identities BEFORE the Play Login frames.
    // Three visible real sockets across two negotiated compression profiles,
    // and a fourth admitted real socket outside the viewer set.
    let wire = [
        entities.alloc_entity_id().unwrap(),
        entities.alloc_entity_id().unwrap(),
        entities.alloc_entity_id().unwrap(),
        entities.alloc_entity_id().unwrap(),
    ];
    let (a, b, c, far) = tokio::join!(
        motion_peer(&official, "DropWireA", PlayerId(1), wire[0], Some(1)),
        motion_peer(&official, "DropWireB", PlayerId(2), wire[1], Some(1)),
        motion_peer(&official, "DropWireC", PlayerId(3), wire[2], None),
        motion_peer(&official, "DropWireFar", PlayerId(4), wire[3], None),
    );
    let peers = [a, b, c, far]
        .into_iter()
        .map(|peer| (peer.recipient.player, peer))
        .collect::<BTreeMap<_, _>>();
    let mut players = PlayerStore::new();
    for (&id, peer) in &peers {
        let pos = if id == PlayerId(4) {
            Vec3d::new(500.0, 65.0, 0.0)
        } else {
            Vec3d::new(f64::from(u32::try_from(id.0).unwrap()), 65.0, 0.0)
        };
        let record = PlayerRecord::new(
            peer.uuid,
            peer.name.clone(),
            peer.entity_id,
            pos,
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            peer.recipient.conn_gen,
        )
        .unwrap();
        players.admit(id, record, world.spatial_mut()).unwrap();
    }
    let viewed = world
        .spatial()
        .query_radius(position, VISIBILITY_RADIUS)
        .unwrap();
    let visible = viewed
        .entries
        .iter()
        .filter_map(|entry| match entry.id {
            SpatialId::Player(player) => Some(peers[&player].recipient),
            SpatialId::Entity(_) => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        visible.iter().map(|r| r.player).collect::<BTreeSet<_>>(),
        BTreeSet::from([PlayerId(1), PlayerId(2), PlayerId(3)])
    );
    let drop = entities.get(key).unwrap();
    let packet = TeleportEntity {
        entity_id: i32::try_from(drop.key.id.0).unwrap(),
        position: DVec3::new(drop.pos.x, drop.pos.y, drop.pos.z),
        delta_movement: DVec3::new(drop.velocity.x, drop.velocity.y, drop.velocity.z),
        yaw: 0.0,
        pitch: 0.0,
        flags: PlayerPositionFlags::empty(),
        on_ground: false,
    };
    let mut sink = ForwardingSocketSink {
        peers,
        observed: vec![],
        metrics: InboxMetrics::default(),
    };
    let recipients = [visible[2], visible[0], visible[1]];
    let report = publish_drop_motion(&mut sink, &recipients, &packet).unwrap();
    assert_eq!(report.queued_frames, 3);
    assert_eq!(report.dropped_visual_frames, 0);
    assert!(report.pending.is_empty() && report.unavailable.is_empty());
    assert_eq!(
        sink.observed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [PlayerId(1), PlayerId(2), PlayerId(3)]
    );
    // Actual retained identical Bytes allocation for the same compression
    // profile, with different framed bytes across the two real profiles.
    assert_eq!(
        sink.observed[0].1.packet().as_bytes().as_ptr(),
        sink.observed[1].1.packet().as_bytes().as_ptr()
    );
    assert_ne!(
        sink.observed[0].1.packet().as_bytes(),
        sink.observed[2].1.packet().as_bytes()
    );
    for (id, frame) in &sink.observed {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(sink.peers[id].recipient.compression_threshold);
        assert_eq!(frame.packet(), &framer.encode_to_encoded(&packet).unwrap());
        let mut wire = BytesMut::from(frame.packet().as_bytes());
        assert_motion(
            framer.try_decode_frame(&mut wire).unwrap().unwrap(),
            &packet,
        );
        assert!(wire.is_empty());
    }
    for id in [PlayerId(1), PlayerId(2), PlayerId(3)] {
        let peer = sink.peers.get_mut(&id).unwrap();
        let raw = timeout(WAIT, async {
            loop {
                let raw = peer
                    .client
                    .recv_packet_timeout(WAIT)
                    .await
                    .unwrap()
                    .expect("actual delivered drop motion");
                // TestClient answers the real transport keepalive. It is
                // distinct from the helper's critical motion frame.
                if raw.id != PlayKeepAliveS2C::PACKET_ID {
                    break raw;
                }
            }
        })
        .await
        .expect("actual motion frame before deadline");
        assert_motion(raw, &packet);
        timeout(WAIT, async {
            while peer
                .io
                .delivery_counter()
                .flushed_packet_count(peer.conn, peer.recipient.conn_gen)
                .unwrap_or(0)
                < 2
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("actual flushed login and drop frame");
    }

    // Invalid packets must return before ANY actual enqueue, including the
    // first profile of a multi-profile recipient list.
    let accepted = sink.observed.len();
    for invalid in [
        TeleportEntity {
            entity_id: -1,
            ..packet
        },
        TeleportEntity {
            position: DVec3::new(f64::NAN, 65.0, 0.0),
            ..packet
        },
        TeleportEntity {
            delta_movement: DVec3::new(f64::INFINITY, 0.0, 0.0),
            ..packet
        },
        TeleportEntity {
            flags: PlayerPositionFlags::X,
            ..packet
        },
    ] {
        assert!(matches!(
            publish_drop_motion(&mut sink, &recipients, &invalid),
            Err(PublishError::InvalidInput(_))
        ));
        assert_eq!(sink.observed.len(), accepted);
    }
    assert_eq!(sink.metrics.critical_overflows, 0);
    // The non-viewer never received an enqueue from the helper.
    assert!(
        !sink
            .observed
            .iter()
            .any(|(player, _)| *player == PlayerId(4))
    );
    for (_, peer) in sink.peers {
        std::mem::drop(peer.client);
        let _ = peer.shutdown.send(());
        let LifecycleEvent::Disconnected { conn, .. } = lifecycle(&peer.net).await else {
            panic!("actual disconnected lifecycle");
        };
        assert_eq!(conn, peer.conn);
        timeout(WAIT, peer.listener)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
