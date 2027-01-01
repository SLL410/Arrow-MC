//! Independent N3 gate: startup area identity, actual chunk view, ARW durability.
//! Contract R591 distinguishes a live block update from a durable WAL ACK.
use super::common::shared_official_data;
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
};
use arrow_game::{
    item::ItemStack,
    types::{BlockPos, BlockStateId, ChunkPos, ItemRead},
};
use arrow_protocol::{
    ClientboundPacket, PacketReader, RawPacket,
    generated::{blocks, packet_ids::play},
    offline_player_uuid,
    packets::{
        chunk::{
            DEFAULT_MIN_Y, DEFAULT_SECTION_COUNT, MAX_CHUNK_SECTION_BUFFER_BYTES,
            block_section_index, global_block_state_bits,
        },
        play::BlockUpdate,
        play_s2c_world_blocks::{
            LightProfile, LightUpdateData, PaletteRules, PalettedPayload,
            read_combined_chunk_coords,
        },
    },
};
use glam::DVec3;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(45);
const TEST: &str = "startup_area_gate::t2_startup_area_identity_wire_and_crash";
const CHILD_WORLD: &str = "ARROW_STARTUP_AREA_CHILD_WORLD";
const CHILD_RADIUS: &str = "ARROW_STARTUP_AREA_CHILD_RADIUS";
const ACTORS: [&str; 3] = ["AreaFirst", "AreaSecond", "AreaThird"];
const RADIUS: u8 = 3;
const CENTER: ChunkPos = ChunkPos::new(0, 0);
const OUTER: ChunkPos = ChunkPos::new(3, 0);
const A: BlockPos = BlockPos::new(49, 63, 1);
const B: BlockPos = BlockPos::new(50, 63, 1);
const FLOOR: BlockPos = BlockPos::new(49, 64, 1);
const ABOVE: BlockPos = BlockPos::new(49, 65, 1);
const OUTER_SAMPLE: [BlockPos; 4] = [A, B, FLOOR, ABOVE];
const DEFAULT_EDIT: BlockPos = BlockPos::new(1, -64, 1);
const LEGACY_EDIT: BlockPos = BlockPos::new(1, -64, 1);
const LEGACY_CHEST: BlockPos = BlockPos::new(1, 65, 1);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-startup-area-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn world(&self, label: &str) -> PathBuf {
        let dir = self.0.join(label);
        fs::create_dir(&dir).unwrap();
        dir
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("startup-area evidence: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn config(root: &Path, radius: u8) -> EngineConfig {
    EngineConfig {
        startup_chunk_radius: radius,
        storage_format: WorldStorageFormat::ArwV2Wal,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: root.to_owned(),
        plugins_dir: root.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        offline_login: true,
        view_distance: 2,
        max_players: 4,
        loopback_offline_operator_uuids: ACTORS.into_iter().map(offline_player_uuid).collect(),
        ..EngineConfig::default()
    }
}

fn config_contract(root: &Path) {
    assert_eq!(EngineConfig::default().startup_chunk_radius, 1);
    let mut old = serde_json::to_value(config(root, 1)).unwrap();
    old.as_object_mut().unwrap().remove("startup_chunk_radius");
    let decoded: EngineConfig = serde_json::from_value(old).unwrap();
    assert_eq!(decoded.startup_chunk_radius, 1);
    decoded.validate().unwrap();
    for radius in [1, 16] {
        config(root, radius).validate().unwrap();
    }
    for radius in [0, 17, u8::MAX] {
        let error = config(root, radius).validate().unwrap_err().to_string();
        assert!(error.contains("startup_chunk_radius"), "{error}");
    }
}

async fn child() -> bool {
    let Some(root) = std::env::var_os(CHILD_WORLD) else {
        assert!(std::env::var_os(CHILD_RADIUS).is_none());
        return false;
    };
    let root = PathBuf::from(root);
    let radius: u8 = std::env::var(CHILD_RADIUS).unwrap().parse().unwrap();
    assert!(root.is_absolute() && root.is_dir());
    let engine = ArrowEngine::boot(config(&root, radius)).await.unwrap();
    assert!(engine.persistence_arw_only());
    let identity = engine.world_ref("minecraft:overworld").unwrap().unwrap();
    assert_eq!(identity.id(), 0);
    println!("ARROW_STARTUP_AREA_GENERATION {}", identity.generation());
    engine.run_until_signal().await.unwrap();
    true
}

struct Live {
    child: Child,
    out: PathBuf,
    err: PathBuf,
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // Only the exact child owned by this fixture, including panic cleanup.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Live {
    fn diagnostic(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.out).unwrap_or_default(),
            fs::read_to_string(&self.err).unwrap_or_default(),
        )
    }

    async fn start(scratch: &Scratch, root: &Path, radius: u8) -> (Self, SocketAddr) {
        let label = Uuid::new_v4().to_string();
        let out = scratch.0.join(format!("{label}.out"));
        let err = scratch.0.join(format!("{label}.err"));
        let process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, root)
            .env(CHILD_RADIUS, radius.to_string())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .unwrap();
        let mut live = Self {
            child: process,
            out,
            err,
        };
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "{}",
                live.diagnostic()
            );
            let output = fs::read_to_string(&live.out).unwrap();
            if let Some(address) = output
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, tail)| tail))
            {
                let address: SocketAddr = address.trim().parse().unwrap();
                assert!(address.ip().is_loopback() && address.port() != 0);
                return (live, address);
            }
            assert!(Instant::now() < deadline, "{}", live.diagnostic());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn generation(&self) -> u64 {
        fs::read_to_string(&self.out)
            .unwrap()
            .lines()
            .find_map(|line| line.split_once("ARROW_STARTUP_AREA_GENERATION "))
            .unwrap()
            .1
            .trim()
            .parse()
            .unwrap()
    }

    async fn stop(mut self, wrote: bool) {
        assert!(self.child.try_wait().unwrap().is_none());
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", "--", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "{}", self.diagnostic());
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(status.success(), "{}", self.diagnostic());
        let output = fs::read_to_string(&self.out).unwrap();
        let receipts: Vec<_> = output
            .lines()
            .filter_map(|line| line.split_once("ARROW_STOP ").map(|(_, tail)| tail))
            .collect();
        assert_eq!(receipts.len(), 1, "{output}");
        let fields: BTreeMap<_, _> = receipts[0]
            .split_whitespace()
            .map(|field| field.split_once('=').unwrap())
            .collect();
        for key in [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
        ] {
            assert_eq!(fields[key], "0", "{key}");
        }
        if wrote {
            assert!(fields["written"].parse::<u64>().unwrap() > 0);
        }
        println!("ARROW_STARTUP_AREA_CLEAN {}", receipts[0]);
    }

    fn crash(mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        self.child.kill().unwrap();
        let status = self.child.wait().unwrap();
        assert!(!status.success());
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(9));
        }
        assert!(
            !fs::read_to_string(&self.out)
                .unwrap()
                .contains("ARROW_STOP ")
        );
        println!("ARROW_STARTUP_AREA_OWNED_CHILD_KILLED {status}");
    }
}

fn state(name: &str) -> BlockStateId {
    shared_official_data().block_state_by_name(name).unwrap()
}
fn canonical_state(state: BlockStateId) -> String {
    // Same real official state-name round trip as arw_v2_live_boot_gate.
    let official = shared_official_data();
    let name = official
        .block_name(official.block_id(state).unwrap())
        .unwrap();
    let props = official.block_state_properties(state).unwrap();
    let name = if props.is_empty() {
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
    };
    assert_eq!(official.block_state_by_name(&name), Some(state));
    name
}
fn palette_state(palette: &PalettedPayload, index: usize) -> BlockStateId {
    let unpack = |bits: u8, words: &[u64]| {
        let width = usize::from(bits);
        let per = 64 / width;
        ((words[index / per] >> ((index % per) * width)) & ((1u64 << bits) - 1)) as usize
    };
    let id = match palette {
        PalettedPayload::Single(id) => *id,
        PalettedPayload::Indirect {
            bits,
            palette,
            words,
        } => palette[unpack(*bits, words)],
        PalettedPayload::Global { bits, words } => i32::try_from(unpack(*bits, words)).unwrap(),
    };
    BlockStateId(u32::try_from(id).unwrap())
}

fn bounded(value: i32, max: usize) -> usize {
    let value = usize::try_from(value).unwrap();
    assert!(value <= max);
    value
}

/// Decode actual packet sections, official IDs, plains and light. No
/// observed state is inferred from a chunk coordinate or server ACK alone.
fn sample_chunk(raw: &RawPacket, positions: &[BlockPos]) -> Option<Vec<BlockStateId>> {
    if raw.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
        return None;
    }
    let expected = positions[0].chunk_pos();
    assert!(positions.iter().all(|pos| pos.chunk_pos() == expected));
    let mut reader = PacketReader::new(&raw.payload);
    if read_combined_chunk_coords(&mut reader).unwrap() != (expected.x, expected.z) {
        return None;
    }
    for _ in 0..bounded(reader.read_varint().unwrap(), 64) {
        reader.read_varint().unwrap();
        let n = bounded(reader.read_varint().unwrap(), 4096);
        reader.read_bytes(n * 8).unwrap();
    }
    let len = bounded(
        reader.read_varint().unwrap(),
        MAX_CHUNK_SECTION_BUFFER_BYTES,
    );
    let mut sections = PacketReader::new(reader.read_bytes(len).unwrap());
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    let plains =
        i32::try_from(shared_official_data().biome_id("minecraft:plains").unwrap()).unwrap();
    let mut found = vec![None; positions.len()];
    for sec in 0..DEFAULT_SECTION_COUNT {
        for _ in 0..2 {
            assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        }
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .unwrap();
        for (index, pos) in positions.iter().enumerate() {
            if usize::try_from((pos.y - DEFAULT_MIN_Y).div_euclid(16)).unwrap() == sec {
                let i = block_section_index(
                    pos.x.rem_euclid(16) as usize,
                    pos.y.rem_euclid(16) as usize,
                    pos.z.rem_euclid(16) as usize,
                );
                assert!(found[index].replace(palette_state(&palette, i)).is_none());
            }
        }
        assert_eq!(
            (sections.read_u8().unwrap(), sections.read_varint().unwrap()),
            (0, plains)
        );
    }
    assert!(sections.is_empty());
    assert_eq!(
        reader.read_varint().unwrap(),
        0,
        "flat terrain has no block entities"
    );
    let profile = LightProfile {
        section_min_y: -4,
        section_count: 24,
        has_sky: true,
    };
    LightUpdateData::read_data(&mut reader, profile)
        .unwrap()
        .validate_initial_full(profile)
        .unwrap();
    assert!(reader.is_empty());
    Some(found.into_iter().map(Option::unwrap).collect())
}

struct Peer<'a> {
    client: TestClient,
    positions: &'a [BlockPos],
    center: Option<ChunkPos>,
    pose: Option<DVec3>,
    visible: BTreeSet<ChunkPos>,
    sample: Option<Vec<BlockStateId>>,
    samples: usize,
    forgotten: usize,
}
impl<'a> Peer<'a> {
    async fn join(addr: SocketAddr, name: &str, positions: &'a [BlockPos]) -> Self {
        let client = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, name))
            .await
            .unwrap()
            .unwrap();
        let mut peer = Self {
            client,
            positions,
            center: None,
            pose: None,
            visible: BTreeSet::new(),
            sample: None,
            samples: 0,
            forgotten: 0,
        };
        peer.until(|p| {
            p.pose.is_some()
                && (-1..=1).all(|x| (-1..=1).all(|z| p.visible.contains(&ChunkPos::new(x, z))))
        })
        .await;
        assert_eq!(peer.pose, Some(DVec3::new(0.5, 65.0, 0.5)));
        peer.client.send_player_loaded().await.unwrap();
        peer
    }

    fn observe(&mut self, raw: &RawPacket) {
        assert_ne!(raw.id, play::clientbound::DISCONNECT);
        let mut r = PacketReader::new(&raw.payload);
        match raw.id {
            play::clientbound::PLAYER_POSITION => {
                assert!(r.read_varint().unwrap() > 0);
                let pos = r.read_dvec3().unwrap();
                assert!(pos.is_finite() && r.read_dvec3().unwrap().is_finite());
                assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
                assert_eq!(r.read_i32().unwrap(), 0);
                assert!(
                    r.is_empty() && self.pose.replace(pos).is_none(),
                    "unexpected teleport/correction"
                );
            }
            play::clientbound::SET_CHUNK_CACHE_CENTER => {
                self.center = Some(ChunkPos::new(
                    r.read_varint().unwrap(),
                    r.read_varint().unwrap(),
                ));
                assert!(r.is_empty());
            }
            play::clientbound::FORGET_LEVEL_CHUNK => {
                let packed = r.read_i64().unwrap();
                let pos = ChunkPos::new(packed as i32, (packed >> 32) as i32);
                assert!(r.is_empty() && self.visible.remove(&pos));
                if pos == self.positions[0].chunk_pos() {
                    self.forgotten += 1;
                }
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let (x, z) = read_combined_chunk_coords(&mut r).unwrap();
                self.visible.insert(ChunkPos::new(x, z));
                if let Some(sample) = sample_chunk(raw, self.positions) {
                    self.sample = Some(sample);
                    self.samples += 1;
                }
            }
            _ => {}
        }
    }

    async fn receive(&mut self, deadline: Instant) -> Option<RawPacket> {
        let wait = deadline.saturating_duration_since(Instant::now());
        assert!(!wait.is_zero(), "missing required TCP frame");
        let raw = self
            .client
            .recv_packet_timeout(wait.min(Duration::from_millis(250)))
            .await
            .unwrap()?;
        self.observe(&raw);
        Some(raw)
    }

    async fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            let _ = self.receive(deadline).await;
        }
    }

    async fn walk(&mut self, xs: &[f64]) {
        for &x in xs {
            self.client
                .send_move(DVec3::new(x, 65.0, 0.5), 0.0, 0.0, true)
                .await
                .unwrap();
            let expected = ChunkPos::new((x.floor() as i32).div_euclid(16), 0);
            self.until(|p| p.center == Some(expected)).await;
        }
    }

    async fn edit(&mut self, pos: BlockPos, name: &str) {
        let expected = state(name);
        self.client
            .send_command(&format!("setblock {} {} {} {name}", pos.x, pos.y, pos.z))
            .await
            .unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            let Some(raw) = self.receive(deadline).await else {
                continue;
            };
            if raw.id != BlockUpdate::PACKET_ID {
                continue;
            }
            let mut r = PacketReader::new(&raw.payload);
            let update = BlockUpdate::decode(&mut r).unwrap();
            assert!(r.is_empty());
            if update.pos == arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z) {
                assert_eq!(u32::try_from(update.block_state_id).unwrap(), expected.0);
                return;
            }
        }
    }
}

const OUTBOUND: [f64; 6] = [8.5, 16.5, 24.5, 32.5, 40.5, 48.5];
const INBOUND: [f64; 6] = [40.5, 32.5, 24.5, 16.5, 8.5, 0.5];
async fn enter_outer(peer: &mut Peer<'_>) {
    peer.walk(&OUTBOUND).await;
    peer.until(|p| p.center == Some(OUTER) && p.visible.contains(&OUTER) && p.sample.is_some())
        .await;
}
fn assert_floor(sample: &[BlockStateId]) {
    assert!(
        [
            state("minecraft:stone_bricks"),
            state("minecraft:polished_andesite")
        ]
        .contains(&sample[2])
    );
    assert_eq!(sample[3], BlockStateId::AIR);
}
async fn leave_and_return(peer: &mut Peer<'_>, expected: BlockStateId) {
    let forgotten = peer.forgotten;
    peer.walk(&INBOUND).await;
    peer.until(|p| {
        p.center == Some(CENTER) && p.forgotten > forgotten && !p.visible.contains(&OUTER)
    })
    .await;
    let images = peer.samples;
    enter_outer(peer).await;
    peer.until(|p| p.samples > images && p.visible.contains(&OUTER))
        .await;
    let sample = peer.sample.as_ref().unwrap();
    assert_eq!(sample[0], expected);
    assert_floor(sample);
}

#[derive(Debug, PartialEq, Eq)]
struct Cut {
    manifest: Vec<u8>,
    base: PathBuf,
    generation: u64,
    through: u64,
    parent_sha: [u8; 32],
    seq: u64,
    wal: Vec<u8>,
    ack: Vec<u8>,
    last_record: Option<Vec<u8>>,
}

fn le64(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}
fn le32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}
fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb88320 } else { 0 };
        }
    }
    !crc
}

fn json_hash(value: &serde_json::Value) -> Option<[u8; 32]> {
    serde_json::from_value(value.clone()).ok()
}
fn verify_manifest(manifest: &[u8]) -> Option<serde_json::Value> {
    let json: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    // Writer serializes Envelope {manifest, checksum} compactly and the
    // checksum is SHA256 of the exact serialized manifest object.
    let prefix = b"{\"manifest\":";
    let separator = b",\"checksum\":";
    let end = manifest
        .windows(separator.len())
        .rposition(|w| w == separator)?;
    let payload = manifest.get(prefix.len()..end)?;
    if !manifest.starts_with(prefix)
        || <[u8; 32]>::from(Sha256::digest(payload)) != json_hash(&json["checksum"])?
    {
        return None;
    }
    let m = &json["manifest"];
    if m["magic"].as_str()? != "ARWGEN01"
        || m["version"].as_u64()? != 1
        || m["coord"]["rx"].as_i64()? != 0
        || m["coord"]["rz"].as_i64()? != 0
        || m["published_seq"].as_u64()? < m["through"].as_u64()?
        || json_hash(&m["schema"]["palette_hash"])? != shared_official_data().blocks_report_sha256()
    {
        return None;
    }
    Some(json)
}
fn prefix_matches(
    bytes: &[u8],
    len: &serde_json::Value,
    digest: &serde_json::Value,
) -> Option<bool> {
    let len = usize::try_from(len.as_u64()?).ok()?;
    Some(<[u8; 32]>::from(Sha256::digest(bytes.get(..len)?)) == json_hash(digest)?)
}

/// The outer edit is in chunk (3,0), still in region (0,0). Inspect only
/// actual on-disk immutable generation + acknowledged bytes, no competing
/// writer lease. Production recovery independently verifies the entire cut.
fn cut(root: &Path) -> Option<Cut> {
    let dir = root
        .join("worlds")
        .join(hex::encode("minecraft:overworld"))
        .join("region_wal");
    let manifest_path = fs::read_dir(&dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("r.0.0.arw.g") && name.ends_with(".manifest"))
        })
        .max()?;
    let manifest = fs::read(manifest_path).ok()?;
    let json = verify_manifest(&manifest)?;
    let m = &json["manifest"];
    let generation = m["generation"].as_u64()?;
    let through = m["through"].as_u64()?;
    let parent_sha = json_hash(&m["parent_sha"])?;
    let attempt = m["attempt"].as_u64()?;
    let base = if generation == 0 {
        dir.join("r.0.0.arw")
    } else {
        dir.join(format!("r.0.0.g{generation:020}.{attempt:016x}.arw"))
    };
    let base_bytes = fs::read(&base).ok()?;
    let wal_path = base.with_extension("arw.wal");
    let wal = fs::read(&wal_path).ok()?;
    let ack = fs::read(wal_path.with_extension("wal.ack")).ok()?;
    if m["base_len"].as_u64()? != base_bytes.len() as u64
        || !prefix_matches(&base_bytes, &m["base_len"], &m["base_sha"])?
        || !prefix_matches(&wal, &m["wal_seed_len"], &m["wal_seed_sha"])?
        || !prefix_matches(&ack, &m["ack_seed_len"], &m["ack_seed_sha"])?
        || !wal.starts_with(b"ARWWAL02")
        || !ack.starts_with(b"ARWACK01")
        || wal.len() < 56
        || ack.len() < 24
        || !(ack.len() - 24).is_multiple_of(52)
        || le64(&ack[8..16])? != generation
        || le32(&ack[16..20])? != 0
        || le32(&ack[20..24])? != 0
        || le32(&wal[12..16])? != 0
        || le32(&wal[16..20])? != 0
    {
        return None;
    }
    let count = (ack.len() - 24) / 52;
    let (seq, last_record) = if count == 0 {
        if wal.len() != 56 {
            return None;
        }
        (through, None)
    } else {
        let offset = ack.len() - 52;
        let receipt = &ack[offset..];
        let seq = le64(&receipt[..8])?;
        let end = usize::try_from(le64(&receipt[8..16])?).ok()?;
        let start = if count == 1 {
            56
        } else {
            usize::try_from(le64(&ack[offset - 44..offset - 36])?).ok()?
        };
        let record = wal.get(start..end)?;
        if end != wal.len()
            || record.len() < 17
            || le64(&record[..8])? != seq
            || Sha256::digest(record)[..] != receipt[16..48]
            || checksum(&receipt[..48]) != le32(&receipt[48..52])?
            || checksum(&record[..record.len() - 4]) != le32(&record[record.len() - 4..])?
        {
            return None;
        }
        (seq, Some(record.to_vec()))
    };
    if seq < m["published_seq"].as_u64()? {
        return None;
    }
    Some(Cut {
        manifest,
        base: base.strip_prefix(root).ok()?.to_owned(),
        generation,
        through,
        parent_sha,
        seq,
        wal,
        ack,
        last_record,
    })
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (head, tail) = bytes.split_at_checked(N)?;
    *bytes = tail;
    head.try_into().ok()
}
fn take_bytes<'a>(bytes: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = bytes.split_at_checked(n)?;
    *bytes = tail;
    Some(head)
}

/// Actual ARWWAL02 tag 12 layout, independent of a merely incremented ACK.
/// Only the expected outer chunk, coordinate and canonical palette state
/// count as evidence. The edited outer chunk has no BE changes.
fn record_contains(record: &[u8], pos: BlockPos, expected: &str) -> Option<bool> {
    if record.get(8).copied()? != 12 || record.len() < 17 {
        return None;
    }
    let payload_len = usize::try_from(le32(record.get(9..13)?)?).ok()?;
    if record.len() != 17usize.checked_add(payload_len)? {
        return None;
    }
    let mut p = record.get(13..13 + payload_len)?;
    let chunk = ChunkPos::new(
        i32::from_le_bytes(take(&mut p)?),
        i32::from_le_bytes(take(&mut p)?),
    );
    if chunk != pos.chunk_pos() || u64::from_le_bytes(take(&mut p)?) == 0 {
        return None;
    }
    let _ = take::<32>(&mut p)?;
    let count = usize::try_from(u32::from_le_bytes(take(&mut p)?)).ok()?;
    if count > p.len() / 5 {
        return None;
    }
    let mut palette = Vec::with_capacity(count);
    for _ in 0..count {
        let len = usize::try_from(u32::from_le_bytes(take(&mut p)?)).ok()?;
        palette.push(std::str::from_utf8(take_bytes(&mut p, len)?).ok()?);
    }
    let edits = usize::try_from(u32::from_le_bytes(take(&mut p)?)).ok()?;
    if edits > p.len() / 8 {
        return None;
    }
    let mut matched = false;
    for _ in 0..edits {
        let [x] = take(&mut p)?;
        let y = i16::from_le_bytes(take(&mut p)?);
        let [z] = take(&mut p)?;
        let palette_index = usize::try_from(u32::from_le_bytes(take(&mut p)?)).ok()?;
        let value = *palette.get(palette_index)?;
        if i32::from(x) == pos.x.rem_euclid(16)
            && i32::from(y) == pos.y
            && i32::from(z) == pos.z.rem_euclid(16)
        {
            if matched || value != expected {
                return None;
            }
            matched = true;
        }
    }
    if u32::from_le_bytes(take(&mut p)?) != 0 || !p.is_empty() {
        return None;
    }
    Some(matched)
}
fn cleared(root: &Path) -> bool {
    fs::metadata(root.join("coupled.wal")).is_ok_and(|m| m.is_file() && m.len() == 0)
}
fn advances(before: &Cut, after: &Cut) -> bool {
    if after.seq <= before.seq || after.seq <= after.through {
        return false;
    }
    if after.generation == before.generation {
        // The exact immutable manifest and both prior acknowledged prefixes
        // survive; the new operation must be a strict append.
        after.manifest == before.manifest
            && after.through == before.through
            && after.wal.len() > before.wal.len()
            && after.ack.len() > before.ack.len()
            && after.wal.starts_with(&before.wal)
            && after.ack.starts_with(&before.ack)
    } else {
        // A real one-generation compaction may occur before the new save.
        // Accept only the cryptographically linked immediate successor
        // whose validated base absorbed the old acknowledged cut.
        before.generation.checked_add(1) == Some(after.generation)
            && after.parent_sha == <[u8; 32]>::from(Sha256::digest(&before.manifest))
            && after.through >= before.seq
    }
}
async fn settled(root: &Path, before: &Cut, pos: BlockPos, expected: &str) -> Cut {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(after) = cut(root)
            && advances(before, &after)
            && after
                .last_record
                .as_deref()
                .and_then(|record| record_contains(record, pos, expected))
                == Some(true)
            && cleared(root)
            && cut(root).as_ref() == Some(&after)
            && cleared(root)
        {
            println!(
                "ARROW_STARTUP_AREA_DURABLE generation={} through={} seq={} pos={pos:?} state={expected} wal_bytes={} ack_bytes={} record_sha256={:x} coupled_bytes=0",
                after.generation,
                after.through,
                after.seq,
                after.wal.len(),
                after.ack.len(),
                Sha256::digest(after.last_record.as_ref().unwrap())
            );
            return after;
        }
        assert!(
            Instant::now() < deadline,
            "no actual settled WAL ACK for {pos:?} after {}",
            before.seq
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    File(Vec<u8>),
}
type Tree = BTreeMap<PathBuf, Entry>;
fn files(root: &Path) -> Tree {
    fn visit(root: &Path, dir: &Path, out: &mut Tree) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if kind.is_dir() {
                assert!(out.insert(relative, Entry::Directory).is_none());
                visit(root, &path, out);
            } else {
                assert!(kind.is_file(), "unexpected nonregular path {path:?}");
                assert!(
                    out.insert(relative, Entry::File(fs::read(path).unwrap()))
                        .is_none()
                );
            }
        }
    }
    let mut tree = Tree::new();
    visit(root, root, &mut tree);
    tree
}
fn copy_tree(tree: &Tree, root: &Path) {
    for (path, entry) in tree {
        let dest = root.join(path);
        match entry {
            Entry::Directory => fs::create_dir_all(dest).unwrap(),
            Entry::File(bytes) => {
                fs::create_dir_all(dest.parent().unwrap()).unwrap();
                fs::write(dest, bytes).unwrap();
            }
        }
    }
}
fn assert_unchanged(before: &Tree, after: &Tree) {
    let changed: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|key| before.get(*key) != after.get(*key))
        .collect();
    assert!(
        changed.is_empty(),
        "world files or directory catalog changed: {changed:?}"
    );
}
fn terrain_files(root: &Path) -> Tree {
    files(root)
        .into_iter()
        .filter(|(path, _)| {
            path == Path::new("arw_v2.mode")
                || path == Path::new("arw_v2.ready")
                || path == Path::new("coupled.wal")
                || path
                    .ancestors()
                    .any(|parent| parent.file_name().is_some_and(|name| name == "region_wal"))
        })
        .collect()
}
fn assert_arw(root: &Path) {
    let tree = files(root);
    assert!(
        matches!(tree.get(Path::new("arw_v2.mode")), Some(Entry::File(bytes))
        if bytes.starts_with(b"ARWWLD02:"))
    );
    assert!(
        matches!(tree.get(Path::new("arw_v2.ready")), Some(Entry::File(bytes))
        if bytes.starts_with(b"ARWWLD02:"))
    );
    assert!(
        tree.iter()
            .any(|(p, entry)| p.extension().is_some_and(|e| e == "arw")
                && matches!(entry, Entry::File(bytes) if bytes.starts_with(b"ARWWLD02")))
    );
    assert!(!tree.keys().any(|p| {
        p.ancestors()
            .any(|a| a.file_name().is_some_and(|s| s == "chunks"))
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".json") || n.ends_with(".json.tmp"))
    }));
}

async fn refuse_radius_without_changes(root: &Path) {
    let original = files(root);
    for radius in [1, RADIUS + 1] {
        let error = match ArrowEngine::boot(config(root, radius)).await {
            Err(error) => error.to_string(),
            Ok(engine) => {
                let _ = engine.shutdown().await;
                panic!("opening radius {radius} against radius {RADIUS} was allowed");
            }
        };
        let lower = error.to_ascii_lowercase();
        assert!(
            lower.contains("radius")
                || lower.contains("startup area")
                || lower.contains("world identity"),
            "{error}"
        );
        assert_unchanged(&original, &files(root));
    }
}

async fn stop_engine(engine: ArrowEngine) {
    let stop = engine.shutdown().await.unwrap();
    let m = stop.persistence.metrics;
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves,
            m.failed
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(
        (
            stop.critical_overflows,
            stop.snapshot_overflows,
            stop.sdk_command_overflows,
            stop.sdk_callback_faults,
            stop.closed_unsent_frames
        ),
        (0, 0, 0, 0, 0)
    );
}

async fn default_roundtrip(scratch: &Scratch) {
    let root = scratch.world("default");
    let (live, addr) =
        Live::start(scratch, &root, EngineConfig::default().startup_chunk_radius).await;
    let generation = live.generation();
    let positions = [DEFAULT_EDIT];
    let mut peer = Peer::join(addr, ACTORS[0], &positions).await;
    assert_ne!(peer.sample.as_ref().unwrap()[0], state("minecraft:dirt"));
    peer.edit(DEFAULT_EDIT, "minecraft:dirt").await;
    drop(peer);
    live.stop(true).await;
    let engine = ArrowEngine::boot(config(&root, EngineConfig::default().startup_chunk_radius))
        .await
        .unwrap();
    assert!(engine.persistence_arw_only());
    assert!(
        engine
            .world_ref("minecraft:overworld")
            .unwrap()
            .unwrap()
            .generation()
            > generation
    );
    assert_eq!(
        engine.world_block_state(DEFAULT_EDIT),
        Some(state("minecraft:dirt"))
    );
    assert_eq!(engine.world_block_state(A), None);
    stop_engine(engine).await;
    assert_arw(&root);
}

/// Real legacy fixture generated by the unmodified pre-field producer.
/// Copy the exact bytes; opening the checked-in fixture itself is forbidden.
async fn legacy_roundtrip(scratch: &Scratch) {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/startup_area_r1_78cbe37");
    let readme =
        fs::read_to_string(fixture.join("README.md")).expect("verified old producer fixture");
    assert!(readme.contains("78cbe37e2705c71860225538b0161a41ac64c82f"));
    let root = scratch.world("legacy");
    copy_tree(&files(&fixture.join("world")), &root);
    assert_arw(&root);
    let terrain = terrain_files(&root);
    let engine = ArrowEngine::boot(config(&root, 1)).await.unwrap();
    assert!(engine.persistence_arw_only());
    assert_eq!(
        engine.world_block_state(LEGACY_EDIT),
        Some(state("minecraft:dirt"))
    );
    assert_eq!(
        engine.world_block_state(LEGACY_CHEST),
        Some(state("minecraft:chest[facing=north,type=single]"))
    );
    let be = engine.world_block_entity(LEGACY_CHEST).unwrap();
    assert_eq!(be.container().unwrap().capacity(), 27);
    let expected = ItemStack::new(
        shared_official_data()
            .item_by_name("minecraft:stone")
            .unwrap(),
        7,
    );
    assert_eq!(be.container().unwrap().slot(0), Some(&expected));
    assert_eq!(be.container().unwrap().iter().count(), 1);
    assert_eq!(engine.world_block_state(A), None);
    stop_engine(engine).await;
    assert_unchanged(&terrain, &terrain_files(&root));
}

async fn outer_roundtrip_and_crash(scratch: &Scratch) {
    let root = scratch.world("large");
    let (live, addr) = Live::start(scratch, &root, RADIUS).await;
    let generation = live.generation();
    let mut peer = Peer::join(addr, ACTORS[0], &OUTER_SAMPLE).await;
    enter_outer(&mut peer).await;
    let baseline = peer.sample.as_ref().unwrap().clone();
    assert_floor(&baseline);
    assert_ne!(baseline[0], state("minecraft:dirt"));
    assert_ne!(baseline[1], state("minecraft:deepslate"));
    peer.edit(A, "minecraft:dirt").await;
    leave_and_return(&mut peer, state("minecraft:dirt")).await;
    assert_eq!(peer.sample.as_ref().unwrap()[1], baseline[1]);
    drop(peer);
    live.stop(true).await;
    assert_arw(&root);
    refuse_radius_without_changes(&root).await;

    let (live, addr) = Live::start(scratch, &root, RADIUS).await;
    let live_generation = live.generation();
    assert!(live_generation > generation);
    let mut peer = Peer::join(addr, ACTORS[1], &OUTER_SAMPLE).await;
    enter_outer(&mut peer).await;
    assert_eq!(peer.sample.as_ref().unwrap()[0], state("minecraft:dirt"));
    assert_eq!(peer.sample.as_ref().unwrap()[1], baseline[1]);
    let before = cut(&root).expect("actual region WAL/ACK before second edit");
    peer.edit(B, "minecraft:deepslate").await;
    // Wire BlockUpdate proves live effect only. R591 requires the matching
    // durable record/ACK and cleared coupled journal before SIGKILL.
    let expected = canonical_state(state("minecraft:deepslate"));
    let committed = settled(&root, &before, B, &expected).await;
    live.crash();
    drop(peer);
    assert_eq!(cut(&root).as_ref(), Some(&committed));
    assert!(cleared(&root));
    assert_arw(&root);

    let (live, addr) = Live::start(scratch, &root, RADIUS).await;
    assert!(live.generation() > live_generation);
    let mut peer = Peer::join(addr, ACTORS[2], &OUTER_SAMPLE).await;
    enter_outer(&mut peer).await;
    let sample = peer.sample.as_ref().unwrap();
    assert_eq!(
        (sample[0], sample[1]),
        (state("minecraft:dirt"), state("minecraft:deepslate"))
    );
    assert_floor(sample);
    drop(peer);
    live.stop(false).await;
    assert_arw(&root);
}

#[tokio::test]
async fn t2_startup_area_identity_wire_and_crash() {
    if child().await {
        return;
    }
    let scratch = Scratch::new();
    config_contract(&scratch.0);
    default_roundtrip(&scratch).await;
    outer_roundtrip_and_crash(&scratch).await;
    legacy_roundtrip(&scratch).await;
}
