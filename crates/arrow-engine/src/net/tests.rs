use super::listener::{connection_channels, lifecycle_channel};
use super::*;
use arrow_protocol::packets::chat_commands::ChatMessage;
use arrow_protocol::packets::play::{
    BlockFace, MovePlayerFlags, MovePlayerPos, PlayerAction, PlayerActionStatus,
};
use arrow_protocol::{BlockPos, PacketReader, RawPacket, ServerboundPacket};
use bytes::BytesMut;
use glam::DVec3;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

fn movement(tick: u64, x: f64) -> InboundPacket {
    let mut bytes = BytesMut::new();
    MovePlayerPos {
        position: DVec3::new(x, 64.0, 0.0),
        flags: MovePlayerFlags::ON_GROUND,
    }
    .encode(&mut bytes)
    .unwrap();
    InboundPacket {
        arrival_tick: tick,
        packet: RawPacket::new(MovePlayerPos::PACKET_ID, bytes.freeze()),
    }
}

fn config(capacity: usize, per_connection: usize, global: usize) -> InboxConfig {
    InboxConfig {
        capacity_per_connection: capacity,
        max_per_conn_per_tick: per_connection,
        max_global_per_tick: global,
    }
}

#[test]
fn single_connection_fifo_across_move_dig_chat() {
    let id = ConnId(1);
    let mut scheduler = InboxScheduler::new(config(3, 2, 2));
    assert!(scheduler.register(id));
    let movement = movement(1, 12.5);
    let mut bytes = BytesMut::new();
    PlayerAction {
        status: PlayerActionStatus::StartDestroyBlock,
        location: BlockPos::new(12, 64, 1),
        face: BlockFace::Up,
        sequence: 17,
    }
    .encode(&mut bytes)
    .unwrap();
    let dig = InboundPacket {
        arrival_tick: 2,
        packet: RawPacket::new(PlayerAction::PACKET_ID, bytes.freeze()),
    };
    let mut bytes = BytesMut::new();
    ChatMessage {
        message: "hello".into(),
        timestamp: 1,
        salt: 2,
        signature: None,
        message_count: 0,
        acknowledged: [0; 3],
        checksum: 0,
    }
    .encode_body(&mut bytes)
    .unwrap();
    let chat = InboundPacket {
        arrival_tick: 3,
        packet: RawPacket::new(ChatMessage::PACKET_ID, bytes.freeze()),
    };
    for packet in [&movement, &dig, &chat] {
        scheduler
            .enqueue(id, packet.clone(), OverloadAction::DeferToNextTick)
            .unwrap();
    }
    assert_eq!(scheduler.drain_tick(4), vec![(id, movement), (id, dig)]);
    let drained = scheduler.drain_tick(5);
    assert_eq!(drained, vec![(id, chat)]);
    let packet = &drained[0].1.packet;
    assert_eq!(
        ChatMessage::decode(&mut PacketReader::new(&packet.payload))
            .unwrap()
            .message,
        "hello"
    );
    assert_eq!(scheduler.metrics().deferred_count, 1);
    assert_eq!(scheduler.metrics().p99_wait_ticks, 2);
    assert_eq!(scheduler.metrics().max_wait_ticks, 3);
}

#[test]
fn round_robin_prevents_flooder_starvation() {
    let flooder = ConnId(1);
    let other = ConnId(2);
    let mut scheduler = InboxScheduler::new(config(8, 2, 2));
    assert!(scheduler.register(flooder));
    assert!(scheduler.register(other));
    for i in 0..8 {
        scheduler
            .enqueue(
                flooder,
                movement(0, f64::from(i)),
                OverloadAction::DeferToNextTick,
            )
            .unwrap();
    }
    let other_packet = movement(0, 123.5);
    scheduler
        .enqueue(other, other_packet.clone(), OverloadAction::DeferToNextTick)
        .unwrap();
    let first = scheduler.drain_tick(1);
    assert_eq!(
        first.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [flooder, flooder]
    );
    // Even if the flooder refills between ticks, the other client runs next.
    scheduler
        .enqueue(flooder, movement(1, 100.0), OverloadAction::DeferToNextTick)
        .unwrap();
    let second = scheduler.drain_tick(2);
    assert_eq!(second[0], (other, other_packet));
    assert_eq!(second[1].0, flooder);
    assert_eq!(scheduler.remaining_capacity(flooder), Some(2));
    assert_eq!(scheduler.metrics().deferred_count, 13);
}

#[test]
fn disconnect_lifecycle_not_dropped_when_inbox_full() {
    let id = ConnId(1);
    let listener = ListenerConfig {
        max_connections: 1,
        packet_capacity: 1,
        critical_capacity: 1,
        visual_capacity: 1,
        negotiation_timeout: Duration::from_secs(1),
        compression_threshold: None,
        offline_login: true,
    };
    let permit = Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap());
    let (endpoint, socket) = connection_channels(&listener, permit);
    let first = movement(0, 1.0);
    socket.packets.try_send(first.clone()).unwrap();
    let rejected = movement(0, 2.0);
    assert!(
        matches!(socket.packets.try_send(rejected.clone()), Err(crossbeam_channel::TrySendError::Full(packet)) if packet == rejected)
    );
    let (events, handle) = lifecycle_channel();
    // Both packet bridge and lifecycle channel use the production constructors.
    assert!(
        events
            .send(LifecycleEvent::Disconnected {
                conn: id,
                reason: DisconnectReason::PacketFlood
            })
            .is_ok()
    );
    assert!(
        matches!(handle.try_recv_lifecycle().unwrap(), LifecycleEvent::Disconnected { conn, reason: DisconnectReason::PacketFlood } if conn == id)
    );
    assert_eq!(endpoint.try_recv_packet().unwrap(), first);
    assert_eq!(endpoint.pending_packets(), 0);

    let mut scheduler = InboxScheduler::new(config(1, 1, 1));
    assert!(scheduler.register(id));
    scheduler
        .enqueue(id, first, OverloadAction::DeferToNextTick)
        .unwrap();
    for action in [
        OverloadAction::DeferToNextTick,
        OverloadAction::RejectWithResync,
        OverloadAction::DisconnectFlooder,
    ] {
        let packet = movement(0, 3.0);
        assert_eq!(
            scheduler.enqueue(id, packet.clone(), action),
            Err(EnqueueFailure::Overloaded { action, packet })
        );
    }
    assert_eq!(scheduler.metrics().deferred_count, 1);
    assert_eq!(scheduler.metrics().rejected_count, 1);
    assert_eq!(scheduler.metrics().kicked_flood_count, 1);
}

#[test]
fn deterministic_execution_order_independent_of_registration_order() {
    fn execute(registration: [u64; 3]) -> Vec<Vec<(ConnId, InboundPacket)>> {
        let mut scheduler = InboxScheduler::new(config(4, 1, 2));
        for number in registration {
            let id = ConnId(number);
            assert!(scheduler.register(id));
            for tick in 0..3 {
                scheduler
                    .enqueue(
                        id,
                        movement(tick, number as f64),
                        OverloadAction::DeferToNextTick,
                    )
                    .unwrap();
            }
        }
        (3..8).map(|tick| scheduler.drain_tick(tick)).collect()
    }
    let a = execute([3, 1, 2]);
    let b = execute([1, 2, 3]);
    assert_eq!(a, b);
    let ids: Vec<Vec<_>> = a
        .iter()
        .map(|packets| packets.iter().map(|(id, _)| id.0).collect())
        .collect();
    assert_eq!(
        ids,
        [vec![1, 2], vec![3, 1], vec![2, 3], vec![1, 2], vec![3]]
    );
}

#[test]
fn net_v3_teleport_id_monotonic_and_ack_matching() {
    use arrow_game::types::{ConnGen, PlayerId};
    use arrow_protocol::packets::play::{AcceptTeleportation, PlayerPosition, PlayerPositionFlags};

    let config = ListenerConfig {
        max_connections: 2,
        packet_capacity: 2,
        critical_capacity: 2,
        visual_capacity: 1,
        negotiation_timeout: Duration::from_secs(1),
        compression_threshold: None,
        offline_login: true,
    };
    let admission = Arc::new(Semaphore::new(2));
    let (mut endpoint, socket) = connection_channels(
        &config,
        Arc::new(Arc::clone(&admission).try_acquire_owned().unwrap()),
    );
    let conn = ConnId(10);
    assert!(socket.begin_play(conn, PlayerId(21), ConnGen(3)));
    assert!(!socket.begin_play(ConnId(11), PlayerId(21), ConnGen(4)));
    assert_eq!(endpoint.pending_teleport_id(), None);
    let first = endpoint.next_teleport_id().unwrap();
    let correction = PlayerPosition {
        teleport_id: first,
        position: DVec3::new(1.0, 64.0, 2.0),
        delta_movement: DVec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
        flags: PlayerPositionFlags::empty(),
    };
    assert!(!endpoint.encode_play(&correction).unwrap().is_empty());
    let second = endpoint.next_teleport_id().unwrap();
    assert_eq!(first.checked_add(1), Some(second));
    assert_eq!(endpoint.pending_teleport_id(), Some(second));
    assert!(!endpoint.confirm_teleport_ack(conn, first));
    assert!(!endpoint.confirm_teleport_ack(ConnId(11), second));
    let ack = AcceptTeleportation {
        teleport_id: second,
        position: correction.position,
        yaw: 0.0,
        pitch: 0.0,
    };
    let mut body = BytesMut::new();
    ack.encode(&mut body).unwrap();
    let mut reader = PacketReader::new(&body);
    let decoded = AcceptTeleportation::decode(&mut reader).unwrap();
    assert!(reader.is_empty());
    assert!(endpoint.confirm_teleport_ack(conn, decoded.teleport_id));
    assert_eq!(endpoint.pending_teleport_id(), None);
    assert!(!endpoint.confirm_teleport_ack(conn, decoded.teleport_id));
    assert_eq!(endpoint.next_teleport_id(), second.checked_add(1));

    let (mut other, other_socket) =
        connection_channels(&config, Arc::new(admission.try_acquire_owned().unwrap()));
    assert!(other_socket.begin_play(ConnId(11), PlayerId(21), ConnGen(4)));
    assert_eq!(other.next_teleport_id(), Some(first));
    assert!(!other.confirm_teleport_ack(conn, first));
    assert!(other.confirm_teleport_ack(ConnId(11), first));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
async fn net_v3_conn_delivery_counter_tracks_flushed_outbound() {
    use arrow_game::types::{ConnGen, PlayerId};
    use arrow_protocol::packets::play::SystemChat;
    use arrow_protocol::packets::play_ext::BlockDestruction;
    use arrow_protocol::{NbtTag, PacketFramer};
    use tokio::io::AsyncReadExt;
    use tokio::net::{TcpListener, TcpStream};

    for compression_threshold in [None, Some(1)] {
        let config = ListenerConfig {
            max_connections: 1,
            packet_capacity: 1,
            critical_capacity: 1,
            visual_capacity: 1,
            negotiation_timeout: Duration::from_secs(1),
            compression_threshold,
            offline_login: true,
        };
        let permit = Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap());
        let (mut endpoint, mut socket) = connection_channels(&config, permit);
        let conn = ConnId(1);
        let player = PlayerId(7);
        let generation = ConnGen(3);
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, generation),
            None
        );
        assert!(socket.begin_play(conn, player, generation));
        let chat = endpoint
            .encode_play(&SystemChat {
                content: NbtTag::String("hello".into()),
                overlay: false,
            })
            .unwrap();
        let visual = endpoint
            .encode_play(&BlockDestruction {
                breaker_entity_id: 4,
                pos: BlockPos::new(1, 64, 2),
                stage: 3,
            })
            .unwrap();
        let mut metrics = InboxMetrics::default();
        endpoint
            .try_send_critical(chat.clone(), &mut metrics)
            .unwrap();
        endpoint
            .try_send_visual(visual.clone(), &mut metrics)
            .unwrap();
        let retry = match endpoint.try_send_critical(chat.clone(), &mut metrics) {
            Err(OutboundError::CriticalFull(frame)) => frame,
            other => panic!("expected retained critical frame, got {other:?}"),
        };
        assert_eq!(retry, chat);
        assert!(matches!(
            endpoint.try_send_visual(visual.clone(), &mut metrics),
            Err(OutboundError::VisualDropped)
        ));
        assert_eq!(metrics.critical_overflows, 1);
        assert_eq!(metrics.visual_drops, 1);
        // Admission and queuing have not yet delivered any packet.
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_packet_count(conn, generation),
            Some(0)
        );
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, generation),
            Some(0)
        );
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_packet_count(ConnId(2), generation),
            None
        );
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, ConnGen(4)),
            None
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        let writer =
            tokio::spawn(
                async move { socket.write_play(&mut server, compression_threshold).await },
            );
        let mut received = vec![0; chat.len() + visual.len()];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&received[..chat.len()], chat.as_bytes());
        assert_eq!(&received[chat.len()..], visual.as_bytes());
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression_threshold);
        let mut frames = BytesMut::from(received.as_slice());
        assert_eq!(
            framer.try_decode_frame(&mut frames).unwrap().unwrap().id,
            <SystemChat as arrow_protocol::ClientboundPacket>::PACKET_ID
        );
        assert_eq!(
            framer.try_decode_frame(&mut frames).unwrap().unwrap().id,
            <BlockDestruction as arrow_protocol::ClientboundPacket>::PACKET_ID
        );
        assert!(frames.is_empty());
        tokio::time::timeout(Duration::from_secs(2), async {
            while endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, generation)
                != Some(1)
                || endpoint
                    .delivery_counter()
                    .flushed_packet_count(conn, generation)
                    != Some(2)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        endpoint.try_send_critical(retry, &mut metrics).unwrap();
        let mut retried = vec![0; chat.len()];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut retried))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retried, chat.as_bytes());
        tokio::time::timeout(Duration::from_secs(2), async {
            while endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, generation)
                != Some(2)
                || endpoint
                    .delivery_counter()
                    .flushed_packet_count(conn, generation)
                    != Some(3)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        // A malformed frame yields an explicit protocol failure, no receipt.
        endpoint
            .try_send_critical(arrow_protocol::EncodedPacket::default(), &mut metrics)
            .unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(2), writer)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(reason, DisconnectReason::Protocol(_)));
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_packet_count(conn, generation),
            Some(3)
        );
        assert_eq!(
            endpoint
                .delivery_counter()
                .flushed_system_chat_count(player, generation),
            Some(2)
        );
    }
}

fn play_test_channels() -> (ConnectionIo, super::listener::SocketQueues) {
    use arrow_game::types::{ConnGen, PlayerId};

    let config = ListenerConfig {
        max_connections: 1,
        packet_capacity: 2,
        critical_capacity: 2,
        visual_capacity: 1,
        negotiation_timeout: Duration::from_secs(1),
        compression_threshold: None,
        offline_login: true,
    };
    let permit = Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap());
    let (endpoint, socket) = connection_channels(&config, permit);
    assert!(socket.begin_play(ConnId(1), PlayerId(7), ConnGen(3)));
    (endpoint, socket)
}

#[tokio::test]
async fn play_keepalive_valid_response_keeps_connection_alive() {
    use super::codec::PacketCodec;
    use super::listener::{BoundaryCounters, KeepAliveConfig};
    use arrow_protocol::packets::play::{PlayKeepAliveC2S, PlayKeepAliveS2C};
    use arrow_protocol::{ClientboundPacket, PacketFramer};
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};

    let (endpoint, mut socket) = play_test_channels();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut server, _) = listener.accept().await.unwrap();
    let timing = KeepAliveConfig {
        interval: Duration::from_millis(2),
        response_timeout: Duration::from_millis(250),
        write_timeout: Duration::from_millis(100),
    };
    let task = tokio::spawn(async move {
        let (mut reader, mut writer) = server.split();
        socket
            .play(
                &mut reader,
                &mut writer,
                &mut PacketCodec::new(),
                &BoundaryCounters::default(),
                None,
                timing,
            )
            .await
    });

    let framer = PacketFramer::new();
    let mut codec = PacketCodec::new();
    let first = tokio::time::timeout(Duration::from_secs(2), codec.read_raw(&mut client))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.id, PlayKeepAliveS2C::PACKET_ID);
    let mut reader = PacketReader::new(&first.payload);
    let id = reader.read_i64().unwrap();
    assert!(reader.is_empty());
    let mut body = BytesMut::new();
    PlayKeepAliveC2S { id }.encode(&mut body).unwrap();
    let mut wire = BytesMut::new();
    framer
        .encode_raw(PlayKeepAliveC2S::PACKET_ID, &body, &mut wire)
        .unwrap();
    client.write_all(&wire).await.unwrap();

    // A valid reply leaves ordinary Play input live and is not tick ingress.
    let ordinary = movement(0, 4.25);
    wire.clear();
    framer
        .encode_raw(ordinary.packet.id, &ordinary.packet.payload, &mut wire)
        .unwrap();
    client.write_all(&wire).await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), codec.read_raw(&mut client))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.id, PlayKeepAliveS2C::PACKET_ID);
    let mut reader = PacketReader::new(&second.payload);
    let second_id = reader.read_i64().unwrap();
    assert!(reader.is_empty());
    assert_ne!(second_id, id);
    let received = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match endpoint.try_recv_packet() {
                Ok(packet) => break packet,
                Err(crossbeam_channel::TryRecvError::Empty) => tokio::task::yield_now().await,
                Err(error) => panic!("Play ingress closed: {error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received, ordinary);
    assert!(endpoint.try_recv_packet().is_err());

    // Replaying the previous (valid then) ID cannot acknowledge this challenge.
    wire.clear();
    framer
        .encode_raw(PlayKeepAliveC2S::PACKET_ID, &body, &mut wire)
        .unwrap();
    client.write_all(&wire).await.unwrap();
    let reason = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reason,
        DisconnectReason::Protocol("mismatched keepalive id".into())
    );
}

#[tokio::test]
async fn play_keepalive_timeout_disconnects_explicitly() {
    use super::codec::PacketCodec;
    use super::listener::{BoundaryCounters, KeepAliveConfig};
    use arrow_protocol::packets::play::PlayKeepAliveS2C;
    use arrow_protocol::{ClientboundPacket, PacketFramer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    let (endpoint, mut socket) = play_test_channels();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut server, _) = listener.accept().await.unwrap();
    let timing = KeepAliveConfig {
        interval: Duration::from_millis(2),
        response_timeout: Duration::from_millis(100),
        write_timeout: Duration::from_millis(50),
    };
    let task = tokio::spawn(async move {
        let (mut reader, mut writer) = server.split();
        socket
            .play(
                &mut reader,
                &mut writer,
                &mut PacketCodec::new(),
                &BoundaryCounters::default(),
                None,
                timing,
            )
            .await
    });

    // The challenge is really sent, but ordinary movement is not an ACK.
    let raw = tokio::time::timeout(
        Duration::from_secs(2),
        PacketCodec::new().read_raw(&mut client),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(raw.id, PlayKeepAliveS2C::PACKET_ID);
    let mut reader = PacketReader::new(&raw.payload);
    reader.read_i64().unwrap();
    assert!(reader.is_empty());
    let ordinary = movement(0, 6.0);
    let mut frame = BytesMut::new();
    PacketFramer::new()
        .encode_raw(ordinary.packet.id, &ordinary.packet.payload, &mut frame)
        .unwrap();
    client.write_all(&frame).await.unwrap();
    let reason = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reason,
        DisconnectReason::Timeout("keepalive timeout".into())
    );
    assert_eq!(endpoint.try_recv_packet().unwrap(), ordinary);
    assert!(endpoint.try_recv_packet().is_err());
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), client.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn play_write_timeout_disconnects_stalled_peer() {
    use super::codec::PacketCodec;
    use super::listener::{BoundaryCounters, KeepAliveConfig};
    use arrow_game::types::ConnGen;
    use arrow_protocol::NbtTag;
    use arrow_protocol::packets::play::SystemChat;
    use tokio::io::AsyncReadExt;

    let (mut endpoint, mut socket) = play_test_channels();
    // A real bounded async transport makes backpressure deterministic;
    // the peer remains open and deliberately never polls reads during write.
    let (server, mut client) = tokio::io::duplex(8);
    let frame = endpoint
        .encode_play(&SystemChat {
            content: NbtTag::String("stalled peer".into()),
            overlay: false,
        })
        .unwrap();
    assert!(frame.len() > 8);
    endpoint
        .try_send_critical(frame.clone(), &mut InboxMetrics::default())
        .unwrap();
    let timing = KeepAliveConfig {
        write_timeout: Duration::from_millis(25),
        ..KeepAliveConfig::default()
    };
    let (mut reader, mut writer) = tokio::io::split(server);
    let reason = tokio::time::timeout(
        Duration::from_secs(2),
        socket.play(
            &mut reader,
            &mut writer,
            &mut PacketCodec::new(),
            &BoundaryCounters::default(),
            None,
            timing,
        ),
    )
    .await
    .unwrap();
    assert_eq!(reason, DisconnectReason::Timeout("write timeout".into()));
    assert_eq!(
        endpoint
            .delivery_counter_handle()
            .flushed_packet_count(ConnId(1), ConnGen(3)),
        Some(0)
    );
    drop(reader);
    drop(writer);
    let mut partial = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut partial))
        .await
        .unwrap()
        .unwrap();
    assert!(!partial.is_empty() && partial.len() < frame.len());
    assert_eq!(partial, frame.as_bytes()[..partial.len()]);
}

#[tokio::test]
async fn packet_codec_pre_play_limits_restore_for_buffered_play() {
    use super::codec::PacketCodec;
    use arrow_protocol::packets::config::ConfigurationAcknowledged;
    use arrow_protocol::packets::config_ext::ServerboundCustomPayload;
    use arrow_protocol::{
        Compressor, Flate2Compressor, Identifier, PacketFramer, PacketWriter, ProtocolError,
    };

    // R599 amended wire limit; explicit expected values, independent of
    // the production constants. Frame length excludes its outer VarInt.
    const PRE: usize = 131_072;
    const PLAY_FRAME: usize = 2_097_151;
    const PLAY_BODY: usize = 8_388_608;

    fn frame(framer: &PacketFramer, id: i32, payload: &[u8]) -> BytesMut {
        let mut wire = BytesMut::new();
        framer.encode_raw(id, payload, &mut wire).unwrap();
        wire
    }
    fn prefix(len: usize) -> BytesMut {
        let mut wire = BytesMut::new();
        PacketWriter::new(&mut wire).write_varint(i32::try_from(len).unwrap());
        wire
    }
    fn claim(len: usize, compressed: &[u8]) -> BytesMut {
        let mut body = prefix(len);
        body.extend_from_slice(compressed);
        let mut wire = prefix(body.len());
        wire.extend_from_slice(&body);
        wire
    }
    async fn read(codec: &mut PacketCodec, wire: &[u8]) -> Result<RawPacket, DisconnectReason> {
        let mut source = wire;
        codec.read_raw(&mut source).await
    }
    async fn accepts(codec: &mut PacketCodec, wire: &[u8], payload: &[u8]) {
        assert_eq!(read(codec, wire).await.unwrap().payload.as_ref(), payload);
    }
    fn limit(result: Result<RawPacket, DisconnectReason>, len: usize, max: usize) {
        assert_eq!(
            result.unwrap_err(),
            DisconnectReason::Protocol(ProtocolError::FrameTooLarge { len, max }.to_string())
        );
    }

    // The real configuration codecs accept these worst-case legitimate
    // envelopes: 32,767 three-byte UTF-16 units of brand, or a maximum
    // ASCII identifier plus the 32,767-byte discarded opaque message.
    let brand = "\u{0800}".repeat(32_767);
    let mut brand_body = BytesMut::new();
    ServerboundCustomPayload::new_brand(brand.clone())
        .unwrap()
        .encode_body(&mut brand_body)
        .unwrap();
    let channel = Identifier::parse(&format!("x:{}", "a".repeat(32_765))).unwrap();
    let mut discarded_body = BytesMut::new();
    PacketWriter::new(&mut discarded_body)
        .write_identifier(&channel)
        .unwrap();
    discarded_body.resize(discarded_body.len() + 32_767, 0xa5);
    for compression in [None, Some(256)] {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let mut codec = PacketCodec::new();
        codec.set_compression_threshold(compression);
        for (body, expected_brand) in [(&brand_body, Some(brand.as_str())), (&discarded_body, None)]
        {
            let wire = frame(&framer, ServerboundCustomPayload::PACKET_ID, body);
            let raw = read(&mut codec, &wire).await.unwrap();
            assert_eq!(raw.id, ServerboundCustomPayload::PACKET_ID);
            let mut reader = PacketReader::new(&raw.payload);
            let packet = ServerboundCustomPayload::decode(&mut reader).unwrap();
            assert!(reader.is_empty());
            assert_eq!(packet.payload().brand(), expected_brand);
            if expected_brand.is_none() {
                assert_eq!(packet.payload().channel(), &channel);
                assert_eq!(packet.payload().discarded_bytes(), 32_767);
            }
        }
    }

    // Raw transport framing only; these synthetic bodies do not claim to
    // be valid application-level Play packets.
    let framer = PacketFramer::new();
    let mut pre = PacketCodec::new();
    let payload = vec![0xa5; PRE - 1];
    accepts(&mut pre, &frame(&framer, 1, &payload), &payload).await;
    // Oversized frame rejected immediately from its length header alone.
    limit(read(&mut pre, &prefix(PRE + 1)).await, PRE + 1, PRE);

    let mut compressed = PacketFramer::new();
    compressed.set_compression_threshold(Some(256));
    let mut pre = PacketCodec::new();
    pre.set_compression_threshold(Some(256));
    accepts(&mut pre, &frame(&compressed, 1, &payload), &payload).await;
    let next_payload = vec![0xb6; PRE];
    let next = frame(&compressed, 1, &next_payload);
    limit(read(&mut pre, &next).await, PRE + 1, PRE);

    // Last configuration acknowledgement and first compressed Play frame
    // share one read. Prove part of Play is already buffered when widening.
    let mut codec = PacketCodec::new();
    codec.set_compression_threshold(Some(256));
    let mut coalesced = frame(&compressed, ConfigurationAcknowledged::PACKET_ID, &[]);
    coalesced.extend_from_slice(&next);
    let mut source: &[u8] = &coalesced;
    let finish = codec.read_raw(&mut source).await.unwrap();
    assert_eq!(finish.id, ConfigurationAcknowledged::PACKET_ID);
    assert!(finish.payload.is_empty() && source.len() < next.len());
    codec.enter_play();
    let first_play = codec.read_raw(&mut source).await.unwrap();
    assert_eq!(first_play.id, 1);
    assert_eq!(first_play.payload.as_ref(), next_payload);
    assert!(source.is_empty());

    // Existing Play wire and inflated maxima still apply exactly.
    let mut play = PacketCodec::new();
    play.enter_play();
    let payload = vec![0x5a; PLAY_FRAME - 1];
    accepts(&mut play, &frame(&framer, 1, &payload), &payload).await;
    let mut play = PacketCodec::new();
    play.enter_play();
    limit(
        read(&mut play, &prefix(PLAY_FRAME + 1)).await,
        PLAY_FRAME + 1,
        PLAY_FRAME,
    );

    let payload = vec![0x5a; PLAY_BODY - 1];
    accepts(&mut codec, &frame(&compressed, 1, &payload), &payload).await;
    let compressor = Flate2Compressor::fast();
    let tiny = [1_u8, 0x5a];
    let mut zlib = Vec::new();
    compressor.compress(&tiny, &mut zlib).unwrap();
    limit(
        read(&mut codec, &claim(PLAY_BODY + 1, &zlib)).await,
        PLAY_BODY + 1,
        PLAY_BODY,
    );

    // A valid tiny zlib stream lying about its output length still fails,
    // and the actual decoder output Vec does not reserve the claimed 8 MiB.
    let mut out = Vec::new();
    assert!(compressor.decompress(&zlib, PLAY_BODY, &mut out).is_err());
    assert_eq!(out, tiny);
    assert!(
        out.capacity() < 64 * 1024,
        "eager declared-length allocation: {}",
        out.capacity()
    );
    let mut codec = PacketCodec::new();
    codec.set_compression_threshold(Some(256));
    codec.enter_play();
    let error = read(&mut codec, &claim(PLAY_BODY, &zlib))
        .await
        .unwrap_err();
    assert!(
        matches!(error, DisconnectReason::Protocol(message) if message.contains("decompressed size mismatch"))
    );
}
