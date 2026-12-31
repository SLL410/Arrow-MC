//! Five targeted D025 contracts against the real engine owners. The TCP
//! fixture negotiates the actual local listener; it never inserts a fake
//! connection, marks a packet delivered, or advances a simulated save.

use std::{collections::BTreeSet, future::Future, path::PathBuf, time::Duration};

use arrow_game::{
    change::{MutationCause, PlannedTx, PlannedTxBuilder, Reject, RejectCode, ResyncHint, StateOp},
    item::{ItemStack, SlotIndex},
    types::{BlockPos, BlockRead, BlockStateId, ChunkPos, PlayerId},
};
use arrow_protocol::{
    BlockPos as WirePos, Flate2Compressor, PacketFramer, PacketReader, ProtocolResult,
    RawPacket, ServerboundPacket, PROTOCOL_VERSION, offline_player_uuid,
    generated::packet_ids::{configuration, login, play},
    packets::{
        chat_commands::ChatMessage,
        config::{ClientInformation, ConfigurationAcknowledged, SelectKnownPacksC2S},
        handshake::{Intention, IntentionNextState},
        login::{LoginAcknowledged, LoginFinished, LoginHello},
        play::{AcceptTeleportation, BlockChangedAck, BlockFace, ChunkBatchReceived,
            InteractionHand, PlayerAction, PlayerActionStatus, PlayerLoaded, UseItemOn},
    },
};
use arrow_sdk::{EventAction, HostEvent, PluginContext, PluginEntry, abi::opcode};
use bytes::BytesMut;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::oneshot};

use crate::{
    config::EngineConfig,
    flow::{CommitExecutor, FlowOutcome, FlowRunner},
    persist::{PersistCommand, PersistEvent, PersistHandle, PersistKey, PersistRecord},
    sdk::{EventSubscriptions, SdkSnapshot},
};

use super::{ArrowEngine, EngineStopReport, packets::EventFreeHooks};

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-rev5-engine-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("test world cleanup: {error}");
        }
    }
}

struct Harness {
    engine: ArrowEngine,
    stop: oneshot::Sender<()>,
    listener: tokio::task::JoinHandle<std::io::Result<()>>,
    root: TestRoot,
}

impl Harness {
    async fn boot() -> Self {
        let root = TestRoot::new();
        let mut config = EngineConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            offline_login: true,
            world_path: root.0.clone(),
            generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
                .map(PathBuf::from).expect("pinned official generated directory"),
            max_players: 4,
            view_distance: 2,
            ..EngineConfig::default()
        };
        config.network.compression_threshold = None;
        let mut engine = ArrowEngine::boot(config).await.unwrap();
        let listener = engine.listener.take().expect("actual bound listener");
        let (stop, receiver) = oneshot::channel();
        Self { engine, stop, listener: tokio::spawn(listener.run(receiver)), root }
    }

    async fn connect(&mut self, name: &str) -> Wire {
        let addr = self.engine.bound_addr().unwrap();
        let client = drive(&mut self.engine, Wire::connect(addr, name, false)).await;
        let uuid = offline_player_uuid(name);
        wait_ticks(&mut self.engine, |engine| {
            let Some((player, _)) = engine.state.players.iter().find(|(_, p)| p.uuid() == uuid) else { return false; };
            let Some(conn) = engine.connections.active_by_player.get(&player) else { return false; };
            engine.connections.endpoints.get(conn).is_some_and(|io| io.pending_teleport_id().is_none())
                && engine.connections.ready_recipient(*conn).is_some()
        }).await;
        client
    }

    async fn shutdown(self) -> (EngineStopReport, TestRoot) {
        let Self { engine, stop, listener, root } = self;
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(20), listener).await.unwrap().unwrap().unwrap();
        let report = engine.shutdown().await.unwrap();
        (report, root)
    }
}

// Only this test harness owns the accelerated logical tick clock. TCP and
// worker completions still arrive through the real sockets and channels.
async fn drive<T>(engine: &mut ArrowEngine, future: impl Future<Output = T>) -> T {
    tokio::pin!(future);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            tokio::select! {
                output = &mut future => return output,
                _ = tokio::time::sleep(Duration::from_millis(1)) => { engine.step_one_tick().unwrap(); }
            }
        }
    }).await.expect("real engine/socket operation deadline")
}

async fn wait_ticks(engine: &mut ArrowEngine, mut condition: impl FnMut(&ArrowEngine) -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condition(engine) {
            engine.step_one_tick().unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }).await.expect("real engine predicate deadline");
}

struct Wire {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    received: BytesMut,
    pending_teleport: Option<AcceptTeleportation>,
}

impl Wire {
    async fn connect(addr: std::net::SocketAddr, username: &str, hold_teleport: bool) -> Self {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut wire = Self { stream, framer: PacketFramer::new(), received: BytesMut::new(), pending_teleport: None };
        wire.send(&Intention { protocol_version: PROTOCOL_VERSION, server_address: addr.ip().to_string(),
            server_port: addr.port(), next_state: IntentionNextState::Login }, Intention::encode).await;
        wire.send(&LoginHello { username: username.into(), player_uuid: offline_player_uuid(username) }, LoginHello::encode).await;
        let finished = wire.recv().await;
        assert_eq!(finished.id, login::clientbound::LOGIN_FINISHED);
        let mut reader = PacketReader::new(&finished.payload);
        assert_eq!(LoginFinished::decode(&mut reader).unwrap().username, username);
        assert!(reader.is_empty());
        wire.send(&LoginAcknowledged, LoginAcknowledged::encode).await;
        wire.send(&ClientInformation { locale: "en_us".into(), view_distance: 2, chat_mode: 0,
            chat_colors: true, displayed_skin_parts: 0x7f, main_hand: 1, enable_text_filtering: false,
            allow_server_listings: true, particle_status: 0 }, ClientInformation::encode).await;
        loop {
            let p = wire.recv().await;
            match p.id {
                configuration::clientbound::SELECT_KNOWN_PACKS => {
                    wire.send(&SelectKnownPacksC2S { packs: Vec::new() }, SelectKnownPacksC2S::encode).await;
                }
                configuration::clientbound::FINISH_CONFIGURATION => {
                    wire.send(&ConfigurationAcknowledged, ConfigurationAcknowledged::encode).await;
                    break;
                }
                configuration::clientbound::KEEP_ALIVE => wire.send_raw(configuration::serverbound::KEEP_ALIVE, &p.payload).await,
                configuration::clientbound::REGISTRY_DATA | configuration::clientbound::UPDATE_TAGS
                    | configuration::clientbound::UPDATE_ENABLED_FEATURES => {}
                other => panic!("unexpected actual configuration packet {other}"),
            }
        }
        let mut login_seen = false;
        let mut teleport_seen = false;
        let mut chunks_seen = false;
        while !(login_seen && teleport_seen && chunks_seen) {
            let packet = wire.recv().await;
            match packet.id {
                play::clientbound::LOGIN => login_seen = true,
                play::clientbound::PLAYER_POSITION => {
                    let mut reader = PacketReader::new(&packet.payload);
                    let teleport_id = reader.read_varint().unwrap();
                    let position = reader.read_dvec3().unwrap();
                    reader.read_dvec3().unwrap();
                    let yaw = reader.read_f32().unwrap();
                    let pitch = reader.read_f32().unwrap();
                    assert_eq!(reader.read_i32().unwrap(), 0);
                    assert!(reader.is_empty());
                    let ack = AcceptTeleportation { teleport_id, position, yaw, pitch };
                    if hold_teleport { wire.pending_teleport = Some(ack); }
                    else { wire.send(&ack, AcceptTeleportation::encode).await; }
                    teleport_seen = true;
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    let mut reader = PacketReader::new(&packet.payload);
                    assert!(reader.read_varint().unwrap() > 0);
                    assert!(reader.is_empty());
                    wire.send(&ChunkBatchReceived { chunks_per_tick: 8.0 }, ChunkBatchReceived::encode).await;
                    chunks_seen = true;
                }
                play::clientbound::KEEP_ALIVE => wire.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload).await,
                play::clientbound::DISCONNECT => panic!("initial Play disconnected"),
                _ => {}
            }
        }
        if !hold_teleport { wire.send(&PlayerLoaded, PlayerLoaded::encode).await; }
        wire
    }

    async fn recv(&mut self) -> RawPacket {
        loop {
            if let Some(packet) = self.framer.try_decode_frame(&mut self.received).unwrap() { return packet; }
            assert_ne!(self.stream.read_buf(&mut self.received).await.unwrap(), 0, "actual socket EOF");
        }
    }

    async fn send_raw(&mut self, id: i32, payload: &[u8]) {
        let mut frame = BytesMut::new();
        self.framer.encode_raw(id, payload, &mut frame).unwrap();
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn send<P: ServerboundPacket>(&mut self, packet: &P, encode: fn(&P, &mut BytesMut) -> ProtocolResult<()>) {
        let mut body = BytesMut::new();
        encode(packet, &mut body).unwrap();
        self.send_raw(P::PACKET_ID, &body).await;
    }

    async fn play_packet(&mut self, id: i32) -> RawPacket {
        loop {
            let packet = self.recv().await;
            if packet.id == id { return packet; }
            match packet.id {
                play::clientbound::KEEP_ALIVE => self.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload).await,
                play::clientbound::DISCONNECT => panic!("unexpected Play disconnect"),
                _ => {}
            }
        }
    }

    async fn ack(&mut self, sequence: i32) {
        let packet = self.play_packet(play::clientbound::BLOCK_CHANGED_ACK).await;
        let mut reader = PacketReader::new(&packet.payload);
        assert_eq!(BlockChangedAck::decode(&mut reader).unwrap().sequence, sequence);
        assert!(reader.is_empty());
    }
}

fn apply(engine: &mut ArrowEngine, plan: Result<PlannedTx, Reject>) -> FlowOutcome {
    let mut hooks = EventFreeHooks::default();
    let mut executor = CommitExecutor::new_with_official(&mut engine.state.world, &mut engine.state.players,
        &mut engine.state.entities, &mut engine.state.shared, &mut engine.post_commit, &engine.official);
    let outcome = FlowRunner::run(&mut executor, plan, &mut hooks);
    assert!(hooks.into_fault().is_none());
    outcome
}

fn player_id(engine: &ArrowEngine, name: &str) -> PlayerId {
    engine.state.players.iter().find(|(_, record)| record.uuid() == offline_player_uuid(name)).unwrap().0
}

fn action(pos: BlockPos, sequence: i32, status: PlayerActionStatus) -> PlayerAction {
    PlayerAction { status, location: WirePos { x: pos.x, y: pos.y, z: pos.z }, face: BlockFace::Up, sequence }
}

#[tokio::test]
async fn p0_1_unloaded_coord_packets_ack_without_stopping_tick_or_shutdown() {
    let mut h = Harness::boot().await;
    let mut client = h.connect("Unloaded").await;
    let pos = BlockPos::new(100_000, 64, 100_000);
    assert_eq!(h.engine.state.world.block_state(pos), None);
    let revision = h.engine.state.world.revision();
    client.send(&action(pos, 47, PlayerActionStatus::StartDestroyBlock), PlayerAction::encode).await;
    drive(&mut h.engine, client.ack(47)).await;
    assert_eq!(h.engine.state.world.revision(), revision);

    // Exercise the separately reported receipt-sink defect through the real
    // rejected transaction path, not by incrementing its metric manually.
    let before = h.engine.connections.unloaded_block_hints_discarded;
    assert!(matches!(apply(&mut h.engine, Err(Reject::new(
        RejectCode::RuleViolation, "unloaded target", Some(ResyncHint::Block(pos)),
    ))), FlowOutcome::Rejected(_)));
    let tick = h.engine.step_one_tick().unwrap();
    assert!(tick.tick_index > 0);
    assert_eq!(h.engine.connections.unloaded_block_hints_discarded, before + 1);
    assert_eq!(h.engine.post_commit.pending_packet_hints(), 0);
    drop(client);
    let (stop, _) = h.shutdown().await;
    assert_eq!(stop.persistence.metrics.unresolved_failed_saves, 0);
}

#[tokio::test]
async fn p0_2_per_chunk_cache_preserves_unrelated_chunks_on_single_block_edit() {
    let mut h = Harness::boot().await;
    let positions = h.engine.state.world.loaded_chunk_positions();
    let first = positions[0];
    let far = *positions.iter().find(|p| (p.x - first.x).abs().max((p.z - first.z).abs()) > 1).expect("unrelated courtyard chunk");
    let compression = h.engine.config.network.compression_threshold;
    let unaffected = h.engine.initial_chunks.frame_if_current(&h.engine.state.world, far, compression).unwrap().clone();
    let changed_before = h.engine.initial_chunks.frame_if_current(&h.engine.state.world, first, compression).unwrap().clone();
    let pos = BlockPos::new(first.x * 16 + 8, 64, first.z * 16 + 8);
    let old = h.engine.state.world.block_state(pos).unwrap();
    let new = if old == BlockStateId::AIR { h.engine.official.block_state_by_name("minecraft:stone").unwrap() } else { BlockStateId::AIR };
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.push(StateOp::SetBlock { pos, state: new }).unwrap();
    assert!(matches!(apply(&mut h.engine, Ok(plan.build())), FlowOutcome::Applied(_)));
    assert!(h.engine.initial_chunks.frame_if_current(&h.engine.state.world, first, compression).is_none());
    assert_eq!(h.engine.initial_chunks.frame_if_current(&h.engine.state.world, far, compression), Some(&unaffected));

    let (encodes, lighting) = tokio::time::timeout(Duration::from_secs(30), async {
        let mut encodes = 0;
        let mut lighting = 0;
        loop {
            let report = h.engine.step_one_tick().unwrap();
            encodes += report.telemetry.completed.completed_chunk_encodes.unwrap();
            lighting += report.telemetry.completed.completed_lighting.unwrap();
            assert_eq!(report.telemetry.completed.completed_neighbor_updates, None);
            if h.engine.initial_chunks.frame_if_current(&h.engine.state.world, first, compression).is_some() && !h.engine.world_bakes.pending() {
                break (encodes, lighting);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }).await.unwrap();
    assert!(encodes > 0 && encodes < positions.len() as u64);
    assert!(lighting > 0);
    assert_ne!(h.engine.initial_chunks.frame_if_current(&h.engine.state.world, first, compression), Some(&changed_before));
    assert_eq!(h.engine.initial_chunks.frame_if_current(&h.engine.state.world, far, compression), Some(&unaffected));
    h.shutdown().await;
}

struct PanicChat;
impl PluginEntry for PanicChat {
    fn id(&self) -> &str { "rev5-panic-chat" }
    fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        panic!("intentional isolated plugin callback fault")
    }
}

#[tokio::test]
async fn p1_4_plugin_and_connection_faults_are_isolated_from_tick() {
    let mut h = Harness::boot().await;
    h.engine.sdk.register_static(Box::new(PanicChat), EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_CHAT])),
        &SdkSnapshot::empty()).unwrap();
    let mut broken = h.connect("FaultPeer").await;
    let mut healthy = h.connect("HealthyPeer").await;
    let broken_id = player_id(&h.engine, "FaultPeer");
    let healthy_id = player_id(&h.engine, "HealthyPeer");
    let before = h.engine.sdk_callback_faults;
    let timestamp = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let chat = ChatMessage { message: "still-here".into(), timestamp, salt: 0,
        signature: None, message_count: 0, acknowledged: [0; 3], checksum: 0 };
    healthy.send(&chat, ChatMessage::encode_body).await;
    wait_ticks(&mut h.engine, |engine| engine.sdk_callback_faults > before).await;
    // Malformed real serverbound packet on just one admitted socket.
    broken.send_raw(play::serverbound::PLAYER_ACTION, &[]).await;
    wait_ticks(&mut h.engine, |engine| !engine.connections.active_by_player.contains_key(&broken_id)).await;
    assert!(h.engine.connections.active_by_player.contains_key(&healthy_id));
    assert!(h.engine.state.players.get(healthy_id).is_some());
    // Prove the next real chat callback and actual publication still work.
    let before = h.engine.sdk_callback_faults;
    let next_chat = ChatMessage { message: "healthy-after-fault".into(), timestamp: timestamp + 1, ..chat };
    healthy.send(&next_chat, ChatMessage::encode_body).await;
    let actual = drive(&mut h.engine, async {
        loop {
            let p = healthy.play_packet(play::clientbound::SYSTEM_CHAT).await;
            if p.payload.windows(b"healthy-after-fault".len()).any(|v| v == b"healthy-after-fault") { break p; }
        }
    }).await;
    assert_eq!(actual.id, play::clientbound::SYSTEM_CHAT);
    assert!(h.engine.sdk_callback_faults > before);
    drop(broken);
    drop(healthy);
    h.shutdown().await;
}

fn set_slot(engine: &mut ArrowEngine, player: PlayerId, count: u16) {
    let item = engine.official.item_by_name("minecraft:cobblestone").unwrap();
    let generation = engine.state.players.get(player).unwrap().conn_gen();
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.require(arrow_game::change::Precondition::ConnGenIs { player, expected: generation });
    builder.push(StateOp::SetPlayerSlot { player, slot: SlotIndex(0), item: Some(ItemStack::new(item, count)) }).unwrap();
    assert!(matches!(apply(engine, Ok(builder.build())), FlowOutcome::Applied(_)));
}

#[tokio::test]
async fn p1_5_periodic_autosave_coalesces_dirty_keys_until_interval_or_disconnect() {
    let mut h = Harness::boot().await;
    let client = h.connect("Periodic").await;
    let player = player_id(&h.engine, "Periodic");
    let start = h.engine.next_tick;
    let interval = 100;
    let boundary = ((start / interval) + 1) * interval;
    while h.engine.next_tick < boundary + 1 { h.engine.step_one_tick().unwrap(); }
    wait_ticks(&mut h.engine, |engine| engine.persistence.metrics().pending_commands == 0).await;
    let base_accepted = h.engine.persistence.metrics().accepted;
    let base_written = h.engine.persistence.metrics().written;
    let base_gen = h.engine.state.players.get(player).unwrap().save_gen();
    let due = ((h.engine.next_tick / interval) + 1) * interval;
    for count in [1, 2, 3] {
        set_slot(&mut h.engine, player, count);
        assert!(h.engine.next_tick < due);
        h.engine.step_one_tick().unwrap();
        assert_eq!(h.engine.persistence.metrics().accepted, base_accepted);
        assert_eq!(h.engine.state.players.get(player).unwrap().save_gen(), base_gen);
    }
    assert_eq!(h.engine.persistence.dirty_key_count(), 1);
    while h.engine.next_tick < due { h.engine.step_one_tick().unwrap(); }
    h.engine.step_one_tick().unwrap();
    assert_eq!(h.engine.persistence.metrics().accepted, base_accepted + 1);
    wait_ticks(&mut h.engine, |engine| engine.persistence.metrics().written == base_written + 1).await;
    assert_eq!(h.engine.state.players.get(player).unwrap().save_gen(), base_gen.next());

    set_slot(&mut h.engine, player, 4);
    h.engine.step_one_tick().unwrap();
    assert_eq!(h.engine.persistence.metrics().accepted, base_accepted + 1);
    drop(client);
    wait_ticks(&mut h.engine, |engine| engine.state.players.get(player).is_none()).await;
    assert!(h.engine.next_tick < due + interval, "disconnect flushed before next autosave");
    wait_ticks(&mut h.engine, |engine| engine.persistence.metrics().written == base_written + 2).await;
    let (report, root) = h.shutdown().await;
    assert_eq!(report.persistence.metrics.written, base_written + 2);
    let mut persist = PersistHandle::start(root.0.clone(), 4).unwrap();
    persist.try_submit(PersistCommand::Load(PersistKey::Player(offline_player_uuid("Periodic")))).unwrap();
    let read = persist.shutdown_and_drain(Duration::from_secs(10)).unwrap();
    let PersistEvent::Loaded { record: Some(PersistRecord::Player(record)), .. } = &read.events[0] else { panic!("actual durable record missing") };
    assert_eq!(record.slots.get(&0).unwrap().count, 4);
    assert_eq!(record.save_gen, base_gen.next().next());
}

#[tokio::test]
async fn p1_7_rejected_sequenced_inputs_always_emit_ack() {
    let mut h = Harness::boot().await;
    let addr = h.engine.bound_addr().unwrap();
    let mut client = drive(&mut h.engine, Wire::connect(addr, "Sequences", true)).await;
    let player = player_id(&h.engine, "Sequences");
    let conn = h.engine.connections.active_by_player[&player];
    assert!(h.engine.connections.play_recipient(conn).is_some());
    assert!(h.engine.connections.ready_recipient(conn).is_none());
    assert!(h.engine.connections.endpoints[&conn].pending_teleport_id().is_some());
    // A valid sequenced Play action arrives while the real initial teleport
    // fence is outstanding. It must ACK without falsely promoting Ready.
    let pending_pos = BlockPos::new(100_000, 64, 100_000);
    client.send(&action(pending_pos, 70, PlayerActionStatus::StartDestroyBlock), PlayerAction::encode).await;
    drive(&mut h.engine, client.ack(70)).await;
    assert!(h.engine.connections.ready_recipient(conn).is_none());
    assert!(h.engine.connections.endpoints[&conn].pending_teleport_id().is_some());
    let actual_ack = client.pending_teleport.take().unwrap();
    client.send(&actual_ack, AcceptTeleportation::encode).await;
    client.send(&PlayerLoaded, PlayerLoaded::encode).await;
    wait_ticks(&mut h.engine, |engine| engine.connections.ready_recipient(conn).is_some()).await;
    let current = h.engine.state.players.get(player).unwrap().position();
    // Real loaded, but unreachable coordinate: distinct from P0-1.
    let far = h.engine.state.world.loaded_chunk_positions().into_iter()
        .map(|chunk: ChunkPos| BlockPos::new(chunk.x * 16 + 8, 64, chunk.z * 16 + 8))
        .find(|pos| ((f64::from(pos.x) - current.x).powi(2) + (f64::from(pos.z) - current.z).powi(2)) > 100.0).unwrap();
    let state = h.engine.state.world.block_state(far).unwrap();
    let revision = h.engine.state.world.revision();
    let rejected = h.engine.inbox.metrics().rejected_count;
    let dig = action(far, 71, PlayerActionStatus::ChangeDestroyDirection);
    client.send(&dig, PlayerAction::encode).await;
    drive(&mut h.engine, client.ack(71)).await;
    let use_on = UseItemOn { hand: InteractionHand::MainHand,
        location: WirePos { x: far.x, y: far.y, z: far.z }, face: BlockFace::Up,
        cursor_x: 0.5, cursor_y: 0.5, cursor_z: 0.5, inside: false, world_border_hit: false, sequence: 72 };
    client.send(&use_on, UseItemOn::encode).await;
    drive(&mut h.engine, client.ack(72)).await;
    assert!(h.engine.inbox.metrics().rejected_count >= rejected + 2);
    assert_eq!(h.engine.state.world.block_state(far), Some(state));
    assert_eq!(h.engine.state.world.revision(), revision);
    drop(client);
    h.shutdown().await;
}
