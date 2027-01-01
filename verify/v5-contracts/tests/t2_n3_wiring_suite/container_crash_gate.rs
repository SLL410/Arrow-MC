//! Real ARW crash cuts: conservation across the actual durable owners, not packet predictions.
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
    item::ItemStack,
    types::{
        BlockEntityGen, BlockPos, BlockStateId, ChunkPos, DeterministicRng, EntityGen, EntityId,
        EntityKey, GameMode, ItemId, ItemRead, Rotation, SaveGen, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, PacketReader, RawPacket, ServerboundPacket,
    generated::{packet_ids::play, registries::menu},
    offline_player_uuid,
    packets::{
        inventory::{
            ChangedSlot, ClickType, ContainerClickC2S, ContainerSetContent, ContainerSetSlot,
            HashedStack, ItemStack as WireStack, OpenScreen,
        },
        play::{BlockFace, InteractionHand, UseItemOn},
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
    nbt::{TypedNbtCompound, TypedNbtValue},
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3},
};
use bytes::BytesMut;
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

const WAIT: Duration = Duration::from_secs(15);
const CHILD_WORLD: &str = "ARROW_CONTAINER_CRASH_GATE_CHILD_WORLD";
const CASE: &str = "container_crash_gate::t2_arw_container_transfer_crash_conserves_items";
const PLAYER: &str = "CrashGateActor";
const CHEST: BlockPos = BlockPos::new(2, 65, 2);
const HOPPER: BlockPos = BlockPos::new(2, 65, 4);
const TARGET: BlockPos = BlockPos::new(3, 65, 4);
const ABOVE: BlockPos = BlockPos::new(2, 66, 4);
const C: ChunkPos = ChunkPos::new(0, 0);
const SEED: u64 = 0xC0A7_A17E_2603;
const PLAYER_COUNT: u16 = 7;
const CHEST_COUNT: u16 = 11;
const HOPPER_COUNT: u16 = 5;
const ABOVE_COUNT: u16 = 4;
const DROP_COUNT: u16 = 2;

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

#[derive(Clone, Copy)]
struct Items {
    player: ItemId,
    chest: ItemId,
    hopper: ItemId,
    drop: ItemId,
}

impl Items {
    fn official() -> Self {
        let o = shared_official_data();
        Self {
            player: o.item_by_name("minecraft:stone").unwrap(),
            chest: o.item_by_name("minecraft:dirt").unwrap(),
            hopper: o.item_by_name("minecraft:cobblestone").unwrap(),
            drop: o.item_by_name("minecraft:oak_log").unwrap(),
        }
    }

    fn expected(self) -> BTreeMap<ItemId, u64> {
        let counts = BTreeMap::from([
            (self.player, u64::from(PLAYER_COUNT)),
            (self.chest, u64::from(CHEST_COUNT)),
            (self.hopper, u64::from(HOPPER_COUNT + ABOVE_COUNT)),
            (self.drop, u64::from(DROP_COUNT)),
        ]);
        assert_eq!(counts.len(), 4);
        counts
    }

    fn entries(self) -> Vec<Entry> {
        let mut nbt = TypedNbtCompound::new();
        nbt.insert("TransferCooldown", TypedNbtValue::Int(0));
        vec![
            entry(
                CHEST,
                "minecraft:chest[facing=north,type=single]",
                41,
                27,
                BTreeMap::from([(0, ItemStack::new(self.chest, CHEST_COUNT))]),
                TypedNbtCompound::new(),
            ),
            entry(
                HOPPER,
                "minecraft:hopper[facing=east,enabled=true]",
                42,
                5,
                BTreeMap::from([(0, ItemStack::new(self.hopper, HOPPER_COUNT))]),
                nbt,
            ),
            entry(
                TARGET,
                "minecraft:chest[facing=north,type=single]",
                43,
                27,
                BTreeMap::new(),
                TypedNbtCompound::new(),
            ),
            entry(
                ABOVE,
                "minecraft:chest[facing=north,type=single]",
                44,
                27,
                BTreeMap::from([(0, ItemStack::new(self.hopper, ABOVE_COUNT))]),
                TypedNbtCompound::new(),
            ),
        ]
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

fn seed(root: &Path, items: Items, entries: &[Entry]) {
    let mut blocks = BTreeMap::new();
    let mut block_entities = BTreeMap::new();
    for (pos, state, be) in entries {
        assert_eq!(pos.chunk_pos(), C);
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
    }
    for pos in [CHEST, TARGET, ABOVE] {
        let above = pos.offset(0, 1, 0).unwrap().local_pos().unwrap();
        assert!(blocks.insert(above, BlockStateId::AIR).is_none());
    }
    let player = PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: offline_player_uuid(PLAYER),
        save_gen: SaveGen(1),
        pos: Vec3d::new(1.5, 65.0, 1.5),
        rot: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots: BTreeMap::from([(0, ItemStack::new(items.player, PLAYER_COUNT))]),
        effects: Vec::new(),
        cursor_item: None,
    };
    let chunk = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: C,
        save_gen: SaveGen(1),
        blocks,
        block_entities,
    };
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
            item: ItemStack::new(items.drop, DROP_COUNT),
            age_ticks: 0,
            pickup_delay_ticks: 32767,
            pickup_owner: Some(player.uuid),
            infinite_age: true,
        }],
    };
    let expected = BTreeMap::from([
        (PersistKey::Player(player.uuid), SaveGen(1)),
        (
            PersistKey::Chunk {
                world: world_key(),
                chunk: C,
            },
            SaveGen(1),
        ),
        (PersistKey::Drops { world: world_key() }, SaveGen(1)),
    ]);
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![
                CoupledSaveOp::Player(player),
                CoupledSaveOp::ArwChunk {
                    world: world_key(),
                    record: chunk,
                },
                CoupledSaveOp::Drops {
                    world: world_key(),
                    record: drops,
                },
            ],
        })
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
        generations.iter().cloned().collect::<BTreeMap<_, _>>(),
        expected
    );
    assert!(report.metrics.written > 0);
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
            let text = fs::read_to_string(&live.log).unwrap();
            assert!(live.child.try_wait().unwrap().is_none(), "{text}");
            if let Some(addr) = text
                .lines()
                .find_map(|l| l.split_once("ARROW_READY ").map(|(_, s)| s))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(
                Instant::now() < deadline,
                "crash child ready timeout: {text}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn crash(mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "child exited before cut"
        );
        // Only this Child handle, never a process name/group or another worker.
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
        assert!(
            !text.contains("ARROW_STOP "),
            "unexpected graceful drain: {text}"
        );
    }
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

async fn join(addr: SocketAddr) -> TestClient {
    let mut client = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, PLAYER))
        .await
        .unwrap()
        .unwrap();
    let mut chunks = BTreeSet::new();
    let mut positioned = false;
    wait(&mut client, |raw| {
        positioned |= raw.id == play::clientbound::PLAYER_POSITION;
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            chunks
                .insert(read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap());
        }
        (chunks.len() >= 9 && positioned).then_some(())
    })
    .await;
    assert!((-1..=1).all(|x| (-1..=1).all(|z| chunks.contains(&(x, z)))));
    client.send_player_loaded().await.unwrap();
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

#[derive(Clone, Copy, Debug)]
enum Direction {
    PlayerToChest,
    ChestToPlayer,
    Hopper,
}

#[derive(Clone, Copy, Debug)]
enum Cut {
    Held,
    Sent,
    Acked,
    HopperObserved,
}

async fn transfer(client: &mut TestClient, items: Items, direction: Direction, cut: Cut) {
    let first = open(client, CHEST).await;
    assert_eq!(first.items[0], wire(items.chest, CHEST_COUNT));
    let (source, destination, item, count) = match direction {
        Direction::PlayerToChest => {
            let source = first
                .items
                .iter()
                .position(|s| *s == wire(items.player, PLAYER_COUNT))
                .unwrap();
            assert!(source >= 27);
            (source, 1, items.player, PLAYER_COUNT)
        }
        Direction::ChestToPlayer => {
            let dest = first
                .items
                .iter()
                .enumerate()
                .skip(27)
                .find(|(_, s)| **s == WireStack::Empty)
                .unwrap()
                .0;
            (0, dest, items.chest, CHEST_COUNT)
        }
        Direction::Hopper => panic!("hopper uses the scheduled transfer path"),
    };
    assert_eq!(first.items[destination], WireStack::Empty);
    click(
        client,
        &first,
        source,
        HashedStack::Empty,
        hash(item, count),
    )
    .await;
    let held = content(client, first.container_id).await;
    assert_eq!(held.state_id, (first.state_id + 1) & 0x7fff);
    assert_eq!(held.items[source], WireStack::Empty);
    assert_eq!(held.carried_item, wire(item, count));
    if matches!(cut, Cut::Held) {
        return;
    }
    click(
        client,
        &held,
        destination,
        hash(item, count),
        HashedStack::Empty,
    )
    .await;
    if matches!(cut, Cut::Acked) {
        let placed = content(client, held.container_id).await;
        assert_eq!(placed.state_id, (held.state_id + 1) & 0x7fff);
        assert_eq!(placed.items[source], WireStack::Empty);
        assert_eq!(placed.items[destination], wire(item, count));
        assert_eq!(placed.carried_item, WireStack::Empty);
    }
}

fn hopper_stack(stack: &WireStack, item: ItemId) -> u16 {
    match stack {
        WireStack::Empty => 0,
        WireStack::Present { item_id, count, .. } => {
            assert_eq!(*item_id, i32::try_from(item.0).unwrap());
            let count = u16::try_from(*count).unwrap();
            assert!(count > 0);
            assert_eq!(*stack, wire(item, count));
            count
        }
    }
}

async fn observe_hopper(client: &mut TestClient, item: ItemId) -> u16 {
    let target = open(client, TARGET).await;
    let count = target.items[..27]
        .iter()
        .map(|s| hopper_stack(s, item))
        .sum::<u16>();
    if count != 0 {
        assert!(count <= HOPPER_COUNT + ABOVE_COUNT);
        return count;
    }
    wait(client, |raw| {
        if let Some(c) = decode(
            raw,
            ContainerSetContent::PACKET_ID,
            ContainerSetContent::decode_body,
        )
        .filter(|c| c.container_id == target.container_id)
        {
            assert_eq!(c.items.len(), 63);
            let n = c.items[..27]
                .iter()
                .map(|s| hopper_stack(s, item))
                .sum::<u16>();
            assert!(n <= HOPPER_COUNT + ABOVE_COUNT);
            return (n > 0).then_some(n);
        }
        if let Some(s) = decode(
            raw,
            ContainerSetSlot::PACKET_ID,
            ContainerSetSlot::decode_body,
        )
        .filter(|s| s.container_id == target.container_id && (0..27).contains(&s.slot))
        {
            let n = hopper_stack(&s.item, item);
            assert!(n <= HOPPER_COUNT + ABOVE_COUNT);
            return (n > 0).then_some(n);
        }
        None
    })
    .await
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

type Counts = BTreeMap<ItemId, u64>;

#[derive(Debug)]
struct DurableCut {
    player: PlayerSaveRecord,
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

fn recovered(root: &Path) -> DurableCut {
    // Real startup recovery through the sole ARW worker, after the killed
    // child's writer lease is gone. Read ALL tracked regions before loads.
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
    let player_key = PersistKey::Player(offline_player_uuid(PLAYER));
    let drops_key = PersistKey::Drops { world: world_key() };
    handle
        .try_submit(PersistCommand::Load(player_key.clone()))
        .unwrap();
    handle
        .try_submit(PersistCommand::Load(drops_key.clone()))
        .unwrap();
    let drained = clean_persist(&mut handle);
    assert_eq!(drained.events.len(), 2);
    let mut player = None;
    let mut drops = None;
    for event in drained.events {
        match event {
            PersistEvent::Loaded {
                key,
                record: Some(PersistRecord::Player(record)),
            } if key == player_key => {
                assert!(player.replace(record).is_none());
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
    let player = player.expect("seeded player must survive");
    let drops = drops.expect("seeded drop record must survive");
    let chunk_generation = chunk_generation.expect("seeded ARW chunk must survive");
    assert_eq!(player.uuid, offline_player_uuid(PLAYER));
    assert!(player.save_gen.0 >= 1 && drops.save_gen.0 >= 1 && chunk_generation >= 1);
    let expected_file = format!("{}.json", player.uuid);
    let files = fs::read_dir(root.join("players"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| {
            assert!(entry.file_type().unwrap().is_file());
            entry.file_name().into_string().unwrap()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        files,
        BTreeSet::from([expected_file]),
        "unexpected committed player owner"
    );
    DurableCut {
        player,
        drops,
        containers,
        chunk_generation,
    }
}

fn add(counts: &mut Counts, stack: &ItemStack) {
    assert!(stack.count > 0);
    assert_eq!(*stack, ItemStack::new(stack.item, stack.count));
    *counts.entry(stack.item).or_default() += u64::from(stack.count);
}

fn tally(cut: &DurableCut) -> (Counts, BTreeMap<String, Counts>) {
    let mut by_owner = BTreeMap::<String, Counts>::new();
    let player = by_owner.entry("player_slots".into()).or_default();
    for stack in cut.player.slots.values() {
        add(player, stack);
    }
    let cursor = by_owner.entry("cursor".into()).or_default();
    if let Some(stack) = cut.player.cursor_item.as_ref() {
        add(cursor, stack);
    }
    for (pos, be) in &cut.containers {
        let slots = by_owner
            .entry(format!("container_{},{},{}", pos.x, pos.y, pos.z))
            .or_default();
        for (_, stack) in be.container().expect("fixture container expected").iter() {
            add(slots, stack);
        }
    }
    let drops = by_owner.entry("drops".into()).or_default();
    for drop in &cut.drops.drops {
        add(drops, &drop.item);
    }
    let mut total = Counts::new();
    for counts in by_owner.values() {
        for (&item, &count) in counts {
            *total.entry(item).or_default() += count;
        }
    }
    (total, by_owner)
}

async fn verify_reboot(root: &Path, entries: &[Entry], cut: &DurableCut) {
    assert_eq!(
        cut.containers.len(),
        entries.len(),
        "unexpected or missing block entity"
    );
    let engine = ArrowEngine::boot(config(root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    // No tick or login before these checks: exactly the recovered durable cut.
    for (pos, state, seed) in entries {
        let recovered = &cut.containers[pos];
        assert_eq!(recovered.r#gen, seed.generation);
        assert_eq!(recovered.kind, seed.kind);
        assert_eq!(
            recovered.container().unwrap().capacity(),
            seed.container.as_ref().unwrap().capacity
        );
        assert_eq!(engine.world_block_state(*pos), Some(*state));
        assert_eq!(engine.world_block_entity(*pos), Some(recovered));
    }
    stop_report(engine.shutdown().await.unwrap(), false);
}

#[derive(Clone, Copy, Debug)]
struct Trial {
    direction: Direction,
    cut: Cut,
    delay_ms: u64,
}

#[derive(Debug)]
struct TrialEvidence {
    advanced: bool,
    postimage: bool,
    cursor_saved: bool,
}

async fn run_trial(root: &Path, index: usize, trial: Trial, items: Items) -> TrialEvidence {
    let entries = items.entries();
    seed(root, items, &entries);
    arw_only(root);
    let (live, addr) = Live::start(root).await;
    let mut client = join(addr).await;
    let mut hopper_seen = None;
    match trial.direction {
        Direction::PlayerToChest | Direction::ChestToPlayer => {
            transfer(&mut client, items, trial.direction, trial.cut).await;
        }
        Direction::Hopper => {
            hopper_seen = Some(observe_hopper(&mut client, items.hopper).await);
        }
    }
    println!(
        "crash cut seed={SEED:#x} case={index} trial={trial:?} hopper_target_observed={hopper_seen:?}"
    );
    tokio::time::sleep(Duration::from_millis(trial.delay_ms)).await;
    live.crash();
    // Keep the peer live until the child is dead. No client-side disconnect
    // save or graceful stop is allowed to manufacture the durability witness.
    drop(client);
    arw_only(root);
    let saved = recovered(root);
    let (actual, by_owner) = tally(&saved);
    let expected = items.expected();
    println!(
        "crash recovery seed={SEED:#x} case={index} trial={trial:?} checkpoint_phase=UNKNOWN player_gen={} chunk_gen={} drops_gen={} expected={expected:?} actual={actual:?} owners={by_owner:?}",
        saved.player.save_gen.0, saved.chunk_generation, saved.drops.save_gen.0
    );
    assert_eq!(
        actual, expected,
        "seed={SEED:#x} case={index} trial={trial:?} owners={by_owner:?}"
    );
    let container_has = |pos, item| {
        saved.containers[&pos]
            .container()
            .unwrap()
            .iter()
            .any(|(_, s)| s.item == item)
    };
    let evidence = TrialEvidence {
        advanced: saved.player.save_gen.0 > 1
            || saved.chunk_generation > 1
            || saved.drops.save_gen.0 > 1,
        postimage: match trial.direction {
            Direction::PlayerToChest => container_has(CHEST, items.player),
            Direction::ChestToPlayer => saved.player.slots.values().any(|s| s.item == items.chest),
            Direction::Hopper => container_has(TARGET, items.hopper),
        },
        cursor_saved: saved.player.cursor_item.is_some(),
    };
    println!("case={index} durable_coverage={evidence:?}");
    verify_reboot(root, &entries, &saved).await;
    arw_only(root);
    evidence
}

#[tokio::test]
async fn t2_arw_container_transfer_crash_conserves_items() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        let engine = ArrowEngine::boot(config(&root)).await.unwrap();
        assert!(engine.persistence_arw_only());
        engine.run_until_signal().await.unwrap();
        return;
    }
    assert_eq!(
        std::env::consts::FAMILY,
        "unix",
        "SIGKILL witness requires Unix"
    );
    let scratch = Scratch::new();
    let items = Items::official();
    let mut rng = DeterministicRng::from_seed(SEED);
    // A checkpoint interval is 100 engine ticks, not a parent stopwatch.
    // Include held cursors and both sent-only/acknowledged placements, with
    // short and >5s cuts. Never infer in-flight checkpoint phases from delay.
    let schedule = [
        (Direction::PlayerToChest, Cut::Held, 5100),
        (Direction::PlayerToChest, Cut::Sent, 0),
        (Direction::PlayerToChest, Cut::Acked, 5200),
        (Direction::ChestToPlayer, Cut::Held, 90),
        (Direction::ChestToPlayer, Cut::Sent, 25),
        (Direction::ChestToPlayer, Cut::Acked, 5200),
        (Direction::Hopper, Cut::HopperObserved, 0),
        (Direction::Hopper, Cut::HopperObserved, 5300),
    ];
    let started = Instant::now();
    let (advanced, postimages, cursors) = tokio::time::timeout(Duration::from_secs(60), async {
        let mut advanced = 0;
        let mut postimages = [false; 3];
        let mut cursors = 0;
        for (index, (direction, cut, base_ms)) in schedule.into_iter().enumerate() {
            let trial = Trial {
                direction,
                cut,
                delay_ms: base_ms + u64::from(rng.gen_range_u32(17)),
            };
            let evidence = run_trial(&scratch.case(index), index, trial, items).await;
            advanced += usize::from(evidence.advanced);
            cursors += usize::from(evidence.cursor_saved && matches!(cut, Cut::Held));
            let class = match direction {
                Direction::PlayerToChest => 0,
                Direction::ChestToPlayer => 1,
                Direction::Hopper => 2,
            };
            postimages[class] |= evidence.postimage;
        }
        (advanced, postimages, cursors)
    })
    .await
    .expect("container crash gate exceeded 60s; incomplete cuts are not a pass");
    println!(
        "crash gate completed seed={SEED:#x} cuts={} advanced_durable_cuts={advanced} transfer_postimages={postimages:?} held_cursor_cuts={cursors} checkpoint_before=NOT_OBSERVED checkpoint_during=NOT_OBSERVED checkpoint_after=NOT_OBSERVED checkpoint_unknown={} elapsed_ms={}",
        schedule.len(),
        schedule.len(),
        started.elapsed().as_millis()
    );
    // Distinguish an incomplete witness from an item loss. A sequence which
    // only recovers the original seed is not evidence of coupled checkpoints.
    assert!(
        advanced > 0 && postimages.into_iter().all(|seen| seen) && cursors > 0,
        "incomplete durable coverage: advanced={advanced}, transfers={postimages:?}, held_cursor={cursors}"
    );
}
