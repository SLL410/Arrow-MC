//! D-035 deterministic process-crash cuts around real filled-container breaks.
use super::common::{shared_official_arc, shared_official_data};
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::{ArrowEngine, EngineStopReport},
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistCommand,
        PersistEvent, PersistHandle, PersistKey, PersistRecord, PersistedBlockEntity,
        PersistedContainer, PersistedDrop, PlayerSaveRecord, WorldStorageKey,
        region_store::ArwV2RegionStore,
    },
    state::world::{BlockEntityData, WorldState},
};
use arrow_game::{
    item::{ComponentPatchEntry, EnchantmentLevels, ItemStack},
    types::{
        BlockEntityGen, BlockPos, BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey, GameMode,
        ItemId, ItemRead, Rotation, SaveGen, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, PacketReader, RawPacket, ServerboundPacket,
    generated::{packet_ids::play, registries::menu},
    offline_player_uuid,
    packets::{
        inventory::{
            ChangedSlot, ClickType, ContainerClickC2S, ContainerSetContent, HashedStack,
            ItemStack as WireStack, OpenScreen, SetCarriedItemC2S,
        },
        play::{
            BlockChangedAck, BlockFace, BlockUpdate, InteractionHand, PlayerPositionFlags,
            UseItemOn,
        },
        play_s2c_world_blocks::read_combined_chunk_coords,
    },
};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes,
            RegionCoord, ZlibCompressor,
        },
        wal::{StdDirectorySync, WalSchemaBinding},
    },
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3},
};
use bytes::BytesMut;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(12);
const CHILD_WORLD: &str = "ARROW_N3_BREAK_CRASH_CHILD_WORLD";
const CASE: &str = "container_break_crash_gate::t2_arw_break_crash_conserves_items";
const ACTOR: &str = "BreakCrashActor";
const VIEWER: &str = "BreakCrashViewer";
const C: ChunkPos = ChunkPos::new(0, 0);
const SINGLE: BlockPos = BlockPos::new(1, 65, 1);
const ANCHOR: BlockPos = BlockPos::new(3, 65, 1);
const LEFT: BlockPos = BlockPos::new(4, 65, 2);
const LEFT_PARTNER: BlockPos = BlockPos::new(5, 65, 2);
const RIGHT: BlockPos = BlockPos::new(2, 65, 5);
const RIGHT_PARTNER: BlockPos = BlockPos::new(1, 65, 5);
const FURNACE: BlockPos = BlockPos::new(4, 65, 4);
const HOPPER: BlockPos = BlockPos::new(4, 65, 6);
const TARGETS: [BlockPos; 5] = [SINGLE, LEFT, RIGHT, FURNACE, HOPPER];
const ACTOR_POS: Vec3d = Vec3d::new(3.5, 65.0, 3.5);
const VIEWER_POS: Vec3d = Vec3d::new(3.5, 65.0, 2.75);
// One autosave period is 100 ticks (5 s). Every period writes the seeded drop,
// so each completed checkpoint raises the durable drop generation by one.
const SAVE_WAIT: Duration = Duration::from_secs(20);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-container-crash-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn case(&self, index: usize) -> PathBuf {
        let root = self.0.join(format!("case-{index}"));
        fs::create_dir(&root).unwrap();
        root
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("container crash evidence: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn config(root: &Path) -> EngineConfig {
    EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: root.to_owned(),
        plugins_dir: root.join("plugins"),
        max_players: 4,
        view_distance: 2,
        storage_format: WorldStorageFormat::ArwV2Wal,
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        ..EngineConfig::default()
    }
}
fn state_name(o: &OfficialData, id: u32) -> String {
    let s = BlockStateId(id);
    let name = o.block_name(o.block_id(s).unwrap()).unwrap();
    let props = o.block_state_properties(s).unwrap();
    if props.is_empty() {
        name.to_owned()
    } else {
        format!(
            "{name}[{}]",
            props
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}
type RegionInputs = BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>;
fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").unwrap()
}
fn courtyard_baseline(o: &OfficialData) -> RegionInputs {
    // Match the real boot's canonical courtyard: the durable marker includes
    // exact global section state data, not merely a matching region name.
    let mut world = WorldState::new(64);
    let biome = o.biome_id("minecraft:plains").unwrap();
    assert!(world.ensure_courtyard_chunks(o, biome).unwrap() > 0);
    let positions = world.loaded_chunk_positions();
    let mut ids = BTreeSet::from([BlockStateId::AIR.0]);
    for &pos in &positions {
        let chunk = world.chunk(pos).unwrap();
        assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        for n in 0..section_count {
            ids.extend(chunk.section(n).unwrap().to_dense_u32());
        }
    }
    let names = ids.iter().map(|&id| state_name(o, id)).collect::<Vec<_>>();
    let local = ids
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, u32::try_from(i).unwrap()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(local[&BlockStateId::AIR.0], 0);
    let mut regions = RegionInputs::new();
    for pos in positions {
        let chunk = world.chunk(pos).unwrap();
        let region = RegionCoord::from_chunk(pos.x, pos.z);
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        assert_eq!(section_count, 24);
        let sections = (0..section_count)
            .map(|n| {
                let section = chunk.section(n).unwrap();
                Arc::new(if let Some(id) = section.is_uniform() {
                    CompactSection::Uniform(local[&id.0])
                } else {
                    CompactSection::Dense(Box::new(section.to_dense_u32().map(|id| local[&id])))
                })
            })
            .collect();
        regions
            .entry((world_key(), region))
            .or_insert_with(|| ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
                section_min_y: -4,
                section_count: 24,
                palettes: GlobalPalettes {
                    blocks: names.clone(),
                    biomes: vec!["minecraft:plains".to_owned()],
                },
                chunks: Vec::new(),
            })
            .chunks
            .push(ArwV2ChunkInput {
                cx: pos.x,
                cz: pos.z,
                block_sections: sections,
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: Vec::new(),
                wire_cache: None,
            });
    }
    regions
}
fn persist(root: &Path) -> PersistHandle {
    let official = shared_official_arc();
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let baseline = courtyard_baseline(&official);
    let store = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    let handle = PersistHandle::open_or_bootstrap_arw_v2(
        root,
        16,
        schema,
        store,
        Arc::new(StdDirectorySync),
        baseline,
    )
    .unwrap();
    assert!(handle.arw_only());
    handle
}
type Entry = (BlockPos, BlockStateId, PersistedBlockEntity);
fn entry(
    pos: BlockPos,
    name: &str,
    generation: u64,
    capacity: usize,
    slots: BTreeMap<usize, ItemStack>,
    nbt: TypedNbtCompound,
) -> Entry {
    let o = shared_official_data();
    let state = o.block_state_by_name(name).unwrap();
    let kind = o
        .block_entity_type_name(o.block_entity_type_for_state(state).unwrap())
        .unwrap()
        .to_owned();
    (
        pos,
        state,
        PersistedBlockEntity {
            kind,
            generation: BlockEntityGen(generation),
            nbt,
            container: Some(PersistedContainer {
                capacity,
                revision: 0,
                slots,
            }),
            container_rev: 0,
        },
    )
}
fn clean_persist(handle: &mut PersistHandle) -> arrow_engine::persist::ShutdownReport {
    let r = handle.shutdown_and_drain(WAIT).unwrap();
    assert_eq!(
        (
            r.metrics.pending_commands,
            r.metrics.pending_saves,
            r.metrics.unresolved_failed_saves,
            r.metrics.failed
        ),
        (0, 0, 0, 0)
    );
    r
}

fn decode<T>(
    raw: &RawPacket,
    id: i32,
    read: impl FnOnce(&mut PacketReader<'_>) -> arrow_protocol::ProtocolResult<T>,
) -> Option<T> {
    if raw.id != id {
        return None;
    }
    let mut reader = PacketReader::new(&raw.payload);
    let value = read(&mut reader).unwrap();
    assert!(reader.is_empty());
    Some(value)
}

async fn wait<T>(client: &mut TestClient, mut parse: impl FnMut(&RawPacket) -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "missing required live packet");
        if let Some(raw) = client
            .recv_packet_timeout(remaining.min(Duration::from_millis(250)))
            .await
            .unwrap()
        {
            assert_ne!(raw.id, play::clientbound::DISCONNECT);
            if let Some(value) = parse(&raw) {
                return value;
            }
        }
    }
}

async fn join(addr: SocketAddr, name: &str, expected: Vec3d) -> TestClient {
    let mut client = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, name))
        .await
        .unwrap()
        .unwrap();
    let mut chunks = BTreeSet::new();
    let mut pose = None;
    wait(&mut client, |raw| {
        if raw.id == play::clientbound::PLAYER_POSITION {
            let mut r = PacketReader::new(&raw.payload);
            assert!(r.read_varint().unwrap() > 0);
            let pos = r.read_dvec3().unwrap();
            assert_eq!(pos, glam::DVec3::new(expected.x, expected.y, expected.z));
            assert!(r.read_dvec3().unwrap().is_finite());
            assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
            assert!(
                PlayerPositionFlags::from_bits(r.read_i32().unwrap())
                    .unwrap()
                    .is_empty()
                    && r.is_empty()
            );
            pose = Some(pos);
        }
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            chunks
                .insert(read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap());
        }
        (chunks.len() >= 9 && pose.is_some()).then_some(())
    })
    .await;
    assert!((-1..=1).all(|x| (-1..=1).all(|z| chunks.contains(&(x, z)))));
    client.send_player_loaded().await.unwrap();
    client
        .send_move(pose.unwrap(), 0.0, 0.0, true)
        .await
        .unwrap();
    client
}

async fn content(client: &mut TestClient, window: i32) -> ContainerSetContent {
    wait(client, |raw| {
        decode(
            raw,
            ContainerSetContent::PACKET_ID,
            ContainerSetContent::decode_body,
        )
        .filter(|c| c.container_id == window)
    })
    .await
}

async fn open(client: &mut TestClient, pos: BlockPos) -> ContainerSetContent {
    let mut buf = BytesMut::new();
    UseItemOn {
        hand: InteractionHand::MainHand,
        location: arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z),
        face: BlockFace::Up,
        cursor_x: 0.5,
        cursor_y: 0.5,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: 1,
    }
    .encode(&mut buf)
    .unwrap();
    client
        .send_packet(UseItemOn::PACKET_ID, &buf)
        .await
        .unwrap();
    let screen = wait(client, |raw| {
        decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body)
    })
    .await;
    assert!((1..=100).contains(&screen.container_id));
    assert_eq!(
        screen.menu_type,
        menu::by_name("minecraft:generic_9x3").unwrap()
    );
    let value = content(client, screen.container_id).await;
    assert_eq!(value.items.len(), 63);
    assert_eq!(value.carried_item, WireStack::Empty);
    value
}

fn wire(item: ItemId, count: u16) -> WireStack {
    WireStack::Present {
        item_id: i32::try_from(item.0).unwrap(),
        count: i32::from(count),
        patch: Default::default(),
    }
}

fn hash(item: ItemId, count: u16) -> HashedStack {
    HashedStack::Present {
        item_id: i32::try_from(item.0).unwrap(),
        count: i32::from(count),
        added_hashes: vec![],
        removed: vec![],
    }
}

async fn click(
    client: &mut TestClient,
    current: &ContainerSetContent,
    slot: usize,
    changed: HashedStack,
    carried: HashedStack,
) {
    let slot = i16::try_from(slot).unwrap();
    let mut buf = BytesMut::new();
    ContainerClickC2S {
        container_id: current.container_id,
        state_id: current.state_id,
        slot,
        button: 0,
        click_type: ClickType::Pickup,
        changed_slots: vec![ChangedSlot {
            slot,
            stack: changed,
        }],
        carried_item: carried,
    }
    .encode_body(&mut buf)
    .unwrap();
    client
        .send_packet(ContainerClickC2S::PACKET_ID, &buf)
        .await
        .unwrap();
}

fn arw_only(root: &Path) {
    fn visit(dir: &Path, archives: &mut usize) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                visit(&p, archives);
            } else {
                assert!(
                    !(dir.file_name().is_some_and(|s| s == "chunks")
                        && p.extension().is_some_and(|s| s == "json"))
                );
                if p.extension().is_some_and(|s| s == "arw") {
                    *archives += 1;
                }
            }
        }
    }
    assert!(
        fs::read(root.join("arw_v2.mode"))
            .unwrap()
            .starts_with(b"ARWWLD02:durable-v1")
    );
    assert!(root.join("arw_v2.ready").is_file());
    let mut archives = 0;
    visit(root, &mut archives);
    assert!(archives > 0);
}
fn stop_report(r: EngineStopReport, wrote: bool) {
    assert_eq!(
        (
            r.critical_overflows,
            r.snapshot_overflows,
            r.sdk_command_overflows,
            r.sdk_callback_faults,
            r.closed_unsent_frames
        ),
        (0, 0, 0, 0, 0)
    );
    let m = r.persistence.metrics;
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves,
            m.failed
        ),
        (0, 0, 0, 0)
    );
    if wrote {
        assert!(m.written > 0);
    }
}

#[derive(Clone)]
struct Fixture {
    entries: Vec<Entry>,
    players: [PlayerSaveRecord; 2],
    drops: DropSaveRecord,
    cursor: ItemStack,
}
fn stack(name: &str, count: u16) -> ItemStack {
    ItemStack::new(shared_official_data().item_by_name(name).unwrap(), count)
}
fn tool(name: &str) -> ItemStack {
    let mut result = stack(name, 1);
    result.components.unbreakable = ComponentPatchEntry::Add(true);
    // Legitimate efficient survival tools; no creative or direct mutation.
    let efficiency = shared_official_data()
        .enchantment_by_name("minecraft:efficiency")
        .unwrap();
    result.components.enchantments =
        ComponentPatchEntry::Add(EnchantmentLevels(BTreeMap::from([(efficiency, 5)])));
    result
}
fn player(name: &str, pos: Vec3d, slots: BTreeMap<u8, ItemStack>) -> PlayerSaveRecord {
    PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: offline_player_uuid(name),
        save_gen: SaveGen(1),
        pos,
        rot: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots,
        effects: Vec::new(),
        cursor_item: None,
    }
}
impl Fixture {
    fn new() -> Self {
        let mut damaged = stack("minecraft:diamond_sword", 1);
        damaged.set_damage(7);
        let cursor = stack("minecraft:coal", 7);
        let players = [
            player(
                ACTOR,
                ACTOR_POS,
                BTreeMap::from([
                    (0, tool("minecraft:netherite_axe")),
                    (1, tool("minecraft:netherite_pickaxe")),
                ]),
            ),
            player(VIEWER, VIEWER_POS, BTreeMap::from([(0, cursor.clone())])),
        ];
        let chest = |pos, kind, generation, slots| {
            entry(pos, kind, generation, 27, slots, TypedNbtCompound::new())
        };
        // Both half directions in DIFFERENT pairs; the other physical half
        // must survive its own neighbor destruction.
        let entries = vec![
            chest(
                SINGLE,
                "minecraft:chest[facing=north,type=single]",
                41,
                BTreeMap::from([(0, damaged), (1, stack("minecraft:emerald", 5))]),
            ),
            chest(
                ANCHOR,
                "minecraft:chest[facing=north,type=single]",
                42,
                BTreeMap::from([(2, stack("minecraft:bone", 3))]),
            ),
            chest(
                LEFT,
                "minecraft:chest[facing=north,type=left]",
                43,
                BTreeMap::from([(4, stack("minecraft:lapis_lazuli", 11))]),
            ),
            chest(
                LEFT_PARTNER,
                "minecraft:chest[facing=north,type=right]",
                44,
                BTreeMap::from([(5, stack("minecraft:diamond_sword", 1))]),
            ),
            chest(
                RIGHT,
                "minecraft:chest[facing=north,type=right]",
                45,
                BTreeMap::from([(6, stack("minecraft:gold_ingot", 13))]),
            ),
            chest(
                RIGHT_PARTNER,
                "minecraft:chest[facing=north,type=left]",
                46,
                BTreeMap::from([(7, stack("minecraft:amethyst_shard", 2))]),
            ),
            entry(
                FURNACE,
                "minecraft:furnace[lit=false]",
                47,
                3,
                BTreeMap::from([
                    (0, stack("minecraft:diamond", 3)),
                    (2, stack("minecraft:iron_ingot", 9)),
                ]),
                TypedNbtCompound::new(),
            ),
            entry(
                HOPPER,
                "minecraft:hopper[facing=east,enabled=false]",
                48,
                5,
                BTreeMap::from([(3, stack("minecraft:redstone", 17))]),
                TypedNbtCompound::new(),
            ),
        ];
        let drops = DropSaveRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            save_gen: SaveGen(1),
            drops: vec![PersistedDrop {
                entity: EntityKey {
                    id: EntityId(41),
                    r#gen: EntityGen(3),
                },
                pos: Vec3d::new(12.5, 65.25, 12.5),
                velocity: Vec3d::new(0.0, 0.0, 0.0),
                item: stack("minecraft:oak_log", 2),
                age_ticks: 0,
                pickup_delay_ticks: 32767,
                pickup_owner: Some(players[0].uuid),
                infinite_age: true,
            }],
        };
        Self {
            entries,
            players,
            drops,
            cursor,
        }
    }
    fn expected(&self, broken: &[BlockPos]) -> Counts {
        let mut counts = Counts::new();
        for player in &self.players {
            for item in player.slots.values() {
                add(&mut counts, item);
            }
        }
        for (_, _, be) in &self.entries {
            for item in be.container.as_ref().unwrap().slots.values() {
                add(&mut counts, item);
            }
        }
        for drop in &self.drops.drops {
            add(&mut counts, &drop.item);
        }
        // Normal non-explosive survival block loot, independently verified
        // against the pinned MC26.3 block loot tables. Seeded contents are
        // already in the total; only the destroyed block item is new.
        for pos in broken {
            let name = match *pos {
                SINGLE | LEFT | RIGHT => "minecraft:chest",
                FURNACE => "minecraft:furnace",
                HOPPER => "minecraft:hopper",
                _ => panic!("unexpected break target {pos:?}"),
            };
            add(&mut counts, &stack(name, 1));
        }
        counts
    }
}
fn seed(root: &Path, fixture: &Fixture) {
    let mut blocks = BTreeMap::new();
    let mut block_entities = BTreeMap::new();
    for (pos, state, be) in &fixture.entries {
        assert_eq!(pos.chunk_pos(), C);
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
        assert!(
            blocks
                .insert(
                    pos.offset(0, 1, 0).unwrap().local_pos().unwrap(),
                    BlockStateId::AIR
                )
                .is_none()
        );
    }
    let chunk = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: C,
        save_gen: SaveGen(1),
        blocks,
        block_entities,
    };
    let mut ops = fixture
        .players
        .iter()
        .cloned()
        .map(CoupledSaveOp::Player)
        .collect::<Vec<_>>();
    ops.push(CoupledSaveOp::ArwChunk {
        world: world_key(),
        record: chunk,
    });
    ops.push(CoupledSaveOp::Drops {
        world: world_key(),
        record: fixture.drops.clone(),
    });
    let mut expected = BTreeSet::from([
        (
            PersistKey::Chunk {
                world: world_key(),
                chunk: C,
            },
            SaveGen(1),
        ),
        (PersistKey::Drops { world: world_key() }, SaveGen(1)),
    ]);
    expected.extend(
        fixture
            .players
            .iter()
            .map(|p| (PersistKey::Player(p.uuid), p.save_gen)),
    );
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled { tx_id: 1, ops })
        .unwrap();
    let report = clean_persist(&mut handle);
    let [
        PersistEvent::CoupledSaved {
            tx_id: 1,
            generations,
        },
    ] = report.events.as_slice()
    else {
        panic!("seed checkpoint not accepted: {:?}", report.events);
    };
    assert_eq!(generations.len(), expected.len());
    assert_eq!(
        generations.iter().cloned().collect::<BTreeSet<_>>(),
        expected
    );
    assert!(report.metrics.written > 0);
}
fn assert_be(be: &BlockEntityData, expected: &PersistedBlockEntity) {
    assert_eq!(be.r#gen, expected.generation);
    assert_eq!(be.kind, expected.kind);
    let container = be.container().unwrap();
    let seed = expected.container.as_ref().unwrap();
    assert_eq!(container.capacity(), seed.capacity);
    assert_eq!(
        container
            .iter()
            .map(|(i, s)| (i, s.clone()))
            .collect::<BTreeMap<_, _>>(),
        seed.slots
    );
}
fn verify_initial_engine(engine: &ArrowEngine, fixture: &Fixture) {
    assert!(engine.persistence_arw_only());
    for (pos, state, be) in &fixture.entries {
        assert_eq!(engine.world_block_state(*pos), Some(*state));
        assert_be(engine.world_block_entity(*pos).unwrap(), be);
    }
}
async fn child_server(root: &Path) {
    let engine = ArrowEngine::boot(config(root)).await.unwrap();
    verify_initial_engine(&engine, &Fixture::new());
    engine.run_until_signal().await.unwrap();
}

struct Live {
    child: Child,
    log: PathBuf,
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Live {
    async fn start(root: &Path) -> (Self, SocketAddr) {
        let log = root.join("child.out");
        let out = fs::File::create_new(&log).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, root)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let mut live = Self { child, log };
        let deadline = Instant::now() + WAIT;
        loop {
            let text = String::from_utf8_lossy(&fs::read(&live.log).unwrap()).into_owned();
            assert!(live.child.try_wait().unwrap().is_none(), "{text}");
            if let Some((addr, _)) = text
                .split_once("ARROW_READY ")
                .and_then(|(_, rest)| rest.split_once('\n'))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(Instant::now() < deadline, "server not ready: {text}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    fn crash(mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "child exited before crash cut"
        );
        // Only this exact test-owned Child handle, never a process name,
        // process group, external server or another worker.
        self.child.kill().unwrap();
        let status = self.child.wait().unwrap();
        assert!(!status.success());
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );
        let text = fs::read_to_string(&self.log).unwrap();
        assert_eq!(text.matches("ARROW_READY ").count(), 1);
        assert!(!text.contains("ARROW_STOP "), "unexpected graceful drain");
    }
}

#[derive(Debug, PartialEq, Eq)]
struct DiskCut {
    players: BTreeMap<Uuid, Vec<u8>>,
    drops: Vec<u8>,
    region_files: BTreeMap<PathBuf, [u8; 32]>,
    intent: Vec<u8>,
}
/// None while the live writer replaces or removes a file under this read.
fn disk_cut(root: &Path, fixture: &Fixture) -> Option<DiskCut> {
    let read = |path: PathBuf| match fs::read(&path) {
        Ok(data) => Some(data),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("{}: {error}", path.display()),
    };
    let world = root.join("worlds").join(hex::encode(world_key().as_str()));
    let region = world.join("region_wal");
    let mut region_files = BTreeMap::new();
    for entry in fs::read_dir(&region).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file());
        // Lock is an owner lease, not persisted chunk content.
        if !entry
            .path()
            .extension()
            .is_some_and(|e| e == "arw" || e == "wal" || e == "ack" || e == "manifest")
        {
            continue;
        }
        let data = read(entry.path())?;
        assert!(
            region_files
                .insert(
                    PathBuf::from(entry.file_name()),
                    Sha256::digest(data).into()
                )
                .is_none()
        );
    }
    assert!(!region_files.is_empty());
    let players = fixture
        .players
        .iter()
        .map(|p| {
            read(root.join("players").join(format!("{}.json", p.uuid))).map(|data| (p.uuid, data))
        })
        .collect::<Option<_>>()?;
    Some(DiskCut {
        players,
        drops: read(world.join("drops.json"))?,
        region_files,
        intent: read(root.join("coupled.wal"))?,
    })
}
fn drop_generation(disk: &DiskCut) -> u64 {
    serde_json::from_slice::<DropSaveRecord>(&disk.drops)
        .unwrap()
        .save_gen
        .0
}
/// Waits for a finished checkpoint: nothing left in the intent journal, the
/// held cursor saved, drops at least at this generation, and two equal reads.
async fn wait_saved(root: &Path, fixture: &Fixture, generation: u64) -> DiskCut {
    let deadline = Instant::now() + SAVE_WAIT;
    let mut last = None;
    loop {
        let disk = disk_cut(root, fixture).filter(|disk| {
            let viewer: PlayerSaveRecord =
                serde_json::from_slice(&disk.players[&fixture.players[1].uuid]).unwrap();
            disk.intent.is_empty()
                && viewer.cursor_item.as_deref() == Some(&fixture.cursor)
                && drop_generation(disk) >= generation
        });
        if let Some(disk) = disk {
            if last.as_ref() == Some(&disk) {
                return disk;
            }
            last = Some(disk);
        } else {
            last = None;
        }
        assert!(Instant::now() < deadline, "no finished checkpoint on disk");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
async fn hold_cursor(viewer: &mut TestClient, marker: &ItemStack) {
    let first = open(viewer, ANCHOR).await;
    assert_eq!(
        first.items[2],
        wire(
            shared_official_data()
                .item_by_name("minecraft:bone")
                .unwrap(),
            3
        )
    );
    let value = wire(marker.item, marker.count);
    let slot = first
        .items
        .iter()
        .enumerate()
        .skip(27)
        .find_map(|(i, s)| (*s == value).then_some(i))
        .expect("actual seeded VIEWER item in menu inventory");
    click(
        viewer,
        &first,
        slot,
        HashedStack::Empty,
        hash(marker.item, marker.count),
    )
    .await;
    let held = content(viewer, first.container_id).await;
    assert_eq!(held.state_id, (first.state_id + 1) & 0x7fff);
    assert_eq!(held.items[slot], WireStack::Empty);
    assert_eq!(held.carried_item, value);
    // No drop/close request. Keep this real nonempty cursor until SIGKILL.
}
async fn select_tool(client: &mut TestClient, slot: i32) {
    let mut buf = BytesMut::new();
    SetCarriedItemC2S { slot }.encode_body(&mut buf).unwrap();
    client
        .send_packet(SetCarriedItemC2S::PACKET_ID, &buf)
        .await
        .unwrap();
}
fn wire_pos(p: BlockPos) -> arrow_protocol::BlockPos {
    arrow_protocol::BlockPos::new(p.x, p.y, p.z)
}
fn partner(target: BlockPos) -> Option<BlockPos> {
    match target {
        LEFT => Some(LEFT_PARTNER),
        RIGHT => Some(RIGHT_PARTNER),
        _ => None,
    }
}
async fn mine(client: &mut TestClient, pos: BlockPos, sequence: i32) {
    let target = wire_pos(pos);
    client
        .send_dig_start(target, BlockFace::Up, sequence)
        .await
        .unwrap();
    client
        .send_dig_finish(target, BlockFace::Up, sequence + 1)
        .await
        .unwrap();
    let other = partner(pos).map(wire_pos);
    let single = shared_official_data()
        .block_state_by_name("minecraft:chest[facing=north,type=single]")
        .unwrap();
    let mut ack = false;
    let mut air = false;
    let mut single_seen = other.is_none();
    wait(client, |raw| {
        if let Some(value) = decode(raw, BlockChangedAck::PACKET_ID, BlockChangedAck::decode) {
            ack |= value.sequence == sequence + 1;
        }
        if let Some(value) = decode(raw, BlockUpdate::PACKET_ID, BlockUpdate::decode) {
            air |= value.pos == target && value.block_state_id == 0;
            single_seen |= other == Some(value.pos)
                && value.block_state_id == i32::try_from(single.0).unwrap();
        }
        (ack && air && single_seen).then_some(())
    })
    .await;
}

type Counts = BTreeMap<Vec<u8>, u64>;
fn add(counts: &mut Counts, stack: &ItemStack) {
    assert!(stack.count > 0);
    let mut identity = stack.clone();
    identity.count = 1;
    // Equality is exact over native count-independent item + ALL components.
    *counts
        .entry(serde_json::to_vec(&identity).unwrap())
        .or_default() += u64::from(stack.count);
}
#[derive(Debug)]
struct DurableCut {
    players: BTreeMap<Uuid, PlayerSaveRecord>,
    drops: DropSaveRecord,
    containers: BTreeMap<BlockPos, BlockEntityData>,
    chunk_generation: u64,
}
fn world_pos(chunk: ChunkPos, local: arrow_game::types::LocalPos) -> BlockPos {
    BlockPos::new(
        chunk
            .x
            .checked_mul(16)
            .unwrap()
            .checked_add(i32::from(local.x))
            .unwrap(),
        i32::from(local.y),
        chunk
            .z
            .checked_mul(16)
            .unwrap()
            .checked_add(i32::from(local.z))
            .unwrap(),
    )
}
fn recover(root: &Path, fixture: &Fixture) -> DurableCut {
    // Only after the test-owned child is killed and its writer lease closed.
    // Open actual recovery, read ALL tracked region owners and all seeded
    // player/drop records, no guessing from files on a live writer.
    let mut handle = persist(root);
    let mut containers = BTreeMap::new();
    let mut chunk_generation = None;
    let regions = handle.tracked_regions();
    assert!(!regions.is_empty());
    for (key, region) in regions {
        assert_eq!(key, world_key());
        for chunk in handle.read_arw_region(key, region).unwrap() {
            if chunk.pos == C {
                assert!(
                    chunk_generation
                        .replace(chunk.durability.save_gen)
                        .is_none()
                );
            }
            for (local, be) in chunk.block_entities {
                assert!(containers.insert(world_pos(chunk.pos, local), be).is_none());
            }
        }
    }
    let player_ids = fixture
        .players
        .iter()
        .map(|p| p.uuid)
        .collect::<BTreeSet<_>>();
    for id in &player_ids {
        handle
            .try_submit(PersistCommand::Load(PersistKey::Player(*id)))
            .unwrap();
    }
    let drops_key = PersistKey::Drops { world: world_key() };
    handle
        .try_submit(PersistCommand::Load(drops_key.clone()))
        .unwrap();
    let drained = clean_persist(&mut handle);
    assert_eq!(drained.events.len(), player_ids.len() + 1);
    let mut players = BTreeMap::new();
    let mut drops = None;
    for event in drained.events {
        match event {
            PersistEvent::Loaded {
                key: PersistKey::Player(id),
                record: Some(PersistRecord::Player(player)),
            } => {
                assert!(player_ids.contains(&id));
                assert_eq!(id, player.uuid);
                assert!(players.insert(id, player).is_none());
            }
            PersistEvent::Loaded {
                key,
                record: Some(PersistRecord::Drops(record)),
            } if key == drops_key => {
                assert!(drops.replace(record).is_none());
            }
            other => panic!("unexpected recovery record: {other:?}"),
        }
    }
    assert_eq!(players.keys().copied().collect::<BTreeSet<_>>(), player_ids);
    let expected = player_ids
        .iter()
        .map(|id| format!("{id}.json"))
        .collect::<BTreeSet<_>>();
    let files = fs::read_dir(root.join("players"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| {
            assert!(entry.file_type().unwrap().is_file());
            entry.file_name().into_string().unwrap()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(files, expected, "unaccounted player owner");
    let drops = drops.expect("actual seeded durable ground owner");
    let mut ids = BTreeSet::new();
    for drop in &drops.drops {
        assert!(ids.insert(drop.entity.id));
        assert!(drop.pos.is_finite() && drop.velocity.is_finite());
    }
    DurableCut {
        players,
        drops,
        containers,
        chunk_generation: chunk_generation.expect("actual durable target chunk"),
    }
}
fn tally(cut: &DurableCut) -> Counts {
    let mut counts = Counts::new();
    for player in cut.players.values() {
        for stack in player.slots.values() {
            add(&mut counts, stack);
        }
        if let Some(stack) = player.cursor_item.as_deref() {
            add(&mut counts, stack);
        }
    }
    for be in cut.containers.values() {
        for (_, stack) in be.container().expect("fixture container owner").iter() {
            add(&mut counts, stack);
        }
    }
    for drop in &cut.drops.drops {
        add(&mut counts, &drop.item);
    }
    counts
}
fn verify_disk_matches_recovery(disk: &DiskCut, cut: &DurableCut) {
    assert!(disk.intent.is_empty());
    for (&id, bytes) in &disk.players {
        let record: PlayerSaveRecord = serde_json::from_slice(bytes).unwrap();
        assert_eq!(cut.players[&id], record);
    }
    let drops: DropSaveRecord = serde_json::from_slice(&disk.drops).unwrap();
    assert_eq!(cut.drops, drops);
}
async fn reboot(root: &Path, fixture: &Fixture, cut: &DurableCut) -> Vec<BlockPos> {
    let engine = ArrowEngine::boot(config(root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    // Observe all states before the first tick or login of this reboot.
    let broken = TARGETS
        .into_iter()
        .filter(|pos| engine.world_block_state(*pos) == Some(BlockStateId::AIR))
        .collect::<Vec<_>>();
    assert_eq!(cut.containers.len(), fixture.entries.len() - broken.len());
    let single = shared_official_data()
        .block_state_by_name("minecraft:chest[facing=north,type=single]")
        .unwrap();
    for (pos, state, seed) in &fixture.entries {
        if broken.contains(pos) {
            assert_eq!(engine.world_block_state(*pos), Some(BlockStateId::AIR));
            assert!(engine.world_block_entity(*pos).is_none());
            assert!(
                !cut.containers.contains_key(pos),
                "orphan BE after durable destruction"
            );
            continue;
        }
        let state = if (*pos == LEFT_PARTNER && broken.contains(&LEFT))
            || (*pos == RIGHT_PARTNER && broken.contains(&RIGHT))
        {
            single
        } else {
            *state
        };
        let actual = engine
            .world_block_entity(*pos)
            .expect("intact block missing BE");
        assert_eq!(engine.world_block_state(*pos), Some(state));
        assert_eq!(Some(actual), cut.containers.get(pos));
        assert_be(actual, seed);
    }
    stop_report(engine.shutdown().await.unwrap(), false);
    broken
}
#[derive(Clone, Copy, Debug)]
enum Cut {
    BeforeSave,
    AfterSave,
}
async fn run_trial(
    root: &Path,
    fixture: &Fixture,
    targets: &[BlockPos],
    cut: Cut,
) -> (bool, Vec<BlockPos>) {
    seed(root, fixture);
    arw_only(root);
    let (live, addr) = Live::start(root).await;
    let mut actor = join(addr, ACTOR, ACTOR_POS).await;
    let mut viewer = join(addr, VIEWER, VIEWER_POS).await;
    hold_cursor(&mut viewer, &fixture.cursor).await;
    // Start right after a finished checkpoint that already holds the cursor:
    // the next one is about 5 s away, and a break takes under one second.
    let before = wait_saved(root, fixture, fixture.drops.save_gen.0 + 1).await;

    let mut selected = 0;
    for (i, &target) in targets.iter().enumerate() {
        let wanted = i32::from(target == FURNACE || target == HOPPER);
        if selected != wanted {
            select_tool(&mut actor, wanted).await;
            selected = wanted;
        }
        mine(&mut actor, target, 1 + 2 * i32::try_from(i).unwrap()).await;
    }
    if matches!(cut, Cut::AfterSave) {
        // The next checkpoint may have begun during the breaks. The one after
        // it starts later than the last one, so it must contain all of them.
        let current = wait_saved(root, fixture, 0).await;
        wait_saved(root, fixture, drop_generation(&current) + 2).await;
    }
    live.crash();
    // Read after the kill, so no save can slip in between. The early cut is
    // proven by unchanged files, not by timing.
    let disk = disk_cut(root, fixture).expect("no writer is left");
    if matches!(cut, Cut::BeforeSave) {
        assert_eq!(disk, before, "a save completed before the early kill");
    }
    println!("break crash cut {cut:?} targets={targets:?}");
    // Both real clients remain connected until SIGKILL; no disconnect or
    // shutdown save may manufacture the witness.
    drop(actor);
    drop(viewer);
    arw_only(root);

    let saved = recover(root, fixture);
    verify_disk_matches_recovery(&disk, &saved);
    let broken = reboot(root, fixture, &saved).await;
    let actual = tally(&saved);
    assert_eq!(
        actual,
        fixture.expected(&broken),
        "item+component conservation (including both inventories and cursor)"
    );
    let viewer = &saved.players[&fixture.players[1].uuid];
    match cut {
        Cut::BeforeSave => {
            assert!(broken.is_empty(), "early cut did not actually roll back");
            assert_eq!(saved.chunk_generation, 1);
            assert_eq!(saved.drops.drops.len(), fixture.drops.drops.len());
            assert_eq!(viewer.cursor_item.as_deref(), Some(&fixture.cursor));
        }
        Cut::AfterSave => {
            assert_eq!(
                broken.as_slice(),
                targets,
                "durable cut did not keep every observed break"
            );
            assert!(saved.chunk_generation > 1 && saved.drops.save_gen.0 > 1);
            assert!(viewer.save_gen.0 > 1);
            assert_eq!(viewer.cursor_item.as_deref(), Some(&fixture.cursor));
        }
    }
    arw_only(root);
    println!(
        "actual recovered cut {cut:?}: broken={broken:?} durable_chunk_gen={} durable_drop_gen={} viewer_cursor={}",
        saved.chunk_generation,
        saved.drops.save_gen.0,
        viewer.cursor_item.is_some()
    );
    (!broken.is_empty(), broken)
}

#[tokio::test]
async fn t2_arw_break_crash_conserves_items() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        child_server(&root).await;
        return;
    }
    assert_eq!(
        std::env::consts::FAMILY,
        "unix",
        "SIGKILL witness requires Unix"
    );
    let scratch = Scratch::new();
    let fixture = Fixture::new();
    let started = Instant::now();
    let (rolled_back, kept) = tokio::time::timeout(Duration::from_secs(85), async {
        let mut rolled_back = 0;
        let mut kept = BTreeSet::new();
        for (index, (targets, cut)) in [
            (&[SINGLE][..], Cut::BeforeSave),
            (&[LEFT][..], Cut::BeforeSave),
            (&TARGETS[..], Cut::AfterSave),
        ]
        .into_iter()
        .enumerate()
        {
            let (postimage, broken) = run_trial(&scratch.case(index), &fixture, targets, cut).await;
            if postimage {
                kept.extend(broken);
            } else {
                rolled_back += 1;
            }
        }
        (rolled_back, kept)
    })
    .await
    .expect("incomplete crash-cut coverage exceeded 85 seconds");
    assert_eq!(rolled_back, 2);
    assert_eq!(
        kept,
        BTreeSet::from(TARGETS),
        "not all five real saved break forms recovered"
    );
    println!(
        "actual crash coverage before_save_rollback={rolled_back} after_save_kept={} elapsed_ms={}",
        kept.len(),
        started.elapsed().as_millis()
    );
}
