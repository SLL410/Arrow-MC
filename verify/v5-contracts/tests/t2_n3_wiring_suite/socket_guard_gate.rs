//! Real TCP socket guards and per-generation chunk feedback, with actual
//! engine startup, owner dispatch, and durable shutdown. Delays alone are
//! never accepted as a successful rejection.
use arrow_engine::{
    config::EngineConfig,
    engine::ArrowEngine,
    persist::{
        PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent, PersistHandle, PersistKey,
        PersistRecord, PlayerSaveRecord,
    },
};
use arrow_game::types::{GameMode, Rotation, SaveGen, Vec3d};
use arrow_protocol::{
    Flate2Compressor, PacketFramer, PacketReader, ProtocolResult, RawPacket, ServerboundPacket,
    generated::packet_ids::{configuration, login, play},
    nbt::NbtTag,
    offline_player_uuid,
    packets::{
        config::{ClientInformation, ConfigurationAcknowledged, SelectKnownPacksC2S},
        handshake::{Intention, IntentionNextState},
        login::{LoginAcknowledged, LoginCompression, LoginDisconnect, LoginFinished, LoginHello},
        play::{
            AcceptTeleportation, ChatCommand, ChunkBatchReceived, MovePlayerFlags,
            MovePlayerStatusOnly, PlayerLoaded, PlayerPositionFlags,
        },
        play_s2c_world_blocks::read_combined_chunk_coords,
    },
};
use bytes::BytesMut;
use glam::DVec3;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(15);
const CLOSE_WAIT: Duration = Duration::from_secs(4);
const CHILD: &str = "ARROW_N3_SOCKET_GUARD_CASE";
const WORLD: &str = "ARROW_N3_SOCKET_GUARD_WORLD";
const GUARD: &str =
    "t2_socket_guard_rejects_malformed_oversized_wrong_phase_and_flood_without_harming_peer";
const PACING: &str = "t2_chunk_batch_feedback_controls_actual_outer_chunk_counts";
const LEASE: &str = "t2_session_lease_rejects_duplicate_login_and_preserves_newer_durable_state";
// R569: live duplicate and durable rejoin only. Closing and pending-final-save
// races remain an independently assigned in-crate owner test, not this claim.
const OWNER: &str = "LeaseOwner";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-socket-guard-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("world")).unwrap();
        Self(path)
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("owned socket gate scratch cleanup: {error}");
        }
    }
}

fn config(world: &Path, case: &str) -> EngineConfig {
    let mut c = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: world.to_owned(),
        plugins_dir: world.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        max_players: 8,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(OWNER)]),
        ..EngineConfig::default()
    };
    if case == GUARD {
        // Real socket queue limit. Ordinary control sequences still fit.
        c.network.per_conn_inbox = 8;
        c.network.max_per_conn_tick = 8;
    }
    c
}

async fn run_child(case: &str) -> bool {
    let Some(marker) = std::env::var_os(CHILD) else {
        return false;
    };
    assert_eq!(marker.to_str(), Some(case));
    let world = PathBuf::from(std::env::var_os(WORLD).expect("paired scratch world"));
    assert!(world.is_absolute() && world.is_dir());
    let (stop_tx, stop_rx) = oneshot::channel();
    let supervisor = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "stop");
        stop_tx.send(()).expect("real engine stop receiver");
    });
    let report = ArrowEngine::run_dedicated_with_report(config(&world, case), stop_rx)
        .await
        .expect("live owner and graceful drain");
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
            report.stop.sdk_callback_faults
        ),
        (0, 0, 0, 0)
    );
    if case == GUARD {
        let traffic = report.summary.expect("actual tick summary").traffic;
        // Transport packet flood increments rejected_inputs through the real
        // boundary metrics. The four independently observed socket closes
        // must be accounted for while the healthy socket remains usable.
        assert!(traffic.rejected_inputs.unwrap() >= 1);
        assert!(traffic.abnormal_disconnects.unwrap() >= 4);
    }
    true
}

struct Live {
    child: Child,
    log: PathBuf,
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
            "{}\n{}",
            fs::read_to_string(&self.log).unwrap_or_default(),
            fs::read_to_string(&self.err).unwrap_or_default()
        )
    }

    async fn start(scratch: &Scratch, case: &str) -> (Self, SocketAddr) {
        let log = scratch.0.join("child.out");
        let err = scratch.0.join("child.err");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("socket_guard_gate::{case}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, case)
            .env(WORLD, scratch.world())
            .stdin(Stdio::piped())
            .stdout(fs::File::create(&log).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .unwrap();
        let mut live = Self { child, log, err };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "{}",
                live.diagnostic()
            );
            if let Some(addr) = fs::read_to_string(&live.log)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, addr)| addr))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(
                Instant::now() < deadline,
                "actual engine ready: {}",
                live.diagnostic()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn stop(mut self) {
        let mut stdin = self.child.stdin.take().unwrap();
        writeln!(stdin, "stop").unwrap();
        drop(stdin);
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{}", self.diagnostic());
                let log = self.diagnostic();
                assert_eq!(log.matches("ARROW_STOP ").count(), 1, "{log}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "actual shutdown: {}",
                self.diagnostic()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Unlike TestClient, this wire driver never automatically grants chunk
/// feedback. Everything sent uses the real protocol codec except the three
/// deliberately invalid raw inputs in the socket guard gate.
struct Wire {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    buf: BytesMut,
    session: Option<Uuid>,
}

impl Wire {
    async fn connect(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).await.unwrap();
        stream.set_nodelay(true).unwrap();
        Self {
            stream,
            framer: PacketFramer::new(),
            buf: BytesMut::new(),
            session: None,
        }
    }

    async fn send<P: ServerboundPacket>(
        &mut self,
        p: &P,
        encode: fn(&P, &mut BytesMut) -> ProtocolResult<()>,
    ) {
        let mut body = BytesMut::new();
        encode(p, &mut body).unwrap();
        self.send_raw(P::PACKET_ID, &body).await;
    }

    async fn send_raw(&mut self, id: i32, body: &[u8]) {
        let mut frame = BytesMut::new();
        self.framer.encode_raw(id, body, &mut frame).unwrap();
        timeout(WAIT, self.stream.write_all(&frame))
            .await
            .unwrap()
            .unwrap();
    }

    async fn read(&mut self) -> RawPacket {
        timeout(WAIT, async {
            loop {
                if let Some(packet) = self.framer.try_decode_frame(&mut self.buf).unwrap() {
                    return packet;
                }
                assert_ne!(
                    self.stream.read_buf(&mut self.buf).await.unwrap(),
                    0,
                    "unexpected EOF instead of real packet"
                );
            }
        })
        .await
        .expect("actual wire packet")
    }

    async fn hello(&mut self, addr: SocketAddr, username: &str) {
        self.send(
            &Intention {
                protocol_version: arrow_protocol::PROTOCOL_VERSION,
                server_address: addr.ip().to_string(),
                server_port: addr.port(),
                next_state: IntentionNextState::Login,
            },
            Intention::encode,
        )
        .await;
        self.send(
            &LoginHello {
                username: username.to_owned(),
                player_uuid: offline_player_uuid(username),
            },
            LoginHello::encode,
        )
        .await;
    }

    async fn login(addr: SocketAddr, username: &str) -> Self {
        Self::try_login(addr, username)
            .await
            .expect("actual admitted login")
    }

    async fn try_login(addr: SocketAddr, username: &str) -> Result<Self, LoginDisconnect> {
        let mut wire = Self::connect(addr).await;
        wire.hello(addr, username).await;
        let p = wire.read().await;
        if p.id == login::clientbound::LOGIN_DISCONNECT {
            let mut r = PacketReader::new(&p.payload);
            let reason = LoginDisconnect::decode(&mut r).unwrap();
            assert!(r.is_empty());
            return Err(reason);
        }
        assert_eq!(p.id, login::clientbound::LOGIN_COMPRESSION);
        let mut r = PacketReader::new(&p.payload);
        let threshold = LoginCompression::decode(&mut r).unwrap().threshold;
        assert!(r.is_empty());
        wire.framer
            .set_compression_threshold(Some(usize::try_from(threshold).unwrap()));
        let p = wire.read().await;
        assert_eq!(p.id, login::clientbound::LOGIN_FINISHED);
        let mut r = PacketReader::new(&p.payload);
        let profile = LoginFinished::decode(&mut r).unwrap();
        assert_eq!(profile.username, username);
        assert_eq!(profile.uuid, offline_player_uuid(username));
        assert!(!profile.session_id.is_nil());
        wire.session = Some(profile.session_id);
        assert!(r.is_empty());
        wire.send(&LoginAcknowledged, LoginAcknowledged::encode)
            .await;
        wire.send(
            &ClientInformation {
                locale: "en_us".into(),
                view_distance: 2,
                chat_mode: 0,
                chat_colors: true,
                displayed_skin_parts: 0x7f,
                main_hand: 1,
                enable_text_filtering: false,
                allow_server_listings: true,
                particle_status: 0,
            },
            ClientInformation::encode,
        )
        .await;
        loop {
            let p = wire.read().await;
            match p.id {
                configuration::clientbound::SELECT_KNOWN_PACKS => {
                    let mut r = PacketReader::new(&p.payload);
                    SelectKnownPacksC2S::decode(&mut r).unwrap();
                    assert!(r.is_empty());
                    wire.send(
                        &SelectKnownPacksC2S { packs: Vec::new() },
                        SelectKnownPacksC2S::encode,
                    )
                    .await;
                }
                configuration::clientbound::FINISH_CONFIGURATION => {
                    assert!(p.payload.is_empty());
                    wire.send(
                        &ConfigurationAcknowledged,
                        ConfigurationAcknowledged::encode,
                    )
                    .await;
                    break;
                }
                configuration::clientbound::REGISTRY_DATA
                | configuration::clientbound::UPDATE_TAGS
                | configuration::clientbound::UPDATE_ENABLED_FEATURES
                | configuration::clientbound::CUSTOM_PAYLOAD => {}
                id => panic!("unexpected configuration packet {id}"),
            }
        }
        Ok(wire)
    }

    async fn feedback(&mut self, rate: f32) {
        self.send(
            &ChunkBatchReceived {
                chunks_per_tick: rate,
            },
            ChunkBatchReceived::encode,
        )
        .await;
    }

    async fn play(&mut self) -> RawPacket {
        loop {
            let p = self.read().await;
            assert_ne!(
                p.id,
                play::clientbound::DISCONNECT,
                "unexpected Play disconnect"
            );
            if p.id == play::clientbound::KEEP_ALIVE {
                self.send_raw(play::serverbound::KEEP_ALIVE, &p.payload)
                    .await;
            } else {
                return p;
            }
        }
    }

    async fn batch(&mut self) -> Vec<(i32, i32)> {
        let mut chunks = Vec::new();
        let mut started = false;
        loop {
            let p = self.play().await;
            match p.id {
                play::clientbound::CHUNK_BATCH_START => {
                    assert!(!started && p.payload.is_empty());
                    started = true;
                }
                play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                    assert!(started, "terrain outside actual batch");
                    let mut r = PacketReader::new(&p.payload);
                    chunks.push(read_combined_chunk_coords(&mut r).unwrap());
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    assert!(started);
                    let mut r = PacketReader::new(&p.payload);
                    assert_eq!(
                        usize::try_from(r.read_varint().unwrap()).unwrap(),
                        chunks.len()
                    );
                    assert!(r.is_empty() && !chunks.is_empty());
                    let unique = chunks.iter().copied().collect::<BTreeSet<_>>();
                    assert_eq!(unique.len(), chunks.len(), "duplicate terrain within batch");
                    return chunks;
                }
                _ => {}
            }
        }
    }

    async fn position(&mut self) -> DVec3 {
        loop {
            let p = self.play().await;
            if p.id != play::clientbound::PLAYER_POSITION {
                continue;
            }
            let mut r = PacketReader::new(&p.payload);
            let teleport_id = r.read_varint().unwrap();
            let position = r.read_dvec3().unwrap();
            r.read_dvec3().unwrap();
            let yaw = r.read_f32().unwrap();
            let pitch = r.read_f32().unwrap();
            assert_eq!(
                PlayerPositionFlags::from_bits(r.read_i32().unwrap()),
                Some(PlayerPositionFlags::empty()),
                "absolute initial/correction pose"
            );
            assert!(r.is_empty());
            self.send(
                &AcceptTeleportation {
                    teleport_id,
                    position,
                    yaw,
                    pitch,
                },
                AcceptTeleportation::encode,
            )
            .await;
            return position;
        }
    }
}

// EOF or the peer's TCP reset is the positive result. A timeout, a locally
// closed socket, and unrelated errors are never counted as rejection.
async fn peer_closed(stream: &mut TcpStream) {
    // Shorter than the negotiation/keepalive deadline. A silent idle
    // offender must not pass via the unrelated automatic idle timeout.
    timeout(CLOSE_WAIT, async {
        let mut discard = [0_u8; 8192];
        loop {
            match stream.read(&mut discard).await {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return,
                Err(e) => panic!("unexpected socket termination: {e}"),
            }
        }
    })
    .await
    .expect("server must positively terminate the offending connection");
}

async fn ready(addr: SocketAddr, username: &str) -> TestClient {
    let mut client = TestClient::connect_and_login(addr, username).await.unwrap();
    timeout(WAIT, async {
        loop {
            if let Some(p) = client
                .recv_packet_timeout(Duration::from_millis(250))
                .await
                .unwrap()
            {
                assert_ne!(p.id, play::clientbound::DISCONNECT);
                if p.id == play::clientbound::PLAYER_POSITION {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    client.send_player_loaded().await.unwrap();
    client
}

async fn chat_witness(client: &mut TestClient, player: &str, marker: &str) {
    client.send_chat(marker).await.unwrap();
    timeout(WAIT, async {
        let expected = NbtTag::text_literal(format!("<{player}> {marker}"));
        loop {
            let Some(p) = client
                .recv_packet_timeout(Duration::from_millis(250))
                .await
                .unwrap()
            else {
                continue;
            };
            assert_ne!(p.id, play::clientbound::DISCONNECT);
            if p.id == play::clientbound::SYSTEM_CHAT {
                let mut r = PacketReader::new(&p.payload);
                let actual = NbtTag::decode_network(&mut r).unwrap();
                let overlay = r.read_bool().unwrap();
                assert!(r.is_empty());
                if !overlay && actual == expected {
                    return;
                }
            }
        }
    })
    .await
    .expect("actual healthy player chat echo");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_socket_guard_rejects_malformed_oversized_wrong_phase_and_flood_without_harming_peer() {
    if run_child(GUARD).await {
        return;
    }
    let scratch = Scratch::new();
    let (live, addr) = Live::start(&scratch, GUARD).await;
    let mut healthy = ready(addr, "GuardHealthy").await;
    chat_witness(&mut healthy, "GuardHealthy", "before-guard").await;
    // Complete one-byte payload with an unterminated packet-id VarInt.
    // Separate oversized VarInt21 header declares 2,097,152 bytes.
    for (bytes, marker) in [
        (&[1, 0x80][..], "after-malformed"),
        (&[0x80, 0x80, 0x80, 1][..], "after-oversized"),
    ] {
        let mut bad = TcpStream::connect(addr).await.unwrap();
        bad.write_all(bytes).await.unwrap();
        peer_closed(&mut bad).await;
        chat_witness(&mut healthy, "GuardHealthy", marker).await;
    }
    let mut wrong = Wire::connect(addr).await;
    wrong
        .send(
            &Intention {
                protocol_version: arrow_protocol::PROTOCOL_VERSION,
                server_address: addr.ip().to_string(),
                server_port: addr.port(),
                next_state: IntentionNextState::Login,
            },
            Intention::encode,
        )
        .await;
    // Login Ack before Login Hello: valid packet in the wrong negotiation step.
    wrong
        .send(&LoginAcknowledged, LoginAcknowledged::encode)
        .await;
    peer_closed(&mut wrong.stream).await;
    chat_witness(&mut healthy, "GuardHealthy", "after-wrong-phase").await;

    let mut flood = Wire::login(addr, "GuardFlood").await;
    assert_eq!(flood.batch().await.len(), 9);
    flood.feedback(8.0).await;
    flood.position().await;
    flood.send(&PlayerLoaded, PlayerLoaded::encode).await;
    // Every individual packet is a valid, small, status-only standing input.
    // Submit a burst far above the actual eight-packet socket cap.
    let mut body = BytesMut::new();
    MovePlayerStatusOnly {
        flags: MovePlayerFlags::ON_GROUND,
    }
    .encode(&mut body)
    .unwrap();
    let mut one = BytesMut::new();
    flood
        .framer
        .encode_raw(MovePlayerStatusOnly::PACKET_ID, &body, &mut one)
        .unwrap();
    let burst = one.repeat(4096);
    match timeout(CLOSE_WAIT, flood.stream.write_all(&burst))
        .await
        .unwrap()
    {
        Ok(()) => peer_closed(&mut flood.stream).await,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
            ) => {}
        Err(e) => panic!("unexpected flood write error: {e}"),
    }
    chat_witness(&mut healthy, "GuardHealthy", "after-flood").await;
    drop(healthy);
    live.stop().await;
}

fn seed_edge_players(root: &Path, names: &[&str]) {
    let mut persist = PersistHandle::start(root.to_owned(), names.len()).unwrap();
    for name in names {
        let record = PlayerSaveRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            uuid: offline_player_uuid(name),
            save_gen: SaveGen(1),
            pos: Vec3d {
                x: 16.5,
                y: 65.0,
                z: 0.5,
            },
            rot: Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            gamemode: GameMode::Creative,
            allow_flight: true,
            flying: false,
            held_slot: 0,
            cursor_item: None,
            slots: BTreeMap::new(),
            effects: Vec::new(),
        };
        persist
            .try_submit(PersistCommand::SavePlayer(record))
            .unwrap();
    }
    let report = persist.shutdown_and_drain(WAIT).unwrap();
    assert_eq!(report.metrics.written, names.len() as u64);
    assert_eq!(report.metrics.failed, 0);
    assert_eq!(report.events.len(), names.len());
    for (name, event) in names.iter().zip(report.events) {
        assert!(
            matches!(event, PersistEvent::Saved { key: PersistKey::Player(uuid), generation: SaveGen(1) }
            if uuid == offline_player_uuid(name))
        );
    }
}

async fn paced_view(
    addr: SocketAddr,
    name: &str,
    initial_feedback: Option<f32>,
    expected: &[usize],
) {
    let mut wire = Wire::login(addr, name).await;
    // Real baseline has exactly the 3x3 courtyard. Loading at chunk (1,0)
    // means six immediate chunks and three genuinely unseen outer chunks.
    let immediate = wire.batch().await.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(
        immediate,
        (0..=1)
            .flat_map(|x| (-1..=1).map(move |z| (x, z)))
            .collect()
    );
    let since_initial = Instant::now();
    if let Some(rate) = initial_feedback {
        wire.feedback(rate).await;
        if !rate.is_finite() {
            wire.feedback(0.0).await;
            wire.feedback(-1.0).await;
        }
    }
    assert_eq!(wire.position().await, DVec3::new(16.5, 65.0, 0.5));
    wire.send(&PlayerLoaded, PlayerLoaded::encode).await;
    let mut outer = BTreeSet::new();
    for (i, &count) in expected.iter().enumerate() {
        let batch = wire.batch().await;
        assert_eq!(batch.len(), count, "{name} outer batch {i}");
        if i == 0 && initial_feedback.is_none_or(|rate| !rate.is_finite()) {
            // Positive eventual batch, with a conservative wall lower bound
            // against immediate credit. Not a synthetic exact tick counter.
            assert!(
                since_initial.elapsed() >= Duration::from_millis(500),
                "invalid/withheld feedback granted immediate outer credit"
            );
        }
        for pos in batch {
            assert_eq!(pos.0, -1);
            assert!(outer.insert(pos), "duplicate outer chunk");
        }
        if let Some(rate) = initial_feedback.filter(|rate| rate.is_finite()) {
            wire.feedback(rate).await;
        }
    }
    assert_eq!(outer, (-1..=1).map(|z| (-1, z)).collect());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_chunk_batch_feedback_controls_actual_outer_chunk_counts() {
    if run_child(PACING).await {
        return;
    }
    let scratch = Scratch::new();
    let names = ["PaceFast", "PaceSlow", "PaceWithheld", "PaceInvalid"];
    seed_edge_players(&scratch.world(), &names);
    let (live, addr) = Live::start(&scratch, PACING).await;
    paced_view(addr, names[0], Some(8.0), &[3]).await;
    paced_view(addr, names[1], Some(1.0), &[1, 1, 1]).await;
    paced_view(addr, names[2], None, &[2, 1]).await;
    paced_view(addr, names[3], Some(f32::NAN), &[2, 1]).await;
    live.stop().await;
}

fn assert_lease_denial(denial: &LoginDisconnect) {
    let actual: serde_json::Value = serde_json::from_str(&denial.reason_json).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({"text": "Offline loopback policy or pending login denied"})
    );
}

async fn load_initial(wire: &mut Wire) -> DVec3 {
    assert_eq!(wire.batch().await.len(), 9);
    wire.feedback(8.0).await;
    let pos = wire.position().await;
    wire.send(&PlayerLoaded, PlayerLoaded::encode).await;
    pos
}

async fn teleport(wire: &mut Wire, pos: DVec3) {
    wire.send(
        &ChatCommand {
            command: format!("tp {OWNER} {:.3} {:.3} {:.3}", pos.x, pos.y, pos.z),
        },
        ChatCommand::encode,
    )
    .await;
    assert_eq!(
        wire.position().await,
        pos,
        "actual committed teleport on the original socket"
    );
}

async fn saved_pose(root: &Path, pos: DVec3) -> PlayerSaveRecord {
    let file = root
        .join("players")
        .join(format!("{}.json", offline_player_uuid(OWNER)));
    timeout(WAIT, async {
        loop {
            match fs::read(&file) {
                Ok(bytes) => {
                    // Atomic rename installs the complete actual record.
                    let record: PlayerSaveRecord = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(record.uuid, offline_player_uuid(OWNER));
                    if record.pos == Vec3d::new(pos.x, pos.y, pos.z) {
                        return record;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => panic!("read owned player checkpoint: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("actual saved position, not a sleep or simulated receipt")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_session_lease_rejects_duplicate_login_and_preserves_newer_durable_state() {
    if run_child(LEASE).await {
        return;
    }
    let scratch = Scratch::new();
    let root = scratch.world();
    let (live, addr) = Live::start(&scratch, LEASE).await;
    let mut owner = Wire::login(addr, OWNER).await;
    let first_session = owner.session.expect("actual login session UUID");
    assert_eq!(load_initial(&mut owner).await, DVec3::new(0.5, 65.0, 0.5));
    teleport(&mut owner, DVec3::new(2.5, 65.0, 1.5)).await;
    match Wire::try_login(addr, OWNER).await {
        Err(denial) => assert_lease_denial(&denial),
        Ok(_) => panic!("duplicate login admitted while exact original socket remains connected"),
    }

    // Prove the original was not evicted by the duplicate. A different
    // authoritative position is committed and observed on that same socket.
    let retained = DVec3::new(4.5, 65.0, 1.5);
    teleport(&mut owner, retained).await;
    drop(owner);
    let first = saved_pose(&root, retained).await;
    assert!(first.save_gen.0 > 0);

    // A durable file may be visible before completion reaches the owner.
    // Accept explicit denial while waiting to rejoin, but do not count it
    // as proof of the closing/in-flight phase (R569: separate in-crate gate).
    let mut replacement = timeout(WAIT, async {
        loop {
            match Wire::try_login(addr, OWNER).await {
                Ok(wire) => return wire,
                Err(denial) => assert_lease_denial(&denial),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("actual successful same-UUID reconnect");
    assert_ne!(
        replacement
            .session
            .expect("actual replacement session UUID"),
        first_session
    );
    assert_eq!(load_initial(&mut replacement).await, retained);
    let newest = DVec3::new(6.5, 65.0, 1.5);
    teleport(&mut replacement, newest).await;
    drop(replacement);
    live.stop().await;

    let mut persist = PersistHandle::start(root, 2).unwrap();
    persist
        .try_submit(PersistCommand::Load(PersistKey::Player(
            offline_player_uuid(OWNER),
        )))
        .unwrap();
    let report = persist.shutdown_and_drain(WAIT).unwrap();
    assert_eq!((report.metrics.loaded, report.metrics.failed), (1, 0));
    let [event]: [PersistEvent; 1] = report.events.try_into().unwrap();
    let PersistEvent::Loaded {
        key: PersistKey::Player(uuid),
        record: Some(PersistRecord::Player(record)),
    } = event
    else {
        panic!("actual newest owner reload missing");
    };
    assert_eq!(uuid, offline_player_uuid(OWNER));
    assert_eq!(record.uuid, uuid);
    assert_eq!(record.pos, Vec3d::new(newest.x, newest.y, newest.z));
    assert!(
        record.save_gen.0 > first.save_gen.0,
        "newer owner's save generation"
    );
}
