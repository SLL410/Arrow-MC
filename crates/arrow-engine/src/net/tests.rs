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
    MovePlayerPos { position: DVec3::new(x, 64.0, 0.0), flags: MovePlayerFlags::ON_GROUND }
        .encode(&mut bytes).unwrap();
    InboundPacket { arrival_tick: tick, packet: RawPacket::new(MovePlayerPos::PACKET_ID, bytes.freeze()) }
}

fn config(capacity: usize, per_connection: usize, global: usize) -> InboxConfig {
    InboxConfig { capacity_per_connection: capacity, max_per_conn_per_tick: per_connection, max_global_per_tick: global }
}

#[test]
fn single_connection_fifo_across_move_dig_chat() {
    let id = ConnId(1);
    let mut scheduler = InboxScheduler::new(config(3, 2, 2));
    assert!(scheduler.register(id));
    let movement = movement(1, 12.5);
    let mut bytes = BytesMut::new();
    PlayerAction { status: PlayerActionStatus::StartDestroyBlock, location: BlockPos::new(12, 64, 1), face: BlockFace::Up, sequence: 17 }
        .encode(&mut bytes).unwrap();
    let dig = InboundPacket { arrival_tick: 2, packet: RawPacket::new(PlayerAction::PACKET_ID, bytes.freeze()) };
    let mut bytes = BytesMut::new();
    ChatMessage { message: "hello".into(), timestamp: 1, salt: 2, signature: None, message_count: 0, acknowledged: [0; 3], checksum: 0 }
        .encode_body(&mut bytes).unwrap();
    let chat = InboundPacket { arrival_tick: 3, packet: RawPacket::new(ChatMessage::PACKET_ID, bytes.freeze()) };
    for packet in [&movement, &dig, &chat] {
        scheduler.enqueue(id, packet.clone(), OverloadAction::DeferToNextTick).unwrap();
    }
    assert_eq!(scheduler.drain_tick(4), vec![(id, movement), (id, dig)]);
    let drained = scheduler.drain_tick(5);
    assert_eq!(drained, vec![(id, chat)]);
    let packet = &drained[0].1.packet;
    assert_eq!(ChatMessage::decode(&mut PacketReader::new(&packet.payload)).unwrap().message, "hello");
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
        scheduler.enqueue(flooder, movement(0, f64::from(i)), OverloadAction::DeferToNextTick).unwrap();
    }
    let other_packet = movement(0, 123.5);
    scheduler.enqueue(other, other_packet.clone(), OverloadAction::DeferToNextTick).unwrap();
    let first = scheduler.drain_tick(1);
    assert_eq!(first.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [flooder, flooder]);
    // Even if the flooder refills between ticks, the other client runs next.
    scheduler.enqueue(flooder, movement(1, 100.0), OverloadAction::DeferToNextTick).unwrap();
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
        max_connections: 1, packet_capacity: 1, critical_capacity: 1, visual_capacity: 1,
        negotiation_timeout: Duration::from_secs(1), compression_threshold: None, offline_login: true,
    };
    let permit = Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap());
    let (endpoint, socket) = connection_channels(&listener, permit);
    let first = movement(0, 1.0);
    socket.packets.try_send(first.clone()).unwrap();
    let rejected = movement(0, 2.0);
    assert!(matches!(socket.packets.try_send(rejected.clone()), Err(crossbeam_channel::TrySendError::Full(packet)) if packet == rejected));
    let (events, handle) = lifecycle_channel();
    // Both packet bridge and lifecycle channel use the production constructors.
    assert!(events.send(LifecycleEvent::Disconnected { conn: id, reason: DisconnectReason::PacketFlood }).is_ok());
    assert!(matches!(handle.try_recv_lifecycle().unwrap(), LifecycleEvent::Disconnected { conn, reason: DisconnectReason::PacketFlood } if conn == id));
    assert_eq!(endpoint.try_recv_packet().unwrap(), first);
    assert_eq!(endpoint.pending_packets(), 0);

    let mut scheduler = InboxScheduler::new(config(1, 1, 1));
    assert!(scheduler.register(id));
    scheduler.enqueue(id, first, OverloadAction::DeferToNextTick).unwrap();
    for action in [OverloadAction::DeferToNextTick, OverloadAction::RejectWithResync, OverloadAction::DisconnectFlooder] {
        let packet = movement(0, 3.0);
        assert_eq!(scheduler.enqueue(id, packet.clone(), action), Err(EnqueueFailure::Overloaded { action, packet }));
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
                scheduler.enqueue(id, movement(tick, number as f64), OverloadAction::DeferToNextTick).unwrap();
            }
        }
        (3..8).map(|tick| scheduler.drain_tick(tick)).collect()
    }
    let a = execute([3, 1, 2]);
    let b = execute([1, 2, 3]);
    assert_eq!(a, b);
    let ids: Vec<Vec<_>> = a.iter().map(|packets| packets.iter().map(|(id, _)| id.0).collect()).collect();
    assert_eq!(ids, [vec![1, 2], vec![3, 1], vec![2, 3], vec![1, 2], vec![3]]);
}
