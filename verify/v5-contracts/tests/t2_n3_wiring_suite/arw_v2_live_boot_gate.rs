//! D-035 terrain gate: real ARW-only owner, TCP edits, durable cut and reboot.
//! R-518: BE/container persistence belongs to the sibling 69B contract.
//! This module never opens a live region's exclusive writer for inspection.
use super::common::shared_official_data;
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
};
use arrow_game::types::{BlockPos, BlockStateId, ItemRead};
use arrow_protocol::{
    PacketReader,
    generated::packet_ids::play,
    offline_player_uuid,
    packets::{play::BlockUpdate, play_s2c_world_blocks::read_combined_chunk_coords},
};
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
use v5_contracts::{TestClient, verify_server_identity};
const WAIT: Duration = Duration::from_secs(45);
const A: BlockPos = BlockPos { x: 1, y: -64, z: 1 };
const B: BlockPos = BlockPos { x: 2, y: -64, z: 1 };
const OPERATOR: &str = "ArwGateOperator";
const CHILD: &str = "ARROW_69A_CASE";
const WORLD: &str = "ARROW_69A_WORLD";
const FORMAT: &str = "ARROW_69A_FORMAT";
const ROUNDTRIP: &str = "t2_arw_v2_live_boot_roundtrip_revert_be_no_chunk_json";
const CRASH: &str = "t2_arw_v2_live_boot_crash_recovery_and_fail_closed";
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-69a-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("69A evidence: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn generated() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}
fn cfg(world: &Path, storage_format: WorldStorageFormat) -> EngineConfig {
    EngineConfig {
        storage_format,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: world.to_owned(),
        plugins_dir: world.join("plugins"),
        generated_dir: generated(),
        offline_login: true,
        max_players: 4,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(OPERATOR)]),
        ..EngineConfig::default()
    }
}
fn incarnation(engine: &ArrowEngine) -> u64 {
    let registered = engine.world_ref("minecraft:overworld").unwrap().unwrap();
    assert_eq!(registered.id(), 0);
    registered.generation()
}
async fn snapshot(world: &Path, format: WorldStorageFormat) -> (BlockStateId, BlockStateId, u64) {
    let engine = ArrowEngine::boot(cfg(world, format))
        .await
        .expect("actual engine boot");
    assert_eq!(
        engine.persistence_arw_only(),
        format == WorldStorageFormat::ArwV2Wal
    );
    let value = (
        engine.world_block_state(A).unwrap(),
        engine.world_block_state(B).unwrap(),
        incarnation(&engine),
    );
    let stop = engine.shutdown().await.unwrap();
    assert_eq!(
        (
            stop.persistence.metrics.pending_saves,
            stop.persistence.metrics.unresolved_failed_saves
        ),
        (0, 0)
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
    value
}
async fn child(case: &str) -> bool {
    let Some(marker) = std::env::var_os(CHILD) else {
        assert!(std::env::var_os(WORLD).is_none() && std::env::var_os(FORMAT).is_none());
        return false;
    };
    assert_eq!(marker.to_str(), Some(case));
    let world = PathBuf::from(std::env::var_os(WORLD).unwrap());
    assert!(world.is_absolute() && world.is_dir());
    let format = match std::env::var(FORMAT).unwrap().as_str() {
        "arw" => WorldStorageFormat::ArwV2Wal,
        "json" => WorldStorageFormat::JsonBootstrap,
        other => panic!("invalid child storage format {other}"),
    };
    let engine = ArrowEngine::boot(cfg(&world, format)).await.unwrap();
    assert_eq!(
        engine.persistence_arw_only(),
        format == WorldStorageFormat::ArwV2Wal
    );
    println!("ARROW_69A_GENERATION {}", incarnation(&engine));
    engine
        .run_until_signal()
        .await
        .expect("actual listener, tick and graceful drain");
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
            fs::read_to_string(&self.err).unwrap_or_default()
        )
    }
    async fn launch(scratch: &Scratch, command: &mut Command) -> (Self, SocketAddr) {
        let label = Uuid::new_v4().to_string();
        let out = scratch.0.join(format!("{label}.out"));
        let err = scratch.0.join(format!("{label}.err"));
        let process = command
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
            let text = fs::read_to_string(&live.out).unwrap();
            if let Some(line) = text
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, tail)| tail))
            {
                let address: SocketAddr = line.trim().parse().unwrap();
                assert!(address.ip().is_loopback() && address.port() != 0);
                return (live, address);
            }
            assert!(Instant::now() < deadline, "{}", live.diagnostic());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn start(
        scratch: &Scratch,
        world: &Path,
        case: &str,
        format: &str,
    ) -> (Self, SocketAddr) {
        Self::launch(
            scratch,
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("arw_v2_live_boot_gate::{case}"),
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD, case)
                .env(WORLD, world)
                .env(FORMAT, format),
        )
        .await
    }
    fn generation(&self) -> u64 {
        let text = fs::read_to_string(&self.out).unwrap();
        text.lines()
            .find_map(|line| line.split_once("ARROW_69A_GENERATION "))
            .unwrap()
            .1
            .trim()
            .parse()
            .unwrap()
    }
    async fn stop(mut self) -> u64 {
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
        let receipts = output
            .lines()
            .filter_map(|line| line.split_once("ARROW_STOP ").map(|(_, tail)| tail))
            .collect::<Vec<_>>();
        assert_eq!(receipts.len(), 1, "{output}");
        let fields = receipts[0]
            .split_whitespace()
            .map(|field| field.split_once('=').unwrap())
            .collect::<BTreeMap<_, _>>();
        for name in [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
        ] {
            assert_eq!(fields[name], "0");
        }
        fields["written"].parse().unwrap()
    }
    fn crash(mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        self.child.kill().unwrap();
        assert!(!self.child.wait().unwrap().success());
        assert!(
            !fs::read_to_string(&self.out)
                .unwrap()
                .contains("ARROW_STOP ")
        );
    }
}
async fn peer(addr: SocketAddr) -> TestClient {
    let mut peer = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, OPERATOR))
        .await
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    let mut chunks = BTreeSet::new();
    let mut positioned = false;
    while chunks.len() < 9 || !positioned {
        assert!(Instant::now() < deadline, "missing actual terrain/pose");
        let Some(raw) = peer
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        assert_ne!(raw.id, play::clientbound::DISCONNECT);
        positioned |= raw.id == play::clientbound::PLAYER_POSITION;
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            chunks
                .insert(read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap());
        }
    }
    assert_eq!(
        chunks,
        (-1..=1)
            .flat_map(|x| (-1..=1).map(move |z| (x, z)))
            .collect::<BTreeSet<_>>()
    );
    peer.send_player_loaded().await.unwrap();
    peer
}
fn state_name(state: BlockStateId) -> String {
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
fn different(before: BlockStateId) -> BlockStateId {
    let data = shared_official_data();
    let stone = data.block_state_by_name("minecraft:stone").unwrap();
    if stone == before {
        data.block_state_by_name("minecraft:dirt").unwrap()
    } else {
        stone
    }
}
async fn edit(peer: &mut TestClient, pos: BlockPos, state: BlockStateId) {
    peer.send_command(&format!(
        "setblock {} {} {} {}",
        pos.x,
        pos.y,
        pos.z,
        state_name(state)
    ))
    .await
    .unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < deadline,
            "no committed real block update for {pos:?}"
        );
        let Some(raw) = peer
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        assert_ne!(raw.id, play::clientbound::DISCONNECT);
        if raw.id != play::clientbound::BLOCK_UPDATE {
            continue;
        }
        let mut r = PacketReader::new(&raw.payload);
        let update = BlockUpdate::decode(&mut r).unwrap();
        assert!(r.is_empty());
        if update.pos == arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z) {
            assert_eq!(u32::try_from(update.block_state_id).unwrap(), state.0);
            return;
        }
    }
}
// Actual on-disk active region layout from wal.rs generation_paths. No writer
// is opened on the live directory. The later private boot validates the
// manifest, CRCs and all committed record payloads using production readers.
#[derive(Debug, PartialEq, Eq)]
struct Cut {
    base: PathBuf,
    manifest: Vec<u8>,
    generation: u64,
    through: u64,
    seq: u64,
    wal: Vec<u8>,
    ack: Vec<u8>,
}
fn cut(root: &Path) -> Option<Cut> {
    let dir = root
        .join("worlds")
        .join(hex::encode("minecraft:overworld"))
        .join("region_wal");
    let manifest_path = fs::read_dir(&dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("r.0.0.arw.g") && n.ends_with(".manifest"))
        })
        .max()?;
    let manifest = fs::read(manifest_path).ok()?;
    let parsed: serde_json::Value = serde_json::from_slice(&manifest).ok()?;
    let m = &parsed["manifest"];
    let generation = m["generation"].as_u64()?;
    let through = m["through"].as_u64()?;
    let attempt = m["attempt"].as_u64()?;
    let base = if generation == 0 {
        dir.join("r.0.0.arw")
    } else {
        dir.join(format!("r.0.0.g{generation:020}.{attempt:016x}.arw"))
    };
    let wal_path = base.with_extension("arw.wal");
    let wal = fs::read(&wal_path).ok()?;
    let ack = fs::read(wal_path.with_extension("wal.ack")).ok()?;
    if !wal.starts_with(b"ARWWAL02")
        || !ack.starts_with(b"ARWACK01")
        || wal.len() < 56
        || ack.len() < 24
        || !(ack.len() - 24).is_multiple_of(52)
    {
        return None;
    }
    let le = |bytes: &[u8]| Some(u64::from_le_bytes(bytes.try_into().ok()?));
    let count = (ack.len() - 24) / 52;
    let seq = if count == 0 {
        if wal.len() != 56 {
            return None;
        }
        through
    } else {
        let offset = ack.len() - 52;
        let receipt = &ack[offset..];
        let seq = le(&receipt[..8])?;
        let end = usize::try_from(le(&receipt[8..16])?).ok()?;
        let start = if count == 1 {
            56
        } else {
            usize::try_from(le(&ack[offset - 44..offset - 36])?).ok()?
        };
        let record = wal.get(start..end)?;
        if end != wal.len()
            || record.len() < 17
            || le(&record[..8])? != seq
            || Sha256::digest(record)[..] != receipt[16..48]
        {
            return None;
        }
        if seq > through && record[8] != 12 {
            return None;
        }
        seq
    };
    Some(Cut {
        base: base.strip_prefix(root).ok()?.to_owned(),
        manifest,
        generation,
        through,
        seq,
        wal,
        ack,
    })
}
fn cleared(root: &Path) -> bool {
    fs::metadata(root.join("coupled.wal")).is_ok_and(|m| m.is_file() && m.len() == 0)
}
async fn settled(root: &Path, before: &Cut) -> Cut {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(after) = cut(root)
            && after.generation == before.generation
            && after.seq > before.seq
            && after.seq > after.through
            && after.wal.len() > before.wal.len()
            && after.ack.len() > before.ack.len()
            && cleared(root)
            && cut(root).as_ref() == Some(&after)
            && cleared(root)
        {
            return after;
        }
        assert!(
            Instant::now() < deadline,
            "no new settled uncompacted WAL ACK after seq {}",
            before.seq
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, all: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(root, &path, all);
            } else {
                assert!(kind.is_file());
                all.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut all = BTreeMap::new();
    walk(root, root, &mut all);
    all
}
fn copy_files(source: &BTreeMap<PathBuf, Vec<u8>>, dest: &Path) {
    for (relative, bytes) in source {
        let path = dest.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}
fn chunk_json(all: &BTreeMap<PathBuf, Vec<u8>>) -> BTreeMap<PathBuf, Vec<u8>> {
    all.iter()
        .filter(|(p, _)| {
            p.ancestors()
                .skip(1)
                .any(|dir| dir.file_name().is_some_and(|n| n == "chunks"))
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".json") || n.ends_with(".json.tmp"))
        })
        .map(|(p, b)| (p.clone(), b.clone()))
        .collect()
}
fn arw_files(root: &Path) {
    let all = files(root);
    assert!(
        chunk_json(&all).is_empty(),
        "legacy chunk JSON in ARW-only world"
    );
    for marker in ["arw_v2.mode", "arw_v2.ready"] {
        assert!(all[Path::new(marker)].starts_with(b"ARWWLD02:"));
    }
    assert!(all.iter().any(|(p, b)| {
        p.ancestors()
            .any(|d| d.file_name().is_some_and(|n| n == "region_wal"))
            && p.extension().is_some_and(|n| n == "arw")
            && b.starts_with(b"ARWWLD02")
    }));
    let active = cut(root).expect("active manifest and actual WAL/ACK");
    assert!(all[&active.base].starts_with(b"ARWWLD02") && active.wal.starts_with(b"ARWWAL02"));
}
async fn config_contract(scratch: &Scratch) {
    let world = scratch.dir("config-world");
    let settings = scratch.0.join("storage.json");
    let mut value = serde_json::to_value(cfg(&world, WorldStorageFormat::ArwV2Wal)).unwrap();
    assert_eq!(value["storage_format"], "arw_v2_wal");
    fs::write(&settings, serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        EngineConfig::load(Some(&settings)).unwrap().storage_format,
        WorldStorageFormat::ArwV2Wal
    );
    value["storage_format"] = serde_json::json!("unknown_storage");
    fs::write(&settings, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(EngineConfig::load(Some(&settings)).is_err());
    if let Some(binary) = std::env::var_os("ARROW_T3_SERVER_BIN") {
        let identity = verify_server_identity(PathBuf::from(binary), "arrow-engine").unwrap();
        let negative = Command::new(&identity.binary_path)
            .args(["--storage-format", "unknown_storage"])
            .output()
            .unwrap();
        assert!(!negative.status.success());
        assert!(String::from_utf8_lossy(&negative.stderr).contains("--storage-format"));
        let (live, _) = Live::launch(
            scratch,
            Command::new(&identity.binary_path)
                .args([
                    "--storage-format",
                    "arw_v2_wal",
                    "--bind",
                    "127.0.0.1:0",
                    "--world",
                ])
                .arg(&world)
                .arg("--generated-dir")
                .arg(generated())
                .arg("--plugins-dir")
                .arg(world.join("plugins"))
                .args(["--view-distance", "2", "--offline-login"]),
        )
        .await;
        live.stop().await;
        arw_files(&world);
    } else {
        println!("69A CLI NOT_RUN: ARROW_T3_SERVER_BIN absent");
    }
}
#[tokio::test]
async fn t2_arw_v2_live_boot_roundtrip_revert_be_no_chunk_json() {
    if child(ROUNDTRIP).await {
        return;
    }
    let scratch = Scratch::new();
    config_contract(&scratch).await;
    let world = scratch.dir("arw");
    let (old_a, old_b, initial_generation) = snapshot(&world, WorldStorageFormat::ArwV2Wal).await;
    let (live, addr) = Live::start(&scratch, &world, ROUNDTRIP, "arw").await;
    let live_generation = live.generation();
    assert!(live_generation > initial_generation);
    let mut peer = peer(addr).await;
    let first = cut(&world).expect("actual active WAL/ACK baseline");
    let new_a = different(old_a);
    let new_b = different(old_b);
    edit(&mut peer, A, new_a).await;
    let after_a = settled(&world, &first).await;
    edit(&mut peer, B, new_b).await;
    let after_b = settled(&world, &after_a).await;
    let private = scratch.dir("intermediate");
    let durable_bytes = files(&world);
    assert_eq!(cut(&world).as_ref(), Some(&after_b));
    assert!(cleared(&world));
    copy_files(&durable_bytes, &private);
    assert_eq!(cut(&private).as_ref(), Some(&after_b));
    assert!(cleared(&private));
    let (actual_a, actual_b, _) = snapshot(&private, WorldStorageFormat::ArwV2Wal).await;
    assert_eq!((actual_a, actual_b), (new_a, new_b));
    edit(&mut peer, B, old_b).await;
    let _reverted = settled(&world, &after_b).await;
    drop(peer);
    assert!(live.stop().await > 0);
    arw_files(&world);
    let (a, b, generation) = snapshot(&world, WorldStorageFormat::ArwV2Wal).await;
    assert_eq!((a, b), (new_a, old_b));
    assert!(generation > live_generation);
    arw_files(&world);
}
#[tokio::test]
async fn t2_arw_v2_live_boot_crash_recovery_and_fail_closed() {
    if child(CRASH).await {
        return;
    }
    let scratch = Scratch::new();
    let legacy = scratch.dir("legacy");
    let (old, _, _) = snapshot(&legacy, WorldStorageFormat::JsonBootstrap).await;
    let (live, addr) = Live::start(&scratch, &legacy, CRASH, "json").await;
    let mut client = peer(addr).await;
    edit(&mut client, A, different(old)).await;
    drop(client);
    assert!(live.stop().await > 0);
    let legacy_json = chunk_json(&files(&legacy));
    assert!(!legacy_json.is_empty());
    assert!(
        ArrowEngine::boot(cfg(&legacy, WorldStorageFormat::ArwV2Wal))
            .await
            .is_err()
    );
    assert_eq!(chunk_json(&files(&legacy)), legacy_json);
    let world = scratch.dir("crash");
    let (old, _, _) = snapshot(&world, WorldStorageFormat::ArwV2Wal).await;
    let (live, addr) = Live::start(&scratch, &world, CRASH, "arw").await;
    let live_generation = live.generation();
    let mut client = peer(addr).await;
    let before = cut(&world).unwrap();
    let expected = different(old);
    edit(&mut client, A, expected).await;
    let committed = settled(&world, &before).await;
    live.crash();
    drop(client);
    assert_eq!(cut(&world).as_ref(), Some(&committed));
    assert!(cleared(&world));
    arw_files(&world);
    let (state, _, generation) = snapshot(&world, WorldStorageFormat::ArwV2Wal).await;
    assert_eq!(state, expected);
    assert!(generation > live_generation);
    arw_files(&world);
    let closed = files(&world);
    let base = cut(&world).unwrap().base;
    let corrupt = scratch.dir("corrupt");
    let tampered = scratch.dir("tampered");
    copy_files(&closed, &corrupt);
    copy_files(&closed, &tampered);
    for (root, relative) in [
        (&corrupt, base.as_path()),
        (&tampered, Path::new("arw_v2.mode")),
    ] {
        let path = root.join(relative);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0x80;
        fs::write(path, bytes).unwrap();
        assert!(
            ArrowEngine::boot(cfg(root, WorldStorageFormat::ArwV2Wal))
                .await
                .is_err()
        );
    }
}
