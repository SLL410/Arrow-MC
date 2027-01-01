//! Independent D-035 single tick driver contracts.
//! A real server process with a connected player is frozen by the kernel, so
//! the driver sees a real stall without any test hook in the engine. Linux
//! only: the thread census reads /proc and the stall uses SIGSTOP/SIGCONT.
use arrow_engine::{
    config::{EngineConfig, RuntimeLimits},
    engine::ArrowEngine,
    tick::{
        TICK_BUDGET_US, TickHooks, TickPhase, TickPhaseError, TickPhaseHook, TickScheduler,
        TickTelemetry,
    },
};
use arrow_protocol::generated::packet_ids::play;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use uuid::Uuid;
use v5_contracts::TestClient;

const CASE: &str = "tick_driver_gate::t2_one_tick_thread_resumes_after_a_stall_without_catch_up";
const CHILD_WORLD: &str = "ARROW_N3_TICK_DRIVER_CHILD_WORLD";
const PLAYER: &str = "TickDriverGate";
const WAIT: Duration = Duration::from_secs(30);
const PERIOD: Duration = Duration::from_millis(50);
const STALL: Duration = Duration::from_millis(1_500);
/// Long enough after the stall for a catch-up burst to show up in the count.
const AFTER: Duration = Duration::from_secs(3);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-tick-driver-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("world")).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("scratch cleanup: {error}");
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
        max_players: 2,
        view_distance: 2,
        runtime: RuntimeLimits {
            tick_history_capacity: NonZeroUsize::new(4096).unwrap(),
            ..RuntimeLimits::default()
        },
        ..EngineConfig::default()
    }
}

/// Server half: the normal dedicated driver, stopped by one line on stdin.
async fn run_child() -> bool {
    let Some(world) = std::env::var_os(CHILD_WORLD) else {
        return false;
    };
    let world = PathBuf::from(world);
    assert!(world.is_absolute() && world.is_dir());
    let (stop_tx, stop_rx) = oneshot::channel();
    let stop = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "stop");
        stop_tx.send(()).unwrap();
    });
    let report = ArrowEngine::run_dedicated_with_report(config(&world), stop_rx)
        .await
        .unwrap();
    stop.await.unwrap();
    println!(
        "ARROW_DRIVER {}",
        json!({
            "thread": report.tick_thread_name,
            "summary": report.summary.expect("dedicated tick summary"),
            "last_tick": report.last_tick.expect("dedicated last tick").tick_index,
        })
    );
    true
}

struct Live {
    child: Child,
    log: PathBuf,
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // SIGKILL also ends a process that is still stopped.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Live {
    async fn start(root: &Path) -> (Self, SocketAddr) {
        let log = root.join("server.out");
        let out = fs::File::create_new(&log).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, root.join("world"))
            .stdin(Stdio::piped())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let mut live = Self { child, log };
        let deadline = Instant::now() + WAIT;
        loop {
            let text = fs::read_to_string(&live.log).unwrap();
            assert!(live.child.try_wait().unwrap().is_none(), "{text}");
            if let Some((_, addr)) = text
                .lines()
                .find_map(|line| line.split_once("ARROW_READY "))
            {
                return (live, addr.trim().parse().unwrap());
            }
            assert!(Instant::now() < deadline, "ready timeout: {text}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn signal(&self, name: &str) {
        assert!(
            Command::new("/bin/kill")
                .args([name, "--", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
    }

    /// Kernel view of the process: every thread named like the tick owner.
    fn tick_threads(&self) -> Vec<u32> {
        fs::read_dir(format!("/proc/{}/task", self.child.id()))
            .unwrap()
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = fs::read_to_string(entry.path().join("comm")).ok()?;
                (name.trim() == "arrow-tick").then(|| entry.file_name())
            })
            .map(|id| id.to_str().unwrap().parse().unwrap())
            .collect()
    }

    /// Freeze every thread, and prove the kernel really stopped the process.
    async fn stall(&self) -> Duration {
        let began = Instant::now();
        self.signal("-STOP");
        tokio::time::sleep(STALL).await;
        let status = fs::read_to_string(format!("/proc/{}/status", self.child.id())).unwrap();
        let state = status
            .lines()
            .find_map(|line| line.strip_prefix("State:"))
            .unwrap();
        assert!(state.trim_start().starts_with('T'), "not stopped: {state}");
        let frozen = began.elapsed();
        self.signal("-CONT");
        frozen
    }

    async fn stop(mut self) -> Value {
        writeln!(self.child.stdin.take().unwrap(), "stop").unwrap();
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "stop timeout");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let text = fs::read_to_string(&self.log).unwrap();
        assert!(status.success(), "{text}");
        let (_, report) = text
            .lines()
            .find_map(|line| line.split_once("ARROW_DRIVER "))
            .expect("driver report");
        serde_json::from_str(report).unwrap()
    }
}

/// Join as a normal client does: loaded only after position and terrain.
async fn join(addr: SocketAddr) -> TestClient {
    let mut client = TestClient::connect_and_login(addr, PLAYER).await.unwrap();
    let deadline = Instant::now() + WAIT;
    let (mut positioned, mut terrain) = (false, false);
    while !(positioned && terrain) {
        assert!(Instant::now() < deadline, "position or terrain missing");
        if let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        {
            assert_ne!(raw.id, play::clientbound::DISCONNECT);
            positioned |= raw.id == play::clientbound::PLAYER_POSITION;
            terrain |= raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT;
        }
    }
    client.send_player_loaded().await.unwrap();
    client
}

/// One chat line sent by the player must come back from the running engine.
async fn echo(client: &mut TestClient, marker: &str) {
    client.send_chat(marker).await.unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "chat {marker} never returned");
        let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        assert_ne!(raw.id, play::clientbound::DISCONNECT);
        if raw.id == play::clientbound::SYSTEM_CHAT
            && raw
                .payload
                .windows(marker.len())
                .any(|bytes| bytes == marker.as_bytes())
        {
            return;
        }
    }
}

fn whole_ticks(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis() / PERIOD.as_millis()).unwrap()
}

#[tokio::test]
async fn t2_one_tick_thread_resumes_after_a_stall_without_catch_up() {
    if run_child().await {
        return;
    }
    let root = Scratch::new();
    let (live, addr) = Live::start(&root.0).await;
    let ready = Instant::now();
    let before = live.tick_threads();
    assert_eq!(before.len(), 1, "exactly one tick thread");

    let mut client = join(addr).await;
    echo(&mut client, "driver-before-stall").await;
    let frozen = live.stall().await;
    echo(&mut client, "driver-after-stall").await;
    assert_eq!(live.tick_threads(), before, "tick owner changed");

    let until = Instant::now() + AFTER;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        if let Some(raw) = client.recv_packet_timeout(left).await.unwrap() {
            assert_ne!(raw.id, play::clientbound::DISCONNECT);
        }
    }
    echo(&mut client, "driver-before-stop").await;
    assert_eq!(live.tick_threads(), before, "tick owner changed");
    let running = ready.elapsed().checked_sub(frozen).unwrap();
    drop(client);
    let report = live.stop().await;

    assert_eq!(report["thread"], "arrow-tick");
    let summary = &report["summary"];
    let count = summary["total_recorded"].as_u64().unwrap();
    // The index is the game clock: no index is dropped or repeated by a stall.
    assert_eq!(summary["first_tick_index"], 1);
    assert_eq!(summary["last_tick_index"], count);
    assert_eq!(report["last_tick"], count);
    assert_eq!(summary["missed_tick_indices"], 0);
    assert_eq!(summary["non_monotonic_tick_indices"], 0);
    // At most one tick per 50 ms of running time. A second driver would double
    // the count, and catching up would add the stall's 30 ticks. The margin
    // covers the ready poll, process stop and one tick on either side of it.
    let expected = whole_ticks(running);
    let margin = whole_ticks(STALL) / 3;
    assert!(
        count <= expected + margin,
        "{count} ticks in {running:?}, at most {expected}+{margin} without catch-up"
    );
    // A busy host may lose boundaries, but the driver must have kept running.
    assert!(
        count >= expected / 2,
        "{count} ticks in {running:?}, expected about {expected}"
    );
    // Every over-budget tick is in one account: total, window and rows agree.
    let skipped = summary["skipped_ticks"].as_u64().unwrap();
    assert_eq!(summary["window_skipped_ticks"], skipped);
    assert_eq!(summary["retained_overrun_count"], skipped);
    let rows = summary["retained_overrun_ticks"].as_array().unwrap();
    let omitted = summary["omitted_overrun_count"].as_u64().unwrap();
    assert_eq!(u64::try_from(rows.len()).unwrap() + omitted, skipped);
    assert!(
        rows.iter()
            .all(|row| row["duration_us"].as_u64().unwrap() > TICK_BUDGET_US)
    );
    eprintln!("tick driver: {count} ticks, {expected} expected, {frozen:?} frozen, {skipped} over");
}

/// Only tick `SLOW` spends real time over the 50 ms budget.
struct OneSlowTick {
    tick: u64,
}
const SLOW: u64 = 3;
impl TickPhaseHook for OneSlowTick {
    fn run_phase(&mut self, phase: TickPhase) -> Result<Option<u64>, TickPhaseError> {
        if self.tick == SLOW && phase == TickPhase::EffectTick {
            std::thread::sleep(Duration::from_millis(60));
        }
        Ok(None)
    }
}
impl TickHooks for OneSlowTick {
    fn sample_telemetry(&mut self, _tick_index: u64) -> TickTelemetry {
        TickTelemetry::default()
    }
}

#[test]
fn t2_every_overrun_account_names_the_same_slow_tick() {
    let mut scheduler = TickScheduler::new(NonZeroUsize::new(16).unwrap());
    let mut over = Vec::new();
    for tick in 1..=6 {
        let report = scheduler.run_tick(tick, &mut OneSlowTick { tick }).unwrap();
        if report.over_budget() {
            over.push(tick);
        }
    }
    assert!(over.contains(&SLOW), "the 60 ms tick is over budget");
    let metrics = scheduler.metrics();
    let summary = metrics.export_report();
    // A paused host could push another tick over; the accounts still agree.
    let count = u64::try_from(over.len()).unwrap();
    assert_eq!(metrics.tick_count(), 6);
    assert_eq!(metrics.overrun_count(), count);
    assert_eq!(summary.skipped_ticks, count);
    assert_eq!(summary.window_skipped_ticks, over.len());
    assert_eq!(summary.retained_overrun_count, over.len());
    assert_eq!(summary.omitted_overrun_count, 0);
    assert_eq!(summary.missed_tick_indices, Some(0));
    let mut rows = summary
        .retained_overrun_ticks
        .iter()
        .map(|row| row.tick_index)
        .collect::<Vec<_>>();
    rows.sort_unstable();
    assert_eq!(rows, over);
}
