//! Independent N3 behavior contracts. The test-owned sinks observe public
//! callback boundaries or forward into actual socket queues; they never mint
//! receipts or substitute a simulated production state owner.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use arrow_engine::{
    config::EngineConfig,
    engine::ArrowEngine,
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, NeighborDelivery,
        PostCommitDispatcher, PostCommitSink, PostEventDelivery, PostEventHook, PreEventHook,
        PublicationOrigin,
    },
    net::{
        ConfigurationPackets, ConnId, ConnectionIo, DisconnectReason, InboundPacket, InboxConfig,
        InboxMetrics, InboxScheduler, LifecycleEvent, ListenerConfig, LoginDecision, NetHandle,
        OverloadAction, TcpServerListener,
    },
    official::OfficialData,
    publish::{
        DeliveryStop, EnqueueProgress, OutboundFrame, PublishSink, Recipient, publish_system_chat,
    },
    state::{
        entity::EntityStore,
        player::PlayerStore,
        shared::SharedStore,
        world::{
            BlockEntityData, Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME, SpatialCellGrid,
            SpatialChange, SpatialEntry, SpatialError, SpatialId, WorldError, WorldState,
        },
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
        Precondition, PublishHint, StateOp,
    },
    item::{ItemStack, slot_box::SlotBox},
    neighbor::{
        NeighborEnqueueError, NeighborExpandError, NeighborKind, NeighborPumpConfig, NeighborQueue,
        NeighborUpdate, expand_neighbors,
    },
    types::{
        BlockEntityGen, BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityGen, EntityId,
        EntityKey, PlayerId, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, EncodedPacket, Identifier, NbtTag, PacketFramer, PacketReader,
    ProtocolError, ProtocolState, RawPacket,
    generated::{blocks, packet_ids::play},
    offline_player_uuid,
    packets::{
        chunk::{MAX_CHUNK_SECTION_BUFFER_BYTES, block_section_index, global_block_state_bits},
        play::{CommonPlayerSpawnInfo, GameEvent, GameEventKind, PlayLogin, SystemChat},
        play_s2c_world_blocks::{PaletteRules, PalettedPayload, read_combined_chunk_coords},
    },
};
use arrow_world::nbt::{TypedNbtCompound, TypedNbtList, TypedNbtValue};
use bytes::BytesMut;
use std::sync::Arc;
use tokio::{
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(15);

fn official() -> OfficialData {
    OfficialData::load_from_env_or_root(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("pinned official assets")
}

struct NoDeclaredEvents;
impl PreEventHook for NoDeclaredEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("unexpected feature pre-event")
    }
}
impl PostEventHook for NoDeclaredEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("unexpected feature post-event")
    }
}

// Real dispatcher observer: accepting means this test's public callback
// consumed the work. It is not a claim that a vanilla NC/PP rule was invoked.
#[derive(Default)]
struct NeighborObserver {
    updates: Vec<NeighborUpdate>,
    dirty: Vec<ChunkPos>,
    hints: Vec<PublishHint>,
}

impl PostCommitSink for NeighborObserver {
    fn neighbor(&mut self, _: BlockPos) -> NeighborDelivery {
        panic!("typed callback should receive the actual update")
    }
    fn neighbor_update(&mut self, update: NeighborUpdate) -> NeighborDelivery {
        self.updates.push(update);
        NeighborDelivery::Accepted
    }
    fn mark_chunk_dirty(&mut self, chunk: ChunkPos) -> bool {
        self.dirty.push(chunk);
        true
    }
    fn mark_player_dirty(&mut self, _: PlayerId) -> bool {
        panic!("unexpected player dirty")
    }
    fn publish_current(
        &mut self,
        origin: PublicationOrigin,
        _: Option<ConnGen>,
        hint: &PublishHint,
    ) -> bool {
        assert_eq!(origin, PublicationOrigin::Committed);
        self.hints.push(hint.clone());
        true
    }
}

#[test]
fn t2_neighbor_pump_checked_expand_budget_carryover_and_depth_cap() {
    let source = BlockPos::new(4, 70, -5);
    let updates = expand_neighbors(source, NeighborKind::ShapeChanged, 2).unwrap();
    let expected = [
        BlockPos::new(3, 70, -5),
        BlockPos::new(5, 70, -5),
        BlockPos::new(4, 69, -5),
        BlockPos::new(4, 71, -5),
        BlockPos::new(4, 70, -6),
        BlockPos::new(4, 70, -4),
    ];
    assert_eq!(updates.map(|update| update.target), expected);
    assert!(updates.iter().all(|update| update.source == source
        && update.kind == NeighborKind::ShapeChanged
        && update.depth == 2));
    for extreme in [
        BlockPos::new(i32::MAX, 0, 0),
        BlockPos::new(i32::MIN, 0, 0),
        BlockPos::new(0, i32::MAX, 0),
        BlockPos::new(0, i32::MIN, 0),
        BlockPos::new(0, 0, i32::MAX),
        BlockPos::new(0, 0, i32::MIN),
    ] {
        assert_eq!(
            expand_neighbors(extreme, NeighborKind::BlockChanged, 1),
            Err(NeighborExpandError::CoordinateOverflow { source: extreme })
        );
    }
    let config = NeighborPumpConfig {
        max_depth: 2,
        max_updates_per_tick: 2,
        max_queue_capacity: 8,
    };
    let over = NeighborUpdate {
        depth: 3,
        ..updates[0]
    };
    let mut queue = NeighborQueue::new(config);
    queue.enqueue_batch(&updates).unwrap();
    assert_eq!(
        queue.enqueue_batch(&[updates[0], over]),
        Err(NeighborEnqueueError::DepthCapped)
    );
    assert_eq!(queue.depth_capped(), 1);
    assert_eq!(queue.len(), 6);
    assert_eq!(
        queue.enqueue_batch(&updates),
        Err(NeighborEnqueueError::Full)
    );
    assert_eq!(
        std::iter::from_fn(|| queue.pop_front()).collect::<Vec<_>>(),
        updates
    );
    assert!(queue.is_empty());

    let mut dispatcher = PostCommitDispatcher::new(8);
    let mut observer = NeighborObserver::default();
    assert_eq!(
        dispatcher
            .dispatch_with_config(&mut observer, &config)
            .accepted_neighbors,
        0
    );
    dispatcher.enqueue_neighbor_updates(&updates).unwrap();
    assert_eq!(
        dispatcher.enqueue_neighbor_updates(&[updates[1], over]),
        Err(NeighborEnqueueError::DepthCapped)
    );
    assert_eq!(dispatcher.depth_capped_neighbors(), 1);
    for remaining in [4, 2, 0] {
        let report = dispatcher.dispatch_with_config(&mut observer, &config);
        assert_eq!(report.accepted_neighbors, 2);
        assert_eq!(report.depth_capped_neighbors, 0);
        assert_eq!(dispatcher.pending_neighbors(), remaining);
        assert_eq!(dispatcher.carried_over_neighbors(), remaining);
    }
    assert_eq!(observer.updates, updates);
    dispatcher.enqueue_neighbor_updates(&updates[..2]).unwrap();
    let lower = NeighborPumpConfig {
        max_depth: 1,
        ..config
    };
    let report = dispatcher.dispatch_with_config(&mut observer, &lower);
    assert_eq!(report.accepted_neighbors, 0);
    assert_eq!(report.depth_capped_neighbors, 2);
    assert_eq!(dispatcher.depth_capped_neighbors(), 3);
    assert_eq!(dispatcher.carried_over_neighbors(), 0);
    assert_eq!(observer.updates, updates);

    // One actual committed block creates one legacy root job, not six
    // invented child callbacks or a manually fabricated receipt.
    let official = official();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let mut world = WorldState::new(4);
    world
        .insert_chunk(source.chunk_pos(), Chunk::filled(BlockStateId::AIR))
        .unwrap();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
    plan.require(Precondition::BlockStateIs {
        pos: source,
        expected: BlockStateId::AIR,
    });
    plan.push(StateOp::SetBlock {
        pos: source,
        state: stone,
    })
    .unwrap();
    {
        let mut executor = CommitExecutor::new_with_official(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            &official,
        );
        assert!(matches!(
            FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoDeclaredEvents),
            FlowOutcome::Applied(_)
        ));
    }
    assert_eq!(world.block_state(source), Some(stone));
    assert_eq!(dispatcher.pending_neighbors(), 1);
    let report = dispatcher.dispatch(&mut observer, 8);
    assert_eq!(report.accepted_neighbors, 1);
    assert_eq!(dispatcher.pending_neighbors(), 0);
    assert_eq!(
        &observer.updates[6..],
        &[NeighborUpdate {
            source,
            target: source,
            kind: NeighborKind::BlockChanged,
            depth: 0
        }]
    );
    assert_eq!(observer.dirty, [source.chunk_pos()]);
    assert_eq!(observer.hints.len(), 1);
}

async fn lifecycle(net: &NetHandle) -> LifecycleEvent {
    timeout(WAIT, async {
        loop {
            if let Ok(event) = net.try_recv_lifecycle() {
                return event;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("actual listener lifecycle")
}

struct AwaitingPeer {
    conn: ConnId,
    recipient: Recipient,
    io: ConnectionIo,
    net: NetHandle,
    client: JoinHandle<Result<TestClient, String>>,
    shutdown: oneshot::Sender<()>,
    listener: JoinHandle<std::io::Result<()>>,
}

async fn awaiting_peer(
    official: &OfficialData,
    name: &str,
    player: PlayerId,
    threshold: Option<usize>,
) -> AwaitingPeer {
    let config = ListenerConfig {
        max_connections: 1,
        packet_capacity: 16,
        critical_capacity: 128,
        visual_capacity: 8,
        negotiation_timeout: WAIT,
        compression_threshold: threshold,
        offline_login: true,
    };
    let packets = ConfigurationPackets::new(
        official.config_registries().to_vec(),
        official.config_tags().clone(),
        official.enabled_features().clone(),
    )
    .unwrap();
    let (server, net) = TcpServerListener::bind("127.0.0.1:0", config, packets)
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let (shutdown, stop) = oneshot::channel();
    let listener = tokio::spawn(server.run(stop));
    let username = name.to_owned();
    let client = tokio::spawn(async move { TestClient::connect_and_login(addr, &username).await });
    let LifecycleEvent::Connected { conn, peer, io } = lifecycle(&net).await else {
        panic!("Connected");
    };
    assert!(peer.ip().is_loopback());
    let LifecycleEvent::LoginRequested {
        conn: login_conn,
        username,
        uuid,
        respond,
    } = lifecycle(&net).await
    else {
        panic!("LoginRequested");
    };
    assert_eq!((login_conn, username.as_str()), (conn, name));
    let generation = ConnGen(1);
    respond
        .send(LoginDecision::Accept {
            player_id: player,
            conn_gen: generation,
            session_id: Uuid::new_v4(),
        })
        .unwrap();
    let LifecycleEvent::LoginComplete {
        conn: login_conn,
        username,
        uuid: actual_uuid,
        player_id,
        conn_gen,
    } = lifecycle(&net).await
    else {
        panic!("LoginComplete");
    };
    assert_eq!(
        (
            login_conn,
            username.as_str(),
            actual_uuid,
            player_id,
            conn_gen
        ),
        (conn, name, uuid, player, generation)
    );
    let LifecycleEvent::ConfigComplete {
        conn: config_conn,
        player_id,
        conn_gen,
        ..
    } = lifecycle(&net).await
    else {
        panic!("ConfigComplete");
    };
    assert_eq!(
        (config_conn, player_id, conn_gen),
        (conn, player, generation)
    );
    timeout(WAIT, async {
        while io.delivery_counter().flushed_packet_count(conn, generation) != Some(0) {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("actual Play generation, no flushed frames");
    AwaitingPeer {
        conn,
        recipient: Recipient {
            player,
            conn_gen: generation,
            compression_threshold: threshold,
            protocol_state: ProtocolState::Play,
        },
        io,
        net,
        client,
        shutdown,
        listener,
    }
}

struct Peer {
    conn: ConnId,
    recipient: Recipient,
    io: ConnectionIo,
    client: TestClient,
    shutdown: oneshot::Sender<()>,
    listener: JoinHandle<std::io::Result<()>>,
}

impl AwaitingPeer {
    async fn login(mut self, official: &OfficialData) -> Peer {
        let dimension = Identifier::new("minecraft", "overworld").unwrap();
        let login = PlayLogin {
            entity_id: i32::try_from(self.recipient.player.0).unwrap(),
            is_hardcore: false,
            dimension_names: vec![dimension.clone()],
            max_players: 4,
            view_distance: 2,
            simulation_distance: 2,
            reduced_debug_info: false,
            enable_respawn_screen: true,
            do_limited_crafting: false,
            spawn_info: CommonPlayerSpawnInfo {
                dimension_type: official
                    .dimension_type_by_name("minecraft:overworld")
                    .unwrap(),
                dimension_name: dimension,
                hashed_seed: 0,
                game_mode: 0,
                previous_game_mode: None,
                is_debug: false,
                is_flat: false,
                death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            online_mode: false,
            enforces_secure_chat: false,
        };
        let frame = self.io.encode_play(&login).unwrap();
        self.io
            .try_send_critical(frame, &mut InboxMetrics::default())
            .unwrap();
        let mut client = timeout(WAIT, self.client).await.unwrap().unwrap().unwrap();
        assert_eq!(
            client.recv_packet_timeout(WAIT).await.unwrap().unwrap().id,
            PlayLogin::PACKET_ID
        );
        let peer = Peer {
            conn: self.conn,
            recipient: self.recipient,
            io: self.io,
            client,
            shutdown: self.shutdown,
            listener: self.listener,
        };
        peer.wait_counts(1, 0).await;
        peer
    }
}

impl Peer {
    async fn wait_counts(&self, packets: u64, chats: u64) {
        timeout(WAIT, async {
            let counter = self.io.delivery_counter();
            while counter.flushed_packet_count(self.conn, self.recipient.conn_gen) != Some(packets)
                || counter.flushed_system_chat_count(self.recipient.player, self.recipient.conn_gen)
                    != Some(chats)
            {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("exact real post-flush counts");
    }
    async fn recv(&mut self) -> RawPacket {
        self.client
            .recv_packet_timeout(WAIT)
            .await
            .unwrap()
            .expect("actual wire packet")
    }
    async fn finish(self) {
        drop(self.client);
        let _ = self.shutdown.send(());
        timeout(WAIT, self.listener)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

fn chat(text: String) -> SystemChat {
    SystemChat {
        content: NbtTag::String(text),
        overlay: false,
    }
}
fn assert_chat(raw: RawPacket, expected: &SystemChat) {
    assert_eq!(raw.id, SystemChat::PACKET_ID);
    let mut reader = PacketReader::new(&raw.payload);
    assert_eq!(
        NbtTag::decode_network(&mut reader).unwrap(),
        expected.content
    );
    assert!(!reader.read_bool().unwrap());
    assert!(reader.is_empty());
}

#[tokio::test]
async fn t2_framer_peek_packet_id_and_coalesced_writer_post_flush_counts() {
    let message = chat("real zlib witness ".repeat(40));
    for threshold in [None, Some(4096), Some(1)] {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(threshold);
        let frame = framer.encode_to_encoded(&message).unwrap();
        let mut header = PacketReader::new(frame.as_bytes());
        assert!(header.read_varint().unwrap() > 0);
        if let Some(threshold) = threshold {
            let declared = header.read_varint().unwrap();
            if threshold == 1 {
                assert!(declared > 1);
            } else {
                assert_eq!(declared, 0);
            }
        }
        assert_eq!(
            framer.peek_packet_id(frame.as_bytes()).unwrap(),
            SystemChat::PACKET_ID
        );
        let mut exact = BytesMut::from(frame.as_bytes());
        assert_chat(
            framer.try_decode_frame(&mut exact).unwrap().unwrap(),
            &message,
        );
        assert!(exact.is_empty());
        let mut trailing = frame.as_bytes().to_vec();
        trailing.push(0);
        assert!(matches!(
            framer.peek_packet_id(&trailing),
            Err(ProtocolError::TrailingBytes { .. })
        ));
        assert!(
            framer
                .peek_packet_id(&frame.as_bytes()[..frame.len() - 1])
                .is_err()
        );
    }
    let framer = PacketFramer::new();
    assert!(matches!(
        framer.peek_packet_id(&[5, 0xff, 0xff, 0xff, 0xff, 0x0f]),
        Err(ProtocolError::InvalidDiscriminant {
            kind: "packet_id",
            value: -1
        })
    ));
    assert!(framer.peek_packet_id(&[1, 0x80]).is_err());
    let mut compressed = PacketFramer::new();
    compressed.set_compression_threshold(Some(1));
    assert!(compressed.peek_packet_id(&[2, 12, 0]).is_err());

    let official = official();
    for threshold in [None, Some(256)] {
        let mut peer = awaiting_peer(&official, "BurstProof", PlayerId(1), threshold)
            .await
            .login(&official)
            .await;
        // Default current-thread test runtime: this whole burst is queued
        // without yielding to the actual writer, including two classes of IDs.
        let mut metrics = InboxMetrics::default();
        for index in 0..32 {
            let frame = if index % 2 == 0 {
                peer.io
                    .encode_play(&chat(format!("burst-{index}-{}", "x".repeat(320))))
                    .unwrap()
            } else {
                peer.io
                    .encode_play(&GameEvent {
                        event: GameEventKind::ChangeGameMode,
                        value: (index % 4) as f32,
                    })
                    .unwrap()
            };
            peer.io.try_send_critical(frame, &mut metrics).unwrap();
        }
        assert_eq!(
            peer.io
                .delivery_counter()
                .flushed_packet_count(peer.conn, peer.recipient.conn_gen),
            Some(1)
        );
        assert_eq!(
            peer.io
                .delivery_counter()
                .flushed_system_chat_count(peer.recipient.player, peer.recipient.conn_gen),
            Some(0)
        );
        for index in 0..32 {
            let raw = peer.recv().await;
            if index % 2 == 0 {
                assert_chat(raw, &chat(format!("burst-{index}-{}", "x".repeat(320))));
            } else {
                assert_eq!(raw.id, GameEvent::PACKET_ID);
                let mut body = PacketReader::new(&raw.payload);
                assert_eq!(body.read_u8().unwrap(), 3); // Change Game Mode
                assert_eq!(body.read_f32().unwrap(), (index % 4) as f32);
                assert!(body.is_empty());
            }
        }
        assert_eq!(metrics.critical_overflows, 0);
        peer.wait_counts(33, 16).await;
        peer.finish().await;
    }
    // A fresh real Play socket, before even the first Play Login frame.
    // The malformed queued frame must fail before flush; no receive or
    // fabricated receipt can make its exact generation count advance.
    let mut broken = awaiting_peer(&official, "BeforeFlush", PlayerId(2), Some(256)).await;
    assert_eq!(
        broken
            .io
            .delivery_counter()
            .flushed_packet_count(broken.conn, broken.recipient.conn_gen),
        Some(0)
    );
    assert_eq!(
        broken
            .io
            .delivery_counter()
            .flushed_system_chat_count(broken.recipient.player, broken.recipient.conn_gen),
        Some(0)
    );
    broken
        .io
        .try_send_critical(EncodedPacket::default(), &mut InboxMetrics::default())
        .unwrap();
    let LifecycleEvent::Disconnected { conn, reason } = lifecycle(&broken.net).await else {
        panic!("actual malformed disconnect");
    };
    assert_eq!(conn, broken.conn);
    assert!(matches!(reason, DisconnectReason::Protocol(_)));
    assert_eq!(
        broken
            .io
            .delivery_counter()
            .flushed_packet_count(conn, broken.recipient.conn_gen),
        None
    );
    assert_eq!(
        broken
            .io
            .delivery_counter()
            .flushed_system_chat_count(broken.recipient.player, broken.recipient.conn_gen),
        None
    );
    assert!(
        timeout(WAIT, broken.client)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    let _ = broken.shutdown.send(());
    timeout(WAIT, broken.listener)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[test]
fn t2_world_container_typed_nbt_sealed_slotbox_cow_and_rollback() {
    let official = official();
    let chest = official.block_state_by_name("minecraft:chest").unwrap();
    let sign = official.block_state_by_name("minecraft:oak_sign").unwrap();
    let pos = BlockPos::new(1, 64, 1);
    let sign_pos = BlockPos::new(2, 64, 1);
    let missing = BlockPos::new(3, 64, 1);
    let local = pos.local_pos().unwrap();
    let sign_local = sign_pos.local_pos().unwrap();
    let mut nbt = TypedNbtCompound::new();
    nbt.insert("long", TypedNbtValue::Long(i64::MIN + 9));
    nbt.insert("nan", TypedNbtValue::FloatBits(0x7fc0_4321));
    nbt.insert(
        "minusZero",
        TypedNbtValue::DoubleBits(0x8000_0000_0000_0000),
    );
    nbt.insert("ints", TypedNbtValue::IntArray(vec![i32::MIN, i32::MAX]));
    nbt.insert(
        "typedEmpty",
        TypedNbtValue::List(TypedNbtList::Short(Vec::new())),
    );
    let mut nested = TypedNbtCompound::new();
    nested.insert("bytes", TypedNbtValue::ByteArray(vec![-128, 0, 127]));
    nbt.insert("child", TypedNbtValue::Compound(nested));
    let named = nbt.encode_named("chest").unwrap();
    assert_eq!(
        TypedNbtCompound::decode_named(&named).unwrap(),
        ("chest".into(), nbt.clone())
    );

    let item = official.item_by_name("minecraft:stone").unwrap();
    let initial = ItemStack::new(item, 7);
    let replacement = ItemStack::new(item, 11);
    let mut slots = SlotBox::new(27).unwrap();
    assert_eq!(slots.set_slot(2, Some(initial.clone())), Ok(true));
    let gen_at_admission = BlockEntityGen(9);
    let be = BlockEntityData::with_container(
        "minecraft:chest".into(),
        gen_at_admission,
        nbt.clone(),
        slots,
    );
    assert_eq!(be.container_rev(), 0);
    assert_eq!(be.container().unwrap().revision(), 1);
    let air = Arc::new(ChunkSection::filled(BlockStateId::AIR));
    let mut sections = vec![air; SECTION_COUNT];
    let mut dense = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
    dense[local.section_block_index().unwrap()] = chest;
    dense[sign_local.section_block_index().unwrap()] = sign;
    sections[local.section_index().unwrap()] = Arc::new(ChunkSection::from_blocks(dense));
    let mut world = WorldState::new(4);
    world
        .insert_chunk(
            pos.chunk_pos(),
            Chunk::new(
                sections.into_boxed_slice(),
                BTreeMap::from([
                    (local, be),
                    (
                        sign_local,
                        BlockEntityData::new(
                            "minecraft:sign".into(),
                            BlockEntityGen(10),
                            TypedNbtCompound::new(),
                        ),
                    ),
                ]),
            )
            .unwrap(),
        )
        .unwrap();
    let chunk_rev = world.chunk(pos.chunk_pos()).unwrap().revision();
    let world_rev = world.revision();
    {
        let mut stage = world.stage_tick();
        assert_eq!(
            stage.set_container_slot(pos, 2, Some(initial.clone())),
            Ok(false)
        );
        assert_eq!(stage.block_entity(pos).unwrap().container_rev(), 0);
        assert_eq!(
            stage.set_container_slot(pos, 2, Some(replacement.clone())),
            Ok(true)
        );
        let candidate = stage.block_entity(pos).unwrap();
        assert_eq!(candidate.container_rev(), 1);
        assert_eq!(candidate.container().unwrap().revision(), 2);
        assert_eq!(candidate.container().unwrap().slot(2), Some(&replacement));
        assert_eq!(candidate.r#gen, gen_at_admission);
        assert_eq!(candidate.nbt, nbt);
        assert_eq!(
            stage.set_container_slot(pos, 2, Some(replacement.clone())),
            Ok(false)
        );
        assert_eq!(stage.block_entity(pos).unwrap().container_rev(), 1);
        // Dropped successful prepared owner candidate still has no mint.
        drop(stage.prepare().unwrap());
    }
    // HOLD: committed SetContainerSlot verified in MC-N3-25B; the current
    // public storage contract has no matching production StateOp or mint.
    let live = world.block_entity(pos).unwrap();
    assert_eq!(live.container_rev(), 0);
    assert_eq!(live.container().unwrap().slot(2), Some(&initial));
    assert_eq!(live.nbt, nbt);
    assert_eq!(world.chunk(pos.chunk_pos()).unwrap().revision(), chunk_rev);
    assert_eq!(world.revision(), world_rev);
    for (target, slot, expected) in [
        (missing, 0, WorldError::MissingBlockEntity),
        (sign_pos, 0, WorldError::NotAContainer),
        (pos, 27, WorldError::InvalidContainerSlot),
    ] {
        let mut stage = world.stage_tick();
        assert_eq!(
            stage.set_container_slot(pos, 2, Some(replacement.clone())),
            Ok(true)
        );
        assert_eq!(
            stage.set_container_slot(target, slot, Some(initial.clone())),
            Err(expected)
        );
        assert!(matches!(stage.prepare(), Err(error) if error == expected));
        assert_eq!(
            world
                .block_entity(pos)
                .unwrap()
                .container()
                .unwrap()
                .slot(2),
            Some(&initial)
        );
        assert_eq!(world.block_entity(pos).unwrap().container_rev(), 0);
        assert_eq!(world.chunk(pos.chunk_pos()).unwrap().revision(), chunk_rev);
    }
}

struct ActualSocketSink {
    peers: BTreeMap<PlayerId, Peer>,
    observed: Vec<(PlayerId, OutboundFrame)>,
    metrics: InboxMetrics,
}

impl PublishSink for ActualSocketSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        let Some(peer) = self.peers.get_mut(&player) else {
            return EnqueueProgress {
                consumed: 0,
                visual_dropped: 0,
                stop: Some(DeliveryStop::Closed),
            };
        };
        if peer.recipient.conn_gen != conn_gen {
            return EnqueueProgress {
                consumed: 0,
                visual_dropped: 0,
                stop: Some(DeliveryStop::StaleConnection),
            };
        }
        // The contract's chat packets are critical. Do not simulate a
        // successful enqueue: forward each frame to the actual socket owner.
        for frame in frames {
            let OutboundFrame::Critical(packet) = frame else {
                panic!("chat must be critical");
            };
            peer.io
                .try_send_critical(packet.clone(), &mut self.metrics)
                .expect("real bounded enqueue");
            self.observed.push((player, frame.clone()));
        }
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}

#[tokio::test]
async fn t2_spatial_sparse_delta_multistep_rollback_and_single_bucket_order() {
    let p1 = SpatialId::Player(PlayerId(2));
    let p2 = SpatialId::Player(PlayerId(u64::MAX));
    let e1 = SpatialId::Entity(EntityKey {
        id: EntityId(2),
        r#gen: EntityGen(1),
    });
    let e2 = SpatialId::Entity(EntityKey {
        id: EntityId(2),
        r#gen: EntityGen(2),
    });
    let xyz = |x| Vec3d::new(x, 64.0, 1.0);
    let mut grid = SpatialCellGrid::new();
    for (id, x) in [(e2, 4.0), (p2, 2.0), (e1, 3.0), (p1, 1.0)] {
        grid.insert(SpatialEntry {
            id,
            position: xyz(x),
        })
        .unwrap();
    }
    let one = grid.query_radius(xyz(0.0), 128.0).unwrap();
    let order = [p1, p2, e1, e2];
    assert_eq!(one.visited_buckets, 1);
    assert_eq!(
        one.entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        order
    );
    let one_square = grid.query_chunk_square(ChunkPos::new(0, 0), 0);
    assert_eq!(one_square.visited_buckets, 1);
    assert_eq!(
        one_square
            .entries
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        order
    );
    // Same-cell delta must replace the position even though SpatialEntry's
    // Eq/Ord intentionally use identity alone.
    grid.relocate(
        SpatialEntry {
            id: p1,
            position: xyz(1.0),
        },
        xyz(1.75),
    )
    .unwrap();
    let unchanged_cell = grid.query_radius(xyz(0.0), 128.0).unwrap();
    assert_eq!(unchanged_cell.entries[0].position, xyz(1.75));
    grid.relocate(
        SpatialEntry {
            id: e1,
            position: xyz(3.0),
        },
        xyz(-18.0),
    )
    .unwrap();
    grid.relocate(
        SpatialEntry {
            id: p2,
            position: xyz(2.0),
        },
        xyz(33.0),
    )
    .unwrap();
    let multi = grid.query_radius(xyz(0.0), 128.0).unwrap();
    assert_eq!(multi.visited_buckets, 3);
    assert_eq!(
        multi
            .entries
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        order
    );
    assert_eq!(
        multi
            .entries
            .iter()
            .map(|entry| entry.position)
            .collect::<Vec<_>>(),
        [xyz(1.75), xyz(33.0), xyz(-18.0), xyz(4.0)]
    );
    let multi_square = grid.query_chunk_square(ChunkPos::new(0, 0), 3);
    assert_eq!(multi_square.visited_buckets, 3);
    assert_eq!(
        multi_square
            .entries
            .iter()
            .map(|entry| (entry.id, entry.position))
            .collect::<Vec<_>>(),
        multi
            .entries
            .iter()
            .map(|entry| (entry.id, entry.position))
            .collect::<Vec<_>>()
    );

    let mut world = WorldState::new(4);
    let start = SpatialEntry {
        id: p1,
        position: xyz(1.0),
    };
    let transient = SpatialEntry {
        id: e1,
        position: xyz(2.0),
    };
    let moved_transient = SpatialEntry {
        id: e1,
        position: xyz(21.0),
    };
    world.spatial_mut().insert(start).unwrap();
    {
        let mut stage = world.stage_tick();
        stage
            .stage_spatial_change(SpatialChange::Insert(transient))
            .unwrap();
        stage
            .stage_spatial_change(SpatialChange::Relocate {
                from: transient,
                to: moved_transient.position,
            })
            .unwrap();
        stage
            .stage_spatial_change(SpatialChange::Remove(moved_transient))
            .unwrap();
        stage
            .stage_spatial_change(SpatialChange::Remove(start))
            .unwrap();
        stage
            .stage_spatial_change(SpatialChange::Insert(SpatialEntry {
                id: p1,
                position: xyz(25.0),
            }))
            .unwrap();
        // R440: exercise actual sparse preparation and rollback only; no
        // public CommitMint exists for arbitrary structural index edits.
        drop(
            stage
                .prepare()
                .expect("actual ordered sparse overlay preflight"),
        );
    }
    assert_eq!(
        world
            .spatial()
            .query_radius(xyz(0.0), 128.0)
            .unwrap()
            .entries[0]
            .position,
        start.position
    );
    {
        let mut stage = world.stage_tick();
        stage
            .stage_spatial_change(SpatialChange::Relocate {
                from: start,
                to: xyz(17.0),
            })
            .unwrap();
        stage
            .stage_spatial_change(SpatialChange::Remove(transient))
            .unwrap();
        assert!(matches!(
            stage.prepare(),
            Err(WorldError::Spatial(SpatialError::MissingOrStaleEntry))
        ));
    }
    let after = world.spatial().query_radius(xyz(0.0), 128.0).unwrap();
    assert_eq!(after.entries.len(), 1);
    assert_eq!(
        (after.entries[0].id, after.entries[0].position),
        (p1, start.position)
    );

    // Exercise the real public publish_grouped caller with actual sockets,
    // both borrowed sorted same-profile and owned mixed-order/profile paths.
    let official = official();
    let mut peers = BTreeMap::new();
    for (id, name, threshold) in [
        (1, "GroupOne", Some(256)),
        (2, "GroupTwo", Some(256)),
        (3, "GroupThree", None),
    ] {
        let player = PlayerId(id);
        peers.insert(
            player,
            awaiting_peer(&official, name, player, threshold)
                .await
                .login(&official)
                .await,
        );
    }
    let recipients = peers
        .values()
        .map(|peer| peer.recipient)
        .collect::<Vec<_>>();
    let mut sink = ActualSocketSink {
        peers,
        observed: Vec::new(),
        metrics: InboxMetrics::default(),
    };
    let text = chat("one profile ".repeat(48));
    let report = publish_system_chat(&mut sink, &recipients[..2], &text).unwrap();
    assert_eq!(report.queued_frames, 2);
    assert!(report.pending.is_empty());
    assert_eq!(
        sink.observed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [PlayerId(1), PlayerId(2)]
    );
    assert_eq!(
        sink.observed[0].1.packet().as_bytes().as_ptr(),
        sink.observed[1].1.packet().as_bytes().as_ptr()
    );
    for id in [PlayerId(1), PlayerId(2)] {
        let peer = sink.peers.get_mut(&id).unwrap();
        assert_chat(peer.recv().await, &text);
        peer.wait_counts(2, 1).await;
    }
    sink.observed.clear();
    let text = chat("mixed profiles ".repeat(48));
    let report = publish_system_chat(
        &mut sink,
        &[recipients[2], recipients[0], recipients[1]],
        &text,
    )
    .unwrap();
    assert_eq!(report.queued_frames, 3);
    assert!(report.pending.is_empty());
    assert_eq!(
        sink.observed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [PlayerId(1), PlayerId(2), PlayerId(3)]
    );
    assert_eq!(
        sink.observed[0].1.packet().as_bytes().as_ptr(),
        sink.observed[1].1.packet().as_bytes().as_ptr()
    );
    assert_ne!(
        sink.observed[0].1.packet().as_bytes(),
        sink.observed[2].1.packet().as_bytes()
    );
    for (id, frame) in &sink.observed {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(sink.peers[id].recipient.compression_threshold);
        assert_eq!(frame.packet(), &framer.encode_to_encoded(&text).unwrap());
    }
    for (id, mut peer) in sink.peers {
        assert_chat(peer.recv().await, &text);
        let count = if id == PlayerId(3) { 1 } else { 2 };
        peer.wait_counts(count + 1, count).await;
        peer.finish().await;
    }
    assert_eq!(sink.metrics.critical_overflows, 0);
}

#[tokio::test]
async fn t2_inbox_scratch_reuse_empty_rotation_and_chunk_view_early_skip() {
    if run_chunk_child().await {
        return;
    }
    let mut inbox = InboxScheduler::new(InboxConfig {
        capacity_per_connection: 4,
        max_per_conn_per_tick: 1,
        max_global_per_tick: 2,
    });
    let (a, b, c, d) = (ConnId(10), ConnId(20), ConnId(30), ConnId(25));
    for id in [c, a, b] {
        assert!(inbox.register(id));
    }
    assert!(inbox.drain_tick(1).is_empty());
    assert!(inbox.drain_tick(2).is_empty());
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (0, 0, 0)
    );
    let packet = |arrival_tick, byte| InboundPacket {
        arrival_tick,
        packet: RawPacket::new(1, vec![byte].into()),
    };
    for (id, input) in [
        (c, packet(2, 1)),
        (a, packet(0, 2)),
        (b, packet(1, 3)),
        (c, packet(3, 4)),
    ] {
        inbox
            .enqueue(id, input, OverloadAction::DeferToNextTick)
            .unwrap();
    }
    assert_eq!(inbox.drain_tick(4), [(c, packet(2, 1)), (a, packet(0, 2))]);
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (2, 4, 4)
    );
    assert_eq!(inbox.drain_tick(5), [(b, packet(1, 3)), (c, packet(3, 4))]);
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (2, 4, 4)
    );
    assert!(inbox.drain_tick(6).is_empty());
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (2, 4, 0)
    );
    assert!(inbox.remove(b).is_some());
    assert!(inbox.register(d));
    for (id, input) in [(a, packet(6, 5)), (d, packet(7, 6)), (c, packet(6, 7))] {
        inbox
            .enqueue(id, input, OverloadAction::DeferToNextTick)
            .unwrap();
    }
    assert_eq!(inbox.drain_tick(7), [(d, packet(7, 6)), (c, packet(6, 7))]);
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (3, 4, 1)
    );
    assert_eq!(inbox.drain_tick(8), [(a, packet(6, 5))]);
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (3, 4, 2)
    );
    assert!(inbox.drain_tick(9).is_empty());
    assert_eq!(
        (
            inbox.metrics().deferred_count,
            inbox.metrics().max_wait_ticks,
            inbox.metrics().p99_wait_ticks
        ),
        (3, 4, 0)
    );
    observe_live_chunk_updates().await;
}

const CHUNK_CHILD: &str = "ARROW_N3_CARD_D_CONTRACT_WORLD";
const CHUNK_TEST: &str = "t2_inbox_scratch_reuse_empty_rotation_and_chunk_view_early_skip";
const CHUNK_OPERATOR: &str = "ChunkProof";

async fn run_chunk_child() -> bool {
    let Some(path) = std::env::var_os(CHUNK_CHILD) else {
        return false;
    };
    let world_path = PathBuf::from(path);
    assert!(world_path.is_dir() && world_path.is_absolute());
    let generated_dir = std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"));
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        plugins_dir: world_path.join("plugins"),
        world_path,
        generated_dir,
        max_players: 4,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(CHUNK_OPERATOR)]),
        ..EngineConfig::default()
    };
    ArrowEngine::boot(config)
        .await
        .unwrap()
        .run_until_signal()
        .await
        .unwrap();
    true
}

struct ChildEngine {
    child: Child,
    directory: PathBuf,
}
impl Drop for ChildEngine {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            eprintln!("owned chunk contract cleanup: {error}");
        }
    }
}
impl ChildEngine {
    async fn start() -> (Self, SocketAddr) {
        let directory = std::env::temp_dir().join(format!("arrow-card-d-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let world = directory.join("world");
        fs::create_dir(&world).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("neighbor_container_and_hotpath_contracts::{CHUNK_TEST}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHUNK_CHILD, &world)
            .stdin(Stdio::null())
            .stdout(fs::File::create(directory.join("out")).unwrap())
            .stderr(fs::File::create(directory.join("err")).unwrap())
            .spawn()
            .unwrap();
        let mut engine = Self { child, directory };
        let address = timeout(Duration::from_secs(60), async {
            loop {
                assert!(
                    engine.child.try_wait().unwrap().is_none(),
                    "child failed: {}",
                    engine.diagnostic()
                );
                let out = fs::read_to_string(engine.directory.join("out")).unwrap();
                if let Some(value) = out
                    .lines()
                    .find_map(|line| line.split_once("ARROW_READY ").map(|(_, value)| value))
                {
                    return value.trim().parse::<SocketAddr>().unwrap();
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("actual child engine ready");
        assert!(address.ip().is_loopback() && address.port() != 0);
        (engine, address)
    }
    fn diagnostic(&self) -> String {
        format!(
            "{}\n{}",
            fs::read_to_string(self.directory.join("out")).unwrap(),
            fs::read_to_string(self.directory.join("err")).unwrap()
        )
    }
    async fn stop(mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "{}",
            self.diagnostic()
        );
        let pid = self.child.id().to_string();
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", "--", &pid])
                .status()
                .unwrap()
                .success()
        );
        let status = timeout(Duration::from_secs(30), async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("actual graceful stop");
        assert!(status.success(), "{}", self.diagnostic());
        let out = fs::read_to_string(self.directory.join("out")).unwrap();
        let stops = out
            .lines()
            .filter_map(|line| line.split_once("ARROW_STOP ").map(|(_, value)| value))
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 1, "{out}");
        for name in ["pending_saves=0", "unresolved_failed_saves=0"] {
            assert!(
                stops[0].split_whitespace().any(|field| field == name),
                "{out}"
            );
        }
    }
}

// Independent decode of one real bottom-section voxel. The chosen position
// is y=-64, so we do not skip or approximate uninspected intervening sections.
fn bottom_chunk_state(raw: &RawPacket) -> Option<i32> {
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
    let len = usize::try_from(r.read_varint().unwrap()).unwrap();
    assert!(len <= MAX_CHUNK_SECTION_BUFFER_BYTES);
    let mut section = PacketReader::new(r.read_bytes(len).unwrap());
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
        PalettedPayload::Single(state) => state,
        PalettedPayload::Indirect {
            bits,
            palette,
            words,
        } => palette[read(bits, &words) as usize],
        PalettedPayload::Global { bits, words } => read(bits, &words),
    })
}

async fn observe_live_chunk_updates() {
    let (engine, addr) = ChildEngine::start().await;
    let mut client = TestClient::connect_and_login(addr, CHUNK_OPERATOR)
        .await
        .unwrap();
    let mut initial = BTreeSet::new();
    let mut position = false;
    let mut before = None;
    let deadline = Instant::now() + WAIT;
    while initial.len() < 9 || !position {
        assert!(
            Instant::now() < deadline,
            "initial real chunk square/pose missing"
        );
        let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        if raw.id == play::clientbound::PLAYER_POSITION {
            position = true;
        }
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            let coords = read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap();
            initial.insert(coords);
            if let Some(state) = bottom_chunk_state(&raw) {
                before = Some(state);
            }
        }
    }
    assert_eq!(
        initial,
        (-1..=1)
            .flat_map(|x| (-1..=1).map(move |z| (x, z)))
            .collect::<BTreeSet<_>>()
    );
    client.send_player_loaded().await.unwrap();
    let old = before.expect("actual center voxel");
    let stone = blocks::default_state_id("minecraft:stone").unwrap();
    let name = if old == stone {
        "minecraft:dirt"
    } else {
        "minecraft:stone"
    };
    let expected = blocks::default_state_id(name).unwrap();
    client
        .send_command(&format!("setblock 1 -64 1 {name}"))
        .await
        .unwrap();
    let deadline = Instant::now() + WAIT;
    // This buried opaque-to-opaque edit leaves neighboring light and
    // terrain byte-identical. Only the changed center needs a new image.
    loop {
        assert!(
            Instant::now() < deadline,
            "changed center chunk was not delivered"
        );
        let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        if raw.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            let coords = read_combined_chunk_coords(&mut PacketReader::new(&raw.payload)).unwrap();
            assert_eq!(coords, (0, 0), "resent unchanged neighbor");
            assert_eq!(bottom_chunk_state(&raw), Some(expected));
            break;
        }
    }
    // The unchanged partial loaded square must not spontaneously republish
    // current frames. Actual prior changed-state wire proof prevents a
    // silently stalled server from being a positive witness.
    let until = Instant::now() + Duration::from_millis(350);
    while Instant::now() < until {
        if let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(50))
            .await
            .unwrap()
        {
            assert_ne!(
                raw.id,
                play::clientbound::LEVEL_CHUNK_WITH_LIGHT,
                "duplicate unchanged chunk frame"
            );
            assert_ne!(
                raw.id,
                play::clientbound::FORGET_LEVEL_CHUNK,
                "forgot a still-loaded chunk"
            );
        }
    }
    // Move the actual view beyond the finite 3x3 courtyard in the same
    // bounded steps as ordinary movement. ForgetLevelChunk here proves
    // view departure, not unloading of the authoritative world owner.
    // HOLD: actual private world-unload delivery is not externally exposed.
    for x in [8.5, 16.5, 24.5, 32.5] {
        client
            .send_move(glam::DVec3::new(x, 65.0, 0.5), 0.0, 0.0, false)
            .await
            .unwrap();
    }
    let departing = BTreeSet::from([(-1, -1), (-1, 0), (-1, 1)]);
    let mut forgotten = BTreeSet::new();
    let mut center = None;
    let deadline = Instant::now() + WAIT;
    while center != Some((2, 0)) || forgotten != departing {
        assert!(
            Instant::now() < deadline,
            "actual view did not depart: {center:?} {forgotten:?}"
        );
        let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        let mut r = PacketReader::new(&raw.payload);
        match raw.id {
            play::clientbound::SET_CHUNK_CACHE_CENTER => {
                center = Some((r.read_varint().unwrap(), r.read_varint().unwrap()));
                assert!(r.is_empty());
            }
            play::clientbound::FORGET_LEVEL_CHUNK => {
                let packed = r.read_i64().unwrap();
                let coords = (packed as i32, (packed >> 32) as i32);
                assert!(r.is_empty());
                assert!(departing.contains(&coords) && forgotten.insert(coords));
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                panic!("unexpected new terrain outside the finite load")
            }
            _ => {}
        }
    }
    for x in [24.5, 16.5, 8.5, 0.5] {
        client
            .send_move(glam::DVec3::new(x, 65.0, 0.5), 0.0, 0.0, false)
            .await
            .unwrap();
    }
    let mut readded = BTreeSet::new();
    let deadline = Instant::now() + WAIT;
    while center != Some((0, 0)) || readded != departing {
        assert!(
            Instant::now() < deadline,
            "actual view did not return: {center:?} {readded:?}"
        );
        let Some(raw) = client
            .recv_packet_timeout(Duration::from_millis(250))
            .await
            .unwrap()
        else {
            continue;
        };
        let mut r = PacketReader::new(&raw.payload);
        match raw.id {
            play::clientbound::SET_CHUNK_CACHE_CENTER => {
                center = Some((r.read_varint().unwrap(), r.read_varint().unwrap()));
                assert!(r.is_empty());
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let coords = read_combined_chunk_coords(&mut r).unwrap();
                assert!(departing.contains(&coords) && readded.insert(coords));
            }
            play::clientbound::FORGET_LEVEL_CHUNK => {
                panic!("forgot terrain while returning into loaded view")
            }
            _ => {}
        }
    }
    drop(client);
    engine.stop().await;
}
