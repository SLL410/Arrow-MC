//! R-587: real TCP view tracking with the fixed nine-chunk N3 courtyard.
//! The existing tracking/ACK gate proves departure and pacing; this gate
//! uniquely observes a committed edit while a second peer has forgotten the
//! chunk, then its current voxel in the one-time returned chunk image.
//! Accepted unloaded player centres are exercised, not terrain generation.
use super::common::shared_official_data;
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
};
use arrow_protocol::{
    BlockPos, PacketReader, RawPacket,
    generated::{blocks, packet_ids::play},
    nbt::NbtTag,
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
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(30);
const CHILD_WORLD: &str = "ARROW_N3_CHUNK_VIEW_GATE_WORLD";
const CASE: &str = "chunk_view_gate::t2_live_chunk_view_reentry_streams_out_of_view_edit_once";
const VIEWER: &str = "ViewGatePeer";
const EDITOR: &str = "ViewGateEditor";
type Coord = (i32, i32);
const TARGET: Coord = (-1, 0);
const EDIT: BlockPos = BlockPos::new(-8, 63, 4);
const START: DVec3 = DVec3::new(0.5, 65.0, 0.5);

fn catalog() -> BTreeSet<Coord> {
    (-1..=1)
        .flat_map(|x| (-1..=1).map(move |z| (x, z)))
        .collect()
}

fn departing() -> BTreeSet<Coord> {
    (-1..=1).map(|z| (-1, z)).collect()
}

async fn run_child() -> bool {
    let Some(path) = std::env::var_os(CHILD_WORLD) else {
        return false;
    };
    let world = PathBuf::from(path);
    assert!(world.is_absolute() && world.is_dir());
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: world.clone(),
        plugins_dir: world.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        max_players: 2,
        view_distance: 2,
        storage_format: WorldStorageFormat::ArwV2Wal,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(EDITOR)]),
        ..EngineConfig::default()
    };
    let (stop_tx, stop_rx) = oneshot::channel();
    let supervisor = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "stop");
        stop_tx.send(()).expect("actual engine stop owner");
    });
    let report = ArrowEngine::run_dedicated_with_report(config, stop_rx)
        .await
        .expect("real engine run and graceful drain");
    supervisor.await.unwrap();
    assert_eq!(report.tick_thread_name, "arrow-tick");
    let m = report.stop.persistence.metrics;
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
            report.stop.critical_overflows,
            report.stop.snapshot_overflows,
            report.stop.sdk_command_overflows,
            report.stop.sdk_callback_faults,
        ),
        (0, 0, 0, 0)
    );
    true
}

struct Live {
    child: Child,
    scratch: PathBuf,
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Err(error) = fs::remove_dir_all(&self.scratch) {
            eprintln!("owned chunk view scratch cleanup: {error}");
        }
    }
}
impl Live {
    fn diagnostic(&self) -> String {
        format!(
            "{}\n{}",
            fs::read_to_string(self.scratch.join("out")).unwrap_or_default(),
            fs::read_to_string(self.scratch.join("err")).unwrap_or_default(),
        )
    }

    async fn start() -> (Self, SocketAddr) {
        let scratch = std::env::temp_dir().join(format!("arrow-chunk-view-{}", Uuid::new_v4()));
        fs::create_dir(&scratch).unwrap();
        let world = scratch.join("world");
        fs::create_dir(&world).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, &world)
            .stdin(Stdio::piped())
            .stdout(fs::File::create(scratch.join("out")).unwrap())
            .stderr(fs::File::create(scratch.join("err")).unwrap())
            .spawn()
            .unwrap();
        let mut live = Self { child, scratch };
        let addr = timeout(Duration::from_secs(60), async {
            loop {
                assert!(
                    live.child.try_wait().unwrap().is_none(),
                    "{}",
                    live.diagnostic()
                );
                if let Some(value) = fs::read_to_string(live.scratch.join("out"))
                    .unwrap()
                    .lines()
                    .find_map(|line| line.split_once("ARROW_READY ").map(|(_, value)| value))
                {
                    return value.trim().parse::<SocketAddr>().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("actual engine readiness");
        assert!(addr.ip().is_loopback() && addr.port() != 0);
        (live, addr)
    }

    async fn stop(mut self) {
        let mut stdin = self.child.stdin.take().unwrap();
        writeln!(stdin, "stop").unwrap();
        drop(stdin);
        let status = timeout(WAIT, async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("actual child shutdown");
        assert!(status.success(), "{}", self.diagnostic());
        assert_eq!(self.diagnostic().matches("ARROW_STOP ").count(), 1);
    }
}

fn coord(raw: &RawPacket) -> Coord {
    read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap()
}

fn bounded(n: i32, max: usize) -> usize {
    let n = usize::try_from(n).unwrap();
    assert!(n <= max);
    n
}

fn packed_at(bits: u8, words: &[u64], index: usize) -> usize {
    let width = usize::from(bits);
    let per = 64 / width;
    ((words[index / per] >> ((index % per) * width)) & ((1u64 << bits) - 1)) as usize
}

/// Parse the maintained protocol palette codec, not an inferred block delta.
/// This actual courtyard has uniform plains biomes and no block entities.
fn edited_voxel(raw: &RawPacket) -> i32 {
    assert_eq!(raw.id, play::clientbound::LEVEL_CHUNK_WITH_LIGHT);
    let mut r = PacketReader::new(&raw.payload);
    assert_eq!(read_combined_chunk_coords(&mut r).unwrap(), TARGET);
    for _ in 0..bounded(r.read_varint().unwrap(), 64) {
        r.read_varint().unwrap();
        let longs = bounded(r.read_varint().unwrap(), 4096);
        r.read_bytes(longs * 8).unwrap();
    }
    let len = bounded(r.read_varint().unwrap(), MAX_CHUNK_SECTION_BUFFER_BYTES);
    let mut sections = PacketReader::new(r.read_bytes(len).unwrap());
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    let plains =
        i32::try_from(shared_official_data().biome_id("minecraft:plains").unwrap()).unwrap();
    let target_section = usize::try_from((EDIT.y - DEFAULT_MIN_Y).div_euclid(16)).unwrap();
    let index = block_section_index(
        EDIT.x.rem_euclid(16) as usize,
        EDIT.y.rem_euclid(16) as usize,
        EDIT.z.rem_euclid(16) as usize,
    );
    let mut found = None;
    for section in 0..DEFAULT_SECTION_COUNT {
        for _ in 0..2 {
            assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        }
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .unwrap();
        if section == target_section {
            found = Some(match palette {
                PalettedPayload::Single(id) => id,
                PalettedPayload::Indirect {
                    bits,
                    palette,
                    words,
                } => palette[packed_at(bits, &words, index)],
                PalettedPayload::Global { bits, words } => {
                    i32::try_from(packed_at(bits, &words, index)).unwrap()
                }
            });
        }
        assert_eq!(sections.read_u8().unwrap(), 0, "courtyard single biome");
        assert_eq!(sections.read_varint().unwrap(), plains);
    }
    assert!(sections.is_empty());
    assert_eq!(
        r.read_varint().unwrap(),
        0,
        "no block entities in edited chunk"
    );
    let profile = LightProfile {
        section_min_y: -4,
        section_count: 24,
        has_sky: true,
    };
    LightUpdateData::read_data(&mut r, profile)
        .unwrap()
        .validate_initial_full(profile)
        .unwrap();
    assert!(r.is_empty());
    found.expect("actual target voxel in current chunk section")
}

#[derive(Debug, PartialEq, Eq)]
enum ViewEvent {
    Center(Coord),
    Forget(Coord),
    Batch(Vec<Coord>),
}

struct ViewPeer {
    client: TestClient,
    center: Option<Coord>,
    held: BTreeSet<Coord>,
    batch: Option<Vec<Coord>>,
    events: Vec<ViewEvent>,
    voxel: Option<i32>,
}

impl ViewPeer {
    fn observe(&mut self, raw: &RawPacket) {
        let mut r = PacketReader::new(&raw.payload);
        match raw.id {
            play::clientbound::DISCONNECT => panic!("unexpected Play disconnect"),
            play::clientbound::SET_CHUNK_CACHE_CENTER => {
                let center = (r.read_varint().unwrap(), r.read_varint().unwrap());
                assert!(r.is_empty());
                assert_ne!(self.center, Some(center), "duplicate centre");
                self.center = Some(center);
                self.events.push(ViewEvent::Center(center));
            }
            play::clientbound::FORGET_LEVEL_CHUNK => {
                let packed = r.read_i64().unwrap();
                let pos = (packed as i32, (packed >> 32) as i32);
                assert!(r.is_empty() && self.batch.is_none());
                assert!(self.held.remove(&pos), "forgot unheld chunk {pos:?}");
                if pos == TARGET {
                    self.voxel = None;
                }
                self.events.push(ViewEvent::Forget(pos));
            }
            play::clientbound::CHUNK_BATCH_START => {
                assert!(r.is_empty() && self.batch.is_none());
                self.batch = Some(Vec::new());
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let pos = coord(raw);
                assert!(catalog().contains(&pos), "unloaded chunk emitted: {pos:?}");
                let batch = self.batch.as_mut().expect("terrain outside batch");
                assert!(self.held.insert(pos), "resent retained chunk {pos:?}");
                batch.push(pos);
                if pos == TARGET {
                    self.voxel = Some(edited_voxel(raw));
                }
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                let batch = self.batch.take().expect("batch finish without start");
                assert_eq!(bounded(r.read_varint().unwrap(), 9), batch.len());
                assert!(r.is_empty() && !batch.is_empty());
                // TestClient returned this actual frame only after writing
                // its real ChunkBatchReceived(8.0) response to TCP.
                self.events.push(ViewEvent::Batch(batch));
            }
            play::clientbound::BLOCK_UPDATE => {
                let change = BlockUpdate::decode(&mut r).unwrap();
                assert!(r.is_empty());
                if change.pos == EDIT {
                    assert!(
                        self.held.contains(&TARGET),
                        "out-of-view block delta leaked"
                    );
                }
            }
            _ => {}
        }
    }

    async fn receive(&mut self, duration: Duration) -> Option<RawPacket> {
        let packet = self.client.recv_packet_timeout(duration).await.unwrap()?;
        self.observe(&packet);
        Some(packet)
    }

    async fn wait_for(&mut self, why: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(Instant::now() < deadline, "{why}: {:?}", self.events);
            self.receive(Duration::from_millis(100)).await;
        }
    }

    async fn fence(&mut self, name: &str, marker: &str) {
        self.client.send_chat(marker).await.unwrap();
        let expected = NbtTag::text_literal(format!("<{name}> {marker}"));
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "actual chat fence {marker}");
            let Some(raw) = self.receive(Duration::from_millis(100)).await else {
                continue;
            };
            if raw.id == play::clientbound::SYSTEM_CHAT {
                let mut r = PacketReader::new(&raw.payload);
                let text = NbtTag::decode_network(&mut r).unwrap();
                let overlay = r.read_bool().unwrap();
                assert!(r.is_empty());
                if !overlay && text == expected {
                    return;
                }
            }
        }
    }

    async fn join(addr: SocketAddr, name: &str) -> Self {
        let mut peer = Self {
            client: TestClient::connect_and_login(addr, name).await.unwrap(),
            center: None,
            held: BTreeSet::new(),
            batch: None,
            events: Vec::new(),
            voxel: None,
        };
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "actual initial position");
            let Some(raw) = peer.receive(Duration::from_millis(100)).await else {
                continue;
            };
            if raw.id == play::clientbound::PLAYER_POSITION {
                let mut r = PacketReader::new(&raw.payload);
                r.read_varint().unwrap();
                assert_eq!(r.read_dvec3().unwrap(), START);
                r.read_dvec3().unwrap();
                r.read_f32().unwrap();
                r.read_f32().unwrap();
                r.read_i32().unwrap();
                assert!(r.is_empty());
                break;
            }
        }
        assert_eq!(peer.center, Some((0, 0)));
        assert_eq!(peer.held, catalog());
        assert!(peer.batch.is_none());
        assert_eq!(
            peer.events,
            [
                ViewEvent::Center((0, 0)),
                ViewEvent::Batch(catalog().into_iter().collect()),
            ],
        );
        peer.client.send_player_loaded().await.unwrap();
        peer.fence(name, "view-initial-ready").await;
        assert_eq!(peer.events.len(), 2);
        peer
    }

    async fn steps(&mut self, xs: &[f64]) {
        for &x in xs {
            self.client
                .send_move(DVec3::new(x, START.y, START.z), 0.0, 0.0, false)
                .await
                .unwrap();
        }
    }
}

async fn edit_while_absent(editor: &mut TestClient, viewer: &mut ViewPeer, expected: i32) {
    assert!(!viewer.held.contains(&TARGET) && viewer.voxel.is_none());
    let before = viewer.events.len();
    editor
        .send_command(&format!(
            "setblock {} {} {} minecraft:dirt",
            EDIT.x, EDIT.y, EDIT.z
        ))
        .await
        .unwrap();
    let mut block_update = false;
    let mut edited_image = false;
    let deadline = Instant::now() + WAIT;
    while !block_update || !edited_image {
        assert!(
            Instant::now() < deadline,
            "editor must see committed update and current baked image"
        );
        if let Some(raw) = editor
            .recv_packet_timeout(Duration::from_millis(100))
            .await
            .unwrap()
        {
            assert_ne!(raw.id, play::clientbound::DISCONNECT);
            if raw.id == play::clientbound::BLOCK_UPDATE {
                let mut r = PacketReader::new(&raw.payload);
                let update = BlockUpdate::decode(&mut r).unwrap();
                assert!(r.is_empty());
                if update.pos == EDIT {
                    assert_eq!(update.block_state_id, expected);
                    block_update = true;
                }
            }
            if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT && coord(&raw) == TARGET {
                assert_eq!(edited_voxel(&raw), expected);
                edited_image = true;
            }
        }
        viewer.receive(Duration::from_millis(20)).await;
        assert_eq!(
            viewer.events.len(),
            before,
            "viewer received unexpected terrain while absent"
        );
    }
    viewer.fence(VIEWER, "view-edit-committed").await;
    assert_eq!(viewer.events.len(), before);
    assert!(!viewer.held.contains(&TARGET) && viewer.voxel.is_none());
}

fn verify_return(events: &[ViewEvent], expected: &BTreeSet<Coord>) {
    assert_eq!(events.first(), Some(&ViewEvent::Center((1, 0))));
    let mut received = BTreeSet::new();
    for event in &events[1..] {
        let ViewEvent::Batch(batch) = event else {
            panic!("unexpected return event {event:?}");
        };
        for &pos in batch {
            assert!(expected.contains(&pos) && received.insert(pos));
        }
    }
    assert_eq!(&received, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_live_chunk_view_reentry_streams_out_of_view_edit_once() {
    if run_child().await {
        return;
    }
    let (live, addr) = Live::start().await;
    let mut viewer = ViewPeer::join(addr, VIEWER).await;
    let mut editor = ViewPeer::join(addr, EDITOR).await.client;
    let old = blocks::default_state_id("minecraft:stone").unwrap();
    let edited = blocks::default_state_id("minecraft:dirt").unwrap();
    assert_ne!(old, edited);
    // The actual courtyard at y=63 uses solid stone; an opaque-to-opaque
    // replacement leaves neighboring light/heightmap unchanged.
    assert_eq!(viewer.voxel, Some(old));

    let start = viewer.events.len();
    viewer.steps(&[8.5, 16.5]).await;
    viewer
        .wait_for("cross into loaded centre 1", |p| p.center == Some((1, 0)))
        .await;
    viewer.fence(VIEWER, "view-loaded-border").await;
    assert_eq!(viewer.events[start..], [ViewEvent::Center((1, 0))]);
    assert_eq!(viewer.held, catalog());

    let start = viewer.events.len();
    let removed = departing();
    let retained = catalog()
        .difference(&removed)
        .copied()
        .collect::<BTreeSet<_>>();
    // R-587: existing ordinary movement accepts this unloaded centre;
    // the player remains connected and the loaded-catalog view shrinks.
    viewer.steps(&[24.5, 32.5]).await;
    viewer
        .wait_for("depart exact west column", |p| {
            p.center == Some((2, 0)) && p.held == retained && p.batch.is_none()
        })
        .await;
    viewer.fence(VIEWER, "view-departed").await;
    assert_eq!(
        viewer.events[start..],
        std::iter::once(ViewEvent::Center((2, 0)))
            .chain(removed.iter().copied().map(ViewEvent::Forget))
            .collect::<Vec<_>>(),
    );
    assert_eq!(viewer.voxel, None);
    edit_while_absent(&mut editor, &mut viewer, edited).await;

    let start = viewer.events.len();
    viewer.steps(&[24.5]).await;
    viewer
        .wait_for("return exact forgotten column", |p| {
            p.center == Some((1, 0)) && p.held == catalog() && p.batch.is_none()
        })
        .await;
    viewer.fence(VIEWER, "view-reentered").await;
    verify_return(&viewer.events[start..], &removed);
    assert_eq!(
        viewer.voxel,
        Some(edited),
        "fresh re-entry voxel, not pre-edit cached image"
    );

    let start = viewer.events.len();
    viewer.steps(&[16.5, 8.5, 0.5]).await;
    viewer
        .wait_for("return to initial centre", |p| p.center == Some((0, 0)))
        .await;
    viewer.fence(VIEWER, "view-finished").await;
    assert_eq!(viewer.events[start..], [ViewEvent::Center((0, 0))]);
    assert_eq!(viewer.held, catalog());
    drop(viewer);
    drop(editor);
    live.stop().await;
}
