//! Bounded real TCP admission, slot reuse, non-reading peer shutdown and
//! separately owned background ticket capacity. No synthetic refusal metric.
use super::common::shared_official_data;
use arrow_engine::{
    config::{EngineConfig, NetworkLimits, RuntimeLimits},
    engine::{ArrowEngine, DedicatedRunReport},
    state::world::{BackgroundJob, BackgroundKind, BackgroundRequest, WorldState},
};
use arrow_game::types::ChunkPos;
use arrow_protocol::{
    PacketReader, RawPacket,
    generated::packet_ids::play,
    offline_player_uuid,
    packets::{play::PlayerPositionFlags, play_s2c_world_blocks::read_combined_chunk_coords},
};
use glam::DVec3;
use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, net::TcpStream, sync::oneshot};
use uuid::Uuid;
use v5_contracts::TestClient;

const CASE: &str = "io_pool_gate::t2_bounded_io_pool_refusal_reuse_and_shutdown";
const CHILD_WORLD: &str = "ARROW_IO_POOL_GATE_CHILD_WORLD";
const MAX_CONNECTIONS: usize = 3;
const BG_CAP: usize = 2;
const REUSE_ROUNDS: usize = 5;
const REFUSAL_PROBES: usize = REUSE_ROUNDS + 2;
const START_WAIT: Duration = Duration::from_secs(20);
const WAIT: Duration = Duration::from_secs(10);
const REFUSAL_WAIT: Duration = Duration::from_secs(2);
const STOP_MS: u64 = 10_000;
const STALL: Duration = Duration::from_millis(500);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-io-pool-{}", Uuid::new_v4()));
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
            eprintln!("I/O pool evidence retained: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn config(world: &Path) -> EngineConfig {
    EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: world.to_owned(),
        plugins_dir: world.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        offline_login: true,
        max_players: MAX_CONNECTIONS,
        view_distance: 2,
        network: NetworkLimits {
            max_connections: MAX_CONNECTIONS,
            ..NetworkLimits::default()
        },
        runtime: RuntimeLimits {
            bg_cap: BG_CAP,
            stop_timeout_ms: STOP_MS,
            ..RuntimeLimits::default()
        },
        ..EngineConfig::default()
    }
}

fn start_ticket(world: &mut WorldState, pos: ChunkPos) -> Box<BackgroundJob> {
    let BackgroundRequest::Started(job) = world.request_background(pos, BackgroundKind::Lighting)
    else {
        panic!("expected an actual available background ticket: {pos:?}");
    };
    assert_eq!(job.ticket().chunk(), pos);
    assert_eq!(job.ticket().kind(), BackgroundKind::Lighting);
    assert!(!job.snapshots().is_empty());
    job
}

// Actual public snapshot owner only. No assertion that these cancelled
// tickets performed CPU work; real completed bakes are checked separately.
fn background_capacity() {
    let official = shared_official_data();
    let mut world = WorldState::new(BG_CAP);
    let biome = official.biome_id("minecraft:plains").unwrap();
    assert!(world.ensure_courtyard_chunks(official, biome).unwrap() >= 3);
    let positions = world.loaded_chunk_positions();
    let first = start_ticket(&mut world, positions[0]);
    let second = start_ticket(&mut world, positions[1]);
    let pinned = world.metrics().snapshot_retained_bytes;
    assert!(pinned > 0);
    assert_eq!(world.metrics().pending_bg_jobs, BG_CAP);
    assert_eq!(world.metrics().pending_light_jobs, BG_CAP);
    assert!(matches!(
        world.request_background(positions[0], BackgroundKind::Lighting),
        BackgroundRequest::Coalesced
    ));
    assert!(matches!(
        world.request_background(positions[2], BackgroundKind::Lighting),
        BackgroundRequest::AtCapacity
    ));
    assert_eq!(world.metrics().pending_bg_jobs, BG_CAP);
    assert_eq!(world.metrics().snapshot_retained_bytes, pinned);
    world.abort_background(*first).unwrap();
    assert_eq!(world.metrics().pending_bg_jobs, BG_CAP - 1);
    let third = start_ticket(&mut world, positions[2]);
    assert_eq!(world.metrics().pending_bg_jobs, BG_CAP);
    world.abort_background(*second).unwrap();
    world.abort_background(*third).unwrap();
    let metrics = world.metrics();
    assert_eq!(
        (
            metrics.pending_bg_jobs,
            metrics.pending_light_jobs,
            metrics.pending_chunk_encodes,
            metrics.pending_save_jobs,
            metrics.snapshot_retained_bytes,
            metrics.stale_arc_bytes,
            metrics.stale_arc_snapshots,
        ),
        (0, 0, 0, 0, 0, 0, 0)
    );
}

fn assert_report(report: &DedicatedRunReport) {
    let stop = &report.stop;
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
            stop.closed_unsent_frames,
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(m.written > 0, "real admitted/moved players must save");
    let summary = report
        .summary
        .as_ref()
        .expect("actual dedicated tick summary");
    assert!(summary.history_covers_full_run);
    // The boundary counter is folded into rejected_inputs; it is NOT a
    // public per-cause refusal metric. Actual refused sockets are witnessed
    // independently by the parent, before any protocol/player admission.
    let rejected = summary
        .traffic
        .rejected_inputs
        .expect("actual aggregate rejections");
    assert!(rejected >= REFUSAL_PROBES as u64);
    // Fresh courtyard has nine initial-view chunks. Boot
    // can bake only BG_CAP tickets; remaining real bakes complete in ticks.
    // Terrain stays unchanged, so no coalesced newer-revision backlog exists.
    let lighting = summary
        .completed
        .completed_lighting
        .expect("actual completed lighting");
    let encodes = summary
        .completed
        .completed_chunk_encodes
        .expect("actual completed wire bakes");
    assert!(lighting >= (9 - BG_CAP) as u64);
    assert!(encodes >= (9 - BG_CAP) as u64);
    assert_eq!(summary.backlog_peak.pending_light_jobs, Some(BG_CAP as u64));
    assert_eq!(summary.backlog_latest.pending_light_jobs, Some(0));
    // Encode-kind tickets are a different gauge; do not call it a count
    // of the combined lighting/wire bakes.
    assert_eq!(summary.backlog_latest.pending_chunk_encodes, Some(0));
    println!(
        "IO_POOL_REPORT aggregate_rejected={rejected} lighting={lighting} encodes={encodes} light_peak={} light_latest=0 written={}",
        BG_CAP, m.written
    );
}

async fn run_child(world: &Path) {
    assert!(world.is_absolute() && world.is_dir());
    let (stop_tx, stop_rx) = oneshot::channel();
    let stop = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "stop");
        stop_tx.send(()).expect("live dedicated shutdown receiver");
    });
    let report = ArrowEngine::run_dedicated_with_report(config(world), stop_rx)
        .await
        .expect("real dedicated runner and clean drain");
    stop.await.unwrap();
    assert_report(&report);
}

struct Live {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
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
    fn diagnostics(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }

    async fn start(scratch: &Scratch) -> (Self, SocketAddr) {
        let stdout = scratch.0.join("child.out");
        let stderr = scratch.0.join("child.err");
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, scratch.world())
            .stdin(Stdio::piped())
            .stdout(fs::File::create_new(&stdout).unwrap())
            .stderr(fs::File::create_new(&stderr).unwrap())
            .spawn()
            .unwrap();
        let mut live = Self {
            child,
            stdout,
            stderr,
        };
        let deadline = Instant::now() + START_WAIT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "{}",
                live.diagnostics()
            );
            let out = fs::read_to_string(&live.stdout).unwrap();
            if let Some(addr) = out
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, s)| s))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(Instant::now() < deadline, "{}", live.diagnostics());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn stop(mut self) -> Duration {
        assert!(self.child.try_wait().unwrap().is_none());
        let start = Instant::now();
        let deadline = start + Duration::from_millis(STOP_MS);
        let mut stdin = self.child.stdin.take().expect("owned shutdown pipe");
        writeln!(stdin, "stop").unwrap();
        drop(stdin);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "shutdown deadline: {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let elapsed = start.elapsed();
        assert!(elapsed <= Duration::from_millis(STOP_MS), "{elapsed:?}");
        assert!(status.success(), "{}", self.diagnostics());
        let out = fs::read_to_string(&self.stdout).unwrap();
        for marker in ["ARROW_READY ", "ARROW_STOP ", "IO_POOL_REPORT "] {
            assert_eq!(out.matches(marker).count(), 1, "{out}");
        }
        let line = out
            .lines()
            .find(|line| line.starts_with("IO_POOL_REPORT "))
            .unwrap();
        println!("{line}");
        elapsed
    }
}

struct Peer {
    wire: TestClient,
    entity: i32,
    uuid: Uuid,
}

async fn next_packet(client: &mut TestClient, deadline: Instant) -> RawPacket {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "real TCP packet deadline");
        if let Some(packet) = client
            .recv_packet_timeout(remaining.min(Duration::from_millis(250)))
            .await
            .unwrap()
        {
            assert_ne!(packet.id, play::clientbound::DISCONNECT);
            return packet;
        }
    }
}

async fn wait_packet(client: &mut TestClient, mut matches: impl FnMut(&RawPacket) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        if matches(&next_packet(client, deadline).await) {
            return;
        }
    }
}

async fn ready(addr: SocketAddr, name: &str) -> Peer {
    let mut wire = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, name))
        .await
        .expect("real TCP login deadline")
        .unwrap();
    let mut entity = None;
    let mut positioned = false;
    let mut seen = BTreeSet::new();
    let deadline = Instant::now() + WAIT;
    while seen.len() < 9 || !positioned || entity.is_none() {
        let raw = next_packet(&mut wire, deadline).await;
        match raw.id {
            play::clientbound::LOGIN => {
                // The reusable TestClient has already validated the entire Login.
                assert!(
                    entity
                        .replace(PacketReader::new(&raw.payload).read_i32().unwrap())
                        .is_none()
                );
            }
            play::clientbound::PLAYER_POSITION => positioned = true,
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                seen.insert(
                    read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap(),
                );
            }
            _ => {}
        }
    }
    assert!((-1..=1).all(|x| (-1..=1).all(|z| seen.contains(&(x, z)))));
    let entity = entity.unwrap();
    assert!(entity > 0);
    wire.send_player_loaded().await.unwrap();
    Peer {
        wire,
        entity,
        uuid: offline_player_uuid(name),
    }
}

fn added(raw: &RawPacket, entity: i32, uuid: Uuid) -> bool {
    if raw.id != play::clientbound::ADD_ENTITY {
        return false;
    }
    let mut r = PacketReader::new(&raw.payload);
    let id = r.read_varint().unwrap();
    let actual_uuid = r.read_uuid().unwrap();
    let kind = r.read_varint().unwrap();
    let pos = r.read_dvec3().unwrap();
    let velocity = r.read_lp_vec3().unwrap();
    r.read_angle().unwrap();
    r.read_angle().unwrap();
    r.read_angle().unwrap();
    r.read_varint().unwrap();
    assert!(r.is_empty() && kind >= 0 && pos.is_finite() && velocity.is_finite());
    if id == entity {
        assert_eq!(actual_uuid, uuid);
    }
    id == entity
}

fn removed(raw: &RawPacket, entity: i32) -> bool {
    if raw.id != play::clientbound::REMOVE_ENTITIES {
        return false;
    }
    let mut r = PacketReader::new(&raw.payload);
    let ids = r.read_vec(4096, |r| r.read_varint()).unwrap();
    assert!(r.is_empty());
    ids.contains(&entity)
}

fn moved(raw: &RawPacket, entity: i32, position: DVec3) -> bool {
    if raw.id != play::clientbound::TELEPORT_ENTITY {
        return false;
    }
    let mut r = PacketReader::new(&raw.payload);
    let id = r.read_varint().unwrap();
    let pos = r.read_dvec3().unwrap();
    let velocity = r.read_dvec3().unwrap();
    let yaw = r.read_f32().unwrap();
    let pitch = r.read_f32().unwrap();
    let flags = PlayerPositionFlags::from_bits(r.read_i32().unwrap()).unwrap();
    let on_ground = r.read_bool().unwrap();
    assert!(r.is_empty() && pos.is_finite() && velocity.is_finite());
    if id == entity && pos == position {
        assert_eq!(
            flags,
            PlayerPositionFlags::DELTA_X
                | PlayerPositionFlags::DELTA_Y
                | PlayerPositionFlags::DELTA_Z
        );
        assert_eq!((yaw, pitch, on_ground), (0.0, 0.0, true));
        true
    } else {
        false
    }
}

async fn healthy_move(sender: &mut Peer, observer: &mut Peer, position: DVec3) {
    sender
        .wire
        .send_move(position, 0.0, 0.0, true)
        .await
        .unwrap();
    let entity = sender.entity;
    wait_packet(&mut observer.wire, |raw| moved(raw, entity, position)).await;
}

async fn refused(addr: SocketAddr) {
    // TCP connect succeeds against the actual listener. No Intention
    // packet is sent: a permitted socket would wait for negotiation, so
    // immediate EOF/reset witnesses transport refusal rather than login policy.
    let start = Instant::now();
    let mut socket = tokio::time::timeout(REFUSAL_WAIT, TcpStream::connect(addr))
        .await
        .expect("TCP connect deadline")
        .expect("actual listener must accept the TCP handshake");
    let remaining = REFUSAL_WAIT.saturating_sub(start.elapsed());
    let mut one = [0_u8; 1];
    match tokio::time::timeout(remaining, socket.read(&mut one)).await {
        Ok(Ok(0)) => {}
        Ok(Err(error)) if error.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("full transport did not promptly refuse: {other:?}"),
    }
    assert!(start.elapsed() <= REFUSAL_WAIT);
}

fn transport_closed(error: &str) -> bool {
    error == "TCP connection closed (EOF)"
        || error.contains("Connection reset by peer")
        || error.contains("ConnectionReset")
        || error.contains("Broken pipe")
        || error.contains("BrokenPipe")
}

async fn assert_closed(peer: &mut Peer) {
    // TestClient performs replies to buffered controls. A real EOF, reset
    // or broken pipe is closure; parse errors/timeouts are NOT closure.
    let deadline = Instant::now() + REFUSAL_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "peer {} did not close", peer.entity);
        match tokio::time::timeout(remaining, peer.wire.recv_packet_timeout(remaining)).await {
            Ok(Err(error)) if transport_closed(&error) => return,
            Ok(Ok(Some(_))) => {}
            other => panic!("peer {} closure not observed: {other:?}", peer.entity),
        }
    }
}

async fn exercise(addr: SocketAddr, live: Live) {
    let mut a = ready(addr, "PoolStableA").await;
    let mut b = ready(addr, "PoolStableB").await;
    let mut churn = ready(addr, "PoolCycle0").await;
    assert_eq!(
        BTreeSet::from([a.entity, b.entity, churn.entity]).len(),
        MAX_CONNECTIONS
    );
    let mut seen_ids = BTreeSet::from([a.entity, b.entity, churn.entity]);
    for round in 0..=REUSE_ROUNDS {
        wait_packet(&mut a.wire, |raw| added(raw, churn.entity, churn.uuid)).await;
        refused(addr).await;
        let delta = (round + 1) as f64 * 0.0625;
        healthy_move(&mut a, &mut b, DVec3::new(0.5 + delta, 65.0, 0.5)).await;
        healthy_move(&mut b, &mut a, DVec3::new(0.5, 65.0, 0.5 + delta)).await;
        if round == REUSE_ROUNDS {
            break;
        }
        let departed = churn.entity;
        drop(churn);
        wait_packet(&mut a.wire, |raw| removed(raw, departed)).await;
        churn = ready(addr, &format!("PoolCycle{}", round + 1)).await;
        assert!(
            seen_ids.insert(churn.entity),
            "replacement must be a new live identity"
        );
    }
    assert_eq!(seen_ids.len(), MAX_CONNECTIONS + REUSE_ROUNDS);
    // Keep the last peer parked without polling its socket while healthy
    // peers keep exchanging actual committed movement. No claim of OS
    // send-buffer saturation; that belongs to the writer-backpressure gate.
    let stalled = Instant::now();
    for step in 1..=4 {
        healthy_move(
            &mut a,
            &mut b,
            DVec3::new(1.0 + f64::from(step) * 0.0625, 65.0, 0.5),
        )
        .await;
    }
    tokio::time::sleep(STALL).await;
    refused(addr).await; // the non-reading peer still occupies its permit
    // The listener count is collected at MetricsFinalize, not on stop.
    // Two sequential observed movements after refusal cross at least one
    // full tick boundary before asking the dedicated owner for its report.
    healthy_move(&mut a, &mut b, DVec3::new(1.3125, 65.0, 0.5)).await;
    healthy_move(&mut b, &mut a, DVec3::new(0.5, 65.0, 0.9375)).await;
    let stalled_ms = stalled.elapsed().as_millis();
    let stop_elapsed = live.stop().await;
    // Clients stay alive until actual child exit, including the nonreader.
    assert_closed(&mut a).await;
    assert_closed(&mut b).await;
    assert_closed(&mut churn).await;
    println!(
        "IO_POOL_GATE max_connections={MAX_CONNECTIONS} raw_refusal_witnesses={REFUSAL_PROBES} replacements={REUSE_ROUNDS} nonreader_ms={stalled_ms} stop_ms={} closed_live_clients=3",
        stop_elapsed.as_millis()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_bounded_io_pool_refusal_reuse_and_shutdown() {
    if let Some(world) = std::env::var_os(CHILD_WORLD) {
        run_child(&PathBuf::from(world)).await;
        return;
    }
    let scratch = Scratch::new();
    tokio::time::timeout(Duration::from_secs(60), async {
        background_capacity();
        let (live, addr) = Live::start(&scratch).await;
        exercise(addr, live).await;
    })
    .await
    .expect("bounded I/O pool gate exceeded 60s");
}
