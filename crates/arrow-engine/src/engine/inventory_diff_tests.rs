//! R586 real engine/TCP inventory publication contract.
//! Registered by the coordinator as a child of engine::tests to reuse its
//! actual socket/tick helpers without altering any existing test.

#[cfg(test)]
use super::{Harness, TestRoot, Wire, apply, drive, player_id, wait_ticks};
#[cfg(test)]
use crate::config::{EngineConfig, WorldStorageFormat};
#[cfg(test)]
use crate::engine::ArrowEngine;
#[cfg(test)]
use crate::features::inventory::game_to_wire_stack;
#[cfg(test)]
use crate::flow::FlowOutcome;
#[cfg(test)]
use crate::publish::OutboundFrame;
#[cfg(test)]
use arrow_game::change::{MutationCause, PlannedTxBuilder, StateOp};
#[cfg(test)]
use arrow_game::item::{ItemStack, SlotIndex};
#[cfg(test)]
use arrow_game::types::{BlockPos, PlayerId};
#[cfg(test)]
use arrow_protocol::generated::packet_ids::{configuration, login, play};
#[cfg(test)]
use arrow_protocol::packets::{
    config::{ClientInformation, ConfigurationAcknowledged, SelectKnownPacksC2S},
    handshake::{Intention, IntentionNextState},
    inventory::{
        ClickType, ContainerClickC2S, ContainerCloseC2S, ContainerSetContent, ContainerSetSlot,
        HashedStack, OpenScreen,
    },
    login::{LoginAcknowledged, LoginFinished, LoginHello},
    play::{
        AcceptTeleportation, BlockFace, ChunkBatchReceived, InteractionHand, PlayerLoaded,
        SystemChat, UseItemOn,
    },
};
#[cfg(test)]
use arrow_protocol::{
    BlockPos as WirePos, ClientboundPacket, NbtTag, PROTOCOL_VERSION, PacketFramer, PacketReader,
    offline_player_uuid,
};
#[cfg(test)]
use arrow_world::nbt::TypedNbtCompound;
#[cfg(test)]
use bytes::BytesMut;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use tokio::{net::TcpStream, sync::oneshot};

#[cfg(test)]
const NAME: &str = "InventoryDiff";

// Same real boot and listener as Harness, explicitly ARW for its existing
// nonzero-menu gate. The test owns its isolated temporary world.
#[cfg(test)]
async fn boot_arw() -> Harness {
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
        storage_format: WorldStorageFormat::ArwV2Wal,
        ..EngineConfig::default()
    };
    config.network.compression_threshold = None;
    config.network.critical_cap = 64;
    let mut engine = ArrowEngine::boot(config).await.unwrap();
    let listener = engine.listener.take().expect("actual listener");
    let (stop, receiver) = oneshot::channel();
    Harness {
        engine,
        stop,
        listener: tokio::spawn(listener.run(receiver)),
        root,
    }
}

// Wire::connect discards initial inventory packets. Reuse its actual
// send/recv codec on the same real listener, capturing the required full
// initial inventory instead of inferring it from a server-side cache.
#[cfg(test)]
async fn configure(addr: std::net::SocketAddr) -> Wire {
    let mut wire = Wire {
        stream: TcpStream::connect(addr).await.unwrap(),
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
            username: NAME.into(),
            player_uuid: offline_player_uuid(NAME),
        },
        LoginHello::encode,
    )
    .await;
    let finished = wire.recv().await;
    assert_eq!(finished.id, login::clientbound::LOGIN_FINISHED);
    let mut reader = PacketReader::new(&finished.payload);
    assert_eq!(LoginFinished::decode(&mut reader).unwrap().username, NAME);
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
        let packet = wire.recv().await;
        match packet.id {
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
                return wire;
            }
            configuration::clientbound::KEEP_ALIVE => {
                wire.send_raw(configuration::serverbound::KEEP_ALIVE, &packet.payload)
                    .await;
            }
            configuration::clientbound::REGISTRY_DATA
            | configuration::clientbound::UPDATE_TAGS
            | configuration::clientbound::UPDATE_ENABLED_FEATURES => {}
            other => panic!("unexpected actual Configuration packet {other}"),
        }
    }
}

#[cfg(test)]
async fn initial_play(mut wire: Wire) -> (Wire, ContainerSetContent) {
    let (mut login_seen, mut teleport_seen, mut chunks_seen) = (false, false, false);
    let mut content = None;
    while !(login_seen && teleport_seen && chunks_seen && content.is_some()) {
        let packet = wire.recv().await;
        let mut reader = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::LOGIN => login_seen = true,
            play::clientbound::PLAYER_POSITION => {
                let teleport_id = reader.read_varint().unwrap();
                let position = reader.read_dvec3().unwrap();
                reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                assert_eq!(reader.read_i32().unwrap(), 0);
                assert!(reader.is_empty());
                wire.send(
                    &AcceptTeleportation {
                        teleport_id,
                        position,
                        yaw,
                        pitch,
                    },
                    AcceptTeleportation::encode,
                )
                .await;
                teleport_seen = true;
            }
            play::clientbound::CONTAINER_SET_CONTENT => {
                let full = ContainerSetContent::decode_body(&mut reader).unwrap();
                assert!(reader.is_empty() && full.container_id == 0 && full.items.len() == 46);
                assert!(
                    content.replace(full).is_none(),
                    "one initial full inventory"
                );
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                assert!(reader.read_varint().unwrap() > 0 && reader.is_empty());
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
    wire.send(&PlayerLoaded, PlayerLoaded::encode).await;
    (wire, content.unwrap())
}

#[cfg(test)]
async fn connect_inventory(h: &mut Harness) -> (Wire, ContainerSetContent, PlayerId) {
    let addr = h.engine.bound_addr().unwrap();
    let (wire, content) = drive(&mut h.engine, async {
        initial_play(configure(addr).await).await
    })
    .await;
    let uuid = offline_player_uuid(NAME);
    wait_ticks(&mut h.engine, |engine| {
        let Some((player, _)) = engine.state.players.iter().find(|(_, p)| p.uuid() == uuid) else {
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
    let player = player_id(&h.engine, NAME);
    assert_eq!(
        content.state_id,
        h.engine.state.players.get(player).unwrap().menu_state_id()
    );
    (wire, content, player)
}

#[cfg(test)]
#[derive(Default)]
struct InventoryPackets {
    full: Vec<ContainerSetContent>,
    slots: Vec<ContainerSetSlot>,
    cursor: usize,
    held: usize,
    order: Vec<i32>,
}

#[cfg(test)]
impl InventoryPackets {
    fn observe(&mut self, packet: &arrow_protocol::RawPacket) {
        let mut reader = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::CONTAINER_SET_CONTENT => {
                self.order.push(packet.id);
                self.full
                    .push(ContainerSetContent::decode_body(&mut reader).unwrap());
                assert!(reader.is_empty());
            }
            play::clientbound::CONTAINER_SET_SLOT => {
                self.order.push(packet.id);
                self.slots
                    .push(ContainerSetSlot::decode_body(&mut reader).unwrap());
                assert!(reader.is_empty());
            }
            play::clientbound::SET_CURSOR_ITEM => {
                self.order.push(packet.id);
                self.cursor += 1;
            }
            play::clientbound::SET_HELD_SLOT => {
                self.order.push(packet.id);
                self.held += 1;
            }
            _ => {}
        }
    }
}

// A real critical chat marker in the same FIFO separates actual receipt
// frames from later work. No timing-only absence assertion and no fake
// inventory publish. Read every preceding frame on the actual socket.
#[cfg(test)]
async fn inventory_until_marker(
    h: &mut Harness,
    wire: &mut Wire,
    player: PlayerId,
) -> InventoryPackets {
    let conn = h.engine.connections.active_by_player[&player];
    let recipient = h.engine.connections.ready_recipient(conn).unwrap();
    let marker = SystemChat {
        content: NbtTag::String("inventory-diff-fifo-marker".into()),
        overlay: false,
    };
    let mut body = BytesMut::new();
    marker.encode(&mut body).unwrap();
    let frame = PacketFramer::new().encode_to_encoded(&marker).unwrap();
    let observed = h.engine.connections.publish_critical_frames(
        recipient,
        vec![OutboundFrame::Critical(frame)],
        h.engine.inbox.metrics_mut(),
        h.engine.config.network.critical_cap,
    );
    assert_eq!(observed.queued_frames + observed.retained_frames, 1);
    assert_eq!(
        (
            observed.closed_connections,
            observed.stale_frames,
            observed.indeterminate_frames
        ),
        (0, 0, 0)
    );
    drive(&mut h.engine, async {
        let mut seen = InventoryPackets::default();
        loop {
            let packet = wire.recv().await;
            match packet.id {
                play::clientbound::SYSTEM_CHAT if packet.payload.as_ref() == body.as_ref() => {
                    return seen;
                }
                play::clientbound::KEEP_ALIVE => {
                    wire.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await
                }
                play::clientbound::CHUNK_BATCH_FINISHED => {
                    wire.send(
                        &ChunkBatchReceived {
                            chunks_per_tick: 8.0,
                        },
                        ChunkBatchReceived::encode,
                    )
                    .await
                }
                play::clientbound::DISCONNECT => panic!("inventory client disconnected"),
                _ => seen.observe(&packet),
            }
        }
    })
    .await
}

#[cfg(test)]
fn apply_slots(h: &mut Harness, player: PlayerId, slots: &[(u8, u16)]) -> FlowOutcome {
    let item = h.engine.official.item_by_name("minecraft:stone").unwrap();
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    for &(slot, count) in slots {
        plan.push(StateOp::SetPlayerSlot {
            player,
            slot: SlotIndex(slot),
            item: (count != 0).then(|| ItemStack::new(item, count)),
        })
        .unwrap();
    }
    apply(&mut h.engine, Ok(plan.build()))
}

#[cfg(test)]
fn set_slots(h: &mut Harness, player: PlayerId, slots: &[(u8, u16)]) -> FlowOutcome {
    let result = apply_slots(h, player, slots);
    h.engine.step_one_tick().unwrap();
    result
}

#[cfg(test)]
fn expected_slot(
    h: &Harness,
    player: PlayerId,
    slot: u8,
) -> arrow_protocol::packets::inventory::ItemStack {
    use arrow_game::item::InventoryRead;
    let record = h.engine.state.players.get(player).unwrap();
    game_to_wire_stack(record.inventory().slot(SlotIndex(slot)), &h.engine.official).unwrap()
}

#[cfg(test)]
fn assert_delta(h: &Harness, player: PlayerId, packets: InventoryPackets, expected: &[(u8, i16)]) {
    assert!(
        packets.full.is_empty(),
        "ordinary receipt must not send full content"
    );
    assert_eq!((packets.cursor, packets.held), (0, 0));
    assert_eq!(packets.slots.len(), expected.len());
    let state_id = h.engine.state.players.get(player).unwrap().menu_state_id();
    for (packet, &(owner, wire)) in packets.slots.iter().zip(expected) {
        assert_eq!(
            (packet.container_id, packet.state_id, packet.slot),
            (0, state_id, wire)
        );
        assert_eq!(packet.item, expected_slot(h, player, owner));
    }
}

// A genuine cursor-only state-id advance cannot be represented by a
// changed slot. R586 requires exactly one full authoritative refresh.
#[cfg(test)]
async fn check_cursor_only(h: &mut Harness, wire: &mut Wire, player: PlayerId) {
    let stone = h.engine.official.item_by_name("minecraft:stone").unwrap();
    for item in [Some(ItemStack::new(stone, 1)), None] {
        let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
        plan.push(StateOp::SetPlayerCursor {
            player,
            item: item.clone(),
        })
        .unwrap();
        assert!(matches!(
            apply(&mut h.engine, Ok(plan.build())),
            FlowOutcome::Applied(_)
        ));
        h.engine.step_one_tick().unwrap();
        let packets = inventory_until_marker(h, wire, player).await;
        assert!(packets.slots.is_empty());
        assert_eq!(packets.full.len(), 1);
        let full = &packets.full[0];
        assert_eq!(
            full.state_id,
            h.engine.state.players.get(player).unwrap().menu_state_id()
        );
        assert_eq!(
            full.carried_item,
            game_to_wire_stack(item.as_ref(), &h.engine.official).unwrap()
        );
    }
}

/// The current-thread fixture prevents the real socket task from returning
/// a queue credit between the last filler and the two-slot receipt. It
/// uses the actual retained FIFO, then reverts before that suffix drains.
#[cfg(test)]
async fn check_partial_publication(h: &mut Harness, wire: &mut Wire, player: PlayerId) {
    let conn = h.engine.connections.active_by_player[&player];
    let cap = h.engine.config.network.critical_cap;
    let filler = PacketFramer::new()
        .encode_to_encoded(&SystemChat {
            content: NbtTag::String("inventory pressure filler".into()),
            overlay: false,
        })
        .unwrap();
    let io = h.engine.connections.endpoints.get_mut(&conn).unwrap();
    assert!(io.can_send_critical_batch(cap - 1, filler.len() * (cap - 1)));
    for _ in 0..cap - 1 {
        io.try_send_critical(filler.clone(), h.engine.inbox.metrics_mut())
            .unwrap();
    }
    // Both native changes really commit; only one slot fits before the
    // real socket would stage any filler. The second becomes retained.
    assert!(matches!(
        apply_slots(h, player, &[(0, 5), (9, 6)]),
        FlowOutcome::Applied(_)
    ));
    h.engine.dispatch_receipts().unwrap();
    assert_eq!(h.engine.connections.pending_frames[&conn].len(), 1);
    assert!(!h.engine.connections.inventory_baselines.contains_key(&conn));
    assert!(matches!(
        apply_slots(h, player, &[(0, 3), (9, 4)]),
        FlowOutcome::Applied(_)
    ));
    h.engine.dispatch_receipts().unwrap();
    assert!(!h.engine.connections.inventory_baselines.contains_key(&conn));
    let packets = inventory_until_marker(h, wire, player).await;
    assert_eq!(
        packets.order,
        vec![
            play::clientbound::CONTAINER_SET_SLOT,
            play::clientbound::CONTAINER_SET_SLOT,
            play::clientbound::CONTAINER_SET_CONTENT,
            play::clientbound::SET_HELD_SLOT,
            play::clientbound::SET_CURSOR_ITEM,
        ]
    );
    assert_eq!(packets.slots.len(), 2);
    let stone = h.engine.official.item_by_name("minecraft:stone").unwrap();
    for (slot, (wire_slot, count)) in packets.slots.iter().zip([(36, 5), (9, 6)]) {
        assert_eq!(slot.slot, wire_slot);
        assert_eq!(
            slot.item,
            game_to_wire_stack(Some(&ItemStack::new(stone, count)), &h.engine.official).unwrap()
        );
    }
    assert_eq!(packets.full.len(), 1);
    assert_eq!(packets.full[0].items[36], expected_slot(h, player, 0));
    assert_eq!(packets.full[0].items[9], expected_slot(h, player, 9));
}

#[cfg(test)]
async fn check_refused_click(h: &mut Harness, wire: &mut Wire, player: PlayerId) {
    let state_id = h.engine.state.players.get(player).unwrap().menu_state_id();
    let click = ContainerClickC2S {
        container_id: 0,
        state_id: (state_id + 1) & 0x7fff,
        slot: 36,
        button: 0,
        click_type: ClickType::Pickup,
        changed_slots: Vec::new(),
        carried_item: HashedStack::Empty,
    };
    wire.send(&click, ContainerClickC2S::encode_body).await;
    let full = drive(&mut h.engine, async {
        loop {
            let packet = wire.recv().await;
            match packet.id {
                play::clientbound::CONTAINER_SET_SLOT => {
                    panic!("stale click received slot instead of full resync")
                }
                play::clientbound::CONTAINER_SET_CONTENT => {
                    let mut reader = PacketReader::new(&packet.payload);
                    let full = ContainerSetContent::decode_body(&mut reader).unwrap();
                    assert!(reader.is_empty());
                    return full;
                }
                play::clientbound::KEEP_ALIVE => {
                    wire.send_raw(play::serverbound::KEEP_ALIVE, &packet.payload)
                        .await
                }
                play::clientbound::DISCONNECT => panic!("stale click disconnected"),
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(
        (full.container_id, full.state_id, full.items.len()),
        (0, state_id, 46)
    );
    assert_eq!(full.items[36], expected_slot(h, player, 0));
    assert_eq!(
        h.engine.state.players.get(player).unwrap().menu_state_id(),
        state_id
    );
    let trailing = inventory_until_marker(h, wire, player).await;
    assert!(trailing.full.is_empty() && trailing.slots.is_empty());
}

#[cfg(test)]
async fn check_open_menu(h: &mut Harness, wire: &mut Wire, player: PlayerId) {
    let pos = BlockPos::new(2, 65, 2);
    let state = h
        .engine
        .official
        .block_state_by_name("minecraft:chest")
        .unwrap();
    let kind = h
        .engine
        .official
        .block_entity_type_name(
            h.engine
                .official
                .block_entity_type_for_state(state)
                .unwrap(),
        )
        .unwrap()
        .to_owned();
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    let air = arrow_game::types::BlockStateId::AIR;
    assert_eq!(
        h.engine.world_block_state(pos),
        Some(air),
        "real chest placement preimage"
    );
    plan.require(arrow_game::change::Precondition::BlockStateIs { pos, expected: air });
    plan.push(StateOp::PlaceBlockEntity {
        pos,
        state,
        kind,
        container_capacity: Some(27),
        nbt: TypedNbtCompound::new(),
    })
    .unwrap();
    let outcome = apply(&mut h.engine, Ok(plan.build()));
    assert!(
        matches!(&outcome, FlowOutcome::Applied(_)),
        "actual chest placement: {outcome:?}"
    );
    h.engine.step_one_tick().unwrap();
    let packet = UseItemOn {
        hand: InteractionHand::MainHand,
        location: WirePos {
            x: pos.x,
            y: pos.y,
            z: pos.z,
        },
        face: BlockFace::Up,
        cursor_x: 0.5,
        cursor_y: 1.0,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: 73,
    };
    wire.send(&packet, UseItemOn::encode).await;
    let open = drive(&mut h.engine, wire.play_packet(OpenScreen::PACKET_ID)).await;
    let mut reader = PacketReader::new(&open.payload);
    let window = reader.read_varint().unwrap();
    assert!(window > 0);
    let raw = drive(
        &mut h.engine,
        wire.play_packet(ContainerSetContent::PACKET_ID),
    )
    .await;
    let mut reader = PacketReader::new(&raw.payload);
    let content = ContainerSetContent::decode_body(&mut reader).unwrap();
    assert!(reader.is_empty());
    assert_eq!((content.container_id, content.items.len()), (window, 63));
    let _ = inventory_until_marker(h, wire, player).await;

    assert!(matches!(
        set_slots(h, player, &[(9, 7)]),
        FlowOutcome::Applied(_)
    ));
    let published = inventory_until_marker(h, wire, player).await;
    assert_eq!(
        published.full.len(),
        1,
        "R586 active nonzero menu retains its full owner path"
    );
    let full = &published.full[0];
    assert_eq!((full.container_id, full.items.len()), (window, 63));
    assert_eq!(full.items[27], expected_slot(h, player, 9));
    let generation = h.engine.state.players.get(player).unwrap().conn_gen();
    let active = h
        .engine
        .connections
        .menus()
        .active(player, generation)
        .unwrap();
    assert_eq!(full.state_id, active.menu_state_id);
    // Offhand is deliberately still published through window zero.
    assert_eq!(published.slots.len(), 1);
    assert_eq!(
        (published.slots[0].container_id, published.slots[0].slot),
        (0, 45)
    );

    wire.send(
        &ContainerCloseC2S {
            container_id: window,
        },
        ContainerCloseC2S::encode_body,
    )
    .await;
    wait_ticks(&mut h.engine, |engine| {
        engine
            .connections
            .menus()
            .active(player, generation)
            .is_none()
    })
    .await;
    assert!(matches!(
        set_slots(h, player, &[(10, 8)]),
        FlowOutcome::Applied(_)
    ));
    let after_close = inventory_until_marker(h, wire, player).await;
    assert_eq!(
        after_close.full.len(),
        1,
        "window-zero image is unknown after a menu close"
    );
    assert!(after_close.slots.is_empty());
    assert_eq!(after_close.full[0].container_id, 0);
    assert_eq!(after_close.full[0].items[10], expected_slot(h, player, 10));
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn player_inventory_receipts_diff_refusal_reconnect_and_menu() {
    let mut h = boot_arw().await;
    let (mut wire, initial, player) = connect_inventory(&mut h).await;
    assert_eq!(initial.items[36], expected_slot(&h, player, 0));
    let _ = inventory_until_marker(&mut h, &mut wire, player).await;

    assert!(matches!(
        set_slots(&mut h, player, &[(0, 2)]),
        FlowOutcome::Applied(_)
    ));
    let one = inventory_until_marker(&mut h, &mut wire, player).await;
    assert_delta(&h, player, one, &[(0, 36)]);
    assert!(matches!(
        set_slots(&mut h, player, &[(0, 3), (9, 4)]),
        FlowOutcome::Applied(_)
    ));
    let two = inventory_until_marker(&mut h, &mut wire, player).await;
    assert_delta(&h, player, two, &[(0, 36), (9, 9)]);
    assert!(matches!(
        set_slots(&mut h, player, &[(0, 3), (9, 4)]),
        FlowOutcome::Unchanged(_)
    ));
    let unchanged = inventory_until_marker(&mut h, &mut wire, player).await;
    assert_delta(&h, player, unchanged, &[]);
    check_cursor_only(&mut h, &mut wire, player).await;
    check_refused_click(&mut h, &mut wire, player).await;
    check_partial_publication(&mut h, &mut wire, player).await;

    let generation = h.engine.state.players.get(player).unwrap().conn_gen();
    let uuid = offline_player_uuid(NAME);
    drop(wire);
    wait_ticks(&mut h.engine, |engine| {
        engine.state.players.get(player).is_none()
            && !engine.persistence.has_unsettled_player_save(uuid)
    })
    .await;
    let (mut wire, rejoined, current) = connect_inventory(&mut h).await;
    assert_eq!(current, player);
    assert_ne!(
        h.engine.state.players.get(current).unwrap().conn_gen(),
        generation
    );
    assert_eq!(rejoined.items[36], expected_slot(&h, current, 0));
    assert_eq!(rejoined.items[9], expected_slot(&h, current, 9));
    check_open_menu(&mut h, &mut wire, current).await;

    drop(wire);
    let (stop, _) = h.shutdown().await;
    assert_eq!(stop.persistence.metrics.unresolved_failed_saves, 0);
}

// A real spawned entity, collected by the engine's ordinary DropTickAndMerge
// phase after player actions; never a direct GivePlayerItem substitute.
#[cfg(test)]
fn spawn_prediction_stone(h: &mut Harness, player: PlayerId, count: u16) {
    use arrow_game::types::Vec3d;
    assert!(h.engine.state.entities.is_empty());
    let position = h.engine.state.players.get(player).unwrap().position();
    let stone = h.engine.official.item_by_name("minecraft:stone").unwrap();
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.push(StateOp::SpawnItemDrop {
        position,
        velocity: Vec3d::new(0.0, 0.0, 0.0),
        item: ItemStack::new(stone, count),
        pickup_delay_ticks: 0,
        pickup_owner: None,
    })
    .unwrap();
    let outcome = apply(&mut h.engine, Ok(plan.build()));
    assert!(matches!(&outcome, FlowOutcome::Applied(_)), "{outcome:?}");
    assert_eq!(h.engine.state.entities.len(), 1);
    assert_eq!(
        h.engine.state.entities.iter().next().unwrap().stack.count,
        count
    );
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn predicted_click_same_tick_pickup_resends_authoritative_reverted_slot() {
    use arrow_game::item::InventoryRead;
    use arrow_protocol::packets::inventory::ChangedSlot;
    use arrow_protocol::packets::play_s2c_items_trade_map::{SetCursorItemS2C, StackSummary};
    use std::time::{Duration, Instant};

    let mut h = boot_arw().await;
    let (mut wire, _, player) = connect_inventory(&mut h).await;
    let _ = inventory_until_marker(&mut h, &mut wire, player).await;
    let stone = h.engine.official.item_by_name("minecraft:stone").unwrap();
    let wire_stone = i32::try_from(stone.0).unwrap();
    assert!(matches!(
        set_slots(&mut h, player, &[(0, 64)]),
        FlowOutcome::Applied(_)
    ));
    let before = inventory_until_marker(&mut h, &mut wire, player).await;
    assert_delta(&h, player, before, &[(0, 36)]);
    let record = h.engine.state.players.get(player).unwrap();
    assert_eq!(
        record.inventory().slot(SlotIndex(0)),
        Some(&ItemStack::new(stone, 64))
    );
    assert!(record.inventory().slot(SlotIndex(1)).is_none() && record.cursor_item().is_none());
    let predicted = HashedStack::Present {
        item_id: wire_stone,
        count: 32,
        added_hashes: Vec::new(),
        removed: Vec::new(),
    };
    let click = ContainerClickC2S {
        container_id: 0,
        state_id: record.menu_state_id(),
        slot: 36,
        button: 1,
        click_type: ClickType::Pickup,
        changed_slots: vec![ChangedSlot {
            slot: 36,
            stack: predicted.clone(),
        }],
        carried_item: predicted,
    };
    wire.send(&click, ContainerClickC2S::encode_body).await;
    // Stage the actual socket packet via the real connection scheduler, without
    // advancing a gameplay tick. The following tick must own both transitions.
    let conn = h.engine.connections.active_by_player[&player];
    let tick = h.engine.next_tick;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !h
        .engine
        .inputs
        .iter()
        .any(|(id, input)| *id == conn && input.packet.id == play::serverbound::CONTAINER_CLICK)
    {
        assert!(Instant::now() < deadline, "actual click was not staged");
        h.engine.collect_inputs(tick).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    spawn_prediction_stone(&mut h, player, 33);
    assert_eq!(h.engine.next_tick, tick);
    h.engine.step_one_tick().unwrap();
    assert_eq!(h.engine.next_tick, tick + 1);
    let record = h.engine.state.players.get(player).unwrap();
    assert_eq!(
        record.inventory().slot(SlotIndex(0)),
        Some(&ItemStack::new(stone, 64))
    );
    assert_eq!(
        record.inventory().slot(SlotIndex(1)),
        Some(&ItemStack::new(stone, 1))
    );
    assert_eq!(record.cursor_item(), Some(&ItemStack::new(stone, 32)));
    assert!(
        h.engine.state.entities.is_empty(),
        "actual drop was collected in the same tick"
    );
    let state_id = record.menu_state_id();
    // Read the clientbound group through its real cursor frame, not a forged
    // "last image". A predicted client still shows 32 in slot36 until the
    // actual slot36 update is received.
    let (slots, cursor) = drive(&mut h.engine, async {
        let mut slots = Vec::new();
        loop {
            let raw = wire.recv().await;
            let mut reader = PacketReader::new(&raw.payload);
            match raw.id {
                play::clientbound::CONTAINER_SET_SLOT => {
                    slots.push(ContainerSetSlot::decode_body(&mut reader).unwrap());
                    assert!(reader.is_empty());
                }
                play::clientbound::SET_CURSOR_ITEM => {
                    let cursor = SetCursorItemS2C::decode(&mut reader).unwrap();
                    return (slots, cursor.contents.summary());
                }
                play::clientbound::CONTAINER_SET_CONTENT => {
                    panic!("prediction repair must remain a slot delta")
                }
                play::clientbound::KEEP_ALIVE => {
                    wire.send_raw(play::serverbound::KEEP_ALIVE, &raw.payload)
                        .await
                }
                play::clientbound::DISCONNECT => panic!("prediction client disconnected"),
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(
        cursor,
        StackSummary::Present {
            item_id: wire_stone,
            count: 32
        }
    );
    assert_eq!(
        slots.iter().map(|p| p.slot).collect::<Vec<_>>(),
        vec![36, 37],
        "the client predicted 32 in slot36; the authoritative reverted 64 must be queued"
    );
    for (packet, owner) in slots.iter().zip([0, 1]) {
        assert_eq!((packet.container_id, packet.state_id), (0, state_id));
        assert_eq!(packet.item, expected_slot(&h, player, owner));
    }
    let trailing = inventory_until_marker(&mut h, &mut wire, player).await;
    assert!(trailing.order.is_empty());

    // A later server-only pickup merges into native slot1: the corrected
    // prediction marks must have drained with the previous complete group.
    spawn_prediction_stone(&mut h, player, 2);
    h.engine.step_one_tick().unwrap();
    assert!(h.engine.state.entities.is_empty());
    assert_eq!(
        h.engine
            .state
            .players
            .get(player)
            .unwrap()
            .inventory()
            .slot(SlotIndex(1)),
        Some(&ItemStack::new(stone, 3))
    );
    let later = inventory_until_marker(&mut h, &mut wire, player).await;
    assert_delta(&h, player, later, &[(1, 37)]);
    drop(wire);
    let (stop, _) = h.shutdown().await;
    assert_eq!(stop.persistence.metrics.unresolved_failed_saves, 0);
}
