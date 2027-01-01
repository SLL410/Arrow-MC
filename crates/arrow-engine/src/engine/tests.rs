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
    BlockPos as WirePos, Flate2Compressor, PROTOCOL_VERSION, PacketFramer, PacketReader,
    ProtocolResult, RawPacket, ServerboundPacket,
    generated::packet_ids::{configuration, login, play},
    offline_player_uuid,
    packets::{
        chat_commands::ChatMessage,
        config::{ClientInformation, ConfigurationAcknowledged, SelectKnownPacksC2S},
        handshake::{Intention, IntentionNextState},
        login::{LoginAcknowledged, LoginFinished, LoginHello},
        play::{
            AcceptTeleportation, BlockChangedAck, BlockFace, ChunkBatchReceived, InteractionHand,
            PlayerAction, PlayerActionStatus, PlayerLoaded, UseItemOn,
        },
    },
};
use arrow_sdk::{EventAction, HostEvent, PluginContext, PluginEntry, abi::opcode};
use bytes::BytesMut;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

use crate::{
    config::EngineConfig,
    flow::{CommitExecutor, FlowOutcome, FlowRunner},
    persist::{PersistCommand, PersistEvent, PersistHandle, PersistKey, PersistRecord},
    sdk::{EventSubscriptions, SdkSnapshot},
};

use super::{ArrowEngine, CheckpointStats, EngineStopReport, packets::EventFreeHooks};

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
                .map(PathBuf::from)
                .expect("pinned official generated directory"),
            max_players: 4,
            view_distance: 2,
            ..EngineConfig::default()
        };
        config.network.compression_threshold = None;
        let mut engine = ArrowEngine::boot(config).await.unwrap();
        let listener = engine.listener.take().expect("actual bound listener");
        let (stop, receiver) = oneshot::channel();
        Self {
            engine,
            stop,
            listener: tokio::spawn(listener.run(receiver)),
            root,
        }
    }

    async fn connect(&mut self, name: &str) -> Wire {
        let addr = self.engine.bound_addr().unwrap();
        let client = drive(&mut self.engine, Wire::connect(addr, name, false)).await;
        let uuid = offline_player_uuid(name);
        wait_ticks(&mut self.engine, |engine| {
            let Some((player, _)) = engine.state.players.iter().find(|(_, p)| p.uuid() == uuid)
            else {
                return false;
            };
            let Some(conn) = engine.connections.active_by_player.get(&player) else {
                return false;
            };
            engine
                .connections
                .endpoints
                .get(conn)
                .is_some_and(|io| io.pending_teleport_id().is_none())
                && engine.connections.ready_recipient(*conn).is_some()
        })
        .await;
        client
    }

    async fn shutdown(self) -> (EngineStopReport, TestRoot) {
        let Self {
            engine,
            stop,
            listener,
            root,
        } = self;
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(20), listener)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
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
    })
    .await
    .expect("real engine predicate deadline");
}

struct Wire {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    received: BytesMut,
    pending_teleport: Option<AcceptTeleportation>,
}

impl Wire {
    async fn connect(addr: std::net::SocketAddr, username: &str, hold_teleport: bool) -> Self {
        Self::connect_capturing_chunks(addr, username, hold_teleport, None).await
    }

    async fn connect_capturing_chunks(
        addr: std::net::SocketAddr,
        username: &str,
        hold_teleport: bool,
        mut initial: Option<&mut Vec<RawPacket>>,
    ) -> Self {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut wire = Self {
            stream,
            framer: PacketFramer::new(),
            received: BytesMut::new(),
            pending_teleport: None,
        };
        wire.send(
            &Intention {
                protocol_version: PROTOCOL_VERSION,
                server_address: addr.ip().to_string(),
                server_port: addr.port(),
                next_state: IntentionNextState::Login,
            },
            Intention::encode,
        )
        .await;
        wire.send(
            &LoginHello {
                username: username.into(),
                player_uuid: offline_player_uuid(username),
            },
            LoginHello::encode,
        )
        .await;
        let finished = wire.recv().await;
        assert_eq!(finished.id, login::clientbound::LOGIN_FINISHED);
        let mut reader = PacketReader::new(&finished.payload);
        assert_eq!(
            LoginFinished::decode(&mut reader).unwrap().username,
            username
        );
        assert!(reader.is_empty());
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
            let p = wire.recv().await;
            match p.id {
                configuration::clientbound::SELECT_KNOWN_PACKS => {
                    wire.send(
                        &SelectKnownPacksC2S { packs: Vec::new() },
                        SelectKnownPacksC2S::encode,
                    )
                    .await;
                }
                configuration::clientbound::FINISH_CONFIGURATION => {
                    wire.send(
                        &ConfigurationAcknowledged,
                        ConfigurationAcknowledged::encode,
                    )
                    .await;
                    break;
                }
                configuration::clientbound::KEEP_ALIVE => {
                    wire.send_raw(configuration::serverbound::KEEP_ALIVE, &p.payload)
                        .await
                }
                configuration::clientbound::REGISTRY_DATA
                | configuration::clientbound::UPDATE_TAGS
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
                    let ack = AcceptTeleportation {
                        teleport_id,
                        position,
                        yaw,
                        pitch,
                    };
                    if hold_teleport {
                        wire.pending_teleport = Some(ack);
                    } else {
                        wire.send(&ack, AcceptTeleportation::encode).await;
                    }
                    teleport_seen = true;
                }
                play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                    if let Some(initial) = initial.as_mut() {
                        initial.push(packet);
                    }
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    let mut reader = PacketReader::new(&packet.payload);
                    assert!(reader.read_varint().unwrap() > 0);
                    assert!(reader.is_empty());
                    wire.send(
                        &ChunkBatchReceived {
                            chunks_per_tick: 8.0,
                        },
                        ChunkBatchReceived::encode,
                    )
                    .await;
                    chunks_seen = true;
                }
                play::clientbound::KEEP_ALIVE => {
                    wire.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await
                }
                play::clientbound::DISCONNECT => panic!("initial Play disconnected"),
                _ => {}
            }
        }
        if !hold_teleport {
            wire.send(&PlayerLoaded, PlayerLoaded::encode).await;
        }
        wire
    }

    async fn recv(&mut self) -> RawPacket {
        loop {
            if let Some(packet) = self.framer.try_decode_frame(&mut self.received).unwrap() {
                return packet;
            }
            assert_ne!(
                self.stream.read_buf(&mut self.received).await.unwrap(),
                0,
                "actual socket EOF"
            );
        }
    }

    async fn send_raw(&mut self, id: i32, payload: &[u8]) {
        let mut frame = BytesMut::new();
        self.framer.encode_raw(id, payload, &mut frame).unwrap();
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn send<P: ServerboundPacket>(
        &mut self,
        packet: &P,
        encode: fn(&P, &mut BytesMut) -> ProtocolResult<()>,
    ) {
        let mut body = BytesMut::new();
        encode(packet, &mut body).unwrap();
        self.send_raw(P::PACKET_ID, &body).await;
    }

    async fn play_packet(&mut self, id: i32) -> RawPacket {
        loop {
            let packet = self.recv().await;
            if packet.id == id {
                return packet;
            }
            match packet.id {
                play::clientbound::KEEP_ALIVE => {
                    self.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await
                }
                play::clientbound::DISCONNECT => panic!("unexpected Play disconnect"),
                _ => {}
            }
        }
    }

    async fn ack(&mut self, sequence: i32) {
        let packet = self.play_packet(play::clientbound::BLOCK_CHANGED_ACK).await;
        let mut reader = PacketReader::new(&packet.payload);
        assert_eq!(
            BlockChangedAck::decode(&mut reader).unwrap().sequence,
            sequence
        );
        assert!(reader.is_empty());
    }
}

fn apply(engine: &mut ArrowEngine, plan: Result<PlannedTx, Reject>) -> FlowOutcome {
    let mut hooks = EventFreeHooks::default();
    let mut executor = CommitExecutor::new_with_official(
        &mut engine.state.world,
        &mut engine.state.players,
        &mut engine.state.entities,
        &mut engine.state.shared,
        &mut engine.post_commit,
        &engine.official,
    );
    let outcome = FlowRunner::run(&mut executor, plan, &mut hooks);
    assert!(hooks.into_fault().is_none());
    outcome
}

fn player_id(engine: &ArrowEngine, name: &str) -> PlayerId {
    engine
        .state
        .players
        .iter()
        .find(|(_, record)| record.uuid() == offline_player_uuid(name))
        .unwrap()
        .0
}

fn action(pos: BlockPos, sequence: i32, status: PlayerActionStatus) -> PlayerAction {
    PlayerAction {
        status,
        location: WirePos {
            x: pos.x,
            y: pos.y,
            z: pos.z,
        },
        face: BlockFace::Up,
        sequence,
    }
}

#[tokio::test]
async fn p0_1_unloaded_coord_packets_ack_without_stopping_tick_or_shutdown() {
    let mut h = Harness::boot().await;
    let mut client = h.connect("Unloaded").await;
    let pos = BlockPos::new(100_000, 64, 100_000);
    assert_eq!(h.engine.state.world.block_state(pos), None);
    let revision = h.engine.state.world.revision();
    client
        .send(
            &action(pos, 47, PlayerActionStatus::StartDestroyBlock),
            PlayerAction::encode,
        )
        .await;
    drive(&mut h.engine, client.ack(47)).await;
    assert_eq!(h.engine.state.world.revision(), revision);

    // Exercise the separately reported receipt-sink defect through the real
    // rejected transaction path, not by incrementing its metric manually.
    let before = h.engine.connections.unloaded_block_hints_discarded;
    assert!(matches!(
        apply(
            &mut h.engine,
            Err(Reject::new(
                RejectCode::RuleViolation,
                "unloaded target",
                Some(ResyncHint::Block(pos)),
            ))
        ),
        FlowOutcome::Rejected(_)
    ));
    let tick = h.engine.step_one_tick().unwrap();
    assert!(tick.tick_index > 0);
    assert_eq!(
        h.engine.connections.unloaded_block_hints_discarded,
        before + 1
    );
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
    let far = *positions
        .iter()
        .find(|p| (p.x - first.x).abs().max((p.z - first.z).abs()) > 1)
        .expect("unrelated courtyard chunk");
    let compression = h.engine.config.network.compression_threshold;
    let unaffected = h
        .engine
        .initial_chunks
        .frame_if_current(&h.engine.state.world, far, compression)
        .unwrap()
        .clone();
    let changed_before = h
        .engine
        .initial_chunks
        .frame_if_current(&h.engine.state.world, first, compression)
        .unwrap()
        .clone();
    let pos = BlockPos::new(first.x * 16 + 8, 64, first.z * 16 + 8);
    let old = h.engine.state.world.block_state(pos).unwrap();
    let new = if old == BlockStateId::AIR {
        h.engine
            .official
            .block_state_by_name("minecraft:stone")
            .unwrap()
    } else {
        BlockStateId::AIR
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.push(StateOp::SetBlock { pos, state: new }).unwrap();
    assert!(matches!(
        apply(&mut h.engine, Ok(plan.build())),
        FlowOutcome::Applied(_)
    ));
    assert!(
        h.engine
            .initial_chunks
            .frame_if_current(&h.engine.state.world, first, compression)
            .is_none()
    );
    assert_eq!(
        h.engine
            .initial_chunks
            .frame_if_current(&h.engine.state.world, far, compression),
        Some(&unaffected)
    );

    let (encodes, lighting) = tokio::time::timeout(Duration::from_secs(30), async {
        let mut encodes = 0;
        let mut lighting = 0;
        loop {
            let report = h.engine.step_one_tick().unwrap();
            encodes += report.telemetry.completed.completed_chunk_encodes.unwrap();
            lighting += report.telemetry.completed.completed_lighting.unwrap();
            assert_eq!(report.telemetry.completed.completed_neighbor_updates, None);
            if h.engine
                .initial_chunks
                .frame_if_current(&h.engine.state.world, first, compression)
                .is_some()
                && !h.engine.world_bakes.pending()
            {
                break (encodes, lighting);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(encodes > 0 && encodes < positions.len() as u64);
    assert!(lighting > 0);
    assert_ne!(
        h.engine
            .initial_chunks
            .frame_if_current(&h.engine.state.world, first, compression),
        Some(&changed_before)
    );
    assert_eq!(
        h.engine
            .initial_chunks
            .frame_if_current(&h.engine.state.world, far, compression),
        Some(&unaffected)
    );
    h.shutdown().await;
}

#[tokio::test]
async fn neighbor_light_change_resends_already_visible_chunk() {
    let mut h = Harness::boot().await;
    let target = ChunkPos { x: 1, z: 0 };
    let source = BlockPos::new(15, 100, 8);
    let receiver = BlockPos::new(16, 100, 8);
    assert_ne!(source.chunk_pos(), target);
    assert_eq!(receiver.chunk_pos(), target);
    assert_eq!(
        h.engine.state.world.block_state(source),
        Some(BlockStateId::AIR)
    );
    assert_eq!(
        h.engine.state.world.block_state(receiver),
        Some(BlockStateId::AIR)
    );
    let coords = |packet: &RawPacket| {
        let mut reader = PacketReader::new(&packet.payload);
        ChunkPos {
            x: reader.read_i32().unwrap(),
            z: reader.read_i32().unwrap(),
        }
    };

    let mut initial = Vec::new();
    let addr = h.engine.bound_addr().unwrap();
    let mut client = drive(
        &mut h.engine,
        Wire::connect_capturing_chunks(addr, "NeighborLight", false, Some(&mut initial)),
    )
    .await;
    wait_ticks(&mut h.engine, |engine| {
        engine
            .state
            .players
            .iter()
            .find(|(_, p)| p.uuid() == offline_player_uuid("NeighborLight"))
            .and_then(|(id, _)| engine.connections.active_by_player.get(&id))
            .is_some_and(|&conn| {
                engine.connections.ready_recipient(conn).is_some()
                    && engine
                        .connections
                        .endpoints
                        .get(&conn)
                        .is_some_and(|io| io.pending_teleport_id().is_none())
            })
    })
    .await;
    let player = player_id(&h.engine, "NeighborLight");
    let generation = h.engine.state.players.get(player).unwrap().conn_gen();
    assert!(
        h.engine
            .connections
            .chunk_views
            .get(&(player, generation))
            .unwrap()
            .visible
            .contains(&target)
    );
    let before = initial
        .iter()
        .find(|p| coords(p) == target)
        .expect("actual initial neighbor terrain received by this client");
    assert_eq!(initial.iter().filter(|p| coords(p) == target).count(), 1);
    let compression = h.engine.config.network.compression_threshold;
    let old_frame = h
        .engine
        .initial_chunks
        .frame_if_current(&h.engine.state.world, target, compression)
        .unwrap();
    let mut bytes = BytesMut::from(old_frame.as_bytes());
    let old_wire = PacketFramer::new()
        .try_decode_frame(&mut bytes)
        .unwrap()
        .unwrap();
    assert!(bytes.is_empty());
    assert_eq!(before.id, old_wire.id);
    assert_eq!(before.payload, old_wire.payload);

    let old_stamp = h.engine.state.world.light_stamp(target).unwrap();
    let old_block_light = h.engine.state.world.light(target).unwrap().1.to_vec();
    let glowstone = h
        .engine
        .official
        .block_state_by_name("minecraft:glowstone")
        .unwrap();
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.push(StateOp::SetBlock {
        pos: source,
        state: glowstone,
    })
    .unwrap();
    assert!(matches!(
        apply(&mut h.engine, Ok(plan.build())),
        FlowOutcome::Applied(_)
    ));
    assert_eq!(h.engine.state.world.block_state(source), Some(glowstone));
    assert!(
        h.engine
            .initial_chunks
            .frame_if_current(&h.engine.state.world, target, compression)
            .is_none()
    );

    // Read the actual next full chunk batch, acknowledge its real count,
    // and require the already-visible neighbor (not just the edited center).
    let actual = drive(&mut h.engine, receive_neighbor(&mut client, target)).await;
    let new_stamp = h.engine.state.world.light_stamp(target).unwrap();
    assert_ne!(new_stamp, old_stamp);
    assert_eq!(
        new_stamp.0[4], old_stamp.0[4],
        "neighbor center revision unchanged"
    );
    assert_eq!(
        h.engine.state.world.block_state(receiver),
        Some(BlockStateId::AIR)
    );
    assert_ne!(
        h.engine.state.world.light(target).unwrap().1,
        old_block_light.as_slice(),
        "real accepted neighboring block-light image changed"
    );
    let frame = h
        .engine
        .initial_chunks
        .frame_if_current(&h.engine.state.world, target, compression)
        .unwrap();
    let mut bytes = BytesMut::from(frame.as_bytes());
    let expected = PacketFramer::new()
        .try_decode_frame(&mut bytes)
        .unwrap()
        .unwrap();
    assert!(bytes.is_empty());
    assert_ne!(actual.payload, before.payload);
    assert_eq!(actual.id, expected.id);
    assert_eq!(actual.payload, expected.payload);
    drop(client);
    h.shutdown().await;
}

struct PanicChat;
impl PluginEntry for PanicChat {
    fn id(&self) -> &str {
        "rev5-panic-chat"
    }
    fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        panic!("intentional isolated plugin callback fault")
    }
}

#[tokio::test]
async fn p1_4_plugin_and_connection_faults_are_isolated_from_tick() {
    let mut h = Harness::boot().await;
    h.engine
        .sdk
        .register_static(
            Box::new(PanicChat),
            EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_CHAT])),
            &SdkSnapshot::empty(),
        )
        .unwrap();
    let mut broken = h.connect("FaultPeer").await;
    let mut healthy = h.connect("HealthyPeer").await;
    let broken_id = player_id(&h.engine, "FaultPeer");
    let healthy_id = player_id(&h.engine, "HealthyPeer");
    let before = h.engine.sdk_callback_faults;
    let timestamp = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let chat = ChatMessage {
        message: "still-here".into(),
        timestamp,
        salt: 0,
        signature: None,
        message_count: 0,
        acknowledged: [0; 3],
        checksum: 0,
    };
    healthy.send(&chat, ChatMessage::encode_body).await;
    wait_ticks(&mut h.engine, |engine| engine.sdk_callback_faults > before).await;
    // Malformed real serverbound packet on just one admitted socket.
    broken.send_raw(play::serverbound::PLAYER_ACTION, &[]).await;
    wait_ticks(&mut h.engine, |engine| {
        !engine.connections.active_by_player.contains_key(&broken_id)
    })
    .await;
    assert!(
        h.engine
            .connections
            .active_by_player
            .contains_key(&healthy_id)
    );
    assert!(h.engine.state.players.get(healthy_id).is_some());
    // Prove the next real chat callback and actual publication still work.
    let before = h.engine.sdk_callback_faults;
    let next_chat = ChatMessage {
        message: "healthy-after-fault".into(),
        timestamp: timestamp + 1,
        ..chat
    };
    healthy.send(&next_chat, ChatMessage::encode_body).await;
    let actual = drive(&mut h.engine, async {
        loop {
            let p = healthy.play_packet(play::clientbound::SYSTEM_CHAT).await;
            if p.payload
                .windows(b"healthy-after-fault".len())
                .any(|v| v == b"healthy-after-fault")
            {
                break p;
            }
        }
    })
    .await;
    assert_eq!(actual.id, play::clientbound::SYSTEM_CHAT);
    assert!(h.engine.sdk_callback_faults > before);
    drop(broken);
    drop(healthy);
    h.shutdown().await;
}

fn set_slot(engine: &mut ArrowEngine, player: PlayerId, count: u16) {
    let item = engine
        .official
        .item_by_name("minecraft:cobblestone")
        .unwrap();
    let generation = engine.state.players.get(player).unwrap().conn_gen();
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.require(arrow_game::change::Precondition::ConnGenIs {
        player,
        expected: generation,
    });
    builder
        .push(StateOp::SetPlayerSlot {
            player,
            slot: SlotIndex(0),
            item: Some(ItemStack::new(item, count)),
        })
        .unwrap();
    assert!(matches!(
        apply(engine, Ok(builder.build())),
        FlowOutcome::Applied(_)
    ));
}

#[tokio::test]
async fn p1_5_periodic_autosave_coalesces_dirty_keys_until_interval_or_disconnect() {
    let mut h = Harness::boot().await;
    let client = h.connect("Periodic").await;
    let player = player_id(&h.engine, "Periodic");
    let start = h.engine.next_tick;
    let interval = 100;
    let boundary = ((start / interval) + 1) * interval;
    while h.engine.next_tick < boundary + 1 {
        h.engine.step_one_tick().unwrap();
    }
    wait_ticks(&mut h.engine, |engine| {
        engine.persistence.metrics().pending_commands == 0
    })
    .await;
    let base_accepted = h.engine.persistence.metrics().accepted;
    let base_written = h.engine.persistence.metrics().written;
    let base_gen = h.engine.state.players.get(player).unwrap().save_gen();
    let due = ((h.engine.next_tick / interval) + 1) * interval;
    for count in [1, 2, 3] {
        set_slot(&mut h.engine, player, count);
        assert!(h.engine.next_tick < due);
        h.engine.step_one_tick().unwrap();
        assert_eq!(h.engine.persistence.metrics().accepted, base_accepted);
        assert_eq!(
            h.engine.state.players.get(player).unwrap().save_gen(),
            base_gen
        );
    }
    assert_eq!(h.engine.persistence.dirty_key_count(), 1);
    while h.engine.next_tick < due {
        h.engine.step_one_tick().unwrap();
    }
    h.engine.step_one_tick().unwrap();
    assert_eq!(h.engine.persistence.metrics().accepted, base_accepted + 1);
    wait_ticks(&mut h.engine, |engine| {
        engine.persistence.metrics().written == base_written + 1
    })
    .await;
    assert_eq!(
        h.engine.state.players.get(player).unwrap().save_gen(),
        base_gen.next()
    );

    set_slot(&mut h.engine, player, 4);
    h.engine.step_one_tick().unwrap();
    assert_eq!(h.engine.persistence.metrics().accepted, base_accepted + 1);
    drop(client);
    wait_ticks(&mut h.engine, |engine| {
        engine.state.players.get(player).is_none()
    })
    .await;
    assert!(
        h.engine.next_tick < due + interval,
        "disconnect flushed before next autosave"
    );
    wait_ticks(&mut h.engine, |engine| {
        engine.persistence.metrics().written == base_written + 2
    })
    .await;
    let (report, root) = h.shutdown().await;
    assert_eq!(report.persistence.metrics.written, base_written + 2);
    let mut persist = PersistHandle::start(root.0.clone(), 4).unwrap();
    persist
        .try_submit(PersistCommand::Load(PersistKey::Player(
            offline_player_uuid("Periodic"),
        )))
        .unwrap();
    let read = persist.shutdown_and_drain(Duration::from_secs(10)).unwrap();
    let PersistEvent::Loaded {
        record: Some(PersistRecord::Player(record)),
        ..
    } = &read.events[0]
    else {
        panic!("actual durable record missing")
    };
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
    assert!(
        h.engine.connections.endpoints[&conn]
            .pending_teleport_id()
            .is_some()
    );
    // A valid sequenced Play action arrives while the real initial teleport
    // fence is outstanding. It must ACK without falsely promoting Ready.
    let pending_pos = BlockPos::new(100_000, 64, 100_000);
    client
        .send(
            &action(pending_pos, 70, PlayerActionStatus::StartDestroyBlock),
            PlayerAction::encode,
        )
        .await;
    drive(&mut h.engine, client.ack(70)).await;
    assert!(h.engine.connections.ready_recipient(conn).is_none());
    assert!(
        h.engine.connections.endpoints[&conn]
            .pending_teleport_id()
            .is_some()
    );
    let actual_ack = client.pending_teleport.take().unwrap();
    client.send(&actual_ack, AcceptTeleportation::encode).await;
    client.send(&PlayerLoaded, PlayerLoaded::encode).await;
    wait_ticks(&mut h.engine, |engine| {
        engine.connections.ready_recipient(conn).is_some()
    })
    .await;
    let current = h.engine.state.players.get(player).unwrap().position();
    // Real loaded, but unreachable coordinate: distinct from P0-1.
    let far = h
        .engine
        .state
        .world
        .loaded_chunk_positions()
        .into_iter()
        .map(|chunk: ChunkPos| BlockPos::new(chunk.x * 16 + 8, 64, chunk.z * 16 + 8))
        .find(|pos| {
            ((f64::from(pos.x) - current.x).powi(2) + (f64::from(pos.z) - current.z).powi(2))
                > 100.0
        })
        .unwrap();
    let state = h.engine.state.world.block_state(far).unwrap();
    let revision = h.engine.state.world.revision();
    let rejected = h.engine.inbox.metrics().rejected_count;
    let dig = action(far, 71, PlayerActionStatus::ChangeDestroyDirection);
    client.send(&dig, PlayerAction::encode).await;
    drive(&mut h.engine, client.ack(71)).await;
    let use_on = UseItemOn {
        hand: InteractionHand::MainHand,
        location: WirePos {
            x: far.x,
            y: far.y,
            z: far.z,
        },
        face: BlockFace::Up,
        cursor_x: 0.5,
        cursor_y: 0.5,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: 72,
    };
    client.send(&use_on, UseItemOn::encode).await;
    drive(&mut h.engine, client.ack(72)).await;
    assert!(h.engine.inbox.metrics().rejected_count >= rejected + 2);
    assert_eq!(h.engine.state.world.block_state(far), Some(state));
    assert_eq!(h.engine.state.world.revision(), revision);
    drop(client);
    h.shutdown().await;
}

// Observe decoded real TCP packets, not the visibility owner's cached set.
async fn visible_add(engine: &mut ArrowEngine, wire: &mut Wire, expected: i32) {
    use arrow_protocol::{ClientboundPacket, packets::display::AddEntity};
    let packet = drive(engine, wire.play_packet(AddEntity::PACKET_ID)).await;
    let mut reader = PacketReader::new(&packet.payload);
    assert_eq!(reader.read_varint().unwrap(), expected);
}

#[tokio::test]
async fn dense_membership_removes_disconnected_generation_and_announces_rejoin() {
    use arrow_protocol::{ClientboundPacket, packets::display::RemoveEntities};

    let mut h = Harness::boot().await;
    let mut a = h.connect("MemberOne").await;
    let a_id = player_id(&h.engine, "MemberOne");
    let a_entity = i32::try_from(h.engine.state.players.get(a_id).unwrap().entity_id().0).unwrap();
    let mut b = h.connect("MemberTwo").await;
    let b_id = player_id(&h.engine, "MemberTwo");
    let b_record = h.engine.state.players.get(b_id).unwrap();
    let old_gen = b_record.conn_gen();
    let uuid = b_record.uuid();
    let b_entity = i32::try_from(b_record.entity_id().0).unwrap();
    assert_ne!(a_entity, b_entity);
    visible_add(&mut h.engine, &mut a, b_entity).await;
    visible_add(&mut h.engine, &mut b, a_entity).await;

    drop(b);
    wait_ticks(&mut h.engine, |engine| {
        engine.state.players.get(b_id).is_none()
    })
    .await;
    let removal = drive(&mut h.engine, a.play_packet(RemoveEntities::PACKET_ID)).await;
    let mut reader = PacketReader::new(&removal.payload);
    assert_eq!(reader.read_varint().unwrap(), 1);
    assert_eq!(reader.read_varint().unwrap(), b_entity);
    assert!(reader.is_empty());
    wait_ticks(&mut h.engine, |engine| {
        !engine.persistence.has_unsettled_player_save(uuid)
    })
    .await;

    let mut b = h.connect("MemberTwo").await;
    assert_eq!(player_id(&h.engine, "MemberTwo"), b_id);
    let replacement = h.engine.state.players.get(b_id).unwrap();
    assert_ne!(replacement.conn_gen(), old_gen);
    let replacement_entity = i32::try_from(replacement.entity_id().0).unwrap();
    visible_add(&mut h.engine, &mut a, replacement_entity).await;
    visible_add(&mut h.engine, &mut b, a_entity).await;
    drop(a);
    drop(b);
    h.shutdown().await;
}

#[tokio::test(flavor = "current_thread")]
async fn world_substep_and_movement_export_retain_same_tick_observations() {
    use crate::tick::TickPhase;

    let mut h = Harness::boot().await;
    let mut a = h.connect("TelemetryOne").await;
    let mut b = h.connect("TelemetryTwo").await;
    let ids = [
        player_id(&h.engine, "TelemetryOne"),
        player_id(&h.engine, "TelemetryTwo"),
    ];
    let entities = ids.map(|player| {
        i32::try_from(h.engine.state.players.get(player).unwrap().entity_id().0).unwrap()
    });
    visible_add(&mut h.engine, &mut a, entities[1]).await;
    visible_add(&mut h.engine, &mut b, entities[0]).await;
    let c = h.connect("TelemetryViewA").await;
    let d = h.connect("TelemetryViewB").await;
    wait_ticks(&mut h.engine, |engine| {
        engine.post_commit.pending_packet_hints() == 0
    })
    .await;

    // Actual owner transactions produce the two distinct movement receipts;
    // no fabricated connection, metric, time, or receipt.
    let targets = ids.map(|player| {
        let owner = h.engine.state.players.get(player).unwrap();
        let mut position = owner.position();
        position.x += 0.125;
        (
            player,
            owner.conn_gen(),
            position,
            owner.rotation(),
            owner.on_ground(),
        )
    });
    for (player, generation, position, rotation, on_ground) in targets {
        let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
        plan.require(arrow_game::change::Precondition::ConnGenIs {
            player,
            expected: generation,
        });
        plan.push(StateOp::SetPlayerPosition {
            player,
            position,
            rotation,
            on_ground: Some(on_ground),
        })
        .unwrap();
        assert!(matches!(
            apply(&mut h.engine, Ok(plan.build())),
            FlowOutcome::Applied(_)
        ));
        assert_eq!(
            h.engine.state.players.get(player).unwrap().position(),
            position
        );
    }
    assert_eq!(h.engine.post_commit.pending_packet_hints(), 2);

    let tick = h.engine.step_one_tick().unwrap();
    let observed = tick
        .telemetry
        .world_substeps
        .expect("actual World substeps");
    assert_eq!(observed.movement, h.engine.connections.movement_dispatch);
    assert_eq!(observed.movement.position_hints, 2);
    assert!(observed.movement.attempts > 0);
    assert_eq!(h.engine.post_commit.pending_packet_hints(), 0);

    let phase = TickPhase::WorldChunkStageAndLight;
    let outer_wall = tick
        .phase_timings
        .get(&phase)
        .copied()
        .expect("actual World wall span");
    let outer_cpu = tick
        .phase_cpu_timings
        .get(&phase)
        .copied()
        .expect("actual World CPU span");
    let timings = [
        ("tick_containers", observed.tick_containers),
        ("advance_world_wire", observed.advance_world_wire),
        ("reconcile_visibility", observed.reconcile_visibility),
        ("dispatch_receipts", observed.dispatch_receipts),
    ];
    for (_, timing) in timings {
        assert!(timing.wall_us <= outer_wall);
        if let (Some(cpu), Some(outer)) = (timing.cpu_us, outer_cpu) {
            assert!(cpu <= outer);
        }
    }

    // Reset in the next real World phase must not alter the earlier report.
    let idle = h.engine.step_one_tick().unwrap();
    assert_eq!(idle.tick_index, tick.tick_index + 1);
    let idle_observed = idle
        .telemetry
        .world_substeps
        .expect("actual next World substeps");
    assert_eq!(
        idle_observed.movement,
        h.engine.connections.movement_dispatch
    );
    assert_eq!(idle_observed.movement.position_hints, 0);

    assert_world_export(&tick);

    drop(a);
    drop(b);
    drop(c);
    drop(d);
    let (stop, _) = h.shutdown().await;
    assert_eq!(stop.persistence.metrics.unresolved_failed_saves, 0);
}

async fn expect_encoded(wire: &mut Wire, frame: &arrow_protocol::EncodedPacket) {
    // Harness::boot explicitly disables compression, as does this framer.
    let mut bytes = BytesMut::from(frame.as_bytes());
    let expected = PacketFramer::new()
        .try_decode_frame(&mut bytes)
        .unwrap()
        .unwrap();
    assert!(bytes.is_empty());
    let actual = tokio::time::timeout(Duration::from_secs(10), wire.play_packet(expected.id))
        .await
        .expect("actual accepted frame reached socket");
    assert_eq!(actual.id, expected.id);
    assert_eq!(actual.payload, expected.payload);
}

// Current-thread fixture: no await between actual credit preflight, filling
// the real slow endpoint and calling the synchronous movement owner. The
// listener's socket task cannot free those credits during this span.
async fn dense_pressure_case(older_suffix: bool) {
    use crate::publish::OutboundFrame;
    use arrow_protocol::{NbtTag, packets::play::SystemChat};

    let mut h = Harness::boot().await;
    let mut a = h.connect("MoverOne").await;
    let mut b = h.connect("MoverTwo").await;
    let mut healthy = h.connect("Healthy").await;
    let mut slow = h.connect("Slow").await;
    let ids = ["MoverOne", "MoverTwo", "Healthy", "Slow"].map(|name| player_id(&h.engine, name));
    let connections = ids.map(|player| h.engine.connections.active_by_player[&player]);
    let slow_conn = connections[3];

    let mut movers = ids[..2]
        .iter()
        .map(|&id| (id, Some(h.engine.state.players.get(id).unwrap().conn_gen())))
        .collect::<Vec<_>>();
    movers.sort_by_key(|&(id, _)| id);
    let framer = PacketFramer::new();
    let expected = expected_movements(&h.engine, &movers, &framer);
    let filler = framer
        .encode_to_encoded(&SystemChat {
            content: NbtTag::String("already queued".into()),
            overlay: false,
        })
        .unwrap();
    let older = framer
        .encode_to_encoded(&SystemChat {
            content: NbtTag::String("older retained suffix".into()),
            overlay: false,
        })
        .unwrap();
    let cap = fill_recipient(
        &mut h.engine,
        &connections,
        &filler,
        &older,
        &expected,
        older_suffix,
    )
    .await;
    // Old globally-rejecting dense path returns None in either case. A
    // successful partial dense path must actually own all new dispositions.
    let result = h
        .engine
        .connections
        .try_publish_dense_movement(&h.engine.state, &movers, h.engine.inbox.metrics_mut(), cap)
        .expect("one pressured observer must not disable healthy dense delivery");
    let counters = h.engine.connections.movement_dispatch;
    assert_eq!(counters.fallback_runs, 0);
    assert_eq!(counters.batch_viewers, 3);
    assert_eq!(counters.pending_viewers, usize::from(older_suffix));
    assert_eq!(
        counters.capacity_limited_viewers,
        usize::from(!older_suffix)
    );
    assert_eq!(result.queued_frames, 4); // 1 each to movers, 2 to healthy
    assert_eq!(result.retained_frames, 2);
    assert_eq!(
        (
            result.visual_drops,
            result.closed_frames,
            result.stale_frames,
            result.indeterminate_frames,
            result.closed_connections
        ),
        (0, 0, 0, 0, 0)
    );
    let suffix = h.engine.connections.pending_frames.get(&slow_conn).unwrap();
    let wanted = older_suffix
        .then_some(&older)
        .into_iter()
        .chain(expected.iter().map(|(_, packet)| packet))
        .collect::<Vec<_>>();
    assert_eq!(suffix.len(), wanted.len());
    for (actual, expected) in suffix.iter().zip(&wanted) {
        assert!(matches!(actual, OutboundFrame::Critical(packet) if packet == *expected));
    }
    assert!(connections[..3].iter().all(|conn| {
        h.engine
            .connections
            .pending_frames
            .get(conn)
            .is_none_or(|q| q.is_empty())
    }));

    // Actual healthy sockets observe exactly the expected authoritative pose
    // frames, in mover order; each mover's own ID is excluded.
    expect_encoded(
        &mut a,
        &expected.iter().find(|(id, _)| *id != ids[0]).unwrap().1,
    )
    .await;
    expect_encoded(
        &mut b,
        &expected.iter().find(|(id, _)| *id != ids[1]).unwrap().1,
    )
    .await;
    for (_, frame) in &expected {
        expect_encoded(&mut healthy, frame).await;
    }
    for _ in 0..cap {
        expect_encoded(&mut slow, &filler).await;
    }
    // Transfer previously retained charges through the real FIFO owner.
    tokio::time::timeout(Duration::from_secs(10), async {
        while h.engine.connections.pending_frames.contains_key(&slow_conn) {
            let flushed = h
                .engine
                .connections
                .flush_publication(h.engine.inbox.metrics_mut());
            assert_eq!(
                (flushed.closed_connections, flushed.indeterminate_frames),
                (0, 0)
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    if older_suffix {
        expect_encoded(&mut slow, &older).await;
    }
    for (_, frame) in &expected {
        expect_encoded(&mut slow, frame).await;
    }
    assert!(
        connections
            .iter()
            .all(|conn| h.engine.connections.ready_recipient(*conn).is_some())
    );
    drop(a);
    drop(b);
    drop(healthy);
    drop(slow);
    h.shutdown().await;
}

#[tokio::test(flavor = "current_thread")]
async fn dense_movement_one_full_recipient_keeps_healthy_batch_and_fifo() {
    dense_pressure_case(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn dense_movement_older_suffix_precedes_new_movement_for_slow_peer() {
    dense_pressure_case(true).await;
}

async fn fill_recipient(
    engine: &mut ArrowEngine,
    connections: &[crate::net::ConnId; 4],
    filler: &arrow_protocol::EncodedPacket,
    older: &arrow_protocol::EncodedPacket,
    expected: &[(PlayerId, arrow_protocol::EncodedPacket)],
    older_suffix: bool,
) -> usize {
    use crate::publish::OutboundFrame;
    let recipient = engine.connections.ready_recipient(connections[3]).unwrap();
    let cap = engine.config.network.critical_cap;
    let fill_bytes = cap.checked_mul(filler.len()).unwrap();
    let movement_bytes = expected.iter().map(|(_, frame)| frame.len()).sum::<usize>();
    assert!(cap >= 3);
    assert!(
        fill_bytes
            .checked_add(older.len())
            .unwrap()
            .checked_add(movement_bytes)
            .unwrap()
            <= engine.config.network.max_outbound_bytes,
        "fixture isolates frame credits from byte exhaustion"
    );
    wait_ticks(engine, |engine| {
        connections.iter().all(|conn| {
            engine.connections.ready_recipient(*conn).is_some()
                && engine
                    .connections
                    .pending_frames
                    .get(conn)
                    .is_none_or(|q| q.is_empty())
                && engine.connections.endpoints[conn].can_send_critical_batch(cap, fill_bytes)
        })
    })
    .await;

    for _ in 0..cap {
        engine
            .connections
            .endpoints
            .get_mut(&connections[3])
            .unwrap()
            .try_send_critical(filler.clone(), engine.inbox.metrics_mut())
            .unwrap();
    }
    assert!(
        !engine.connections.endpoints[&connections[3]].can_send_critical_batch(1, filler.len())
    );
    assert!(connections[..3].iter().all(|conn| {
        engine.connections.endpoints[conn].can_send_critical_batch(2, movement_bytes)
    }));
    if older_suffix {
        let prior = engine.connections.publish_critical_frames(
            recipient,
            vec![OutboundFrame::Critical(older.clone())],
            engine.inbox.metrics_mut(),
            cap,
        );
        assert_eq!(prior.queued_frames, 0);
        assert_eq!(prior.retained_frames, 1);
        assert_eq!(prior.closed_connections, 0);
    } else {
        assert!(
            engine
                .connections
                .pending_frames
                .get(&connections[3])
                .is_none_or(|q| q.is_empty())
        );
    }
    cap
}

fn expected_movements(
    engine: &ArrowEngine,
    movers: &[(PlayerId, Option<arrow_game::types::ConnGen>)],
    framer: &PacketFramer,
) -> Vec<(PlayerId, arrow_protocol::EncodedPacket)> {
    use arrow_protocol::packets::{display::TeleportEntity, play::PlayerPositionFlags};
    movers
        .iter()
        .map(|&(id, _)| {
            let record = engine.state.players.get(id).unwrap();
            let p = record.position();
            let r = record.rotation();
            let packet = TeleportEntity {
                entity_id: i32::try_from(record.entity_id().0).unwrap(),
                position: glam::DVec3::new(p.x, p.y, p.z),
                delta_movement: glam::DVec3::ZERO,
                yaw: r.yaw,
                pitch: r.pitch,
                flags: PlayerPositionFlags::DELTA_X
                    | PlayerPositionFlags::DELTA_Y
                    | PlayerPositionFlags::DELTA_Z,
                on_ground: record.on_ground(),
            };
            (id, framer.encode_to_encoded(&packet).unwrap())
        })
        .collect()
}

async fn receive_neighbor(client: &mut Wire, target: ChunkPos) -> RawPacket {
    let coords = |packet: &RawPacket| {
        let mut reader = PacketReader::new(&packet.payload);
        ChunkPos::new(reader.read_i32().unwrap(), reader.read_i32().unwrap())
    };

    let mut count = None;
    let mut neighbor = None;
    loop {
        let packet = client.recv().await;
        match packet.id {
            play::clientbound::CHUNK_BATCH_START => {
                assert!(packet.payload.is_empty() && count.replace(0i32).is_none());
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                *count.as_mut().expect("real chunk batch start") += 1;
                if coords(&packet) == target {
                    assert!(neighbor.replace(packet).is_none());
                }
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                let mut reader = PacketReader::new(&packet.payload);
                let stated = reader.read_varint().unwrap();
                assert!(stated > 0 && reader.is_empty() && count.take() == Some(stated));
                client
                    .send(
                        &ChunkBatchReceived {
                            chunks_per_tick: 8.0,
                        },
                        ChunkBatchReceived::encode,
                    )
                    .await;
                if let Some(packet) = neighbor.take() {
                    break packet;
                }
            }
            play::clientbound::KEEP_ALIVE => {
                client
                    .send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                    .await;
            }
            play::clientbound::DISCONNECT => panic!("neighbor-light client disconnected"),
            _ => {}
        }
    }
}

fn assert_world_export(tick: &crate::tick::TickReport) {
    use crate::tick::TickMetrics;
    use std::num::NonZeroUsize;
    let observed = tick.telemetry.world_substeps.unwrap();
    let phase = crate::tick::TickPhase::WorldChunkStageAndLight;
    let timings = [
        ("tick_containers", observed.tick_containers),
        ("advance_world_wire", observed.advance_world_wire),
        ("reconcile_visibility", observed.reconcile_visibility),
        ("dispatch_receipts", observed.dispatch_receipts),
    ];
    // Use the real unchanged TickReport as the sole retained sample. This
    // makes the max projection non-vacuous regardless of machine speed.
    let mut retained = TickMetrics::new(NonZeroUsize::new(1).unwrap());
    retained.record(tick.clone());
    let summary = retained.export_report();
    assert_eq!(summary.window_samples, 1);
    let row = summary
        .max_duration_tick
        .as_ref()
        .expect("actual retained tick");
    assert_eq!(row.tick_index, tick.tick_index);
    assert_eq!(row.duration_us, tick.duration_us);
    assert_eq!(
        row.phase_wall_us.get(&phase),
        tick.phase_timings.get(&phase)
    );
    assert_eq!(
        row.phase_cpu_us.get(&phase),
        tick.phase_cpu_timings.get(&phase)
    );
    assert_eq!(row.world_substeps, Some(observed));
    assert_eq!(row.completed, tick.telemetry.completed);
    assert_eq!(row.backlog, tick.telemetry.backlog);
    assert_eq!(row.traffic, tick.telemetry.traffic);
    // No fabricated overrun: the same projection must appear in the
    // overrun list exactly when the actual retained tick exceeded budget.
    assert_eq!(
        summary.retained_overrun_count,
        usize::from(tick.over_budget())
    );
    assert_eq!(
        summary.retained_overrun_ticks.len(),
        usize::from(tick.over_budget())
    );
    assert_eq!(summary.omitted_overrun_count, 0);
    if tick.over_budget() {
        assert_eq!(&summary.retained_overrun_ticks[0], row);
    }

    let json = serde_json::to_value(&summary).unwrap();
    let exported = &json["max_duration_tick"]["world_substeps"];
    for (name, timing) in timings {
        let actual = exported.get(name).expect("named World substep");
        assert_eq!(actual["wall_us"].as_u64(), Some(timing.wall_us));
        let cpu = actual.get("cpu_us").expect("CPU field (possibly null)");
        match timing.cpu_us {
            Some(us) => assert_eq!(cpu.as_u64(), Some(us)),
            None => assert!(cpu.is_null()),
        }
    }
    let movement = observed.movement;
    for (name, count) in [
        ("attempts", movement.attempts),
        ("position_hints", movement.position_hints),
        ("fallback_runs", movement.fallback_runs),
        ("sparse_runs", movement.sparse_runs),
        ("batch_viewers", movement.batch_viewers),
        ("pending_viewers", movement.pending_viewers),
        (
            "capacity_limited_viewers",
            movement.capacity_limited_viewers,
        ),
    ] {
        assert_eq!(
            exported["movement"][name].as_u64(),
            Some(u64::try_from(count).unwrap())
        );
    }
    if tick.over_budget() {
        assert_eq!(
            json["retained_overrun_ticks"][0]["world_substeps"],
            *exported
        );
    }
}

#[cfg(unix)]
fn mixed_arw_config(root: &TestRoot) -> EngineConfig {
    let mut config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: root.0.clone(),
        plugins_dir: root.0.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .expect("pinned official generated directory"),
        max_players: 4,
        view_distance: 2,
        storage_format: crate::config::WorldStorageFormat::ArwV2Wal,
        ..EngineConfig::default()
    };
    config.runtime.stop_timeout_ms = 30_000;
    config
}

#[cfg(unix)]
fn assert_mixed_arw_stop(r: EngineStopReport, wrote: bool) {
    assert_eq!(
        (
            r.critical_overflows,
            r.snapshot_overflows,
            r.sdk_command_overflows,
            r.sdk_callback_faults,
            r.closed_unsent_frames
        ),
        (0, 0, 0, 0, 0)
    );
    let m = r.persistence.metrics;
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves,
            m.failed
        ),
        (0, 0, 0, 0)
    );
    if wrote {
        assert!(m.written > 0);
    }
}

#[cfg(unix)]
fn assert_mixed_arw_layout(root: &std::path::Path) {
    fn visit(dir: &std::path::Path, archives: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(&path, archives);
            } else {
                assert!(
                    !(dir.file_name().is_some_and(|s| s == "chunks")
                        && path.extension().is_some_and(|s| s == "json"))
                );
                if path.extension().is_some_and(|s| s == "arw") {
                    *archives += 1;
                }
            }
        }
    }
    assert!(
        std::fs::read(root.join("arw_v2.mode"))
            .unwrap()
            .starts_with(b"ARWWLD02:durable-v1")
    );
    assert!(root.join("arw_v2.ready").is_file());
    let mut archives = 0;
    visit(root, &mut archives);
    assert!(archives > 0);
}

#[cfg(unix)]
fn assert_mixed_arw_timed_index(
    engine: &ArrowEngine,
    selected: &BTreeSet<BlockPos>,
    expected: &BTreeSet<BlockPos>,
) {
    let actual: BTreeSet<_> = engine
        .state
        .world
        .timed_block_entities()
        .iter()
        .copied()
        .filter(|p| selected.contains(p))
        .collect();
    assert_eq!(&actual, expected);
}

#[cfg(unix)]
struct MixedArwExpected {
    pos: BlockPos,
    state: BlockStateId,
    kind: String,
    generation: arrow_game::types::BlockEntityGen,
    capacity: usize,
    slot: usize,
    stack: ItemStack,
}

#[cfg(unix)]
fn commit_mixed_arw_container(
    engine: &mut ArrowEngine,
    pos: BlockPos,
    i: usize,
) -> MixedArwExpected {
    use arrow_game::change::Precondition;
    use arrow_world::nbt::{TypedNbtCompound, TypedNbtValue};
    let (name, capacity, slot, item_name) = match i % 3 {
        0 => (
            "minecraft:chest[facing=north,type=single]",
            27,
            26,
            "minecraft:stone",
        ),
        1 => ("minecraft:furnace[lit=false]", 3, 0, "minecraft:iron_ore"),
        _ => (
            "minecraft:hopper[facing=east,enabled=true]",
            5,
            0,
            "minecraft:stone",
        ),
    };
    let state = engine.official.block_state_by_name(name).unwrap();
    let kind = engine
        .official
        .block_entity_type_name(engine.official.block_entity_type_for_state(state).unwrap())
        .unwrap()
        .to_owned();
    let item = engine.official.item_by_name(item_name).unwrap();
    let stack = ItemStack::new(item, u16::try_from(i / 3 % 8 + 1).unwrap());
    let mut nbt = TypedNbtCompound::new();
    if i % 3 == 2 {
        nbt.insert("TransferCooldown", TypedNbtValue::Int(8));
    }

    let mut place = PlannedTxBuilder::new(MutationCause::PlayerAction);
    place.require(Precondition::BlockStateIs {
        pos,
        expected: BlockStateId::AIR,
    });
    place
        .push(StateOp::PlaceBlockEntity {
            pos,
            state,
            kind: kind.clone(),
            container_capacity: Some(capacity),
            nbt,
        })
        .unwrap();
    assert!(
        matches!(apply(engine, Ok(place.build())), FlowOutcome::Applied(_)),
        "actual placement failed at {pos:?}"
    );
    let (generation, rev) = {
        let b = engine.world_block_entity(pos).unwrap();
        assert_eq!(b.kind, kind);
        assert_eq!(b.container().unwrap().capacity(), capacity);
        assert!(b.container().unwrap().iter().next().is_none());
        assert!(b.r#gen.0 > 0);
        (b.r#gen, b.container_rev())
    };

    let mut fill = PlannedTxBuilder::new(MutationCause::PlayerAction);
    fill.require(Precondition::BlockEntityGenIs {
        pos,
        expected: generation,
    });
    fill.require(Precondition::ContainerRevIs { pos, expected: rev });
    fill.push(StateOp::SetContainerSlot {
        pos,
        slot,
        item: Some(stack.clone()),
    })
    .unwrap();
    assert!(
        matches!(apply(engine, Ok(fill.build())), FlowOutcome::Applied(_)),
        "actual slot commit failed at {pos:?}"
    );
    let b = engine.world_block_entity(pos).unwrap();
    assert_eq!(b.r#gen, generation);
    assert!(b.container_rev() > rev);
    MixedArwExpected {
        pos,
        state,
        kind,
        generation,
        capacity,
        slot,
        stack,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn n3_arw_mixed_1002_containers_committed_checkpoint_reload() {
    use arrow_world::nbt::TypedNbtValue;

    const PER_KIND: usize = 334;
    const COUNT: usize = 3 * PER_KIND;
    let root = TestRoot::new();
    let mut engine = ArrowEngine::boot(mixed_arw_config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    // Discover actual loaded air, not a fabricated world or player. Interior
    // positions two apart leave real air between container endpoints.
    let mut positions = Vec::with_capacity(COUNT);
    'find: for chunk in engine.state.world.loaded_chunk_positions() {
        for y in (66..=94).step_by(2) {
            for x in (2..=12).step_by(2) {
                for z in (2..=12).step_by(2) {
                    let p = BlockPos::new(chunk.x * 16 + x, y, chunk.z * 16 + z);
                    if engine.world_block_state(p) == Some(BlockStateId::AIR)
                        && engine.world_block_entity(p).is_none()
                        && engine.world_block_state(BlockPos::new(p.x + 1, p.y, p.z))
                            == Some(BlockStateId::AIR)
                        && engine.world_block_state(BlockPos::new(p.x, p.y + 1, p.z))
                            == Some(BlockStateId::AIR)
                    {
                        positions.push(p);
                        if positions.len() == COUNT {
                            break 'find;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(positions.len(), COUNT);
    let selected: BTreeSet<_> = positions.iter().copied().collect();
    assert_eq!(selected.len(), COUNT);
    let mut timed = BTreeSet::new();
    let mut expected = Vec::with_capacity(COUNT);
    for (i, pos) in positions.into_iter().enumerate() {
        expected.push(commit_mixed_arw_container(&mut engine, pos, i));
        if i % 3 != 0 {
            assert!(timed.insert(pos));
        }
        if (i + 1) % 16 == 0 {
            engine.step_one_tick().unwrap();
            wait_ticks(&mut engine, |e| {
                e.post_commit.pending_neighbors() == 0 && e.post_commit.pending_packet_hints() == 0
            })
            .await;
        }
    }
    assert_eq!(expected.len(), COUNT);
    assert_eq!(timed.len(), 2 * PER_KIND);
    assert_mixed_arw_timed_index(&engine, &selected, &timed);

    // Each hopper has a real initial cooldown. No adjacent BE or fuel:
    // items remain conserved, while genuine scheduler changes are durable.
    for _ in 0..8 {
        engine.step_one_tick().unwrap();
    }
    let mut before = Vec::with_capacity(COUNT);
    for (i, expected) in expected.into_iter().enumerate() {
        let MixedArwExpected {
            pos,
            state,
            kind,
            generation,
            capacity,
            slot,
            stack,
        } = expected;
        assert_eq!(engine.world_block_state(pos), Some(state));
        let b = engine.world_block_entity(pos).unwrap();
        assert_eq!(b.kind, kind);
        assert_eq!(b.r#gen, generation);
        let container = b.container().unwrap();
        assert_eq!(container.capacity(), capacity);
        assert_eq!(
            container
                .iter()
                .map(|(i, s)| (i, s.clone()))
                .collect::<Vec<_>>(),
            vec![(slot, stack)]
        );
        if i % 3 == 2 {
            assert_eq!(b.nbt.get("TransferCooldown"), Some(&TypedNbtValue::Int(0)));
        }
        before.push((pos, state, b.clone()));
    }
    let high = engine.world_be_gen_high_water();
    assert!(before.iter().all(|(_, _, b)| b.r#gen.0 <= high));
    // Actual shutdown dispatches receipts, drives persistence, queues ARW
    // shutdown compaction, drains accepted work, and fails on isolation.
    assert_mixed_arw_stop(engine.shutdown().await.unwrap(), true);
    assert_mixed_arw_layout(&root.0);

    let reboot = ArrowEngine::boot(mixed_arw_config(&root)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    assert_eq!(reboot.world_be_gen_high_water(), high);
    assert_mixed_arw_timed_index(&reboot, &selected, &timed);
    for (pos, state, old) in before {
        assert_eq!(reboot.world_block_state(pos), Some(state));
        assert_eq!(
            reboot.world_block_entity(pos),
            Some(&old),
            "restored {pos:?}"
        );
    }
    assert_mixed_arw_stop(reboot.shutdown().await.unwrap(), false);
    assert_mixed_arw_layout(&root.0);
}

/// 300 players joining at once on ARW: one load per tick kept the last ones
/// waiting past the 15 s negotiation timeout. One dispatch must hand over
/// every waiting load, so no second dispatch happens in this test.
#[cfg(unix)]
#[tokio::test]
async fn n3_arw_player_loads_are_dispatched_together() {
    const LOADS: usize = 300;
    let root = TestRoot::new();
    let mut engine = ArrowEngine::boot(mixed_arw_config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    let mut waiting = BTreeSet::new();
    for _ in 0..LOADS {
        let uuid = uuid::Uuid::new_v4();
        assert!(waiting.insert(uuid));
        engine
            .persistence
            .enqueue(PersistCommand::Load(PersistKey::Player(uuid)))
            .unwrap();
    }
    engine
        .persistence
        .dispatch_ready_loads(&engine.connections.ids, &engine.post_commit)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !waiting.is_empty() {
            match engine.persistence.poll_event().unwrap() {
                Some(PersistEvent::Loaded {
                    key: PersistKey::Player(uuid),
                    ..
                }) => assert!(waiting.remove(&uuid), "completed twice: {uuid}"),
                Some(event) => panic!("unexpected completion: {event:?}"),
                None => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} loads were never handed over", waiting.len()));
    assert_mixed_arw_stop(engine.shutdown().await.unwrap(), false);
}

/// The run report counts a checkpoint once it is durable, not when it is
/// handed to the worker, and gives the size of the whole epoch.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn n3_arw_checkpoint_stats_count_only_durable_saves() {
    let root = TestRoot::new();
    let mut engine = ArrowEngine::boot(mixed_arw_config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    for (i, x) in [2, 18, 34].into_iter().enumerate() {
        commit_mixed_arw_container(&mut engine, BlockPos::new(x - 16, 80, 2), i);
    }
    engine.dispatch_receipts().unwrap();
    assert_eq!(
        engine.persistence.checkpoint_stats(),
        CheckpointStats::default()
    );
    engine.persist_dispatch(100, false).unwrap();
    assert_eq!(
        engine.persistence.checkpoint_stats().acknowledged,
        0,
        "handed over is not durable"
    );
    wait_ticks(&mut engine, |e| {
        e.persistence.checkpoint_stats().acknowledged != 0
    })
    .await;
    let stats = engine.persistence.checkpoint_stats();
    assert_eq!(stats.acknowledged, 1);
    assert_eq!(stats.total_keys, 3, "three changed chunks, no players");
    assert_eq!(stats.peak_keys, 3);
    assert!(stats.peak_payload_bytes > 0);
    assert_mixed_arw_stop(engine.shutdown().await.unwrap(), true);
}

#[path = "inventory_diff_tests.rs"]
mod inventory_diff_tests;
