//! Independent outer-entrypoint gate for the N3 full-solid drop-motion subset.
//! Actual TCP and post-stop bytes are witnesses, not a replay of the owner planner.
use super::common::shared_official_data;
use arrow_engine::{
    ENGINE_ID,
    config::EngineConfig,
    engine::ArrowEngine,
    official::OfficialData,
    persist::{DropSaveRecord, PERSIST_SCHEMA_VERSION},
};
use arrow_game::{item::ItemStack as GameStack, types::Vec3d};
use arrow_protocol::{
    BlockPos, PROTOCOL_VERSION, PacketReader, RawPacket,
    generated::{blocks, packet_ids::play},
    offline_player_uuid,
    packets::{
        chunk::{
            DEFAULT_MIN_Y, MAX_CHUNK_SECTION_BUFFER_BYTES, block_section_index,
            global_block_state_bits,
        },
        inventory::{DataComponentPatch, ItemStack},
        play::{BlockChangedAck, BlockFace, BlockUpdate, PlayerPositionFlags},
        play_ext::{
            ArrowWire26_3, METADATA_SERIALIZERS_26_3, MetadataValue, SetEntityMetadata,
            entity_metadata_index,
        },
        play_s2c_world_blocks::{PaletteRules, PalettedPayload, read_combined_chunk_coords},
    },
};
use glam::DVec3;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::process::{Child, Command};
use uuid::Uuid;
use v5_contracts::TestClient;
const CASE: &str =
    "live_drop_motion_gate::t2_live_drop_physics_motion_landing_and_restart_conservation";
const CHILD: &str = "ARROW_N3_DROP_GATE_CHILD";
const WORLD: &str = "ARROW_N3_DROP_GATE_WORLD";
const MINER: &str = "DropGateMiner";
const TARGET: BlockPos = BlockPos::new(0, 67, -4);
const SPAWN: DVec3 = DVec3::new(0.5, 65.0, 0.5);
const LIMIT: Duration = Duration::from_secs(30);
const EPS: f64 = 1e-9;
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-n3-drop-gate-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("world")).unwrap();
        Self(root)
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("preserving drop-gate diagnostics: {}", self.0.display());
        } else if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("drop-gate cleanup: {error}");
        }
    }
}
async fn child() -> bool {
    let Some(marker) = std::env::var_os(CHILD) else {
        assert!(std::env::var_os(WORLD).is_none());
        return false;
    };
    assert_eq!(marker.to_str(), Some(CASE));
    let world = PathBuf::from(std::env::var_os(WORLD).expect("paired world"));
    assert!(world.is_absolute() && world.is_dir());
    assert_eq!((ENGINE_ID, PROTOCOL_VERSION), ("arrow-engine", 777));
    let generated_dir = std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../generated"));
    ArrowEngine::boot(EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: world.clone(),
        plugins_dir: world.join("plugins"),
        generated_dir,
        max_players: 2,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(MINER)]),
        ..EngineConfig::default()
    })
    .await
    .expect("real drop-gate boot")
    .run_until_signal()
    .await
    .expect("actual tick loop and graceful stop");
    true
}
struct Live {
    process: Child,
    out: PathBuf,
}
fn receipts<'a>(s: &'a str, prefix: &str) -> Vec<&'a str> {
    s.split_inclusive('\n')
        .filter(|l| l.ends_with('\n'))
        .filter_map(|l| l.split_once(prefix).map(|(_, v)| v.trim()))
        .collect()
}
impl Live {
    async fn start(scratch: &Scratch) -> (Self, SocketAddr) {
        let stem = Uuid::new_v4().to_string();
        let out = scratch.0.join(format!("{stem}.out"));
        let err = scratch.0.join(format!("{stem}.err"));
        let create = |p: &Path| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p)
                .unwrap()
        };
        let process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD, CASE)
            .env(WORLD, scratch.world())
            .stdin(Stdio::null())
            .stdout(create(&out))
            .stderr(create(&err))
            .kill_on_drop(true)
            .spawn()
            .expect("actual same-binary child");
        let mut live = Self { process, out };
        let deadline = Instant::now() + LIMIT;
        loop {
            assert!(
                live.process.try_wait().unwrap().is_none(),
                "premature child exit; log {:?}",
                live.out
            );
            let output = fs::read_to_string(&live.out).unwrap();
            let ready = receipts(&output, "ARROW_READY ");
            assert!(ready.len() <= 1 && receipts(&output, "ARROW_STOP ").is_empty());
            if let Some(addr) = ready.first() {
                let addr: SocketAddr = addr.parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(
                Instant::now() < deadline,
                "readiness timeout; log {:?}",
                live.out
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn stop(mut self) {
        assert!(
            self.process.try_wait().unwrap().is_none(),
            "child stopped early; log {:?}",
            self.out
        );
        let pid = self.process.id().expect("running child PID").to_string();
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", "--", &pid])
                .status()
                .await
                .unwrap()
                .success()
        );
        let status = tokio::time::timeout(LIMIT, self.process.wait())
            .await
            .expect("actual graceful stop timeout")
            .unwrap();
        assert!(status.success(), "child failed; log {:?}", self.out);
        let output = fs::read_to_string(&self.out).unwrap();
        assert_eq!(receipts(&output, "ARROW_READY ").len(), 1);
        let stop = receipts(&output, "ARROW_STOP ");
        assert_eq!(stop.len(), 1, "{output}");
        let fields: Vec<_> = stop[0].split_whitespace().collect();
        let keys = [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
            "written",
        ];
        assert_eq!(fields.len(), keys.len());
        for (field, name) in fields.iter().zip(keys) {
            let (key, value) = field.split_once('=').unwrap();
            assert_eq!(key, name);
            let actual: u64 = value.parse().unwrap();
            if name == "written" {
                assert!(actual > 0);
            } else {
                assert_eq!(actual, 0, "{name}");
            }
        }
        eprintln!("actual drop-gate ARROW_STOP {}", stop[0]);
    }
}
struct Peer {
    client: TestClient,
    history: Vec<RawPacket>,
    bytes: usize,
}
impl Peer {
    async fn connect(address: SocketAddr, name: &str) -> Self {
        let mut peer = Self {
            client: TestClient::connect_and_login(address, name).await.unwrap(),
            history: Vec::new(),
            bytes: 0,
        };
        peer.wait(0, Instant::now() + LIMIT, "absolute spawn", |p| {
            if p.id != play::clientbound::PLAYER_POSITION {
                return None;
            }
            let mut r = PacketReader::new(&p.payload);
            assert!(r.read_varint().unwrap() > 0);
            assert_eq!(r.read_dvec3().unwrap(), SPAWN);
            assert!(
                r.read_dvec3().unwrap().is_finite()
                    && r.read_f32().unwrap().is_finite()
                    && r.read_f32().unwrap().is_finite()
            );
            assert_eq!(r.read_i32().unwrap(), PlayerPositionFlags::empty().bits());
            assert!(r.is_empty());
            Some(())
        })
        .await;
        peer.wait(0, Instant::now() + LIMIT, "actual spawn chunk", |p| {
            if p.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
                return None;
            }
            (read_combined_chunk_coords(&mut PacketReader::new(&p.payload)).unwrap() == (0, 0))
                .then_some(())
        })
        .await;
        peer.client.send_player_loaded().await.unwrap();
        peer
    }
    async fn receive(&mut self, wait: Duration) {
        if let Some(p) = self
            .client
            .recv_packet_timeout(wait)
            .await
            .expect("actual TCP/control reply")
        {
            assert_ne!(p.id, play::clientbound::DISCONNECT);
            self.bytes = self.bytes.checked_add(p.payload.len()).unwrap();
            assert!(self.bytes <= 128 * 1024 * 1024 && self.history.len() < 32768);
            self.history.push(p);
        }
    }
    async fn wait<T>(
        &mut self,
        mut from: usize,
        deadline: Instant,
        what: &str,
        mut f: impl FnMut(&RawPacket) -> Option<T>,
    ) -> (usize, T) {
        loop {
            for (offset, p) in self.history[from..].iter().enumerate() {
                if let Some(v) = f(p) {
                    return (from + offset, v);
                }
            }
            from = self.history.len();
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "missing actual {what}; {from} packets");
            self.receive(left.min(Duration::from_millis(200))).await;
        }
    }
    async fn quiet(&mut self) {
        let end = Instant::now() + Duration::from_millis(700);
        while Instant::now() < end {
            self.receive(end.saturating_duration_since(Instant::now()))
                .await;
        }
    }
}
fn floor_section(p: &RawPacket, cx: i32, plains: i32) -> Option<PalettedPayload> {
    if p.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
        return None;
    }
    let mut r = PacketReader::new(&p.payload);
    if read_combined_chunk_coords(&mut r).unwrap() != (cx, -1) {
        return None;
    }
    let n = r.read_varint().unwrap();
    assert!((0..=64).contains(&n));
    for _ in 0..n {
        r.read_varint().unwrap();
        let words = r.read_varint().unwrap();
        assert!((0..=4096).contains(&words));
        r.read_bytes(usize::try_from(words).unwrap() * 8).unwrap();
    }
    let mut sections = PacketReader::new(
        r.read_prefixed_bytes(MAX_CHUNK_SECTION_BUFFER_BYTES)
            .unwrap(),
    );
    let wanted = usize::try_from((64 - DEFAULT_MIN_Y).div_euclid(16)).unwrap();
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    for section in 0..=wanted {
        for _ in 0..2 {
            assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        }
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .unwrap();
        if section == wanted {
            return Some(palette);
        }
        // This actual courtyard has a single official plains biome everywhere.
        assert_eq!(
            (sections.read_u8().unwrap(), sections.read_varint().unwrap()),
            (0, plains)
        );
    }
    unreachable!()
}
fn state_at(p: &PalettedPayload, i: usize) -> i32 {
    let unpack = |bits: u8, words: &[u64]| {
        let per = 64 / usize::from(bits);
        ((words[i / per] >> ((i % per) * usize::from(bits))) & ((1u64 << bits) - 1)) as usize
    };
    match p {
        PalettedPayload::Single(id) => *id,
        PalettedPayload::Indirect {
            bits,
            palette,
            words,
        } => palette[unpack(*bits, words)],
        PalettedPayload::Global { bits, words } => i32::try_from(unpack(*bits, words)).unwrap(),
    }
}
async fn verify_corridor(peer: &mut Peer, official: &OfficialData) {
    let id = |name| i32::try_from(official.block_state_by_name(name).unwrap().0).unwrap();
    let air = id("minecraft:air");
    let floors = [
        id("minecraft:stone_bricks"),
        id("minecraft:polished_andesite"),
    ];
    for floor in floors {
        let p = arrow_world::block_props::official_26_3::official_block_props_26_3(floor as usize)
            .unwrap();
        assert!(p.has_collision() && p.is_full_cube_collision());
    }
    let plains = official.biome_by_name("minecraft:plains").unwrap();
    for cx in [-1, 0] {
        let (_, palette) = peer
            .wait(0, Instant::now() + LIMIT, "real corridor terrain", |p| {
                floor_section(p, cx, plains)
            })
            .await;
        for x in (-2_i32..=2).filter(|x| x.div_euclid(16) == cx) {
            for z in -6_i32..=-2 {
                let expected = floors[(x + z).rem_euclid(2) as usize];
                for y in 64..=69 {
                    let index = block_section_index(
                        x.rem_euclid(16) as usize,
                        (y - 64) as usize,
                        z.rem_euclid(16) as usize,
                    );
                    assert_eq!(
                        state_at(&palette, index),
                        if y == 64 { expected } else { air }
                    );
                }
            }
        }
    }
}
fn block_update(p: &RawPacket, state: i32) -> Option<()> {
    if p.id != play::clientbound::BLOCK_UPDATE {
        return None;
    }
    let mut r = PacketReader::new(&p.payload);
    let b = BlockUpdate::decode(&mut r).unwrap();
    assert!(r.is_empty());
    (b.pos == TARGET && b.block_state_id == state).then_some(())
}
async fn mine(a: &mut Peer, air: i32) {
    let from = a.history.len();
    let deadline = Instant::now() + LIMIT;
    a.client
        .send_dig_start(TARGET, BlockFace::Up, 1)
        .await
        .unwrap();
    a.client
        .send_dig_finish(TARGET, BlockFace::Up, 2)
        .await
        .unwrap();
    a.wait(from, deadline, "actual mined AIR", |p| block_update(p, air))
        .await;
    a.wait(from, deadline, "actual STOP ACK", |p| {
        if p.id != play::clientbound::BLOCK_CHANGED_ACK {
            return None;
        }
        let mut r = PacketReader::new(&p.payload);
        let ack = BlockChangedAck::decode(&mut r).unwrap();
        assert!(r.is_empty());
        (ack.sequence == 2).then_some(())
    })
    .await;
}
#[derive(Clone, Copy, Debug)]
struct Motion {
    pos: DVec3,
    vel: DVec3,
    ground: bool,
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
fn motion(p: &RawPacket, id: i32) -> Option<Motion> {
    if p.id != play::clientbound::TELEPORT_ENTITY {
        return None;
    }
    let mut r = PacketReader::new(&p.payload);
    if r.read_varint().unwrap() != id {
        return None;
    }
    let pos = r.read_dvec3().unwrap();
    let vel = r.read_dvec3().unwrap();
    assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
    assert_eq!(r.read_i32().unwrap(), PlayerPositionFlags::empty().bits());
    let ground = r.read_bool().unwrap();
    assert!(r.is_empty());
    assert!(pos.is_finite() && vel.is_finite());
    Some(Motion { pos, vel, ground })
}
fn metadata(p: &RawPacket, id: i32) -> Option<ItemStack> {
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
fn safe_pose(pos: DVec3) {
    // Both unchanged spawn z=.5 poses have pickup volumes (plus item) separated along z.
    assert!(
        pos.is_finite()
            && (-1.75..2.75).contains(&pos.x)
            && (-5.75..-1.5).contains(&pos.z)
            && (65.0..69.0).contains(&pos.y)
    );
}
async fn observe_drop(b: &mut Peer, kind: i32, expected: &ItemStack) -> (i32, DVec3) {
    let deadline = Instant::now() + LIMIT;
    let (start, (id, initial, _)) = b
        .wait(0, deadline, "actual item spawn", |p| spawn(p, kind))
        .await;
    safe_pose(initial);
    assert!(initial.y > 65.0);
    let (_, stack) = b
        .wait(start, deadline, "actual item metadata", |p| metadata(p, id))
        .await;
    assert_eq!(&stack, expected);
    let mut from = start + 1;
    let mut previous: Option<Motion> = None;
    let (mut gravitational_step, mut landed) = (false, false);
    loop {
        let (i, m) = b
            .wait(from, deadline, "actual drop motion", |p| motion(p, id))
            .await;
        from = i + 1;
        safe_pose(m.pos);
        if let Some(old) = previous
            && !old.ground
            && !m.ground
            && old.vel.y < 0.0
            && m.vel.y < 0.0
        {
            // Independent R426 gravity (.04) and air drag (.98) oracle;
            // neither call the production planner nor infer physics from time.
            let next_v = old.vel.y - 0.04;
            gravitational_step |= (m.pos.y - (old.pos.y + next_v)).abs() < EPS
                && (m.vel.y - next_v * 0.98).abs() < EPS
                && m.pos.y < old.pos.y;
        }
        if m.ground {
            assert!((m.pos.y - 65.0).abs() < EPS && m.vel.y == 0.0);
            landed = true;
            if m.vel == DVec3::ZERO {
                assert!(gravitational_step && initial.y - m.pos.y > 1.0);
                return (id, m.pos);
            }
        } else {
            assert!(!landed, "re-airborne after solid floor landing");
        }
        previous = Some(m);
    }
}
fn assert_one_item(peer: &Peer, kind: i32, id: i32) {
    assert_eq!(
        peer.history
            .iter()
            .filter_map(|p| spawn(p, kind))
            .map(|x| x.0)
            .collect::<Vec<_>>(),
        [id]
    );
    for p in &peer.history {
        if p.id == play::clientbound::REMOVE_ENTITIES {
            let mut r = PacketReader::new(&p.payload);
            let ids = r.read_vec(4096, |r| r.read_varint()).unwrap();
            assert!(
                r.is_empty() && !ids.contains(&id),
                "item disappeared before stop"
            );
        }
    }
}
fn check_persisted(scratch: &Scratch, pos: DVec3, expected: &GameStack) {
    let path = scratch
        .world()
        .join("worlds")
        .join(hex::encode("minecraft:overworld"))
        .join("drops.json");
    let saved: DropSaveRecord =
        serde_json::from_slice(&fs::read(path).expect("actual durable drops.json")).unwrap();
    assert_eq!(saved.schema_version, PERSIST_SCHEMA_VERSION);
    assert!(saved.save_gen.0 > 0);
    assert_eq!(saved.drops.len(), 1);
    let drop = &saved.drops[0];
    assert!(drop.pos.is_finite() && drop.velocity.is_finite());
    assert_eq!(drop.pos, Vec3d::new(pos.x, pos.y, pos.z));
    assert_eq!(drop.velocity, Vec3d::new(0.0, 0.0, 0.0));
    assert_eq!(&drop.item, expected);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_live_drop_physics_motion_landing_and_restart_conservation() {
    if child().await {
        return;
    }
    let official = shared_official_data();
    let item = official.item_by_name("minecraft:oak_log").unwrap();
    let expected = ItemStack::Present {
        item_id: i32::try_from(item.0).unwrap(),
        count: 1,
        patch: DataComponentPatch::default(),
    };
    let game_stack = GameStack::new(item, 1);
    let kind = i32::from(official.entity_by_name("minecraft:item").unwrap().0);
    let state = |name| i32::try_from(official.block_state_by_name(name).unwrap().0).unwrap();
    let scratch = Scratch::new();
    let (live, address) = Live::start(&scratch).await;
    let mut a = Peer::connect(address, MINER).await;
    let mut b = Peer::connect(address, "DropGateWitness").await;
    verify_corridor(&mut b, official).await;
    a.client.send_move(SPAWN, 0.0, 0.0, true).await.unwrap();
    let from = a.history.len();
    a.client
        .send_command("setblock 0 67 -4 minecraft:oak_log")
        .await
        .unwrap();
    a.wait(from, Instant::now() + LIMIT, "actual placed oak log", |p| {
        block_update(p, state("minecraft:oak_log"))
    })
    .await;
    let ((), (id, settled)) = tokio::join!(
        mine(&mut a, state("minecraft:air")),
        observe_drop(&mut b, kind, &expected)
    );
    tokio::join!(a.quiet(), b.quiet());
    assert_one_item(&b, kind, id);
    live.stop().await;
    drop((a, b));
    check_persisted(&scratch, settled, &game_stack);
    let (restarted, address) = Live::start(&scratch).await;
    let mut c = Peer::connect(address, "DropGateRestart").await;
    let (_, (new_id, pos, velocity)) = c
        .wait(0, Instant::now() + LIMIT, "restored actual item", |p| {
            spawn(p, kind)
        })
        .await;
    assert_eq!(pos, settled);
    assert_eq!(velocity, DVec3::ZERO);
    let (_, stack) = c
        .wait(0, Instant::now() + LIMIT, "restored item metadata", |p| {
            metadata(p, new_id)
        })
        .await;
    assert_eq!(stack, expected);
    c.quiet().await;
    assert_one_item(&c, kind, new_id);
    restarted.stop().await;
    drop(c);
    check_persisted(&scratch, settled, &game_stack);
}
