//! Actual TCP chunk refresh heightmap witness; test-only socket fixture.

#[cfg(test)]
use std::{future::Future, net::SocketAddr, path::PathBuf, time::Duration};

#[cfg(test)]
use arrow_game::{
    change::{MutationCause, PlannedTxBuilder, Precondition, StateOp},
    types::{BlockPos, BlockStateId, ChunkPos},
};
#[cfg(test)]
use arrow_protocol::{
    Flate2Compressor, PROTOCOL_VERSION, PacketFramer, PacketReader, ProtocolResult, RawPacket,
    ServerboundPacket,
    generated::packet_ids::{configuration, login, play},
    offline_player_uuid,
    packets::{
        config::{ClientInformation, ConfigurationAcknowledged, SelectKnownPacksC2S},
        handshake::{Intention, IntentionNextState},
        login::{LoginAcknowledged, LoginFinished, LoginHello},
        play::{AcceptTeleportation, ChunkBatchReceived, PlayerLoaded},
    },
};
#[cfg(test)]
use arrow_world::{
    block_props::official_block_physics_26_3,
    types::{MAX_Y, MIN_Y},
};
#[cfg(test)]
use bytes::BytesMut;
#[cfg(test)]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

#[cfg(test)]
use super::{ArrowEngine, packets::EventFreeHooks};
#[cfg(test)]
use crate::{
    config::EngineConfig,
    flow::{CommitExecutor, FlowOutcome, FlowRunner},
};

#[cfg(test)]
const CLIENT: &str = "HeightmapOwner";
#[cfg(test)]
const WAIT: Duration = Duration::from_secs(30);

#[cfg(test)]
type ColumnHeights = [u16; 3];

#[cfg(test)]
struct TestRoot(PathBuf);

#[cfg(test)]
impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-heightmap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("heightmap scratch cleanup: {error}");
        }
    }
}

/// Drive the real tick owner while awaiting actual socket IO.
#[cfg(test)]
async fn drive<T>(engine: &mut ArrowEngine, future: impl Future<Output = T>) -> T {
    tokio::pin!(future);
    tokio::time::timeout(WAIT, async {
        loop {
            tokio::select! {
                output = &mut future => return output,
                _ = tokio::time::sleep(Duration::from_millis(1)) => {
                    engine.step_one_tick().unwrap();
                }
            }
        }
    })
    .await
    .expect("real engine/socket deadline")
}

#[cfg(test)]
struct Wire {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    received: BytesMut,
}

#[cfg(test)]
impl Wire {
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

    async fn recv(&mut self) -> RawPacket {
        loop {
            if let Some(packet) = self.framer.try_decode_frame(&mut self.received).unwrap() {
                return packet;
            }
            assert_ne!(self.stream.read_buf(&mut self.received).await.unwrap(), 0);
        }
    }

    async fn configuration(&mut self, addr: SocketAddr) {
        self.send(
            &Intention {
                protocol_version: PROTOCOL_VERSION,
                server_address: addr.ip().to_string(),
                server_port: addr.port(),
                next_state: IntentionNextState::Login,
            },
            Intention::encode,
        )
        .await;
        self.send(
            &LoginHello {
                username: CLIENT.into(),
                player_uuid: offline_player_uuid(CLIENT),
            },
            LoginHello::encode,
        )
        .await;
        let packet = self.recv().await;
        assert_eq!(packet.id, login::clientbound::LOGIN_FINISHED);
        let mut reader = PacketReader::new(&packet.payload);
        assert_eq!(LoginFinished::decode(&mut reader).unwrap().username, CLIENT);
        assert!(reader.is_empty());
        self.send(&LoginAcknowledged, LoginAcknowledged::encode)
            .await;
        self.send(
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
            let packet = self.recv().await;
            match packet.id {
                configuration::clientbound::SELECT_KNOWN_PACKS => {
                    self.send(
                        &SelectKnownPacksC2S { packs: Vec::new() },
                        SelectKnownPacksC2S::encode,
                    )
                    .await;
                }
                configuration::clientbound::FINISH_CONFIGURATION => {
                    self.send(
                        &ConfigurationAcknowledged,
                        ConfigurationAcknowledged::encode,
                    )
                    .await;
                    break;
                }
                configuration::clientbound::KEEP_ALIVE => {
                    self.send_raw(configuration::serverbound::KEEP_ALIVE, &packet.payload)
                        .await;
                }
                configuration::clientbound::REGISTRY_DATA
                | configuration::clientbound::UPDATE_TAGS
                | configuration::clientbound::UPDATE_ENABLED_FEATURES => {}
                other => panic!("unexpected actual configuration packet {other}"),
            }
        }
    }

    async fn teleport(&mut self, packet: &RawPacket) {
        let mut reader = PacketReader::new(&packet.payload);
        let teleport_id = reader.read_varint().unwrap();
        let position = reader.read_dvec3().unwrap();
        reader.read_dvec3().unwrap();
        let yaw = reader.read_f32().unwrap();
        let pitch = reader.read_f32().unwrap();
        assert_eq!(reader.read_i32().unwrap(), 0);
        assert!(reader.is_empty());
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
    }

    async fn finish_batch(&mut self, packet: &RawPacket, actual_count: i32) {
        let mut reader = PacketReader::new(&packet.payload);
        assert!(actual_count > 0);
        assert_eq!(reader.read_varint().unwrap(), actual_count);
        assert!(reader.is_empty());
        self.send(
            &ChunkBatchReceived {
                chunks_per_tick: 8.0,
            },
            ChunkBatchReceived::encode,
        )
        .await;
    }

    async fn connect(addr: SocketAddr, target: ChunkPos) -> (Self, RawPacket) {
        let mut wire = Self {
            stream: TcpStream::connect(addr).await.unwrap(),
            framer: PacketFramer::new(),
            received: BytesMut::new(),
        };
        wire.configuration(addr).await;
        let mut login_seen = false;
        let mut teleport_seen = false;
        let mut count = None;
        let mut initial = None;
        let mut target_batch_finished = false;
        while !(login_seen && teleport_seen && target_batch_finished) {
            let packet = wire.recv().await;
            match packet.id {
                play::clientbound::LOGIN => login_seen = true,
                play::clientbound::PLAYER_POSITION => {
                    wire.teleport(&packet).await;
                    teleport_seen = true;
                }
                play::clientbound::CHUNK_BATCH_START => {
                    assert!(packet.payload.is_empty() && count.replace(0).is_none());
                }
                play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                    *count.as_mut().expect("initial chunk batch start") += 1;
                    if chunk_coords(&packet) == target {
                        assert!(initial.replace(packet).is_none());
                    }
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    wire.finish_batch(&packet, count.take().unwrap()).await;
                    target_batch_finished = initial.is_some();
                }
                play::clientbound::KEEP_ALIVE => {
                    wire.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await;
                }
                play::clientbound::DISCONNECT => panic!("initial Play disconnected"),
                _ => {}
            }
        }
        wire.send(&PlayerLoaded, PlayerLoaded::encode).await;
        (wire, initial.unwrap())
    }

    async fn receive_target(&mut self, target: ChunkPos) -> RawPacket {
        let mut count = None;
        let mut found = None;
        loop {
            let packet = self.recv().await;
            match packet.id {
                play::clientbound::CHUNK_BATCH_START => {
                    assert!(packet.payload.is_empty() && count.replace(0).is_none());
                }
                play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                    *count.as_mut().expect("refresh chunk batch start") += 1;
                    if chunk_coords(&packet) == target {
                        assert!(found.replace(packet).is_none());
                    }
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    self.finish_batch(&packet, count.take().unwrap()).await;
                    if let Some(packet) = found.take() {
                        return packet;
                    }
                }
                play::clientbound::KEEP_ALIVE => {
                    self.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await;
                }
                play::clientbound::DISCONNECT => panic!("heightmap refresh disconnected"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
fn chunk_coords(packet: &RawPacket) -> ChunkPos {
    assert_eq!(packet.id, play::clientbound::LEVEL_CHUNK_WITH_LIGHT);
    let mut reader = PacketReader::new(&packet.payload);
    ChunkPos::new(reader.read_i32().unwrap(), reader.read_i32().unwrap())
}

#[cfg(test)]
async fn wait_ready(engine: &mut ArrowEngine, target: ChunkPos) {
    let uuid = offline_player_uuid(CLIENT);
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some((player, p)) = engine.state.players.by_uuid(uuid)
                && let Some(conn) = engine.connections.active_by_player.get(&player)
                && engine.connections.ready_recipient(*conn).is_some()
                && engine
                    .connections
                    .endpoints
                    .get(conn)
                    .is_some_and(|io| io.pending_teleport_id().is_none())
                && engine
                    .connections
                    .chunk_views
                    .get(&(player, p.conn_gen()))
                    .is_some_and(|view| view.visible.contains(&target))
            {
                return;
            }
            engine.step_one_tick().unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("actual visible ready recipient deadline");
}

/// Independently scan authoritative live blocks; do not call the production
/// heightmap calculator, packer, cache or decode helper.
#[cfg(test)]
fn independent_column(engine: &ArrowEngine, x: i32, z: i32) -> ColumnHeights {
    let mut result = [0; 3];
    for y in (MIN_Y..=MAX_Y).rev() {
        let state = engine.world_block_state(BlockPos::new(x, y, z)).unwrap();
        let physics = official_block_physics_26_3(state.0).expect("official block state");
        let matches = [
            !physics.is_air(),
            physics.blocks_motion() || physics.has_fluid(),
            physics.blocks_motion_no_leaves() || physics.has_fluid(),
        ];
        for (height, matched) in result.iter_mut().zip(matches) {
            if *height == 0 && matched {
                *height = u16::try_from(y + 1 - MIN_Y).unwrap();
            }
        }
    }
    result
}

/// Protocol 777 has three client heightmaps, 256 column indices, seven
/// non-spanning 9-bit entries per word, 37 words. Decode directly from
/// actual received packet bytes, not from the server's calculated array.
#[cfg(test)]
fn wire_column(packet: &RawPacket, target: ChunkPos, x: usize, z: usize) -> ColumnHeights {
    assert_eq!(chunk_coords(packet), target);
    let mut reader = PacketReader::new(&packet.payload);
    assert_eq!(reader.read_i32().unwrap(), target.x);
    assert_eq!(reader.read_i32().unwrap(), target.z);
    assert_eq!(reader.read_varint().unwrap(), 3);
    assert!(x < 16 && z < 16);
    let index = z * 16 + x;
    let mut result = [None; 3];
    for _ in 0..3 {
        let kind = match reader.read_varint().unwrap() {
            1 => 0,
            4 => 1,
            5 => 2,
            other => panic!("unexpected client heightmap kind {other}"),
        };
        assert_eq!(reader.read_varint().unwrap(), 37);
        for word in 0..37 {
            let bits = reader.read_i64().unwrap() as u64;
            if word == index / 7 {
                let height = ((bits >> ((index % 7) * 9)) & 0x1ff) as u16;
                assert!(result[kind].replace(height).is_none());
            }
        }
    }
    result.map(Option::unwrap)
}

#[cfg(test)]
fn edit(engine: &mut ArrowEngine, pos: BlockPos, old: BlockStateId, new: BlockStateId) {
    assert_eq!(engine.world_block_state(pos), Some(old));
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::BlockStateIs { pos, expected: old });
    plan.push(StateOp::SetBlock { pos, state: new }).unwrap();
    let mut hooks = EventFreeHooks::default();
    let mut executor = CommitExecutor::new_with_official(
        &mut engine.state.world,
        &mut engine.state.players,
        &mut engine.state.entities,
        &mut engine.state.shared,
        &mut engine.post_commit,
        &engine.official,
    );
    assert!(matches!(
        FlowRunner::run(&mut executor, Ok(plan.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    assert!(hooks.into_fault().is_none());
    drop(executor);
    assert_eq!(engine.world_block_state(pos), Some(new));
}

#[cfg(test)]
#[tokio::test]
async fn heightmap_wire_tracks_placed_and_removed_top_block() {
    let root = TestRoot::new();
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
        ..EngineConfig::default()
    };
    config.network.compression_threshold = None;
    let mut engine = ArrowEngine::boot(config).await.unwrap();
    let listener = engine.listener.take().unwrap();
    let (stop, receiver) = oneshot::channel();
    let task = tokio::spawn(listener.run(receiver));
    let target = ChunkPos::new(0, 0);
    let (x, z) = (8, 8);
    let before = independent_column(&engine, x, z);
    let neighbor = independent_column(&engine, x + 1, z);
    assert!(before[0] > 0);
    let y = MIN_Y + i32::from(before[0]);
    assert!(y <= MAX_Y);
    let pos = BlockPos::new(x, y, z);
    assert_eq!(engine.world_block_state(pos), Some(BlockStateId::AIR));
    let stone = engine
        .official
        .block_state_by_name("minecraft:stone")
        .unwrap();

    let addr = engine.bound_addr().unwrap();
    let (mut peer, initial) = drive(&mut engine, Wire::connect(addr, target)).await;
    wait_ready(&mut engine, target).await;
    assert_eq!(wire_column(&initial, target, 8, 8), before);
    assert_eq!(wire_column(&initial, target, 9, 8), neighbor);

    edit(&mut engine, pos, BlockStateId::AIR, stone);
    let placed_expected = independent_column(&engine, x, z);
    assert_eq!(placed_expected, [before[0] + 1; 3]);
    let placed = drive(&mut engine, peer.receive_target(target)).await;
    assert_eq!(wire_column(&placed, target, 8, 8), placed_expected);
    assert_eq!(wire_column(&placed, target, 9, 8), neighbor);
    assert_ne!(placed.payload, initial.payload);

    edit(&mut engine, pos, stone, BlockStateId::AIR);
    let removed_expected = independent_column(&engine, x, z);
    assert_eq!(removed_expected, before);
    let removed = drive(&mut engine, peer.receive_target(target)).await;
    assert_eq!(wire_column(&removed, target, 8, 8), removed_expected);
    assert_eq!(wire_column(&removed, target, 9, 8), neighbor);
    assert_ne!(removed.payload, placed.payload);

    drop(peer);
    stop.send(()).unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let report = engine.shutdown().await.unwrap();
    assert_eq!(report.persistence.metrics.pending_saves, 0);
    assert_eq!(report.persistence.metrics.failed, 0);
    assert_eq!(report.persistence.metrics.unresolved_failed_saves, 0);
}
