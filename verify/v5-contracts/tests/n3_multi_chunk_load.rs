#![forbid(unsafe_code)]
#![cfg(unix)]
//! Real preloaded multi-chunk release load. Each connection accounts for
//! actual chunk batches, view center and ForgetLevelChunk, not a packet
//! counter masquerading as terrain. Boot-only is an explicit diagnostic,
//! never a successful load result.
use arrow_engine::{
    ENGINE_ID,
    config::{EngineConfig, RuntimeLimits, WorldStorageFormat},
    engine::ArrowEngine,
    official::OfficialData,
    persist::{
        CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent, PersistHandle,
        PersistKey, PlayerSaveRecord, WorldStorageKey, region_store::ArwV2RegionStore,
    },
    state::world::WorldState,
};
use arrow_game::types::{
    BlockPos, BlockStateId, ChunkPos, GameMode, ItemRead, Rotation, SaveGen, Vec3d,
};
use arrow_protocol::{
    ClientboundPacket, PROTOCOL_VERSION, PacketReader, RawPacket,
    generated::packet_ids::play,
    offline_player_uuid,
    packets::{
        play::{BlockUpdate, PlayerPositionFlags},
        play_s2c_world_blocks::{LightProfile, LightUpdateData, read_combined_chunk_coords},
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
    types::{
        BIOME_SECTION_VOLUME, DATA_VERSION_26_3, MIN_SECTION_Y, SECTION_COUNT, SECTION_VOLUME,
    },
};
use glam::DVec3;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Read,
    net::SocketAddr,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};
use uuid::Uuid;
use v5_contracts::TestClient;

const CASE: &str = "n3_multi_chunk_load";
const CHILD: &str = "ARROW_N3_MULTI_CHUNK_CHILD";
const WORLD: &str = "ARROW_N3_MULTI_CHUNK_WORLD";
const MODE: &str = "ARROW_N3_MULTI_CHUNK_MODE";
const PLAYERS: &str = "ARROW_N3_MULTI_CHUNK_PLAYERS";
const RADIUS: &str = "ARROW_N3_MULTI_CHUNK_RADIUS";
const VIEW: &str = "ARROW_N3_MULTI_CHUNK_VIEW_DISTANCE";
const SECONDS: &str = "ARROW_N3_MULTI_CHUNK_SECONDS";
const JOIN_TIMEOUT: Duration = Duration::from_secs(40);
const BOOT_TIMEOUT: Duration = Duration::from_secs(45);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const VIEW_TIMEOUT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(30);
const STEP_PERIOD: Duration = Duration::from_millis(300);
const HISTORY: usize = 4096;
const STOP_FIELDS: [&str; 8] = [
    "pending_saves",
    "unresolved_failed_saves",
    "critical_overflows",
    "sdk_snapshot_overflows",
    "sdk_command_overflows",
    "sdk_callback_faults",
    "closed_unsent_frames",
    "written",
];
const TICK_FIELDS: [&str; 6] = [
    "tick_count",
    "tick_p50_us",
    "tick_p95_us",
    "tick_p99_us",
    "tick_max_us",
    "overruns",
];
type Counters = BTreeMap<String, u64>;
type RegionInputs = BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>;

#[derive(Clone, Copy)]
struct Settings {
    boot_only: bool,
    players: usize,
    radius: u8,
    distance: u8,
    seconds: usize,
}
fn setting(name: &str, default: usize, min: usize, max: usize) -> usize {
    let value = match std::env::var(name) {
        Ok(s) => s
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("invalid {name}: {s}")),
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => panic!("invalid {name}: {error}"),
    };
    assert!((min..=max).contains(&value), "{name} outside {min}..={max}");
    value
}
impl Settings {
    fn read() -> Self {
        let boot_only = match std::env::var(MODE) {
            Err(std::env::VarError::NotPresent) => false,
            Ok(s) if s == "load" => false,
            Ok(s) if s == "boot" => true,
            other => panic!("invalid {MODE}: {other:?}"),
        };
        let players = setting(PLAYERS, 4, 1, 100);
        let radius =
            u8::try_from(setting(RADIUS, if players == 100 { 8 } else { 5 }, 1, 16)).unwrap();
        let distance = u8::try_from(setting(VIEW, 2, 2, 32)).unwrap();
        let seconds = setting(SECONDS, if players == 100 { 60 } else { 5 }, 1, 120);
        if !boot_only {
            assert!(
                i32::from(radius) >= i32::from(distance) + 3,
                "need a full view on both sides of a walkable exterior border"
            );
            if cfg!(debug_assertions) {
                panic!("actual multi-chunk load requires --release");
            }
        }
        Self {
            boot_only,
            players,
            radius,
            distance,
            seconds,
        }
    }
    fn config(self, root: &Path) -> EngineConfig {
        EngineConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            world_path: root.to_owned(),
            plugins_dir: root.join("plugins"),
            generated_dir: generated_dir(),
            offline_login: true,
            max_players: self.players,
            view_distance: self.distance,
            startup_chunk_radius: self.radius,
            storage_format: WorldStorageFormat::ArwV2Wal,
            loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(&name(0))]),
            runtime: RuntimeLimits {
                tick_history_capacity: NonZeroUsize::new(HISTORY).unwrap(),
                ..RuntimeLimits::default()
            },
            ..EngineConfig::default()
        }
    }
}
fn generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}
fn name(i: usize) -> String {
    format!("MultiChunk{i:03}")
}
fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").unwrap()
}
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-n3-multi-chunk-{}", Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn case(&self, label: &str) -> PathBuf {
        let p = self.0.join(label);
        fs::create_dir(&p).unwrap();
        p
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("multi-chunk failure evidence: {}", self.0.display());
        } else if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("scratch cleanup: {e}");
        }
    }
}
fn executable_sha() -> String {
    let mut file = File::open(std::env::current_exe().unwrap()).unwrap();
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).unwrap();
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    hex::encode(hash.finalize())
}
#[derive(Clone, Copy)]
struct Route {
    a: DVec3,
    b: DVec3,
}
fn center(pos: DVec3) -> ChunkPos {
    ChunkPos::new(
        (pos.x.floor() as i32).div_euclid(16),
        (pos.z.floor() as i32).div_euclid(16),
    )
}
fn routes(cfg: Settings) -> Vec<Route> {
    // Both endpoints remain at least view-distance from the catalog edge.
    // Route strips entirely outside the unchanged 3x3 demo, on real added
    // flat ground. Each 0.6-block C2S step crosses a real chunk boundary.
    let limit = i32::from(cfg.radius) - i32::from(cfg.distance);
    let cells = (-limit..=limit)
        .flat_map(|x| (-limit..=limit).map(move |z| ChunkPos::new(x, z)))
        .filter(|p| p.x.abs() > 1 || p.z.abs() > 1)
        .collect::<Vec<_>>();
    assert!(
        cells.len() >= cfg.players,
        "not enough distinct exterior starting chunks"
    );
    (0..cfg.players)
        .map(|i| {
            let p = cells[i * cells.len() / cfg.players];
            let vary_z = p.x.abs() > 1;
            let (along, fixed) = if vary_z { (p.z, p.x) } else { (p.x, p.z) };
            let next = if along < limit { along + 1 } else { along - 1 };
            let border = f64::from(along.max(next) * 16);
            let sign = if along < next { 1.0 } else { -1.0 };
            let fixed = f64::from(fixed * 16) + 8.5;
            let pos = |v| {
                if vary_z {
                    DVec3::new(fixed, 65.0, v)
                } else {
                    DVec3::new(v, 65.0, fixed)
                }
            };
            let a = pos(border - 0.3 * sign);
            let b = pos(border + 0.3 * sign);
            assert_eq!(center(a), p);
            assert_ne!(center(a), center(b));
            assert!((a.distance(b) - 0.6).abs() < 1e-8);
            Route { a, b }
        })
        .collect()
}
fn state_name(o: &OfficialData, id: BlockStateId) -> String {
    let name = o.block_name(o.block_id(id).unwrap()).unwrap();
    let props = o.block_state_properties(id).unwrap();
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
fn baseline(o: &OfficialData, cfg: Settings) -> RegionInputs {
    // Same configured canonical WorldState recipe as production startup.
    let biome = o.biome_id("minecraft:plains").unwrap();
    let mut world = WorldState::new(64);
    let side = usize::from(cfg.radius) * 2 + 1;
    assert_eq!(
        world
            .ensure_courtyard_chunks_with_radius(o, biome, cfg.radius)
            .unwrap(),
        side * side
    );
    let mut grouping = BTreeMap::<RegionCoord, Vec<ChunkPos>>::new();
    for p in world.loaded_chunk_positions() {
        grouping
            .entry(RegionCoord::from_chunk(p.x, p.z))
            .or_default()
            .push(p);
    }
    let mut regions = RegionInputs::new();
    for (region, mut positions) in grouping {
        positions.sort_unstable();
        let mut states = BTreeSet::from([BlockStateId::AIR]);
        for &p in &positions {
            let chunk = world.chunk(p).unwrap();
            assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
            assert!(chunk.block_entities().is_empty());
            for i in 0..SECTION_COUNT {
                let section = chunk.section(i).unwrap();
                if let Some(id) = section.is_uniform() {
                    states.insert(id);
                } else {
                    states.extend((0..SECTION_VOLUME).map(|cell| section.get(cell)));
                }
            }
        }
        let names = states
            .iter()
            .map(|&id| state_name(o, id))
            .collect::<Vec<_>>();
        let local = states
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, u32::try_from(i).unwrap()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(local[&BlockStateId::AIR], 0);
        let chunks = positions
            .iter()
            .map(|&p| {
                let chunk = world.chunk(p).unwrap();
                let block_sections = (0..SECTION_COUNT)
                    .map(|i| {
                        let section = chunk.section(i).unwrap();
                        Arc::new(if let Some(id) = section.is_uniform() {
                            CompactSection::Uniform(local[&id])
                        } else {
                            CompactSection::Dense(Box::new(std::array::from_fn(|cell| {
                                local[&section.get(cell)]
                            })))
                        })
                    })
                    .collect();
                ArwV2ChunkInput {
                    cx: p.x,
                    cz: p.z,
                    block_sections,
                    biome_sections: vec![[0; BIOME_SECTION_VOLUME]; SECTION_COUNT],
                    block_entities: Vec::new(),
                    wire_cache: None,
                }
            })
            .collect();
        regions.insert(
            (world_key(), region),
            ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
                section_min_y: i16::try_from(MIN_SECTION_Y).unwrap(),
                section_count: u16::try_from(SECTION_COUNT).unwrap(),
                palettes: GlobalPalettes {
                    blocks: names,
                    biomes: vec!["minecraft:plains".into()],
                },
                chunks,
            },
        );
    }
    regions
}
fn seed(root: &Path, cfg: Settings, routes: &[Route]) {
    let official = Arc::new(OfficialData::load(generated_dir()).unwrap());
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let image = baseline(&official, cfg);
    let store = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    let mut handle = PersistHandle::open_or_bootstrap_arw_v2(
        root,
        16,
        schema,
        store,
        Arc::new(StdDirectorySync),
        image,
    )
    .unwrap();
    assert!(handle.arw_only());
    let mut actual = BTreeSet::new();
    for (world, region) in handle.tracked_regions() {
        for chunk in handle.read_arw_region(world, region).unwrap() {
            assert!(actual.insert(chunk.pos));
        }
    }
    let r = i32::from(cfg.radius);
    assert_eq!(
        actual,
        (-r..=r)
            .flat_map(|x| (-r..=r).map(move |z| ChunkPos::new(x, z)))
            .collect::<BTreeSet<_>>()
    );
    let mut expected = BTreeSet::new();
    let ops = routes
        .iter()
        .enumerate()
        .map(|(i, route)| {
            let uuid = offline_player_uuid(&name(i));
            expected.insert((PersistKey::Player(uuid), SaveGen(1)));
            CoupledSaveOp::Player(PlayerSaveRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                uuid,
                save_gen: SaveGen(1),
                pos: Vec3d::new(route.a.x, route.a.y, route.a.z),
                rot: Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                },
                gamemode: GameMode::Survival,
                allow_flight: false,
                flying: false,
                held_slot: 0,
                slots: BTreeMap::new(),
                effects: Vec::new(),
                cursor_item: None,
            })
        })
        .collect();
    handle
        .try_submit(PersistCommand::SaveCoupled { tx_id: 1, ops })
        .unwrap();
    let stop = handle.shutdown_and_drain(STOP_TIMEOUT).unwrap();
    let [
        PersistEvent::CoupledSaved {
            tx_id: 1,
            generations,
        },
    ] = stop.events.as_slice()
    else {
        panic!("actual player seed failed: {:?}", stop.events);
    };
    assert_eq!(generations.len(), expected.len());
    assert_eq!(
        generations.iter().cloned().collect::<BTreeSet<_>>(),
        expected
    );
    assert_eq!(
        (
            stop.metrics.pending_commands,
            stop.metrics.pending_saves,
            stop.metrics.unresolved_failed_saves,
            stop.metrics.failed
        ),
        (0, 0, 0, 0)
    );
}
fn arw_only(root: &Path) {
    assert!(
        fs::read(root.join("arw_v2.mode"))
            .unwrap()
            .starts_with(b"ARWWLD02:durable-v1")
    );
    assert!(root.join("arw_v2.ready").is_file());
    let world = root.join("worlds").join(hex::encode(world_key().as_str()));
    let chunks = world.join("chunks");
    if chunks.exists() {
        assert_eq!(fs::read_dir(chunks).unwrap().count(), 0);
    }
}

fn proc_memory(pid: u32) -> Value {
    fn bytes(status: &str, field: &str) -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(field))?;
        let mut tokens = line.split_whitespace();
        let value = tokens.next()?.parse::<u64>().ok()?;
        if tokens.next() != Some("kB") {
            return None;
        }
        value.checked_mul(1024)
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok();
    json!({"rss_bytes":status.as_deref().and_then(|s|bytes(s,"VmRSS:")),
        "peak_rss_bytes":status.as_deref().and_then(|s|bytes(s,"VmHWM:"))})
}
fn duration_us(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap()
}
fn quantiles(samples: &[u64]) -> Value {
    assert!(!samples.is_empty(), "no measured samples");
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = |percent: usize| sorted[(sorted.len() * percent).div_ceil(100) - 1];
    json!({"samples":sorted.len(),"p50_us":rank(50),"p95_us":rank(95),"p99_us":rank(99),"max_us":sorted.last().unwrap()})
}
fn desired(c: ChunkPos, distance: u8) -> BTreeSet<ChunkPos> {
    let d = i32::from(distance);
    (c.x - d..=c.x + d)
        .flat_map(|x| (c.z - d..=c.z + d).map(move |z| ChunkPos::new(x, z)))
        .collect()
}
fn decode_chunk(packet: &RawPacket) -> ChunkPos {
    let mut r = PacketReader::new(&packet.payload);
    let (x, z) = read_combined_chunk_coords(&mut r).unwrap();
    assert_eq!(r.read_varint().unwrap(), 3);
    let mut kinds = BTreeSet::new();
    for _ in 0..3 {
        assert!(kinds.insert(r.read_varint().unwrap()));
        let n = usize::try_from(r.read_varint().unwrap()).unwrap();
        assert_eq!(n, arrow_world::heightmap::HEIGHTMAP_LONGS_LEN);
        r.read_bytes(n.checked_mul(8).unwrap()).unwrap();
    }
    let section_data = r
        .read_prefixed_bytes(arrow_protocol::packets::chunk::MAX_CHUNK_SECTION_BUFFER_BYTES)
        .unwrap();
    assert!(!section_data.is_empty());
    assert_eq!(
        r.read_varint().unwrap(),
        0,
        "unexpected transmitted block entity"
    );
    let profile = LightProfile {
        section_min_y: MIN_SECTION_Y,
        section_count: u16::try_from(SECTION_COUNT).unwrap(),
        has_sky: true,
    };
    LightUpdateData::read_data(&mut r, profile)
        .unwrap()
        .validate_initial_full(profile)
        .unwrap();
    assert!(r.is_empty(), "chunk frame suffix is not consumed");
    ChunkPos::new(x, z)
}
struct ViewTracker {
    wanted: ChunkPos,
    actual: Option<ChunkPos>,
    expected: BTreeSet<ChunkPos>,
    visible: BTreeSet<ChunkPos>,
    seen_before: BTreeSet<ChunkPos>,
    batch: Option<usize>,
    restored_position: Option<DVec3>,
    received: usize,
    forgotten: usize,
    reentries: usize,
    keepalives: usize,
    last_added_at: Option<Instant>,
}
impl ViewTracker {
    fn new(c: ChunkPos, distance: u8) -> Self {
        Self {
            wanted: c,
            actual: None,
            expected: desired(c, distance),
            visible: BTreeSet::new(),
            seen_before: BTreeSet::new(),
            batch: None,
            restored_position: None,
            received: 0,
            forgotten: 0,
            reentries: 0,
            keepalives: 0,
            last_added_at: None,
        }
    }
    fn complete(&self) -> bool {
        self.actual == Some(self.wanted)
            && self.visible == self.expected
            && self.batch.is_none()
            && self.restored_position.is_some()
    }
    fn expect_center(&mut self, c: ChunkPos, distance: u8) -> usize {
        assert!(self.complete());
        assert_ne!(self.wanted, c);
        let next = desired(c, distance);
        let added = next.difference(&self.expected).count();
        assert!(added > 0);
        assert_eq!(added, self.expected.difference(&next).count());
        self.wanted = c;
        self.expected = next;
        self.last_added_at = None;
        added
    }
    fn observe(&mut self, packet: RawPacket) {
        let mut r = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::SET_CHUNK_CACHE_CENTER => {
                let c = ChunkPos::new(r.read_varint().unwrap(), r.read_varint().unwrap());
                assert!(r.is_empty());
                assert_eq!(c, self.wanted, "movement did not reach requested center");
                assert_ne!(self.actual, Some(c), "duplicate center without movement");
                self.actual = Some(c);
            }
            play::clientbound::CHUNK_BATCH_START => {
                assert!(r.is_empty());
                assert!(self.batch.replace(0).is_none(), "nested batch");
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let c = decode_chunk(&packet);
                assert_eq!(
                    self.actual,
                    Some(self.wanted),
                    "chunk before correct cache center"
                );
                assert!(self.expected.contains(&c), "unexpected chunk {c:?}");
                assert!(
                    self.visible.insert(c),
                    "duplicate chunk in same membership epoch {c:?}"
                );
                if !self.seen_before.insert(c) {
                    self.reentries += 1;
                }
                *self.batch.as_mut().expect("chunk without batch start") += 1;
                self.received += 1;
                self.last_added_at = Some(Instant::now());
            }
            play::clientbound::FORGET_LEVEL_CHUNK => {
                let p = r.read_i64().unwrap();
                assert!(r.is_empty());
                let c = ChunkPos::new(p as i32, (p >> 32) as i32);
                assert_eq!(self.actual, Some(self.wanted));
                assert!(
                    !self.expected.contains(&c),
                    "forget of still-needed chunk {c:?}"
                );
                assert!(
                    self.visible.remove(&c),
                    "forget of never-visible/already-forgotten chunk {c:?}"
                );
                self.forgotten += 1;
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                let count = usize::try_from(r.read_varint().unwrap()).unwrap();
                assert!(r.is_empty());
                assert_eq!(self.batch.take(), Some(count), "batch length mismatch");
            }
            play::clientbound::PLAYER_POSITION => {
                assert!(r.read_varint().unwrap() > 0);
                let p = r.read_dvec3().unwrap();
                r.read_dvec3().unwrap();
                r.read_f32().unwrap();
                r.read_f32().unwrap();
                assert_eq!(r.read_i32().unwrap(), PlayerPositionFlags::empty().bits());
                assert!(r.is_empty());
                assert!(
                    self.restored_position.replace(p).is_none(),
                    "unexpected movement rejection/teleport"
                );
            }
            play::clientbound::KEEP_ALIVE => self.keepalives += 1,
            play::clientbound::DISCONNECT => panic!("server disconnected client"),
            _ => {}
        }
    }
}
async fn observe_until(
    client: &mut TestClient,
    tracker: &mut ViewTracker,
    deadline: Instant,
    complete: impl Fn(&ViewTracker) -> bool,
) {
    while !complete(tracker) {
        assert!(
            Instant::now() < deadline,
            "view deadline center={:?}, received {}/{}; missing {:?}",
            tracker.wanted,
            tracker.visible.len(),
            tracker.expected.len(),
            tracker
                .expected
                .difference(&tracker.visible)
                .collect::<Vec<_>>()
        );
        if let Some(packet) = client
            .recv_packet_timeout(POLL)
            .await
            .expect("actual TCP failure")
        {
            tracker.observe(packet);
        }
    }
}
async fn service_until(client: &mut TestClient, tracker: &mut ViewTracker, deadline: Instant) {
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Some(packet) = client
            .recv_packet_timeout(POLL.min(remaining))
            .await
            .expect("actual TCP failure")
        {
            tracker.observe(packet);
        }
    }
}
struct BotResult {
    index: usize,
    client: TestClient,
    tracker: ViewTracker,
    final_position: DVec3,
    initial_chunks: usize,
    movement_chunks: usize,
    transitions: usize,
    send_to_last_us: Vec<u64>,
    login_us: u64,
    ready_us: u64,
}
struct BotSignals {
    ready: mpsc::Sender<usize>,
    start: watch::Receiver<Option<Instant>>,
    done: mpsc::Sender<usize>,
    finish: watch::Receiver<bool>,
}
async fn bot(
    index: usize,
    route: Route,
    cfg: Settings,
    addr: SocketAddr,
    signals: BotSignals,
) -> BotResult {
    let BotSignals {
        ready,
        mut start,
        done,
        mut finish,
    } = signals;
    let joined = Instant::now();
    let mut client = TestClient::connect_and_login(addr, &name(index))
        .await
        .unwrap();
    let login_us = duration_us(joined.elapsed());
    let mut tracker = ViewTracker::new(center(route.a), cfg.distance);
    observe_until(&mut client, &mut tracker, joined + JOIN_TIMEOUT, |t| {
        t.restored_position.is_some()
    })
    .await;
    assert_eq!(
        tracker.restored_position,
        Some(route.a),
        "persisted distribution not restored"
    );
    client.send_player_loaded().await.unwrap();
    observe_until(
        &mut client,
        &mut tracker,
        joined + JOIN_TIMEOUT,
        ViewTracker::complete,
    )
    .await;
    let ready_us = duration_us(joined.elapsed());
    let initial_chunks = tracker.received;
    assert_eq!(initial_chunks, tracker.expected.len());
    ready.send(index).await.unwrap();
    drop(ready);
    let begin = loop {
        if let Some(begin) = *start.borrow_and_update() {
            break begin;
        }
        // recv_packet_timeout includes automatic control replies. Never
        // cancel a partially emitted reply just because the watch changed.
        assert!(start.has_changed().is_ok(), "start owner dropped");
        if let Some(packet) = client.recv_packet_timeout(POLL).await.unwrap() {
            tracker.observe(packet);
        }
    };
    service_until(&mut client, &mut tracker, begin).await;
    let deadline = begin + Duration::from_secs(u64::try_from(cfg.seconds).unwrap());
    let mut position = route.a;
    let mut transitions = 0usize;
    let mut send_to_last_us = Vec::new();
    while Instant::now() < deadline {
        position = if position == route.a {
            route.b
        } else {
            route.a
        };
        let count = tracker.expect_center(center(position), cfg.distance);
        let prior = (tracker.received, tracker.forgotten);
        let sent = Instant::now();
        client.send_move(position, 0.0, 0.0, true).await.unwrap();
        observe_until(
            &mut client,
            &mut tracker,
            sent + VIEW_TIMEOUT,
            ViewTracker::complete,
        )
        .await;
        assert_eq!(
            (tracker.received - prior.0, tracker.forgotten - prior.1),
            (count, count)
        );
        send_to_last_us.push(duration_us(
            tracker.last_added_at.unwrap().duration_since(sent),
        ));
        transitions += 1;
        service_until(
            &mut client,
            &mut tracker,
            (sent + STEP_PERIOD).min(deadline),
        )
        .await;
    }
    assert!(transitions > 0);
    if transitions > 1 {
        assert!(tracker.reentries > 0, "no legitimate reentry after forget");
    }
    assert!(tracker.complete());
    done.send(index).await.unwrap();
    drop(done);
    while !*finish.borrow_and_update() {
        assert!(finish.has_changed().is_ok(), "finish owner dropped");
        if let Some(packet) = client.recv_packet_timeout(POLL).await.unwrap() {
            tracker.observe(packet);
        }
    }
    assert!(tracker.complete());
    let movement_chunks = tracker.received - initial_chunks;
    assert_eq!(movement_chunks, tracker.forgotten);
    BotResult {
        index,
        client,
        tracker,
        final_position: position,
        initial_chunks,
        movement_chunks,
        transitions,
        send_to_last_us,
        login_us,
        ready_us,
    }
}
struct Live {
    child: Child,
    log: PathBuf,
    sha: String,
}
impl Live {
    fn spawn(root: &Path, log: PathBuf, radius: u8) -> Self {
        let sha = executable_sha();
        let stdout = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&log)
            .unwrap();
        let stderr = stdout.try_clone().unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                CASE,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env(WORLD, root)
            .env(RADIUS, radius.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .unwrap();
        Self { child, log, sha }
    }
    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }
    async fn ready(&mut self) -> SocketAddr {
        let deadline = Instant::now() + BOOT_TIMEOUT;
        loop {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "child exited before readiness: {}",
                self.log()
            );
            let log = self.log();
            if let Some(addr) = log.lines().find_map(|l| l.strip_prefix("ARROW_READY ")) {
                assert!(
                    log.lines()
                        .any(|l| l == format!("ARROW_MULTI_ID {ENGINE_ID} 777 {}", self.sha)),
                    "exact child identity missing"
                );
                let addr: SocketAddr = addr.parse().unwrap();
                assert!(addr.ip().is_loopback());
                return addr;
            }
            assert!(Instant::now() < deadline, "boot timeout: {log}");
            tokio::time::sleep(POLL).await;
        }
    }
    async fn wait_exit(&mut self, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let log = self.log();
                assert!(status.success(), "child failed ({status}): {log}");
                return log;
            }
            assert!(
                Instant::now() < deadline,
                "child exit timeout: {}",
                self.log()
            );
            tokio::time::sleep(POLL).await;
        }
    }
    async fn stop(&mut self) -> String {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "child died: {}",
            self.log()
        );
        assert!(
            Command::new("kill")
                .args(["-s", "INT", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        self.wait_exit(STOP_TIMEOUT).await
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
fn report_object(log: &str, prefix: &str) -> Value {
    let mut rows = log.lines().filter_map(|l| l.strip_prefix(prefix));
    let row = rows
        .next()
        .unwrap_or_else(|| panic!("missing {prefix}: {log}"));
    assert!(rows.next().is_none(), "duplicate {prefix}");
    serde_json::from_str(row).unwrap()
}
fn counters(log: &str, prefix: &str, fields: &[&str]) -> Counters {
    let mut rows = log.lines().filter_map(|l| l.strip_prefix(prefix));
    let row = rows
        .next()
        .unwrap_or_else(|| panic!("missing {prefix}: {log}"));
    assert!(rows.next().is_none());
    let mut map = Counters::new();
    for field in row.split_whitespace() {
        let (k, v) = field.split_once('=').unwrap();
        assert!(map.insert(k.to_owned(), v.parse().unwrap()).is_none());
    }
    assert_eq!(map.len(), fields.len());
    for &field in fields {
        assert!(map.contains_key(field), "missing {field}");
    }
    map
}
async fn child_main(root: &Path, cfg: Settings) {
    assert_eq!(PROTOCOL_VERSION, 777);
    println!(
        "\nARROW_MULTI_ID {ENGINE_ID} {PROTOCOL_VERSION} {}",
        executable_sha()
    );
    if cfg.boot_only {
        let start_memory = proc_memory(std::process::id());
        let started = Instant::now();
        let engine = ArrowEngine::boot(cfg.config(root)).await.unwrap();
        let boot_us = duration_us(started.elapsed());
        let end_memory = proc_memory(std::process::id());
        let r = i32::from(cfg.radius);
        let mut observed = 0usize;
        for x in -r..=r {
            for z in -r..=r {
                assert!(
                    engine
                        .world_block_state(BlockPos::new(x * 16 + 8, 64, z * 16 + 8))
                        .is_some()
                );
                observed += 1;
            }
        }
        assert!(
            engine
                .world_block_state(BlockPos::new((r + 1) * 16, 64, 0))
                .is_none()
        );
        assert!(engine.persistence_arw_only());
        let report = engine.shutdown().await.unwrap();
        assert_eq!(
            (
                report.persistence.metrics.pending_saves,
                report.persistence.metrics.unresolved_failed_saves
            ),
            (0, 0)
        );
        println!(
            "ARROW_MULTI_BOOT {}",
            json!({"radius":cfg.radius,"loaded_chunk_probes":observed,"boot_us":boot_us,"memory_start":start_memory,"memory_end":end_memory,"memory_post_stop":proc_memory(std::process::id())})
        );
        return;
    }
    let mut interrupt =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        interrupt.recv().await;
        let _ = tx.send(());
    });
    let report = ArrowEngine::run_dedicated_with_report(cfg.config(root), rx)
        .await
        .unwrap();
    println!(
        "ARROW_MULTI_SUMMARY {}",
        json!({"tick_thread_name":report.tick_thread_name,"summary":report.summary,
        "memory_at_stop":proc_memory(std::process::id())})
    );
}
async fn boot_diagnostics(scratch: &Scratch) {
    for radius in [1u8, 8, 16] {
        let root = scratch.case(&format!("boot-{radius}"));
        let mut live = Live::spawn(&root, scratch.0.join(format!("boot-{radius}.log")), radius);
        let log = live.wait_exit(Duration::from_secs(90)).await;
        assert!(
            log.lines()
                .any(|l| l == format!("ARROW_MULTI_ID {ENGINE_ID} 777 {}", live.sha))
        );
        let result = report_object(&log, "ARROW_MULTI_BOOT ");
        for field in ["memory_start", "memory_end", "memory_post_stop"] {
            assert!(
                result[field]["rss_bytes"].as_u64().is_some_and(|v| v > 0),
                "missing {field} process RSS"
            );
            assert!(
                result[field]["peak_rss_bytes"]
                    .as_u64()
                    .is_some_and(|v| v > 0),
                "missing {field} process high-water"
            );
        }
        assert!(result["boot_us"].as_u64().is_some_and(|v| v > 0));
        assert_eq!(result["radius"].as_u64(), Some(u64::from(radius)));
        assert_eq!(
            result["loaded_chunk_probes"].as_u64(),
            Some((u64::from(radius) * 2 + 1).pow(2))
        );
        println!("MULTI_BOOT_ONLY {result}");
        arw_only(&root);
    }
    println!("MULTI_LOAD NOT_RUN (explicit boot-only diagnostics)");
}
async fn collect_bots(
    cfg: Settings,
    addr: SocketAddr,
    routes: Vec<Route>,
    pid: u32,
) -> (Vec<BotResult>, Duration, Value, Value) {
    let (ready_tx, mut ready_rx) = mpsc::channel(cfg.players);
    let (start_tx, start_rx) = watch::channel(None);
    let (done_tx, mut done_rx) = mpsc::channel(cfg.players);
    let (finish_tx, finish_rx) = watch::channel(false);
    let mut bots = JoinSet::new();
    for (index, route) in routes.into_iter().enumerate() {
        bots.spawn(bot(
            index,
            route,
            cfg,
            addr,
            BotSignals {
                ready: ready_tx.clone(),
                start: start_rx.clone(),
                done: done_tx.clone(),
                finish: finish_rx.clone(),
            },
        ));
    }
    drop(ready_tx);
    drop(done_tx);
    let join_deadline = Instant::now() + JOIN_TIMEOUT;
    let mut all = BTreeSet::new();
    while all.len() < cfg.players {
        tokio::select! {
            index=ready_rx.recv()=>assert!(all.insert(index.expect("missing readiness witnesses"))),
            result=bots.join_next()=>panic!("client exited before start: {:?}",result.map(|r|r.err())),
            _=tokio::time::sleep_until(tokio::time::Instant::from_std(join_deadline))=>panic!("only {}/{} ready",all.len(),cfg.players),
        }
    }
    let memory_start = proc_memory(pid);
    let began = Instant::now() + Duration::from_millis(100);
    start_tx.send(Some(began)).unwrap();
    let deadline = began
        + Duration::from_secs(u64::try_from(cfg.seconds).unwrap())
        + VIEW_TIMEOUT
        + Duration::from_secs(1);
    let mut finished = BTreeSet::new();
    while finished.len() < cfg.players {
        tokio::select! {
            index=done_rx.recv()=>assert!(finished.insert(index.expect("missing movement witnesses"))),
            result=bots.join_next()=>panic!("client exited before movement completion: {:?}",result.map(|r|r.err())),
            _=tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))=>panic!("only {}/{} completed movement",finished.len(),cfg.players),
        }
    }
    let elapsed = began.elapsed();
    finish_tx.send(true).unwrap();
    let mut results = Vec::new();
    while let Some(bot) = bots.join_next().await {
        results.push(bot.unwrap());
    }
    assert_eq!(results.len(), cfg.players);
    results.sort_by_key(|b| b.index);
    assert_eq!(
        results.iter().map(|b| b.index).collect::<Vec<_>>(),
        (0..cfg.players).collect::<Vec<_>>()
    );
    (results, elapsed, memory_start, proc_memory(pid))
}
async fn edit_and_witness(bot: &mut BotResult, stone: BlockStateId) -> BlockPos {
    let c = center(bot.final_position);
    let p = BlockPos::new(c.x * 16 + 4, 66, c.z * 16 + 4);
    bot.client
        .send_command(&format!("setblock {} {} {} minecraft:stone", p.x, p.y, p.z))
        .await
        .unwrap();
    let deadline = Instant::now() + VIEW_TIMEOUT;
    loop {
        assert!(
            Instant::now() < deadline,
            "no real block update for persisted edit"
        );
        if let Some(packet) = bot.client.recv_packet_timeout(POLL).await.unwrap() {
            assert_ne!(packet.id, play::clientbound::DISCONNECT);
            if packet.id == BlockUpdate::PACKET_ID {
                let mut r = PacketReader::new(&packet.payload);
                let update = BlockUpdate::decode(&mut r).unwrap();
                assert!(r.is_empty());
                if (update.pos.x, update.pos.y, update.pos.z) == (p.x, p.y, p.z) {
                    assert_eq!(update.block_state_id, i32::try_from(stone.0).unwrap());
                    return p;
                }
            }
        }
    }
}
fn summarize_load(
    cfg: Settings,
    results: &[BotResult],
    elapsed: Duration,
    boot_memory: Value,
    memory_start: Value,
    memory_end: Value,
    log: &str,
) {
    let ticks = counters(log, "ARROW_TICK_METRICS ", &TICK_FIELDS);
    let stop = counters(log, "ARROW_STOP ", &STOP_FIELDS);
    let summary = report_object(log, "ARROW_MULTI_SUMMARY ");
    let receive_times = results
        .iter()
        .flat_map(|r| r.send_to_last_us.iter().copied())
        .collect::<Vec<_>>();
    let initial = results.iter().map(|b| b.initial_chunks).sum::<usize>();
    let moved = results.iter().map(|b| b.movement_chunks).sum::<usize>();
    let forgotten = results.iter().map(|b| b.tracker.forgotten).sum::<usize>();
    println!(
        "MULTI_LOAD_METRICS {}",
        json!({
            "players":cfg.players,"radius":cfg.radius,"view_distance":cfg.distance,
            "catalog":(usize::from(cfg.radius)*2+1).pow(2),"requested_seconds":cfg.seconds,
            "observed_movement_seconds":elapsed.as_secs_f64(),"initial_chunks":initial,"movement_chunks":moved,
            "forgotten":forgotten,"reentries":results.iter().map(|b|b.tracker.reentries).sum::<usize>(),
            "transitions":results.iter().map(|b|b.transitions).sum::<usize>(),
            "keepalives":results.iter().map(|b|b.tracker.keepalives).sum::<usize>(),
            "movement_chunks_per_second":moved as f64/elapsed.as_secs_f64(),
            "border_send_to_last_chunk":quantiles(&receive_times),
            "login":quantiles(&results.iter().map(|b|b.login_us).collect::<Vec<_>>()),
            "ready":quantiles(&results.iter().map(|b|b.ready_us).collect::<Vec<_>>()),
            "tick_metrics":ticks,"stop":stop,"memory_at_ready":boot_memory,
            "memory_start":memory_start,"memory_end":memory_end,"dedicated":summary
        })
    );
    for memory in [
        &boot_memory,
        &memory_start,
        &memory_end,
        &summary["memory_at_stop"],
    ] {
        assert!(
            memory["rss_bytes"].as_u64().is_some_and(|v| v > 0),
            "missing actual process RSS"
        );
        assert!(
            memory["peak_rss_bytes"].as_u64().is_some_and(|v| v > 0),
            "missing actual process RSS high-water"
        );
    }
    let t = &summary["summary"];
    for field in [
        "pending_inputs",
        "neighbor_updates",
        "reservations",
        "pending_entity_spawns",
        "pending_saves",
        "pending_light_jobs",
        "pending_chunk_encodes",
        "pending_snapshot_jobs",
        "unsaved_changes",
    ] {
        assert!(
            t["backlog_peak"][field].as_u64().is_some(),
            "missing actual queue peak {field}"
        );
    }
    assert_eq!(summary["tick_thread_name"], "arrow-tick");
    assert_eq!(t["history_covers_full_run"].as_bool(), Some(true));
    assert_eq!(t["total_recorded"].as_u64(), Some(ticks["tick_count"]));
    assert_eq!(
        t["tick_duration"]["p99_us"].as_u64(),
        Some(ticks["tick_p99_us"])
    );
    assert!(ticks["tick_p99_us"] < 50_000, "tick p99 >=50ms");
    assert_eq!(ticks["overruns"], 0, "skipped ticks");
    for field in [
        "skipped_ticks",
        "missed_tick_indices",
        "non_monotonic_tick_indices",
    ] {
        assert_eq!(t[field].as_u64(), Some(0), "{field}");
    }
    for field in [
        "abnormal_disconnects",
        "dropped_inputs",
        "rejected_inputs",
        "critical_overflows",
        "snapshot_overflows",
    ] {
        assert_eq!(t["traffic"][field].as_u64(), Some(0), "{field}");
    }
    assert_eq!(t["critical_or_snapshot_overflow"].as_bool(), Some(false));
    for field in STOP_FIELDS {
        if field != "written" {
            assert_eq!(stop[field], 0, "{field}");
        }
    }
    assert!(stop["written"] > 0, "no durable write receipt");
}
async fn normal_load(cfg: Settings, scratch: &Scratch) {
    let root = scratch.case("live-world");
    let routes = routes(cfg);
    seed(&root, cfg, &routes);
    let mut live = Live::spawn(&root, scratch.0.join("live.log"), cfg.radius);
    let addr = live.ready().await;
    let boot_memory = proc_memory(live.child.id());
    let (mut results, elapsed, start_memory, end_memory) =
        collect_bots(cfg, addr, routes, live.child.id()).await;
    let official = OfficialData::load(generated_dir()).unwrap();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let edited = edit_and_witness(&mut results[0], stone).await;
    // Keep all real sockets alive through the observed load and successful
    // edit. Drop them only once the child has reported its graceful stop.
    let log = live.stop().await;
    summarize_load(
        cfg,
        &results,
        elapsed,
        boot_memory,
        start_memory,
        end_memory,
        &log,
    );
    drop(results);
    arw_only(&root);
    let restarted = ArrowEngine::boot(cfg.config(&root)).await.unwrap();
    assert!(restarted.persistence_arw_only());
    assert_eq!(
        restarted.world_block_state(edited),
        Some(stone),
        "actual TCP edit lost after ARW restart"
    );
    let stop = restarted.shutdown().await.unwrap();
    assert_eq!(
        (
            stop.persistence.metrics.pending_saves,
            stop.persistence.metrics.unresolved_failed_saves
        ),
        (0, 0)
    );
    arw_only(&root);
    println!(
        "MULTI_LOAD_DURABILITY {}",
        json!({"position":[edited.x,edited.y,edited.z],"restored_state":stone.0})
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release-only real TCP multi-chunk load; set ARROW_N3_MULTI_CHUNK_*"]
async fn n3_multi_chunk_load() {
    let cfg = Settings::read();
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(std::env::var(CHILD).unwrap(), "1");
        child_main(Path::new(&std::env::var_os(WORLD).unwrap()), cfg).await;
        return;
    }
    let scratch = Scratch::new();
    if cfg.boot_only {
        boot_diagnostics(&scratch).await;
    } else {
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(175), normal_load(cfg, &scratch))
            .await
            .expect("load exceeded the bounded real time budget");
        assert!(
            started.elapsed() < Duration::from_secs(175),
            "actual load wall deadline exceeded"
        );
        println!("MULTI_LOAD_WALL_US {}", duration_us(started.elapsed()));
    }
}
