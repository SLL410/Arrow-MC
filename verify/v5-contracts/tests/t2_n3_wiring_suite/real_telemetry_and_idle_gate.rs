//! D-035 staged engine-owner telemetry and observable publication contracts.
//! Full load completeness remains pending actual bot-goal and neighbor owners.
//! No claim of global idle O(1), allocation counts, or codec-call counts.
use super::common::shared_official_data;
use arrow_engine::{
    config::EngineConfig,
    engine::{ArrowEngine, DedicatedRunReport, EngineStopReport},
    publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient, publish_block_update},
    tick::{BacklogDepths, MemoryTelemetry, TICK_PHASE_ORDER, TickReport},
};
use arrow_game::types::{BlockPos, BlockStateId, ConnGen, PlayerId};
use arrow_protocol::{
    PacketFramer, PacketReader, ProtocolState, RawPacket,
    generated::{blocks, packet_ids::play},
    offline_player_uuid,
    packets::{
        chunk::{MAX_CHUNK_SECTION_BUFFER_BYTES, block_section_index, global_block_state_bits},
        play::BlockUpdate,
        play_s2c_world_blocks::{PaletteRules, PalettedPayload, read_combined_chunk_coords},
    },
};
use bytes::BytesMut;
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use uuid::Uuid;
use v5_contracts::TestClient;
const WAIT: Duration = Duration::from_secs(40);
const OPERATOR: &str = "D035Operator";
const CHILD_CASE: &str = "ARROW_D035_CHILD_CASE";
const CHILD_WORLD: &str = "ARROW_D035_CHILD_WORLD";
const TELEMETRY_CASE: &str = "t2_real_booted_engine_owned_telemetry_and_dedicated_tick";
const IDLE_CASE: &str = "t2_real_booted_engine_idle_tick_expensive_subpaths_silent";
const TARGET: BlockPos = BlockPos { x: 1, y: -64, z: 1 };
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-d035-{}", Uuid::new_v4()));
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
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.0).unwrap();
        } else {
            eprintln!("D035 failure evidence retained at {}", self.0.display());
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
        max_players: 4,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(OPERATOR)]),
        runtime: arrow_engine::config::RuntimeLimits {
            tick_history_capacity: std::num::NonZeroUsize::new(4096).unwrap(),
            ..arrow_engine::config::RuntimeLimits::default()
        },
        ..EngineConfig::default()
    }
}
fn assert_clean(stop: &EngineStopReport) {
    let m = stop.persistence.metrics;
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves
        ),
        (0, 0, 0)
    );
    assert_eq!(m.failed, 0);
    assert_eq!(
        (
            stop.critical_overflows,
            stop.snapshot_overflows,
            stop.sdk_command_overflows,
            stop.sdk_callback_faults
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(stop.closed_unsent_frames, 0);
}
fn assert_backlog(b: BacklogDepths) {
    assert!(
        [
            b.pending_inputs,
            b.neighbor_updates,
            b.reservations,
            b.pending_entity_spawns,
            b.pending_saves,
            b.pending_light_jobs,
            b.pending_chunk_encodes,
            b.pending_snapshot_jobs,
            b.unsaved_changes
        ]
        .iter()
        .all(Option::is_some)
    );
}
fn assert_memory(m: MemoryTelemetry) {
    assert!(
        [
            m.resident_bytes,
            m.snapshot_bytes,
            m.stale_arc_bytes,
            m.unsaved_bytes
        ]
        .iter()
        .all(Option::is_some)
    );
    assert!(
        m.resident_bytes.unwrap() > 0,
        "actual courtyard resident memory"
    );
}
fn assert_dedicated(report: &DedicatedRunReport) {
    assert_eq!(report.tick_thread_name, "arrow-tick");
    assert_ne!(report.tick_thread_name, "contract-io");
    assert_clean(&report.stop);
    let last = report
        .last_tick
        .as_ref()
        .expect("actual successful final tick");
    let summary = report.summary.as_ref().expect("actual scheduler summary");
    assert!(summary.total_recorded >= 2 && summary.history_covers_full_run);
    assert_eq!(summary.last_tick_index, Some(last.tick_index));
    assert_eq!(summary.missed_tick_indices, Some(0));
    assert_eq!(summary.non_monotonic_tick_indices, 0);
    assert_eq!(summary.phase_timings.len(), TICK_PHASE_ORDER.len());
    for phase in TICK_PHASE_ORDER {
        let timing = &summary.phase_timings[&phase];
        for sample in [&timing.wall, &timing.cpu] {
            assert_eq!(sample.observed_samples, summary.window_samples);
            assert!(sample.avg_us.is_some() && sample.p99_us.is_some() && sample.max_us.is_some());
        }
        assert!(last.phase_timings.get(&phase).is_some());
        assert!(
            last.phase_cpu_timings
                .get(&phase)
                .is_some_and(Option::is_some)
        );
    }
    assert_backlog(summary.backlog_latest);
    assert_backlog(summary.backlog_peak);
    for memory in [
        summary.memory.first,
        summary.memory.latest,
        summary.memory.peak,
    ] {
        assert_memory(memory);
    }
    assert!(
        [
            summary.memory.resident_growth_bytes,
            summary.memory.snapshot_growth_bytes,
            summary.memory.stale_arc_growth_bytes,
            summary.memory.unsaved_growth_bytes
        ]
        .iter()
        .all(Option::is_some)
    );
    let t = summary.traffic;
    assert!(
        [
            t.dropped_inputs,
            t.deferred_inputs,
            t.rejected_inputs,
            t.dropped_visual_frames,
            t.critical_overflows,
            t.abnormal_disconnects,
            t.snapshot_overflows
        ]
        .iter()
        .all(Option::is_some)
    );
    assert_eq!(summary.critical_or_snapshot_overflow, Some(false));
    let wait = summary.work_wait.expect("observed owner wait");
    if wait.samples_since_start == 0 {
        assert_eq!((wait.p99_us, wait.max_us), (None, None));
    } else {
        assert!(wait.p99_us.unwrap() <= wait.max_us.unwrap());
    }
    let lanes = last.telemetry.threads.expect("dedicated owner topology");
    // Two actual configured I/O lanes + dedicated owner + persist + bounded
    // owned Rayon pool (source configuration, not busy CPU threads).
    let rayon = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4);
    assert_eq!(lanes.active_threads, 4 + u32::try_from(rayon).unwrap());
    assert!(lanes.interval_elapsed_us > 0);
    let c = summary.completed;
    assert!(
        [
            c.processed_inputs,
            c.completed_reservations,
            c.spawned_entities,
            c.completed_saves,
            c.completed_lighting,
            c.completed_chunk_encodes
        ]
        .iter()
        .all(Option::is_some)
    );
    // Staged owner contract only: the two unavailable measures MUST NOT be
    // synthesized to turn this partial observation into a full D035 pass.
    assert_eq!(
        (c.completed_bot_goals, c.completed_neighbor_updates),
        (None, None)
    );
    assert!(summary.thread_throughput.is_none());
    assert!(!summary.complete_for_load_evaluation);
}
fn run_child(case: &str) -> bool {
    let Some(marker) = std::env::var_os(CHILD_CASE) else {
        assert!(std::env::var_os(CHILD_WORLD).is_none());
        return false;
    };
    assert_eq!(marker.to_str(), Some(case));
    let world = PathBuf::from(std::env::var_os(CHILD_WORLD).expect("paired child world"));
    assert!(world.is_absolute() && world.is_dir());
    let mutation = case == IDLE_CASE;
    std::thread::Builder::new()
        .name("contract-supervisor".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("contract-io")
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let (stop_tx, stop_rx) = oneshot::channel();
                // The parent sends an explicit line only after real TCP readiness
                // (and, for the positive control, the changed chunk frame).
                let stop = tokio::task::spawn_blocking(move || {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).unwrap();
                    assert_eq!(line.trim(), "stop");
                    stop_tx.send(()).expect("live dedicated shutdown receiver");
                });
                let report = ArrowEngine::run_dedicated_with_report(config(&world), stop_rx)
                    .await
                    .expect("real dedicated runner and clean drain");
                stop.await.unwrap();
                assert_dedicated(&report);
                if mutation {
                    let c = report.summary.as_ref().unwrap().completed;
                    assert!(c.completed_chunk_encodes.unwrap() > 0);
                    assert!(c.completed_lighting.unwrap() > 0);
                    assert!(report.stop.persistence.metrics.written > 0);
                }
            });
        })
        .unwrap()
        .join()
        .unwrap();
    true
}
struct LiveChild {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}
impl Drop for LiveChild {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl LiveChild {
    fn diagnostics(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }
    async fn start(scratch: &Scratch, case: &str) -> (Self, SocketAddr) {
        let stdout = scratch.0.join("child.out");
        let stderr = scratch.0.join("child.err");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("real_telemetry_and_idle_gate::{case}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_CASE, case)
            .env(CHILD_WORLD, scratch.world())
            .stdin(Stdio::piped())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let mut live = Self {
            child,
            stdout,
            stderr,
        };
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "{}",
                live.diagnostics()
            );
            let out = fs::read_to_string(&live.stdout).unwrap();
            if let Some(line) = out
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, addr)| addr))
            {
                let addr: SocketAddr = line.trim().parse().unwrap();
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
    async fn stop(mut self) {
        let mut stdin = self.child.stdin.take().expect("owned shutdown pipe");
        writeln!(stdin, "stop").unwrap();
        drop(stdin);
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(exit) = self.child.try_wait().unwrap() {
                break exit;
            }
            assert!(Instant::now() < deadline, "{}", self.diagnostics());
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(status.success(), "{}", self.diagnostics());
        let out = fs::read_to_string(&self.stdout).unwrap();
        for marker in ["ARROW_READY ", "ARROW_TICK_METRICS ", "ARROW_STOP "] {
            assert_eq!(out.matches(marker).count(), 1, "{out}");
        }
        assert!(
            out.contains("1 passed") && out.contains("0 failed"),
            "{out}"
        );
    }
}
async fn next_packet(client: &mut TestClient, deadline: Instant) -> RawPacket {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "real TCP packet deadline");
        if let Some(raw) = client
            .recv_packet_timeout(remaining.min(Duration::from_millis(250)))
            .await
            .unwrap()
        {
            assert_ne!(raw.id, play::clientbound::DISCONNECT);
            return raw;
        }
    }
}
async fn ready_peer(addr: SocketAddr) -> TestClient {
    let mut client = tokio::time::timeout(WAIT, TestClient::connect_and_login(addr, OPERATOR))
        .await
        .expect("real TCP login deadline")
        .unwrap();
    let deadline = Instant::now() + WAIT;
    let mut seen = BTreeSet::new();
    let mut positioned = false;
    while seen.len() < 9 || !positioned {
        let raw = next_packet(&mut client, deadline).await;
        positioned |= raw.id == play::clientbound::PLAYER_POSITION;
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            seen.insert(read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap());
        }
    }
    assert_eq!(
        seen,
        (-1..=1)
            .flat_map(|x| (-1..=1).map(move |z| (x, z)))
            .collect()
    );
    client.send_player_loaded().await.unwrap();
    client
}
fn bottom_state(raw: &RawPacket) -> Option<i32> {
    if raw.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
        return None;
    }
    let mut r = PacketReader::new(&raw.payload);
    if read_combined_chunk_coords(&mut r).unwrap() != (0, 0) {
        return None;
    }
    let maps = usize::try_from(r.read_varint().unwrap()).unwrap();
    assert!(maps <= 64);
    for _ in 0..maps {
        r.read_varint().unwrap();
        let words = usize::try_from(r.read_varint().unwrap()).unwrap();
        assert!(words <= 4096);
        r.read_bytes(words * 8).unwrap();
    }
    let n = usize::try_from(r.read_varint().unwrap()).unwrap();
    assert!(n <= MAX_CHUNK_SECTION_BUFFER_BYTES);
    let mut section = PacketReader::new(r.read_bytes(n).unwrap());
    for _ in 0..2 {
        assert!((0..=4096).contains(&section.read_i16().unwrap()));
    }
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    let palette = PalettedPayload::read(&mut section, rules, &|id| {
        blocks::block_state_info(id).is_some()
    })
    .unwrap();
    let index = block_section_index(1, 0, 1);
    let read = |bits: u8, words: &[u64]| {
        let bits = usize::from(bits);
        let per_word = 64 / bits;
        ((words[index / per_word] >> ((index % per_word) * bits)) & ((1u64 << bits) - 1)) as i32
    };
    Some(match palette {
        PalettedPayload::Single(id) => id,
        PalettedPayload::Indirect {
            bits,
            palette,
            words,
        } => palette[read(bits, &words) as usize],
        PalettedPayload::Global { bits, words } => read(bits, &words),
    })
}
fn idle(tick: &TickReport) -> bool {
    let c = tick.telemetry.completed;
    let b = tick.telemetry.backlog;
    [
        c.processed_inputs,
        c.completed_lighting,
        c.completed_chunk_encodes,
        c.completed_saves,
        b.pending_inputs,
        b.pending_light_jobs,
        b.pending_chunk_encodes,
        b.pending_saves,
        b.unsaved_changes,
    ]
    .iter()
    .all(|value| *value == Some(0))
}
#[tokio::test]
async fn t2_real_booted_engine_owned_telemetry_and_dedicated_tick() {
    if run_child(TELEMETRY_CASE) {
        return;
    }
    let scratch = Scratch::new();
    let (live, addr) = LiveChild::start(&scratch, TELEMETRY_CASE).await;
    let peer = ready_peer(addr).await;
    drop(peer);
    live.stop().await;
}
#[tokio::test]
async fn t2_real_booted_engine_idle_tick_expensive_subpaths_silent() {
    if run_child(IDLE_CASE) {
        return;
    }
    let scratch = Scratch::new();
    let official = shared_official_data();
    let mut engine = ArrowEngine::boot(config(&scratch.world())).await.unwrap();
    let before = engine
        .world_block_state(TARGET)
        .expect("actual restored courtyard state");
    // Real settled idle work, not a load/allocator benchmark.
    let mut max_us = 0;
    for _ in 0..20 {
        let tick = engine.step_one_tick().unwrap();
        assert!(
            idle(&tick),
            "unexpected expensive completed/pending work: {tick:?}"
        );
        assert_eq!(engine.world_block_state(TARGET), Some(before));
        max_us = max_us.max(tick.duration_us);
    }
    println!(
        "D035_IDLE_OBSERVED ticks=20 max_us={max_us} (no visit/alloc/effect/drop counter claim)"
    );
    assert_clean(&engine.shutdown().await.unwrap());
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let name = if before == stone {
        "minecraft:dirt"
    } else {
        "minecraft:stone"
    };
    let expected = official.block_state_by_name(name).unwrap();
    assert_ne!(before, expected);
    let (live, addr) = LiveChild::start(&scratch, IDLE_CASE).await;
    let mut peer = ready_peer(addr).await;
    peer.send_command(&format!("setblock 1 -64 1 {name}"))
        .await
        .unwrap();
    let deadline = Instant::now() + WAIT;
    let mut update_seen = false;
    let mut rebaked = false;
    while !update_seen || !rebaked {
        let raw = next_packet(&mut peer, deadline).await;
        if raw.id == play::clientbound::BLOCK_UPDATE {
            let mut r = PacketReader::new(&raw.payload);
            let update = BlockUpdate::decode(&mut r).unwrap();
            assert!(r.is_empty());
            update_seen |= update.pos == arrow_protocol::BlockPos::new(1, -64, 1)
                && u32::try_from(update.block_state_id).ok() == Some(expected.0);
        }
        rebaked |= bottom_state(&raw) == Some(i32::try_from(expected.0).unwrap());
    }
    drop(peer);
    live.stop().await;
    let restarted = ArrowEngine::boot(config(&scratch.world())).await.unwrap();
    assert_eq!(
        restarted.world_block_state(TARGET),
        Some(expected),
        "actual durable restart"
    );
    assert_clean(&restarted.shutdown().await.unwrap());
}
#[derive(Default)]
struct Captured(Vec<(PlayerId, ConnGen, OutboundFrame)>);
impl PublishSink for Captured {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        self.0.extend(
            frames
                .iter()
                .cloned()
                .map(|frame| (player, generation, frame)),
        );
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}
#[tokio::test]
async fn t2_real_shared_frame_pointer_reuse_across_viewers() {
    let state: BlockStateId = shared_official_data()
        .block_state_by_name("minecraft:stone")
        .unwrap();
    let packet = BlockUpdate {
        pos: arrow_protocol::BlockPos::new(1, -64, 1),
        block_state_id: i32::try_from(state.0).unwrap(),
    };
    for profile in [None, Some(1)] {
        let recipients = (1..=12)
            .map(|id| Recipient {
                player: PlayerId(id),
                conn_gen: ConnGen(id + 20),
                compression_threshold: profile,
                protocol_state: ProtocolState::Play,
            })
            .collect::<Vec<_>>();
        let mut sink = Captured::default();
        let report = publish_block_update(&mut sink, &recipients, &packet).unwrap();
        assert_eq!(report.queued_frames, recipients.len());
        assert_eq!(report.dropped_visual_frames, 0);
        assert!(report.pending.is_empty() && report.unavailable.is_empty());
        assert_eq!(sink.0.len(), recipients.len());
        let reference = sink.0[0].2.packet().as_bytes();
        assert!(!reference.is_empty());
        for ((id, generation, frame), recipient) in sink.0.iter().zip(&recipients) {
            assert_eq!((*id, *generation), (recipient.player, recipient.conn_gen));
            assert!(matches!(frame, OutboundFrame::Critical(_)));
            let bytes = frame.packet().as_bytes();
            assert!(std::ptr::eq(bytes.as_ptr(), reference.as_ptr()));
            assert_eq!(bytes.len(), reference.len());
            assert_eq!(bytes, reference);
        }
        if profile.is_some() {
            let mut r = PacketReader::new(reference);
            assert!(r.read_varint().unwrap() > 0 && r.read_varint().unwrap() > 0);
        }
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(profile);
        let mut wire = BytesMut::from(reference);
        let decoded = framer.try_decode_frame(&mut wire).unwrap().unwrap();
        assert!(wire.is_empty());
        assert_eq!(decoded.id, play::clientbound::BLOCK_UPDATE);
        let mut reader = PacketReader::new(&decoded.payload);
        let actual = BlockUpdate::decode(&mut reader).unwrap();
        assert!(reader.is_empty());
        assert_eq!(
            (actual.pos, actual.block_state_id),
            (packet.pos, packet.block_state_id)
        );
    }
}
