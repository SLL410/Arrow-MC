//! Independent real scheduler/TCP and durable hopper-drop conservation gate.
use super::common::{shared_official_arc, shared_official_data};
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::{ArrowEngine, EngineStopReport},
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistCommand,
        PersistEvent, PersistHandle, PersistKey, PersistedBlockEntity, PersistedContainer,
        PersistedDrop, WorldStorageKey, region_store::ArwV2RegionStore,
    },
    state::world::{BlockEntityData, WorldState},
};
use arrow_game::{
    item::ItemStack,
    types::{
        BlockEntityGen, BlockPos, BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey, ItemId,
        ItemRead, SaveGen, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, PacketReader, RawPacket, ServerboundPacket,
    generated::{packet_ids::play, registries::menu},
    packets::{
        inventory::{
            ContainerCloseC2S, ContainerCloseS2C, ContainerSetContent, ItemStack as WireStack,
            OpenScreen,
        },
        play::{BlockFace, InteractionHand, PlayerPositionFlags, UseItemOn},
        play_ext::{
            ArrowWire26_3, METADATA_SERIALIZERS_26_3, MetadataValue, SetEntityMetadata,
            entity_metadata_index,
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
    nbt::{TypedNbtCompound, TypedNbtValue},
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3},
};
use bytes::BytesMut;
use glam::DVec3;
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

const WAIT: Duration = Duration::from_secs(30);
const CHILD_WORLD: &str = "ARROW_N3_HOPPER_PICKUP_GATE_CHILD_WORLD";
const CASE: &str = "hopper_pickup_gate::t2_live_hopper_pickup_full_partial_priority_and_restart";
const C: ChunkPos = ChunkPos::new(0, 0);
const FULL: BlockPos = BlockPos::new(2, 65, 0);
const PARTIAL: BlockPos = BlockPos::new(0, 65, 2);
const PRIORITY: BlockPos = BlockPos::new(2, 65, 2);
const ABOVE: BlockPos = BlockPos::new(2, 66, 2);
const COOLDOWN: i32 = 240;
const FULL_ID: i32 = 101;
const PARTIAL_ID: i32 = 102;
const PRIORITY_ID: i32 = 103;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-hopper-pickup-gate-{}", Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        let world = p.join("world");
        fs::create_dir(&world).unwrap();
        Self(world)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(self.0.parent().unwrap()) {
            eprintln!("scratch cleanup: {e}");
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
fn seed(root: &Path, entries: &[Entry], drops: &[PersistedDrop]) {
    let mut blocks = BTreeMap::new();
    let mut block_entities = BTreeMap::new();
    for (pos, state, be) in entries {
        assert_eq!(pos.chunk_pos(), C);
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
    }
    for pos in [
        FULL.offset(0, 1, 0).unwrap(),
        PARTIAL.offset(0, 1, 0).unwrap(),
        ABOVE.offset(0, 1, 0).unwrap(),
    ] {
        assert!(
            blocks
                .insert(pos.local_pos().unwrap(), BlockStateId::AIR)
                .is_none()
        );
    }
    let record = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: C,
        save_gen: SaveGen(1),
        blocks,
        block_entities,
    };
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![
                CoupledSaveOp::ArwChunk {
                    world: world_key(),
                    record,
                },
                CoupledSaveOp::Drops {
                    world: world_key(),
                    record: DropSaveRecord {
                        schema_version: PERSIST_SCHEMA_VERSION,
                        save_gen: SaveGen(1),
                        drops: drops.to_vec(),
                    },
                },
            ],
        })
        .unwrap();
    let drained = clean_persist(&mut handle);
    let [
        PersistEvent::CoupledSaved {
            tx_id: 1,
            generations,
        },
    ] = drained.events.as_slice()
    else {
        panic!("missing actual coupled seed receipt: {:?}", drained.events);
    };
    assert_eq!(
        generations.iter().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            (
                PersistKey::Chunk {
                    world: world_key(),
                    chunk: C
                },
                SaveGen(1)
            ),
            (PersistKey::Drops { world: world_key() }, SaveGen(1)),
        ])
    );
    assert_eq!(generations.len(), 2);
    assert!(drained.metrics.written > 0);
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
        let log = root
            .parent()
            .unwrap()
            .join(format!("{}.out", Uuid::new_v4()));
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
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, s)| s))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(Instant::now() < deadline, "ready timeout: {text}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn stop(mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", "--", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                assert!(s.success(), "{}", fs::read_to_string(&self.log).unwrap());
                break;
            }
            assert!(Instant::now() < deadline, "stop timeout");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let text = fs::read_to_string(&self.log).unwrap();
        assert_eq!(text.matches("ARROW_READY ").count(), 1);
        let stops = text
            .lines()
            .filter_map(|l| l.split_once("ARROW_STOP ").map(|(_, s)| s))
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 1);
        let fields = stops[0]
            .split_whitespace()
            .map(|p| p.split_once('=').unwrap())
            .collect::<BTreeMap<_, _>>();
        assert_eq!(fields.len(), 8);
        for name in [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
        ] {
            assert_eq!(fields[name], "0", "{name}: {text}");
        }
        assert!(fields["written"].parse::<u64>().unwrap() > 0);
    }
}
struct Peer {
    client: TestClient,
    history: Vec<RawPacket>,
    bytes: usize,
}
impl Peer {
    async fn receive(&mut self, wait: Duration) {
        if let Some(p) = self.client.recv_packet_timeout(wait).await.unwrap() {
            assert_ne!(p.id, play::clientbound::DISCONNECT);
            self.bytes += p.payload.len();
            assert!(self.bytes <= 128 * 1024 * 1024 && self.history.len() < 32768);
            self.history.push(p);
        }
    }
    async fn wait<T>(
        &mut self,
        mut from: usize,
        mut parse: impl FnMut(&RawPacket) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            for p in &self.history[from..] {
                if let Some(v) = parse(p) {
                    return v;
                }
            }
            from = self.history.len();
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "missing live packet after {from} packets"
            );
            self.receive(remaining.min(Duration::from_millis(250)))
                .await;
        }
    }
    async fn observe(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            self.receive(deadline.saturating_duration_since(Instant::now()))
                .await;
        }
    }
    async fn join(addr: SocketAddr, name: &str) -> Self {
        let mut p = Self {
            client: TestClient::connect_and_login(addr, name).await.unwrap(),
            history: Vec::new(),
            bytes: 0,
        };
        p.wait(0, |raw| {
            if raw.id != play::clientbound::PLAYER_POSITION {
                return None;
            }
            let mut r = PacketReader::new(&raw.payload);
            assert!(r.read_varint().unwrap() > 0);
            assert_eq!(r.read_dvec3().unwrap(), DVec3::new(0.5, 65.0, 0.5));
            assert!(r.read_dvec3().unwrap().is_finite());
            assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
            assert!(
                PlayerPositionFlags::from_bits(r.read_i32().unwrap())
                    .unwrap()
                    .is_empty()
            );
            assert!(r.is_empty());
            Some(())
        })
        .await;
        p.wait(0, |raw| {
            if raw.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
                return None;
            }
            let mut r = PacketReader::new(&raw.payload);
            (read_combined_chunk_coords(&mut r).unwrap() == (C.x, C.z)).then_some(())
        })
        .await;
        p.client.send_player_loaded().await.unwrap();
        p
    }
    async fn open(
        &mut self,
        pos: BlockPos,
        sequence: i32,
        kind: &str,
        slots: usize,
    ) -> ContainerSetContent {
        let from = self.history.len();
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
            sequence,
        }
        .encode(&mut buf)
        .unwrap();
        self.client
            .send_packet(UseItemOn::PACKET_ID, &buf)
            .await
            .unwrap();
        let screen = self
            .wait(from, |raw| {
                decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body)
            })
            .await;
        assert!((1..=100).contains(&screen.container_id));
        assert_eq!(screen.menu_type, menu::by_name(kind).unwrap());
        let c = self.content(from, screen.container_id).await;
        assert_eq!(c.items.len(), slots + 36);
        c
    }
    async fn content(&mut self, from: usize, window: i32) -> ContainerSetContent {
        self.wait(from, |raw| {
            decode(
                raw,
                ContainerSetContent::PACKET_ID,
                ContainerSetContent::decode_body,
            )
            .filter(|c| c.container_id == window)
        })
        .await
    }
    async fn close(&mut self, window: i32) {
        let from = self.history.len();
        let mut b = BytesMut::new();
        ContainerCloseC2S {
            container_id: window,
        }
        .encode_body(&mut b)
        .unwrap();
        self.client
            .send_packet(ContainerCloseC2S::PACKET_ID, &b)
            .await
            .unwrap();
        self.wait(from, |raw| {
            decode(
                raw,
                ContainerCloseS2C::PACKET_ID,
                ContainerCloseS2C::decode_body,
            )
            .filter(|p| p.container_id == window)
        })
        .await;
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
    let mut r = PacketReader::new(&raw.payload);
    let v = read(&mut r).unwrap();
    assert!(r.is_empty());
    Some(v)
}
fn wire(item: ItemId, n: i32) -> WireStack {
    if n == 0 {
        WireStack::Empty
    } else {
        WireStack::Present {
            item_id: i32::try_from(item.0).unwrap(),
            count: n,
            patch: Default::default(),
        }
    }
}
fn spawn(p: &RawPacket, kind: i32) -> Option<(i32, DVec3, DVec3)> {
    if p.id != play::clientbound::ADD_ENTITY {
        return None;
    }
    let mut r = PacketReader::new(&p.payload);
    let id = r.read_varint().unwrap();
    r.read_uuid().unwrap();
    let ty = r.read_varint().unwrap();
    let pos = r.read_dvec3().unwrap();
    let vel = r.read_lp_vec3().unwrap();
    for _ in 0..3 {
        r.read_angle().unwrap();
    }
    r.read_varint().unwrap();
    assert!(r.is_empty() && id > 0 && pos.is_finite() && vel.is_finite());
    (ty == kind).then_some((id, pos, vel))
}
fn metadata(p: &RawPacket, id: i32) -> Option<WireStack> {
    if p.id != play::clientbound::SET_ENTITY_DATA
        || PacketReader::new(&p.payload).read_varint().unwrap() != id
    {
        return None;
    }
    let data =
        SetEntityMetadata::decode_payload(&ArrowWire26_3, METADATA_SERIALIZERS_26_3, &p.payload)
            .unwrap();
    match data
        .metadata
        .entries()
        .get(&entity_metadata_index::ITEM_ENTITY_STACK)
    {
        Some(MetadataValue::Slot(stack)) => Some(stack.clone()),
        _ => None,
    }
}
fn removed(raw: &RawPacket, id: i32) -> bool {
    if raw.id != play::clientbound::REMOVE_ENTITIES {
        return false;
    }
    let mut reader = PacketReader::new(&raw.payload);
    let ids = reader.read_vec(4096, |r| r.read_varint()).unwrap();
    assert!(reader.is_empty());
    ids.contains(&id)
}
fn hopper_nbt() -> TypedNbtCompound {
    let mut nbt = TypedNbtCompound::new();
    // Long, finite vanilla cooldown lets the actual TCP client observe
    // every known drop and initial menu before the scheduler can transfer.
    nbt.insert("TransferCooldown", TypedNbtValue::Int(COOLDOWN));
    nbt
}
fn drop_at(id: i32, item: ItemId, count: u16, pos: BlockPos, feet_y: f64) -> PersistedDrop {
    PersistedDrop {
        entity: EntityKey {
            id: EntityId(u64::try_from(id).unwrap()),
            r#gen: EntityGen(1),
        },
        pos: Vec3d::new(f64::from(pos.x) + 0.5, feet_y, f64::from(pos.z) + 0.5),
        velocity: Vec3d::new(0.0, 0.0, 0.0),
        item: ItemStack::new(item, count),
        age_ticks: 0,
        // Vanilla HopperBlockEntity.addItem ignores item pickup delay.
        // A stationary observer may not collect these fixture entities.
        pickup_delay_ticks: 32767,
        pickup_owner: None,
        infinite_age: true,
    }
}
fn in_suction(pos: Vec3d, hopper: BlockPos) -> bool {
    // Pinned 26.3 Hopper.SUCK_AABB = Block.column(16, 11, 32):
    // feet within the column are a strict interior witness for intersection.
    pos.x > f64::from(hopper.x)
        && pos.x < f64::from(hopper.x) + 1.0
        && pos.z > f64::from(hopper.z)
        && pos.z < f64::from(hopper.z) + 1.0
        && pos.y > f64::from(hopper.y) + 11.0 / 16.0
        && pos.y < f64::from(hopper.y) + 2.0
}
type Slots = BTreeMap<usize, ItemStack>;
fn slots(b: &BlockEntityData) -> Slots {
    b.container()
        .unwrap()
        .iter()
        .map(|(i, s)| (i, s.clone()))
        .collect()
}
fn menu_slots(c: &ContainerSetContent, expected: &Slots, capacity: usize) {
    assert_eq!(c.items.len(), capacity + 36);
    for (index, item) in c.items[..capacity].iter().enumerate() {
        assert_eq!(
            *item,
            expected
                .get(&index)
                .map_or(WireStack::Empty, |s| wire(s.item, i32::from(s.count)))
        );
    }
    assert!(c.items[capacity..].iter().all(|s| *s == WireStack::Empty));
    assert_eq!(c.carried_item, WireStack::Empty);
}
async fn check_menu(p: &mut Peer, pos: BlockPos, sequence: i32, expected: &Slots, capacity: usize) {
    let kind = if capacity == 5 {
        "minecraft:hopper"
    } else {
        "minecraft:generic_9x3"
    };
    let c = p.open(pos, sequence, kind, capacity).await;
    menu_slots(&c, expected, capacity);
    p.close(c.container_id).await;
}
async fn check_spawn(p: &mut Peer, kind: i32, d: &PersistedDrop, hopper: BlockPos) {
    let id = i32::try_from(d.entity.id.0).unwrap();
    let (_, pos, _) = p
        .wait(0, |raw| spawn(raw, kind).filter(|(seen, _, _)| *seen == id))
        .await;
    assert!(
        in_suction(Vec3d::new(pos.x, pos.y, pos.z), hopper),
        "drop {id} outside hopper suction: {pos:?}"
    );
    let stack = p.wait(0, |raw| metadata(raw, id)).await;
    assert_eq!(stack, wire(d.item.item, i32::from(d.item.count)));
}
fn assert_entities(p: &Peer, kind: i32, expected_spawns: &[i32], expected_removals: &[i32]) {
    let mut spawns: Vec<_> = p
        .history
        .iter()
        .filter_map(|raw| spawn(raw, kind))
        .map(|(id, _, _)| id)
        .collect();
    spawns.sort_unstable();
    assert_eq!(spawns, expected_spawns);
    for &id in &[FULL_ID, PARTIAL_ID, PRIORITY_ID] {
        assert_eq!(
            p.history.iter().filter(|raw| removed(raw, id)).count(),
            usize::from(expected_removals.contains(&id))
        );
    }
}
fn durable_drops(root: &Path) -> DropSaveRecord {
    let path = root
        .join("worlds")
        .join(hex::encode("minecraft:overworld"))
        .join("drops.json");
    let saved: DropSaveRecord =
        serde_json::from_slice(&fs::read(path).expect("actual durable ground-item record"))
            .unwrap();
    assert_eq!(saved.schema_version, PERSIST_SCHEMA_VERSION);
    saved
}
fn totals(entries: &[&Slots], drops: &[PersistedDrop]) -> BTreeMap<ItemId, u64> {
    let mut result = BTreeMap::new();
    for stack in entries
        .iter()
        .flat_map(|s| s.values())
        .chain(drops.iter().map(|d| &d.item))
    {
        *result.entry(stack.item).or_insert(0) += u64::from(stack.count);
    }
    result
}
fn assert_durable(
    root: &Path,
    initial: &[PersistedDrop],
    expected: &BTreeMap<ItemId, u64>,
    containers: &[&Slots],
) -> Vec<PersistedDrop> {
    let saved = durable_drops(root);
    assert!(saved.save_gen.0 > 1);
    assert_eq!(saved.drops.len(), 2);
    let partial = saved
        .drops
        .iter()
        .find(|d| d.entity == initial[1].entity)
        .expect("same partial entity generation");
    assert_eq!(
        partial.item,
        ItemStack::new(initial[1].item.item, initial[1].item.count - 1)
    );
    assert!(in_suction(partial.pos, PARTIAL));
    let priority = saved
        .drops
        .iter()
        .find(|d| d.entity == initial[2].entity)
        .expect("container-priority drop retained");
    assert_eq!(priority.item, initial[2].item);
    assert!(in_suction(priority.pos, PRIORITY));
    assert_eq!(&totals(containers, &saved.drops), expected);
    saved.drops
}

#[tokio::test]
async fn t2_live_hopper_pickup_full_partial_priority_and_restart() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        let engine = ArrowEngine::boot(config(&root)).await.unwrap();
        assert!(engine.persistence_arw_only());
        engine.run_until_signal().await.unwrap();
        return;
    }
    let o = shared_official_data();
    let full_item = o.item_by_name("minecraft:oak_log").unwrap();
    let partial_item = o.item_by_name("minecraft:stone").unwrap();
    let priority_item = o.item_by_name("minecraft:diamond").unwrap();
    let source_item = o.item_by_name("minecraft:iron_ingot").unwrap();
    let cap = o.max_stack_size(partial_item).unwrap();
    assert_eq!(cap, 64);
    let kind = i32::from(o.entity_by_name("minecraft:item").unwrap().0);
    let empty = Slots::new();
    let nearly_full: Slots = (0..5)
        .map(|slot| {
            (
                slot,
                ItemStack::new(partial_item, if slot == 0 { cap - 1 } else { cap }),
            )
        })
        .collect();
    let filled: Slots = (0..5)
        .map(|slot| (slot, ItemStack::new(partial_item, cap)))
        .collect();
    let source = Slots::from([(0, ItemStack::new(source_item, 2))]);
    let full_after = Slots::from([(0, ItemStack::new(full_item, 4))]);
    let priority_after = source.clone();
    let entries = [
        entry(
            FULL,
            "minecraft:hopper[facing=down,enabled=true]",
            81,
            5,
            empty.clone(),
            hopper_nbt(),
        ),
        entry(
            PARTIAL,
            "minecraft:hopper[facing=down,enabled=true]",
            82,
            5,
            nearly_full.clone(),
            hopper_nbt(),
        ),
        entry(
            PRIORITY,
            "minecraft:hopper[facing=down,enabled=true]",
            83,
            5,
            empty.clone(),
            hopper_nbt(),
        ),
        entry(
            ABOVE,
            "minecraft:chest[facing=north,type=single]",
            84,
            27,
            source.clone(),
            TypedNbtCompound::new(),
        ),
    ];
    let initial = [
        drop_at(FULL_ID, full_item, 4, FULL, 66.0),
        drop_at(PARTIAL_ID, partial_item, 4, PARTIAL, 66.0),
        // The above chest top is 14/16; the item remains inside the
        // suction column without requiring an item embedded in the chest.
        drop_at(PRIORITY_ID, priority_item, 3, PRIORITY, 66.875),
    ];
    for (d, pos) in initial.iter().zip([FULL, PARTIAL, PRIORITY]) {
        assert!(in_suction(d.pos, pos));
    }
    let before = totals(&[&empty, &nearly_full, &empty, &source], &initial);
    assert_eq!(
        before,
        BTreeMap::from([
            (full_item, 4),
            (partial_item, 323),
            (priority_item, 3),
            (source_item, 2)
        ])
    );
    let root = Scratch::new();
    seed(&root.0, &entries, &initial);
    assert_eq!(durable_drops(&root.0).drops, initial);
    arw_only(&root.0);

    let (live, addr) = Live::start(&root.0).await;
    let mut p = Peer::join(addr, "HopperPickupGate").await;
    for (d, pos) in initial.iter().zip([FULL, PARTIAL, PRIORITY]) {
        check_spawn(&mut p, kind, d, pos).await;
    }
    for (seq, (pos, expected, capacity)) in [
        (FULL, &empty, 5),
        (PARTIAL, &nearly_full, 5),
        (PRIORITY, &empty, 5),
        (ABOVE, &source, 27),
    ]
    .into_iter()
    .enumerate()
    {
        check_menu(
            &mut p,
            pos,
            i32::try_from(seq + 1).unwrap(),
            expected,
            capacity,
        )
        .await;
    }
    assert_entities(&p, kind, &[FULL_ID, PARTIAL_ID, PRIORITY_ID], &[]);
    // A feature-absent base reaches this point with the real seeded drops
    // still alive; the next wait requires the actual full-pickup removal.
    eprintln!(
        "HOPPER_GATE_INITIAL actual three item entities, four seeded menus, totals {before:?}"
    );
    let deadline = Instant::now() + WAIT;
    while !p.history.iter().any(|raw| removed(raw, FULL_ID)) && Instant::now() < deadline {
        p.receive(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(200)),
        )
        .await;
    }
    if !p.history.iter().any(|raw| removed(raw, FULL_ID)) {
        // Diagnose a missing pickup vs a missing publication from real
        // durable postimages, not a generic timeout or mocked receipt.
        drop(p);
        live.stop().await;
        let saved = durable_drops(&root.0);
        let actual = ArrowEngine::boot(config(&root.0)).await.unwrap();
        assert!(actual.persistence_arw_only());
        let full_slots = slots(actual.world_block_entity(FULL).unwrap());
        let full_drop = saved
            .drops
            .iter()
            .find(|d| d.entity == initial[0].entity)
            .map(|d| d.item.clone());
        stop_report(actual.shutdown().await.unwrap(), false);
        panic!(
            "missing actual full-pickup RemoveEntities id={FULL_ID}; durable full drop={full_drop:?}; actual reopened hopper slots={full_slots:?}"
        );
    }
    p.wait(0, |raw| {
        metadata(raw, PARTIAL_ID).filter(|s| *s == wire(partial_item, 3))
    })
    .await;
    check_menu(&mut p, FULL, 5, &full_after, 5).await;
    check_menu(&mut p, PARTIAL, 6, &filled, 5).await;
    // Real container pull runs every 8 ticks. Keep the loaded client
    // servicing traffic through the second pull and subsequent idle attempt.
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        p.receive(
            end.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100)),
        )
        .await;
    }
    check_menu(&mut p, PRIORITY, 7, &priority_after, 5).await;
    check_menu(&mut p, ABOVE, 8, &empty, 27).await;
    p.observe().await;
    assert_entities(&p, kind, &[FULL_ID, PARTIAL_ID, PRIORITY_ID], &[FULL_ID]);
    drop(p);
    live.stop().await;
    arw_only(&root.0);
    let post_slots = [&full_after, &filled, &priority_after, &empty];
    let restored = assert_durable(&root.0, &initial, &before, &post_slots);

    let (restarted, addr) = Live::start(&root.0).await;
    let mut p = Peer::join(addr, "HopperAgain").await;
    for d in &restored {
        let pos = if d.entity.id == initial[1].entity.id {
            PARTIAL
        } else {
            PRIORITY
        };
        check_spawn(&mut p, kind, d, pos).await;
    }
    for (seq, (pos, expected, capacity)) in [
        (FULL, &full_after, 5),
        (PARTIAL, &filled, 5),
        (PRIORITY, &priority_after, 5),
        (ABOVE, &empty, 27),
    ]
    .into_iter()
    .enumerate()
    {
        check_menu(
            &mut p,
            pos,
            i32::try_from(seq + 1).unwrap(),
            expected,
            capacity,
        )
        .await;
    }
    p.observe().await;
    assert_entities(&p, kind, &[PARTIAL_ID, PRIORITY_ID], &[]);
    drop(p);
    restarted.stop().await;
    arw_only(&root.0);
    assert_durable(&root.0, &initial, &before, &post_slots);

    // Independent ARW boot readback, not a JSON mirror of container state.
    let reboot = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    let mut actual_slots = Vec::new();
    for ((pos, state, seeded), expected) in entries.iter().zip(post_slots) {
        assert_eq!(reboot.world_block_state(*pos), Some(*state));
        let be = reboot.world_block_entity(*pos).unwrap();
        assert_eq!(be.r#gen, seeded.generation);
        assert_eq!(&slots(be), expected);
        if *pos == PRIORITY {
            assert!(
                matches!(be.nbt.get("TransferCooldown"), Some(TypedNbtValue::Int(n)) if *n <= 0),
                "empty source must remain authoritative through an eligible later pickup attempt"
            );
        }
        actual_slots.push(slots(be));
    }
    let actual_refs = actual_slots.iter().collect::<Vec<_>>();
    assert_eq!(totals(&actual_refs, &durable_drops(&root.0).drops), before);
    stop_report(reboot.shutdown().await.unwrap(), false);
    arw_only(&root.0);
}
