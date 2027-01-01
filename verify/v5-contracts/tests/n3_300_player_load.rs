#![forbid(unsafe_code)]
#![cfg(unix)]
//! D-026 real TCP N3-2 load harness. Unix SIGINT is deliberately required
//! for the same-binary child engine's actual graceful shutdown contract.
//! A 5 s smoke does not prove the transport's 15 s keepalive cadence.
//! Login and terrain-ready quantiles are actual TCP timings. Engine tick
//! quantiles are reported only from an actual optional ARROW_TICK_METRICS receipt.
//! Dedicated owner telemetry is reported separately; strict performance gates
//! are opt-in release checks, not the default debug smoke.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use arrow_engine::{
    ENGINE_ID,
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
    tick::TICK_PHASE_ORDER,
};
use arrow_protocol::{
    PROTOCOL_VERSION, PacketReader, RawPacket, ServerboundPacket,
    generated::packet_ids::play,
    packets::{
        play::{MovePlayerFlags, MovePlayerPos, PlayerPositionFlags},
        play_s2c_world_blocks::read_combined_chunk_coords,
    },
};
use bytes::BytesMut;
use glam::DVec3;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};
use uuid::Uuid;
use v5_contracts::TestClient;

const CASE: &str = "n3_real_tcp_multi_player_load_and_p99";
const CHILD: &str = "ARROW_N3_LOAD_CHILD";
const CHILD_WORLD: &str = "ARROW_N3_LOAD_CHILD_WORLD";
const SPAWN: DVec3 = DVec3::new(0.5, 65.0, 0.5);
const MAX_PLAYERS: usize = 300;
const JOIN_TIMEOUT: Duration = Duration::from_secs(40);
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);
const FAILURE_LOG_TAIL_BYTES: u64 = 32 * 1024;
const POLL: Duration = Duration::from_millis(50);
const MOVE_PERIOD: Duration = Duration::from_secs(1);
const QUIET_DRAIN: Duration = Duration::from_millis(500);
// Actual KeepAliveConfig::default at this base: interval 15 s, timeout 30 s.
const KEEPALIVE_SOAK: Duration = Duration::from_secs(30);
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

fn setting(name: &str, default: usize, max: usize) -> usize {
    let value = match std::env::var(name) {
        Ok(value) => value
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("invalid {name}: {value}")),
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => panic!("invalid {name}: {error}"),
    };
    assert!((1..=max).contains(&value), "{name} must be in 1..={max}");
    value
}

// Keep the established load setting, accept the N3-prefixed alias, and
// fail closed on two conflicting explicit values.
fn load_players() -> usize {
    let legacy = setting("ARROW_LOAD_PLAYERS", 16, MAX_PLAYERS);
    if std::env::var_os("ARROW_N3_LOAD_PLAYERS").is_none() {
        return legacy;
    }
    let alias = setting("ARROW_N3_LOAD_PLAYERS", 16, MAX_PLAYERS);
    if std::env::var_os("ARROW_LOAD_PLAYERS").is_some() {
        assert_eq!(
            legacy, alias,
            "conflicting ARROW_LOAD_PLAYERS and ARROW_N3_LOAD_PLAYERS"
        );
    }
    alias
}

fn enforce_performance_gates() -> bool {
    match std::env::var("ARROW_N3_ENFORCE_PERF_GATES") {
        Err(std::env::VarError::NotPresent) => false,
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => {
            #[cfg(debug_assertions)]
            {
                panic!("strict N3 performance gates require --release");
            }
            #[cfg(not(debug_assertions))]
            {
                true
            }
        }
        Ok(value) => panic!("invalid ARROW_N3_ENFORCE_PERF_GATES: {value} (expected 0 or 1)"),
        Err(error) => panic!("invalid ARROW_N3_ENFORCE_PERF_GATES: {error}"),
    }
}

fn executable_sha(path: &Path) -> String {
    let mut file = File::open(path).expect("read actual integration-test executable");
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).expect("read executable bytes");
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    hex::encode(hash.finalize())
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-n3-load-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("exclusive load scratch");
        let scratch = Self(path);
        fs::create_dir(scratch.world()).expect("exclusive fresh world");
        scratch
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}
fn failure_log_tail(path: &Path) -> io::Result<(u64, Vec<u8>)> {
    let mut file = File::open(path)?;
    let start = file
        .metadata()?
        .len()
        .saturating_sub(FAILURE_LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(FAILURE_LOG_TAIL_BYTES).read_to_end(&mut tail)?;
    Ok((start, tail))
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // LiveEngine is declared after this scratch owner and is reaped
        // before this runs, including bot task errors propagated as panics.
        // Print physical log bytes before removing the isolated directory.
        if std::thread::panicking() {
            let mut stderr = io::stderr().lock();
            for name in ["engine.out", "engine.err"] {
                match failure_log_tail(&self.0.join(name)) {
                    Ok((omitted, tail)) => {
                        let _ = writeln!(
                            stderr,
                            "ARROW_LOAD_FAILURE_DIAGNOSTICS {name} (omitted prefix {omitted} bytes):\n{}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "ARROW_LOAD_FAILURE_DIAGNOSTICS {name} unavailable: {error}"
                        );
                    }
                }
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.0) {
            let _ = writeln!(io::stderr().lock(), "load scratch cleanup: {error}");
        }
    }
}

fn generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}

async fn child_engine(players: usize) -> bool {
    child_engine_case(players, CASE, WorldStorageFormat::JsonBootstrap).await
}

async fn child_engine_case(players: usize, case: &str, storage: WorldStorageFormat) -> bool {
    let Some(marker) = std::env::var_os(CHILD) else {
        assert!(
            std::env::var_os(CHILD_WORLD).is_none(),
            "unpaired load child world"
        );
        return false;
    };
    assert_eq!(marker.to_str(), Some(case));
    let world = PathBuf::from(std::env::var_os(CHILD_WORLD).expect("paired load child world"));
    assert!(world.is_absolute() && world.is_dir());
    assert_eq!(ENGINE_ID, "arrow-engine");
    assert_eq!(PROTOCOL_VERSION, 777);
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: world.clone(),
        plugins_dir: world.join("plugins"),
        generated_dir: generated_dir(),
        offline_login: true,
        max_players: players,
        view_distance: 2,
        storage_format: storage,
        // Preserve the actual default transport caps, tick rate, timing,
        // compression, and persistence limits. No trusted plugins/operators.
        ..EngineConfig::default()
    };
    let sha = executable_sha(&std::env::current_exe().expect("actual child executable"));
    println!("ARROW_LOAD_ENGINE_ID {ENGINE_ID} {sha}");
    if case == DIST_CASE {
        assert_eq!(config.storage_format, WorldStorageFormat::ArwV2Wal);
        println!("ARROW_DISTRIBUTED_STORAGE arw_v2_wal");
    }
    // Register the same Unix shutdown signals before the dedicated owner
    // can publish readiness, and forward only an actual received signal.
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .expect("register actual child SIGINT");
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("register actual child SIGTERM");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let dedicated = ArrowEngine::run_dedicated_with_report(config, shutdown_rx);
    tokio::pin!(dedicated);
    let signal = tokio::select! {
        result = &mut dedicated => panic!("dedicated owner exited before requested shutdown: {result:?}"),
        received = interrupt.recv() => received,
        received = terminate.recv() => received,
    };
    assert!(signal.is_some(), "actual child signal stream closed");
    shutdown_tx
        .send(())
        .expect("dedicated shutdown receiver alive");
    let report = dedicated
        .await
        .expect("real listener/tick owner and graceful shutdown");
    // R523: the owner already emits ARROW_READY/TICK_METRICS/STOP exactly
    // once. Only this additive receipt crosses the child boundary.
    println!(
        "ARROW_DEDICATED_SUMMARY {}",
        json!({
            "tick_thread_name": report.tick_thread_name,
            "threads": report.last_tick.as_ref().and_then(|tick| tick.telemetry.threads),
            "summary": report.summary,
        })
    );
    true
}

struct LiveEngine {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    shutdown_requested: bool,
}
impl Drop for LiveEngine {
    fn drop(&mut self) {
        let failed = std::thread::panicking();
        let running = match self.child.try_wait() {
            Ok(Some(status)) => {
                if failed {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "ARROW_LOAD_FAILURE_CLEANUP child already reaped: {status}"
                    );
                }
                return;
            }
            Ok(None) => true,
            Err(error) => {
                if failed {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "ARROW_LOAD_FAILURE_CLEANUP status unavailable: {error}"
                    );
                }
                false
            }
        };
        // Failure cleanup only. On a bot/parent panic, allow the actual
        // engine to drain and emit its fault receipt if still alive.
        // Never send a second SIGINT after stop() already requested it.
        if running && failed && !self.shutdown_requested {
            let pid = self.child.id().to_string();
            if Command::new("/bin/kill")
                .args(["-s", "INT", &pid])
                .status()
                .is_ok_and(|s| s.success())
            {
                let deadline = Instant::now() + CHILD_TIMEOUT;
                while Instant::now() < deadline {
                    match self.child.try_wait() {
                        Ok(Some(status)) => {
                            let _ = writeln!(
                                io::stderr().lock(),
                                "ARROW_LOAD_FAILURE_CLEANUP child reaped: {status}"
                            );
                            return;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
            }
        }
        // Only this owned child; no process-group/name kill. Ensure its
        // log files can be read before Scratch removes them.
        let kill = self.child.kill();
        let wait = self.child.wait();
        if failed {
            let _ = writeln!(
                io::stderr().lock(),
                "ARROW_LOAD_FAILURE_CLEANUP forced child reap: kill={kill:?}, wait={wait:?}"
            );
        }
    }
}

fn receipts<'a>(text: &'a str, marker: &str) -> Vec<&'a str> {
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .filter_map(|line| line.split_once(marker).map(|(_, value)| value.trim()))
        .collect()
}

fn parse_fields(receipt: &str, names: &[&str]) -> Counters {
    let fields: Vec<_> = receipt.split_whitespace().collect();
    assert_eq!(fields.len(), names.len(), "actual receipt field count");
    fields
        .iter()
        .zip(names.iter().copied())
        .map(|(field, name)| {
            let (key, value) = field.split_once('=').expect("actual key=value metric");
            assert_eq!(key, name);
            (
                name.to_owned(),
                value.parse::<u64>().expect("actual numeric metric"),
            )
        })
        .collect()
}

impl LiveEngine {
    async fn start(scratch: &Scratch, players: usize, sha: &str) -> (Self, SocketAddr) {
        Self::start_case(scratch, players, sha, CASE).await
    }

    async fn start_case(
        scratch: &Scratch,
        players: usize,
        sha: &str,
        case: &str,
    ) -> (Self, SocketAddr) {
        let stdout = scratch.0.join("engine.out");
        let stderr = scratch.0.join("engine.err");
        let create = |path: &Path| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap()
        };
        let mut command = Command::new(std::env::current_exe().expect("exact same-binary child"));
        command.args(["--exact", case, "--nocapture", "--test-threads=1"]);
        if case == DIST_CASE {
            command.arg("--ignored");
        }
        let child = command
            .env(CHILD, case)
            .env(CHILD_WORLD, scratch.world())
            .env("ARROW_LOAD_PLAYERS", players.to_string())
            .env("ARROW_N3_LOAD_PLAYERS", players.to_string())
            .stdin(Stdio::null())
            .stdout(create(&stdout))
            .stderr(create(&stderr))
            .spawn()
            .expect("spawn actual isolated engine child");
        let mut live = Self {
            child,
            stdout,
            stderr,
            shutdown_requested: false,
        };
        let deadline = Instant::now() + CHILD_TIMEOUT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "child exited before readiness: {}",
                live.diagnostics()
            );
            let output = fs::read_to_string(&live.stdout).expect("real engine stdout");
            let ready = receipts(&output, "ARROW_READY ");
            if let Some(value) = ready.first() {
                let identity = receipts(&output, "ARROW_LOAD_ENGINE_ID ");
                assert_eq!(identity.len(), 1);
                assert_eq!(identity[0], format!("arrow-engine {sha}"));
                if case == DIST_CASE {
                    assert_eq!(
                        receipts(&output, "ARROW_DISTRIBUTED_STORAGE "),
                        ["arw_v2_wal"]
                    );
                }
                assert_eq!(ready.len(), 1);
                let addr: SocketAddr = value.parse().expect("real kernel-assigned ready address");
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(
                Instant::now() < deadline,
                "actual readiness timeout: {}",
                live.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn diagnostics(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }

    async fn stop(mut self) -> (Counters, Option<Counters>, Value, Duration) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "child exited before stop: {}",
            self.diagnostics()
        );
        let began = Instant::now();
        let pid = self.child.id().to_string();
        assert!(
            Command::new("/bin/kill")
                .args(["-s", "INT", &pid])
                .status()
                .expect("SIGINT to exact owned child")
                .success()
        );
        self.shutdown_requested = true;
        let deadline = Instant::now() + CHILD_TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "actual graceful shutdown timeout: {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let elapsed = began.elapsed();
        assert!(
            status.success(),
            "real child shutdown failed: {}",
            self.diagnostics()
        );
        let output = fs::read_to_string(&self.stdout).unwrap();
        assert_eq!(receipts(&output, "ARROW_READY ").len(), 1);
        assert_eq!(receipts(&output, "ARROW_LOAD_ENGINE_ID ").len(), 1);
        let stop = receipts(&output, "ARROW_STOP ");
        assert_eq!(stop.len(), 1, "exactly one stop receipt: {output}");
        let counters = parse_fields(stop[0], &STOP_FIELDS);
        let ticks = receipts(&output, "ARROW_TICK_METRICS ");
        assert!(ticks.len() <= 1, "duplicate actual tick metric receipt");
        let ticks = ticks.first().map(|line| {
            let metrics = parse_fields(line, &TICK_FIELDS);
            assert!(metrics["tick_count"] > 0 && metrics["overruns"] <= metrics["tick_count"]);
            assert!(
                metrics["tick_p50_us"] <= metrics["tick_p95_us"]
                    && metrics["tick_p95_us"] <= metrics["tick_p99_us"]
                    && metrics["tick_p99_us"] <= metrics["tick_max_us"]
            );
            metrics
        });
        let summaries = receipts(&output, "ARROW_DEDICATED_SUMMARY ");
        assert_eq!(
            summaries.len(),
            1,
            "exactly one actual dedicated summary: {output}"
        );
        let dedicated: Value =
            serde_json::from_str(summaries[0]).expect("actual dedicated report JSON");
        assert_eq!(dedicated["tick_thread_name"].as_str(), Some("arrow-tick"));
        assert!(
            dedicated["summary"].is_object(),
            "actual dedicated summary missing"
        );
        (counters, ticks, dedicated, elapsed)
    }
}

#[derive(Default)]
struct Observed {
    own_entity: Option<i32>,
    initial_position: bool,
    batch: Option<usize>,
    initial_chunks: BTreeSet<(i32, i32)>,
    chunks_received: u64,
    keepalives: u64,
    last_keepalive: Option<i64>,
    soak_keepalives: u64,
    observer_moves: u64,
    observed_movers: BTreeSet<i32>,
}

impl Observed {
    fn joined(&self) -> bool {
        self.own_entity.is_some()
            && self.initial_position
            && self.initial_chunks.len() == 9
            && self.batch.is_none()
    }

    fn packet(&mut self, packet: &RawPacket, joining: bool, soaking: bool) {
        let mut reader = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::DISCONNECT => {
                panic!("unexpected real server disconnect: {:?}", packet.payload)
            }
            play::clientbound::LOGIN => {
                // TestClient already validates the full official Play Login.
                let id = reader.read_i32().expect("actual own entity ID");
                assert!(joining && id > 0 && self.own_entity.replace(id).is_none());
            }
            play::clientbound::PLAYER_POSITION => {
                // TestClient has already sent the actual teleport ACK.
                assert!(
                    joining && !self.initial_position,
                    "unexpected movement correction"
                );
                assert!(reader.read_varint().unwrap() > 0);
                let pos = reader.read_dvec3().unwrap();
                let motion = reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().unwrap()).unwrap();
                assert!(
                    reader.is_empty()
                        && pos == SPAWN
                        && motion.is_finite()
                        && yaw.is_finite()
                        && pitch.is_finite()
                        && flags.is_empty()
                );
                self.initial_position = true;
            }
            play::clientbound::CHUNK_BATCH_START => {
                assert!(reader.is_empty() && self.batch.replace(0).is_none());
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let (x, z) = read_combined_chunk_coords(&mut reader)
                    .expect("actual framed terrain coordinates");
                assert!(reader.remaining() > 0 && (-1..=1).contains(&x) && (-1..=1).contains(&z));
                *self.batch.as_mut().expect("actual chunk batch start") += 1;
                self.chunks_received += 1;
                if joining {
                    self.initial_chunks.insert((x, z));
                }
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                let stated =
                    usize::try_from(reader.read_varint().unwrap()).expect("nonnegative batch size");
                assert!(reader.is_empty() && stated > 0 && self.batch.take() == Some(stated));
                // Real TestClient sent the actual chunk batch reply before return.
            }
            play::clientbound::KEEP_ALIVE => {
                let id = reader.read_i64().unwrap();
                assert!(reader.is_empty() && self.last_keepalive.is_none_or(|last| id > last));
                self.last_keepalive = Some(id);
                // recv_packet_timeout only returns after successful TCP reply.
                self.keepalives += 1;
                if soaking {
                    self.soak_keepalives += 1;
                }
            }
            play::clientbound::TELEPORT_ENTITY if soaking => {
                let id = reader.read_varint().unwrap();
                let pos = reader.read_dvec3().unwrap();
                let motion = reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().unwrap()).unwrap();
                reader.read_bool().unwrap();
                assert!(
                    reader.is_empty()
                        && id > 0
                        && motion.is_finite()
                        && yaw.is_finite()
                        && pitch.is_finite()
                        && pos.is_finite()
                );
                if flags
                    == (PlayerPositionFlags::DELTA_X
                        | PlayerPositionFlags::DELTA_Y
                        | PlayerPositionFlags::DELTA_Z)
                    && (pos == SPAWN + DVec3::new(0.25, 0.0, 0.0)
                        || pos == SPAWN - DVec3::new(0.25, 0.0, 0.0))
                {
                    assert_ne!(Some(id), self.own_entity);
                    self.observer_moves += 1;
                    self.observed_movers.insert(id);
                    assert!(self.observed_movers.len() <= MAX_PLAYERS);
                }
            }
            _ => {}
        }
    }

    async fn poll(
        &mut self,
        client: &mut TestClient,
        wait: Duration,
        joining: bool,
        soaking: bool,
    ) {
        // No cancellation around a control-frame reply: the client's
        // timeout is on the cancellation-safe receive, not its wire write.
        if let Some(packet) = client
            .recv_packet_timeout(wait)
            .await
            .expect("live TCP frame/control reply")
        {
            self.packet(&packet, joining, soaking);
        }
    }
}

struct BotResult {
    login: Duration,
    ready: Duration,
    moves_sent: u64,
    observed: Observed,
}

async fn bot(
    addr: SocketAddr,
    index: usize,
    players: usize,
    duration: Duration,
    ready_tx: mpsc::Sender<(usize, i32)>,
    start_rx: watch::Receiver<Option<Instant>>,
) -> BotResult {
    let name = format!("Load{index:03}");
    let began = Instant::now();
    let mut client = TestClient::connect_and_login(addr, &name)
        .await
        .unwrap_or_else(|error| panic!("{name}: actual TCP login failed: {error}"));
    let login = began.elapsed();
    let mut observed = Observed::default();
    let join_deadline = began + JOIN_TIMEOUT;
    while !observed.joined() {
        let left = join_deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "{name}: initial terrain/position timeout");
        observed
            .poll(&mut client, POLL.min(left), true, false)
            .await;
    }
    client
        .send_player_loaded()
        .await
        .expect("actual PlayerLoaded after nine initial chunks and position");
    let ready = began.elapsed();
    ready_tx
        .send((index, observed.own_entity.unwrap()))
        .await
        .expect("parent receives actual join witness");
    drop(ready_tx);

    // Keep servicing already-joined clients while the slowest peer joins.
    let start = loop {
        let scheduled = *start_rx.borrow();
        if let Some(start) = scheduled {
            break start;
        }
        assert!(
            start_rx.has_changed().is_ok(),
            "parent cancelled load start"
        );
        observed.poll(&mut client, POLL, false, false).await;
    };
    let end = start + duration;
    let finish = end + QUIET_DRAIN;
    let offset = Duration::from_millis(u64::try_from(index * 1000 / players).unwrap());
    let mut next_move = start + offset;
    let mut moves_sent = 0u64;
    while Instant::now() < finish {
        let now = Instant::now();
        if now >= next_move && now < end {
            let delta = if moves_sent.is_multiple_of(2) {
                0.25
            } else {
                -0.25
            };
            let packet = MovePlayerPos {
                position: SPAWN + DVec3::new(delta, 0.0, 0.0),
                flags: MovePlayerFlags::ON_GROUND,
            };
            let mut body = BytesMut::new();
            packet.encode(&mut body).expect("actual position C2S codec");
            client
                .send_packet(MovePlayerPos::PACKET_ID, &body)
                .await
                .expect("actual movement TCP write");
            moves_sent += 1;
            // No catch-up flood. Every client has a staggered bounded rate.
            next_move = Instant::now() + MOVE_PERIOD;
        }
        let now = Instant::now();
        let next = if now < end {
            next_move.min(end)
        } else {
            finish
        };
        let wait = next.saturating_duration_since(now).min(POLL);
        if !wait.is_zero() {
            observed.poll(&mut client, wait, false, now >= start).await;
        }
    }
    assert!(moves_sent > 0, "{name}: no actual movement written");
    if duration >= KEEPALIVE_SOAK {
        assert!(
            observed.soak_keepalives > 0,
            "{name}: no actual keepalive answered during full soak"
        );
    }
    BotResult {
        login,
        ready,
        moves_sent,
        observed,
    }
}

fn quantile_ms(values: &[Duration], percentile: usize) -> f64 {
    assert!(!values.is_empty() && (1..=100).contains(&percentile));
    let rank = (percentile * values.len()).div_ceil(100);
    values[rank - 1].as_secs_f64() * 1000.0
}

fn require_observed_counters(section: &Value, names: &[&str]) {
    for name in names {
        assert!(
            section.get(*name).and_then(Value::as_u64).is_some(),
            "missing actual engine-owned counter {name}: {section}"
        );
    }
}

// R523: strict engine-owned telemetry, not a fabricated complete_for_load_evaluation.
// Both the measured retained summary and the legacy owner's receipt must
// describe the same full run. The external bot-goal/neighbor completions
// (and thus thread_throughput) are still a separate full D035 gate.
fn assert_release_performance(
    players: usize,
    login_p99_ms: f64,
    ticks: &Counters,
    dedicated: &Value,
) {
    assert_eq!(ticks["overruns"], 0, "actual full-run overruns");
    assert!(
        ticks["tick_max_us"] < 50_000,
        "actual tick max must be <50ms: {ticks:?}"
    );
    if players >= 100 {
        assert!(
            ticks["tick_p99_us"] < 5_000,
            "actual tick p99 must be <5ms: {ticks:?}"
        );
    }
    if players >= 300 {
        assert!(
            login_p99_ms < 250.0,
            "actual login p99 must be <250ms: {login_p99_ms}"
        );
    }

    let summary = &dedicated["summary"];
    let samples = summary["window_samples"]
        .as_u64()
        .expect("actual retained sample count");
    assert!(samples > 0);
    assert_eq!(
        summary["history_covers_full_run"].as_bool(),
        Some(true),
        "cannot seal on truncated history"
    );
    assert_eq!(
        summary["total_recorded"].as_u64(),
        Some(ticks["tick_count"])
    );
    assert_eq!(samples, ticks["tick_count"]);
    assert_eq!(summary["missed_tick_indices"].as_u64(), Some(0));
    assert_eq!(summary["non_monotonic_tick_indices"].as_u64(), Some(0));
    assert_eq!(summary["skipped_ticks"].as_u64(), Some(ticks["overruns"]));
    let duration = &summary["tick_duration"];
    assert_eq!(duration["observed_samples"].as_u64(), Some(samples));
    assert_eq!(duration["p99_us"].as_u64(), Some(ticks["tick_p99_us"]));
    assert_eq!(duration["max_us"].as_u64(), Some(ticks["tick_max_us"]));

    let phases = summary["phase_timings"]
        .as_object()
        .expect("actual phase summary");
    assert_eq!(phases.len(), TICK_PHASE_ORDER.len());
    for phase in TICK_PHASE_ORDER {
        let key = serde_json::to_value(phase).expect("actual phase key serialization");
        let name = key.as_str().expect("phase key is a string");
        let phase_summary = phases.get(name).expect("actual phase present");
        for clock in ["wall", "cpu"] {
            let stats = &phase_summary[clock];
            assert_eq!(
                stats["observed_samples"].as_u64(),
                Some(samples),
                "{name} {clock}"
            );
            assert!(
                stats["avg_us"].as_f64().is_some_and(f64::is_finite)
                    && stats["p99_us"]
                        .as_u64()
                        .zip(stats["max_us"].as_u64())
                        .is_some_and(|(p99, max)| p99 <= max),
                "missing actual {name} {clock} measurements: {stats}"
            );
        }
    }

    let wait = &summary["work_wait"];
    let wait_samples = wait["samples_since_start"]
        .as_u64()
        .expect("actual work-wait sample count");
    if wait_samples == 0 {
        assert!(
            wait.get("p99_us").is_some_and(Value::is_null)
                && wait.get("max_us").is_some_and(Value::is_null)
        );
    } else {
        assert!(
            wait["p99_us"]
                .as_u64()
                .zip(wait["max_us"].as_u64())
                .is_some_and(|(p99, max)| p99 <= max)
        );
    }

    const MEMORY: [&str; 4] = [
        "resident_bytes",
        "snapshot_bytes",
        "stale_arc_bytes",
        "unsaved_bytes",
    ];
    for sample in ["first", "latest", "peak"] {
        require_observed_counters(&summary["memory"][sample], &MEMORY);
    }
    for growth in [
        "resident_growth_bytes",
        "snapshot_growth_bytes",
        "stale_arc_growth_bytes",
        "unsaved_growth_bytes",
    ] {
        assert!(
            summary["memory"][growth].as_i64().is_some(),
            "missing actual {growth}"
        );
    }
    const BACKLOG: [&str; 9] = [
        "pending_inputs",
        "neighbor_updates",
        "reservations",
        "pending_entity_spawns",
        "pending_saves",
        "pending_light_jobs",
        "pending_chunk_encodes",
        "pending_snapshot_jobs",
        "unsaved_changes",
    ];
    require_observed_counters(&summary["backlog_latest"], &BACKLOG);
    require_observed_counters(&summary["backlog_peak"], &BACKLOG);
    require_observed_counters(
        &summary["traffic"],
        &[
            "dropped_inputs",
            "deferred_inputs",
            "rejected_inputs",
            "dropped_visual_frames",
            "critical_overflows",
            "abnormal_disconnects",
            "snapshot_overflows",
        ],
    );
    require_observed_counters(
        &summary["completed"],
        &[
            "processed_inputs",
            "completed_reservations",
            "spawned_entities",
            "completed_saves",
            "completed_lighting",
            "completed_chunk_encodes",
        ],
    );
    let threads = &dedicated["threads"];
    assert!(
        threads["active_threads"]
            .as_u64()
            .is_some_and(|lanes| lanes > 0),
        "actual configured dedicated lanes missing"
    );
    assert!(
        threads["interval_elapsed_us"]
            .as_u64()
            .is_some_and(|elapsed| elapsed > 0),
        "actual non-overlapping thread interval missing"
    );

    // Preserve and surface the actual completeness marker even when false.
    // The two external counters and throughput cannot be invented as zeros.
    assert!(summary["complete_for_load_evaluation"].as_bool().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn n3_real_tcp_multi_player_load_and_p99() {
    let players = load_players();
    let enforce_perf = enforce_performance_gates();
    let seconds = setting("ARROW_LOAD_DURATION_SECS", 5, 120);
    let duration = Duration::from_secs(u64::try_from(seconds).unwrap());
    if child_engine(players).await {
        return;
    }

    let began = Instant::now();
    let sha = executable_sha(&std::env::current_exe().expect("parent executable"));
    let scratch = Scratch::new();
    let (live, addr) = LiveEngine::start(&scratch, players, &sha).await;
    let (ready_tx, mut ready_rx) = mpsc::channel(players);
    let (start_tx, start_rx) = watch::channel(None);
    let mut tasks = JoinSet::new();
    for index in 0..players {
        tasks.spawn(bot(
            addr,
            index,
            players,
            duration,
            ready_tx.clone(),
            start_rx.clone(),
        ));
    }
    drop(ready_tx);
    drop(start_rx);
    let (joined, entity_ids) = tokio::time::timeout(JOIN_TIMEOUT, async {
        let mut joined = BTreeSet::new();
        let mut ids = BTreeSet::new();
        while joined.len() < players {
            tokio::select! {
                witness = ready_rx.recv() => {
                    let (index, id) = witness.expect("actual join witness for every bot");
                    assert!(index < players && joined.insert(index) && ids.insert(id));
                }
                result = tasks.join_next() => panic!("bot exited before synchronized soak: {:?}", result.map(|r| r.err())),
            }
        }
        (joined, ids)
    }).await.expect("all actual concurrent bot joins within deadline");
    assert_eq!(joined.len(), players);
    let start = Instant::now() + Duration::from_millis(100);
    start_tx
        .send(Some(start))
        .expect("all bots remain alive for soak");
    let mut results = Vec::with_capacity(players);
    // Full concurrent duration plus bounded completion slack; dropping
    // JoinSet on failure aborts only our own client tasks.
    tokio::time::timeout(duration + QUIET_DRAIN + Duration::from_secs(15), async {
        while let Some(result) = tasks.join_next().await {
            results.push(result.expect("actual bot survived through end of soak"));
        }
    })
    .await
    .expect("bounded load completion");
    let load_elapsed = start.elapsed();
    assert_eq!(results.len(), players);

    let mut login: Vec<_> = results.iter().map(|result| result.login).collect();
    let mut ready: Vec<_> = results.iter().map(|result| result.ready).collect();
    login.sort_unstable();
    ready.sort_unstable();
    let chunks: u64 = results.iter().map(|r| r.observed.chunks_received).sum();
    let keepalives: u64 = results.iter().map(|r| r.observed.keepalives).sum();
    let soak_keepalive_bots = results
        .iter()
        .filter(|r| r.observed.soak_keepalives > 0)
        .count();
    let moves_sent: u64 = results.iter().map(|r| r.moves_sent).sum();
    let observer_moves: u64 = results.iter().map(|r| r.observed.observer_moves).sum();
    let observed_movers: BTreeSet<_> = results
        .iter()
        .flat_map(|r| r.observed.observed_movers.iter().copied())
        .collect();
    assert!(chunks >= 9 * u64::try_from(players).unwrap());
    if players > 1 {
        assert_eq!(
            observed_movers, entity_ids,
            "each real mover observed by another connection"
        );
    }
    if duration >= KEEPALIVE_SOAK {
        assert_eq!(soak_keepalive_bots, players);
    }

    // The tasks kept their sockets alive through the common soak and quiet
    // receive window, then owned sockets dropped. Real shutdown persists.
    let (stop, ticks, dedicated, stop_elapsed) = live.stop().await;
    let total_elapsed = began.elapsed();
    let login_p99_ms = quantile_ms(&login, 99);
    eprintln!(
        "ARROW_N3_LOAD {}",
        json!({
            "engine_id": ENGINE_ID, "protocol": PROTOCOL_VERSION, "executable_sha256": sha,
            "bot_count": players, "connected_ok": joined.len(), "chunks_received_total": chunks,
            "keepalives_answered": keepalives, "soak_keepalive_bots": soak_keepalive_bots,
            "full_keepalive_soak_required": duration >= KEEPALIVE_SOAK,
            "moves_sent": moves_sent, "observer_movement_packets": observer_moves,
            "observed_mover_count": observed_movers.len(), "move_period_ms": MOVE_PERIOD.as_millis(),
            "login_p50_ms": quantile_ms(&login, 50), "login_p95_ms": quantile_ms(&login, 95),
            "login_p99_ms": login_p99_ms, "ready_p50_ms": quantile_ms(&ready, 50),
            "ready_p95_ms": quantile_ms(&ready, 95), "ready_p99_ms": quantile_ms(&ready, 99),
            "soak_requested_secs": seconds, "load_elapsed_ms": load_elapsed.as_millis(),
            "stop_elapsed_ms": stop_elapsed.as_millis(), "total_elapsed_ms": total_elapsed.as_millis(),
            "tick_quantiles_available": ticks.is_some(), "tick_metrics": &ticks,
            // Actual child uses this default capacity. Quantiles/max cover only
            // the retained window; count and >50ms overruns are lifetime.
            "tick_history_capacity": EngineConfig::default().runtime.tick_history_capacity.get(),
            "tick_quantile_scope": ticks.as_ref().map(|_| "retained history, excluding pacing and shutdown"),
            "arrow_stop": &stop,
            "dedicated": &dedicated, "engine_owned_perf_gate_requested": enforce_perf,
            "d035_full_evaluation": dedicated["summary"]["complete_for_load_evaluation"],
            "d035_full_evaluation_note": if dedicated["summary"]["complete_for_load_evaluation"].as_bool() == Some(true) {
                "owner reports complete observations; not a release seal"
            } else {
                "HOLD: external bot-goal and N4 neighbor owners / full thread throughput not yet established"
            },
        })
    );
    // Print the genuine receipt even if a fault counter causes failure.
    for name in STOP_FIELDS {
        if name == "written" {
            assert!(stop[name] > 0, "no real durable saves");
        } else {
            assert_eq!(stop[name], 0, "actual stop fault: {name}");
        }
    }
    if enforce_perf {
        assert_release_performance(
            players,
            login_p99_ms,
            ticks
                .as_ref()
                .expect("strict performance requires actual tick metrics"),
            &dedicated,
        );
    }
    if players == 16 && seconds == 5 {
        assert!(
            total_elapsed < Duration::from_secs(20),
            "default 16-player smoke exceeded 20 s: {total_elapsed:?}"
        );
    }
}

const DIST_CASE: &str = "n3_distributed_300_player_arw_diagnostic";
const DIST_GROUPS: usize = 9;
const ROUTE_WINDOW: Duration = Duration::from_secs(25);
const ROUTE_STEP_PERIOD: Duration = Duration::from_millis(100);

fn dist_center(group: usize) -> DVec3 {
    let axes = [-8.5, 8.5, 24.5];
    DVec3::new(axes[group % 3], SPAWN.y, axes[group / 3])
}

#[derive(Default)]
struct DistObserved {
    wire: Observed,
    seen: BTreeMap<i32, BTreeSet<usize>>,
    moves: u64,
}
impl DistObserved {
    async fn poll(&mut self, client: &mut TestClient, wait: Duration, soak: bool) {
        let Some(packet) = client
            .recv_packet_timeout(wait)
            .await
            .expect("actual diagnostic TCP frame")
        else {
            return;
        };
        match packet.id {
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let mut reader = PacketReader::new(&packet.payload);
                read_combined_chunk_coords(&mut reader)
                    .expect("actual streamed terrain coordinates");
                assert!(reader.remaining() > 0);
                *self.wire.batch.as_mut().expect("actual batch start") += 1;
                self.wire.chunks_received += 1;
            }
            play::clientbound::TELEPORT_ENTITY => {
                let mut reader = PacketReader::new(&packet.payload);
                let id = reader.read_varint().unwrap();
                let pos = reader.read_dvec3().unwrap();
                let motion = reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().unwrap()).unwrap();
                reader.read_bool().unwrap();
                assert!(
                    reader.is_empty()
                        && id > 0
                        && pos.is_finite()
                        && motion.is_finite()
                        && yaw.is_finite()
                        && pitch.is_finite()
                );
                if soak
                    && flags
                        == (PlayerPositionFlags::DELTA_X
                            | PlayerPositionFlags::DELTA_Y
                            | PlayerPositionFlags::DELTA_Z)
                    && let Some(group) = (0..DIST_GROUPS).find(|&g| {
                        let center = dist_center(g);
                        pos == center + DVec3::new(0.25, 0.0, 0.0)
                            || pos == center - DVec3::new(0.25, 0.0, 0.0)
                    })
                {
                    assert_ne!(self.wire.own_entity, Some(id));
                    self.moves += 1;
                    self.seen.entry(id).or_default().insert(group);
                }
            }
            // Existing checks: real batch/keepalive/ACK, fail on correction or disconnect.
            _ => self.wire.packet(&packet, false, soak),
        }
    }
}

async fn dist_write(client: &mut TestClient, position: DVec3) {
    let packet = MovePlayerPos {
        position,
        flags: MovePlayerFlags::ON_GROUND,
    };
    let mut body = BytesMut::new();
    packet.encode(&mut body).unwrap();
    client
        .send_packet(MovePlayerPos::PACKET_ID, &body)
        .await
        .expect("actual movement TCP write");
}

struct DistResult {
    login: Duration,
    ready: Duration,
    route_writes: u64,
    moves_sent: u64,
    observed: DistObserved,
}

async fn dist_bot(
    addr: SocketAddr,
    index: usize,
    ready_tx: mpsc::Sender<(usize, i32)>,
    start_rx: watch::Receiver<Option<Instant>>,
) -> DistResult {
    let name = format!("Dist{index:03}");
    let began = Instant::now();
    let mut client = TestClient::connect_and_login(addr, &name)
        .await
        .expect("actual diagnostic login");
    let login = began.elapsed();
    let mut observed = DistObserved::default();
    while !observed.wire.joined() {
        let left = (began + JOIN_TIMEOUT).saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "initial terrain deadline {name}");
        observed
            .wire
            .poll(&mut client, POLL.min(left), true, false)
            .await;
    }
    client
        .send_player_loaded()
        .await
        .expect("actual PlayerLoaded");
    let ready = began.elapsed();
    ready_tx
        .send((index, observed.wire.own_entity.unwrap()))
        .await
        .unwrap();
    drop(ready_tx);
    let route_start = loop {
        if let Some(at) = *start_rx.borrow() {
            break at;
        }
        assert!(start_rx.has_changed().is_ok());
        observed.poll(&mut client, POLL, false).await;
    };
    let start = route_start + ROUTE_WINDOW;
    let center = dist_center(index % DIST_GROUPS);
    let mut pos = SPAWN;
    let mut next =
        route_start + Duration::from_millis(u64::try_from(index * 100 / MAX_PLAYERS).unwrap());
    let mut route_writes = 0u64;
    while Instant::now() < start {
        let now = Instant::now();
        if now >= next && pos != center {
            if pos.x != center.x {
                pos.x += (center.x - pos.x).clamp(-0.25, 0.25);
            } else {
                pos.z += (center.z - pos.z).clamp(-0.25, 0.25);
            }
            dist_write(&mut client, pos).await;
            route_writes += 1;
            next = Instant::now() + ROUTE_STEP_PERIOD;
        }
        let wake = if pos == center {
            start
        } else {
            next.min(start)
        };
        let wait = wake.saturating_duration_since(Instant::now()).min(POLL);
        if !wait.is_zero() {
            observed.poll(&mut client, wait, false).await;
        }
    }
    assert_eq!(
        pos, center,
        "route writes incomplete {name}; never count as placed"
    );
    let end = start + KEEPALIVE_SOAK;
    let finish = end + QUIET_DRAIN;
    let mut next =
        start + Duration::from_millis(u64::try_from(index * 1000 / MAX_PLAYERS).unwrap());
    let mut moves_sent = 0u64;
    while Instant::now() < finish {
        let now = Instant::now();
        if now >= next && now < end {
            let dx = if moves_sent.is_multiple_of(2) {
                0.25
            } else {
                -0.25
            };
            dist_write(&mut client, center + DVec3::new(dx, 0.0, 0.0)).await;
            moves_sent += 1;
            next = Instant::now() + MOVE_PERIOD;
        }
        let now = Instant::now();
        let wake = if now < end { next.min(end) } else { finish };
        let wait = wake.saturating_duration_since(now).min(POLL);
        if !wait.is_zero() {
            observed.poll(&mut client, wait, now >= start).await;
        }
    }
    assert!(moves_sent > 0 && observed.wire.soak_keepalives > 0);
    DistResult {
        login,
        ready,
        route_writes,
        moves_sent,
        observed,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "explicit ARW diagnostic, not strict baseline evidence"]
async fn n3_distributed_300_player_arw_diagnostic() {
    assert!(
        !enforce_performance_gates(),
        "diagnostic cannot replace strict baseline"
    );
    for name in ["ARROW_LOAD_PLAYERS", "ARROW_N3_LOAD_PLAYERS"] {
        assert_eq!(setting(name, MAX_PLAYERS, MAX_PLAYERS), MAX_PLAYERS);
    }
    assert_eq!(setting("ARROW_LOAD_DURATION_SECS", 30, 120), 30);
    if child_engine_case(MAX_PLAYERS, DIST_CASE, WorldStorageFormat::ArwV2Wal).await {
        return;
    }
    let began = Instant::now();
    let sha = executable_sha(&std::env::current_exe().unwrap());
    let scratch = Scratch::new();
    let (live, addr) = LiveEngine::start_case(&scratch, MAX_PLAYERS, &sha, DIST_CASE).await;
    let (ready_tx, mut ready_rx) = mpsc::channel(MAX_PLAYERS);
    let (start_tx, start_rx) = watch::channel(None);
    let mut tasks = JoinSet::new();
    for index in 0..MAX_PLAYERS {
        tasks.spawn(dist_bot(addr, index, ready_tx.clone(), start_rx.clone()));
    }
    drop(ready_tx);
    drop(start_rx);
    let joined = tokio::time::timeout(JOIN_TIMEOUT, async {
        let mut members = BTreeMap::new();
        let mut unique = BTreeSet::new();
        while members.len() < MAX_PLAYERS {
            tokio::select! {
                witness = ready_rx.recv() => {
                    let (index, id) = witness.expect("actual join witness");
                    assert!(index < MAX_PLAYERS && unique.insert(id) && members.insert(index, id).is_none());
                }
                result = tasks.join_next() => panic!("bot exited before route: {:?}", result.map(|r| r.err())),
            }
        }
        members
    }).await.expect("all 300 real joins");
    let route_start = Instant::now() + Duration::from_millis(100);
    start_tx.send(Some(route_start)).unwrap();
    let mut results = Vec::with_capacity(MAX_PLAYERS);
    tokio::time::timeout(
        ROUTE_WINDOW + KEEPALIVE_SOAK + QUIET_DRAIN + Duration::from_secs(15),
        async {
            while let Some(result) = tasks.join_next().await {
                results.push(result.expect("actual diagnostic bot survived"));
            }
        },
    )
    .await
    .expect("bounded diagnostic route and soak");
    assert_eq!(results.len(), MAX_PLAYERS);
    let soak_elapsed = (route_start + ROUTE_WINDOW).elapsed();
    let mut login = results.iter().map(|r| r.login).collect::<Vec<_>>();
    let mut ready = results.iter().map(|r| r.ready).collect::<Vec<_>>();
    login.sort_unstable();
    ready.sort_unstable();
    let mut observed: BTreeMap<i32, BTreeSet<usize>> = BTreeMap::new();
    for result in &results {
        for (&id, groups) in &result.observed.seen {
            observed
                .entry(id)
                .or_default()
                .extend(groups.iter().copied());
        }
    }
    let mut group_counts = [0usize; DIST_GROUPS];
    let mut placement_ok = 0usize;
    for (&index, &id) in &joined {
        if observed
            .get(&id)
            .is_some_and(|groups| groups.len() == 1 && groups.contains(&(index % DIST_GROUPS)))
        {
            group_counts[index % DIST_GROUPS] += 1;
            placement_ok += 1;
        }
    }
    let unexpected = observed
        .keys()
        .filter(|id| !joined.values().any(|known| known == *id))
        .count();
    let (stop, ticks, dedicated, stop_elapsed) = live.stop().await;
    eprintln!(
        "ARROW_N3_DISTRIBUTED {}",
        json!({
            "engine_id": ENGINE_ID, "protocol": PROTOCOL_VERSION, "executable_sha256": sha,
            "selected_storage_format": "arw_v2_wal", "diagnostic_only": true,
            "joined": joined.len(), "placement_observed": placement_ok, "group_counts": group_counts,
            "unexpected_observed_entities": unexpected,
            "route_writes": results.iter().map(|r| r.route_writes).sum::<u64>(),
            "moves_sent": results.iter().map(|r| r.moves_sent).sum::<u64>(),
            "observer_movement_packets": results.iter().map(|r| r.observed.moves).sum::<u64>(),
            "chunks_received": results.iter().map(|r| r.observed.wire.chunks_received).sum::<u64>(),
            "keepalives_answered": results.iter().map(|r| r.observed.wire.keepalives).sum::<u64>(),
            "login_p50_ms": quantile_ms(&login, 50), "login_p95_ms": quantile_ms(&login, 95), "login_p99_ms": quantile_ms(&login, 99),
            "ready_p50_ms": quantile_ms(&ready, 50), "ready_p95_ms": quantile_ms(&ready, 95), "ready_p99_ms": quantile_ms(&ready, 99),
            "route_requested_ms": ROUTE_WINDOW.as_millis(), "soak_elapsed_ms": soak_elapsed.as_millis(),
            "stop_elapsed_ms": stop_elapsed.as_millis(), "total_elapsed_ms": began.elapsed().as_millis(),
            "tick_metric_scope": "whole run including joins and relocation; retained history",
            "tick_metrics": &ticks, "arrow_stop": &stop, "dedicated": &dedicated,
            "engine_owned_perf_gate_requested": false,
        })
    );
    assert_eq!(
        placement_ok, MAX_PLAYERS,
        "all actual mover IDs seen at their own target-group soak poses"
    );
    assert_eq!(unexpected, 0);
    assert!(group_counts.iter().all(|&count| count > 0));
    assert!(ticks.is_some(), "actual tick receipt required");
    for name in STOP_FIELDS {
        if name == "written" {
            assert!(stop[name] > 0, "actual durable saves required");
        } else {
            assert_eq!(stop[name], 0, "actual stop fault: {name}");
        }
    }
}
