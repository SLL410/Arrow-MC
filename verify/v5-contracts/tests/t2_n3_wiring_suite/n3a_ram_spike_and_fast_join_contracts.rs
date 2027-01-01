//! Independent Batch 15 contracts against real public world, protocol, and
//! transport owners. Retained bytes are owner-reported heap/logical queue
//! bytes, not an RSS or measured syscall-count claim.

use std::{
    collections::{BTreeMap, BTreeSet},
    mem::size_of,
    net::SocketAddr,
    num::NonZeroU64,
    path::Path,
    time::Duration,
};

use arrow_engine::{
    config::{DEFAULT_MAX_OUTBOUND_BYTES, NetworkLimits},
    config_packets::build_configuration_packets,
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
        PostEventDelivery, PostEventHook, PreEventHook,
    },
    net::{
        ConnId, ConnectionIo, DisconnectReason, InboxMetrics, LifecycleEvent, ListenerConfig,
        LoginDecision, NetHandle, OutboundError, TcpServerListener,
    },
    official::OfficialData,
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        shared::SharedStore,
        world::{Chunk, ChunkSection, LightSection, SECTION_VOLUME, WorldState},
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
        Precondition, RejectCode, StateOp,
    },
    item::{InventoryRead, ItemStack, SlotIndex},
    types::{
        BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityId, PlayerId, Rotation, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, NbtTag, PROTOCOL_VERSION, PacketFramer, PacketReader, RawPacket,
    ServerboundPacket, offline_player_uuid,
    packets::{
        chunk::{ChunkPacketData, MAX_CHUNK_SECTION_BUFFER_BYTES},
        config::{
            ConfigurationAcknowledged, FinishConfiguration, KnownPack, RegistryData,
            SelectKnownPacksC2S, SelectKnownPacksS2C, UpdateEnabledFeatures, UpdateTags,
        },
        handshake::{Intention, IntentionNextState},
        login::{LoginAcknowledged, LoginCompression, LoginFinished, LoginHello},
        play::{PlayKeepAliveC2S, PlayKeepAliveS2C, SystemChat},
    },
    types::BitSet,
};
use arrow_world::{
    light::ChunkLightData,
    types::{LIGHT_ARRAY_LEN, LIGHT_SECTION_COUNT, MIN_Y},
    v5_chunk_wire::{V5ChunkSnapshot, encode_world_chunk_with_lighting_and_light},
};
use bytes::BytesMut;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;

const DEADLINE: Duration = Duration::from_secs(15);
const CENTER: ChunkPos = ChunkPos::new(0, 0);

fn official() -> OfficialData {
    OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("verified official MC 26.3 configuration and reports")
}

struct NoEvents;
impl PreEventHook for NoEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("unexpected pre-event in direct public owner contract");
    }
}
impl PostEventHook for NoEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("unexpected post-event in direct public owner contract");
    }
}

fn section_pos(index: usize) -> BlockPos {
    BlockPos::new(
        i32::try_from(index % 16).unwrap(),
        MIN_Y + i32::try_from(index / 256).unwrap(),
        i32::try_from((index / 16) % 16).unwrap(),
    )
}

#[test]
fn t2_n3a_uniform_light_section_and_padded_chunk_compaction() {
    let sky = LightSection::from_bytes(&[0xff; LIGHT_ARRAY_LEN]).unwrap();
    let block = LightSection::from_bytes(&[0; LIGHT_ARRAY_LEN]).unwrap();
    assert!(matches!(sky, LightSection::Uniform(15)));
    assert!(matches!(block, LightSection::Uniform(0)));
    assert_eq!((sky.heap_bytes(), block.heap_bytes()), (0, 0));
    let alternating: [u8; LIGHT_ARRAY_LEN] =
        std::array::from_fn(|i| if i.is_multiple_of(2) { 0x2e } else { 0x91 });
    let mixed = LightSection::from_bytes(&alternating).unwrap();
    assert!(matches!(mixed, LightSection::Nibbles(_)));
    assert_eq!(mixed.heap_bytes(), LIGHT_ARRAY_LEN);
    assert_eq!(mixed.to_vec(), alternating);
    for (index, &byte) in alternating.iter().enumerate() {
        assert_eq!(sky[index], 0xff);
        assert_eq!(block[index], 0);
        assert_eq!(mixed[index], byte);
        assert_eq!(mixed.get_nibble(index * 2), byte & 15);
        assert_eq!(mixed.get_nibble(index * 2 + 1), byte >> 4);
        assert_eq!(sky.get_nibble(index * 2), 15);
        assert_eq!(sky.get_nibble(index * 2 + 1), 15);
        assert_eq!(block.get_nibble(index * 2), 0);
        assert_eq!(block.get_nibble(index * 2 + 1), 0);
    }
    assert!(LightSection::from_bytes(&[0; LIGHT_ARRAY_LEN - 1]).is_err());

    let official = official();
    let states: Vec<_> = (0..u32::try_from(official.state_count()).unwrap())
        .map(BlockStateId)
        .filter(|&state| {
            state != BlockStateId::AIR
                && official.block_state_properties(state).is_some()
                && !official.block_requires_block_entity(state)
        })
        .take(257)
        .collect();
    assert_eq!(states.len(), 257);

    // Five live states require three-bit indirect indices. Unlike contiguous
    // bit packing, 21 entries fit each u64; exercise every padding boundary.
    let padded_input: [BlockStateId; SECTION_VOLUME] = std::array::from_fn(|i| states[i % 5]);
    let padded = ChunkSection::from_blocks(Box::new(padded_input));
    assert_eq!(padded.palette_len(), 5);
    assert_eq!(padded.is_uniform(), None);
    let padded_word_bytes = SECTION_VOLUME.div_ceil(64 / 3) * size_of::<u64>();
    assert!(padded.heap_bytes() >= padded_word_bytes + 5 * size_of::<BlockStateId>());
    assert!(padded.heap_bytes() < SECTION_VOLUME * size_of::<BlockStateId>());
    for (i, &state) in padded_input.iter().enumerate() {
        assert_eq!(padded.get(i), state);
    }
    assert_eq!(padded.to_dense_u32(), padded_input.map(|state| state.0));

    // Fill the exact eight-bit palette via real owner transactions, retire a
    // once-used entry, then insert a different registered state. A previously
    // dead entry must be reused, not spuriously widened to Direct.
    let mut world = WorldState::new_with_incarnation(4, NonZeroU64::MIN);
    world
        .insert_chunk(CENTER, Chunk::filled(BlockStateId::AIR))
        .unwrap();
    world.finish_startup_restore();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(1024);
    let mut populate = PlannedTxBuilder::new(MutationCause::Command);
    for (i, &state) in states[..255].iter().enumerate() {
        let pos = section_pos(i);
        populate.require(Precondition::BlockStateIs {
            pos,
            expected: BlockStateId::AIR,
        });
        populate.push(StateOp::SetBlock { pos, state }).unwrap();
    }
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
            FlowRunner::run(&mut executor, Ok(populate.build()), &mut NoEvents),
            FlowOutcome::Applied(_)
        ));
    }
    let full = world.chunk(CENTER).unwrap().section(0).unwrap();
    assert_eq!(full.palette_len(), 256);
    let full_bytes = full.heap_bytes();
    assert!(full_bytes < SECTION_VOLUME * size_of::<BlockStateId>());
    let mut expected: [BlockStateId; SECTION_VOLUME] = std::array::from_fn(|i| {
        if i < 255 {
            states[i]
        } else {
            BlockStateId::AIR
        }
    });
    assert_eq!(full.to_dense_u32(), expected.map(|state| state.0));

    let replacement = [(0, BlockStateId::AIR), (255, states[255]), (1, states[256])];
    let mut recycle = PlannedTxBuilder::new(MutationCause::Command);
    for (i, state) in replacement {
        let pos = section_pos(i);
        recycle.require(Precondition::BlockStateIs {
            pos,
            expected: expected[i],
        });
        recycle.push(StateOp::SetBlock { pos, state }).unwrap();
        expected[i] = state;
    }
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
            FlowRunner::run(&mut executor, Ok(recycle.build()), &mut NoEvents),
            FlowOutcome::Applied(_)
        ));
    }
    let recycled = world.chunk(CENTER).unwrap().section(0).unwrap();
    assert_eq!(
        recycled.palette_len(),
        256,
        "dead and replaced-last-use entries must not promote to Direct"
    );
    assert_eq!(recycled.heap_bytes(), full_bytes);
    assert_eq!(recycled.to_dense_u32(), expected.map(|state| state.0));
    for (i, &state) in expected.iter().enumerate() {
        assert_eq!(recycled.get(i), state);
        assert_eq!(world.block_state(section_pos(i)), Some(state));
    }
}

fn assert_wire_layer(
    reader: &mut PacketReader<'_>,
    present: &BitSet,
    empty: &BitSet,
    mask: u64,
    empty_mask: u64,
    sections: &[Option<Box<[u8; LIGHT_ARRAY_LEN]>>; LIGHT_SECTION_COUNT],
) {
    for bit in 0..64 {
        assert_eq!(present.get(bit), mask & (1u64 << bit) != 0);
        assert_eq!(empty.get(bit), empty_mask & (1u64 << bit) != 0);
    }
    assert_eq!(mask | empty_mask, (1u64 << LIGHT_SECTION_COUNT) - 1);
    assert_eq!(mask & empty_mask, 0);
    assert_eq!(
        reader.read_varint().unwrap(),
        i32::try_from(mask.count_ones()).unwrap()
    );
    for (i, section) in sections.iter().enumerate() {
        assert_eq!(section.is_some(), present.get(i));
        if let Some(actual) = section {
            assert_eq!(
                reader.read_prefixed_bytes(LIGHT_ARRAY_LEN).unwrap(),
                actual.as_ref(),
                "exact returned bake vs decoded wire layer {i}"
            );
            assert!(actual.iter().any(|&byte| byte != 0));
        }
    }
}

#[test]
fn t2_n3a_zero_redecode_chunk_wire_light_parity() {
    let official = official();
    let mut world = WorldState::new_with_incarnation(4, NonZeroU64::MIN);
    let plains = official.biome_id("minecraft:plains").unwrap();
    assert!(world.ensure_courtyard_chunks(&official, plains).unwrap() > 0);
    world.finish_startup_restore();
    let mut snapshots = BTreeMap::new();
    for pos in world.loaded_chunk_positions() {
        if pos.x.abs() > 1 || pos.z.abs() > 1 {
            continue;
        }
        let snapshot = world
            .chunk_wire_snapshot(pos)
            .expect("actual courtyard wire snapshot");
        assert!(!snapshot.has_unsupported_block_entities);
        snapshots.insert(
            (pos.x, pos.z),
            V5ChunkSnapshot {
                sections: snapshot.sections,
                biome_registry_id: snapshot.biome_registry_id,
                has_unsupported_block_entities: snapshot.has_unsupported_block_entities,
            },
        );
    }
    assert!(snapshots.contains_key(&(0, 0)) && snapshots.len() > 1);
    let registry = official
        .config_registries()
        .iter()
        .find(|row| row.registry_id.as_str() == "minecraft:worldgen/biome")
        .unwrap();
    let biomes = registry
        .entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let id = i32::try_from(i).unwrap();
            let name = entry.id.as_str();
            assert_eq!(official.biome_by_name(name), Some(id));
            (name.to_owned(), id)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(biomes.len(), official.biome_registry_size());
    let be_states = (0..u32::try_from(official.state_count()).unwrap())
        .filter(|&id| official.block_requires_block_entity(BlockStateId(id)))
        .collect::<BTreeSet<_>>();
    let compression = Some(256);
    let (frame, light): (_, ChunkLightData) = encode_world_chunk_with_lighting_and_light(
        &snapshots,
        (0, 0),
        &biomes,
        compression,
        &be_states,
    )
    .expect("actual courtyard bake and encode");
    // Real center chunk contains actual lanterns; parity must check both
    // emitted block light and sky light, not an empty all-zero fixture.
    assert_ne!(light.sky_y_mask, 0);
    assert_ne!(light.block_y_mask, 0);
    let mut wire = BytesMut::from(frame.as_ref());
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(compression);
    let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
    assert!(wire.is_empty());
    assert_eq!(packet.id, ChunkPacketData::PACKET_ID);
    let mut reader = PacketReader::new(&packet.payload);
    assert_eq!(
        (reader.read_i32().unwrap(), reader.read_i32().unwrap()),
        (0, 0)
    );
    assert_eq!(reader.read_varint().unwrap(), 3);
    for _ in 0..3 {
        let _kind = reader.read_varint().unwrap();
        let count = usize::try_from(reader.read_varint().unwrap()).unwrap();
        assert_eq!(count, arrow_world::heightmap::HEIGHTMAP_LONGS_LEN);
        for _ in 0..count {
            let _ = reader.read_i64().unwrap();
        }
    }
    assert!(
        !reader
            .read_prefixed_bytes(MAX_CHUNK_SECTION_BUFFER_BYTES)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        reader.read_varint().unwrap(),
        0,
        "courtyard has no unsupported BE rows"
    );
    let sky_mask = reader.read_bitset_bytes(8).unwrap();
    let block_mask = reader.read_bitset_bytes(8).unwrap();
    let empty_sky = reader.read_bitset_bytes(8).unwrap();
    let empty_block = reader.read_bitset_bytes(8).unwrap();
    assert_wire_layer(
        &mut reader,
        &sky_mask,
        &empty_sky,
        light.sky_y_mask,
        light.empty_sky_y_mask,
        &light.sky_sections,
    );
    assert_wire_layer(
        &mut reader,
        &block_mask,
        &empty_block,
        light.block_y_mask,
        light.empty_block_y_mask,
        &light.block_sections,
    );
    assert!(reader.is_empty(), "all actual encoded light bytes consumed");
}

// Real loopback transport, with a narrow fixture-side admission decision at
// the actual public lifecycle boundary. No fabricated delivery/counter/queue.
struct ListenerHarness {
    addr: SocketAddr,
    net: NetHandle,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<std::io::Result<()>>>,
}

impl ListenerHarness {
    async fn start(official: &OfficialData, compression: Option<usize>) -> Self {
        let config = ListenerConfig {
            max_connections: 4,
            packet_capacity: 64,
            critical_capacity: 128,
            visual_capacity: 16,
            negotiation_timeout: DEADLINE,
            compression_threshold: compression,
            offline_login: true,
        };
        let (listener, net) = TcpServerListener::bind_with_outbound_budget(
            "127.0.0.1:0",
            config,
            build_configuration_packets(official).unwrap(),
            DEFAULT_MAX_OUTBOUND_BYTES,
        )
        .await
        .unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, rx) = oneshot::channel();
        Self {
            addr,
            net,
            stop: Some(stop),
            task: Some(tokio::spawn(listener.run(rx))),
        }
    }

    async fn event(&self) -> LifecycleEvent {
        timeout(DEADLINE, async {
            loop {
                if let Ok(event) = self.net.try_recv_lifecycle() {
                    break event;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("actual transport lifecycle timeout")
    }

    async fn configure_start(
        &self,
        official: &OfficialData,
        name: &str,
        player: PlayerId,
    ) -> ConnectedPeer {
        let mut wire = TestWire::connect(self.addr).await;
        let LifecycleEvent::Connected { conn, io, .. } = self.event().await else {
            panic!("expected real socket acceptance");
        };
        let mut body = BytesMut::new();
        Intention {
            protocol_version: PROTOCOL_VERSION,
            server_address: "localhost".into(),
            server_port: self.addr.port(),
            next_state: IntentionNextState::Login,
        }
        .encode(&mut body)
        .unwrap();
        wire.send(Intention::PACKET_ID, &body).await;
        body.clear();
        LoginHello {
            username: name.into(),
            player_uuid: Uuid::nil(),
        }
        .encode(&mut body)
        .unwrap();
        wire.send(LoginHello::PACKET_ID, &body).await;
        let LifecycleEvent::LoginRequested {
            conn: requested,
            username,
            uuid,
            respond,
        } = self.event().await
        else {
            panic!("actual offline login request missing");
        };
        assert_eq!(
            (requested, username.as_str(), uuid),
            (conn, name, offline_player_uuid(name))
        );
        let generation = ConnGen(1);
        let session_id = Uuid::new_v4();
        respond
            .send(LoginDecision::Accept {
                player_id: player,
                conn_gen: generation,
                session_id,
            })
            .unwrap();
        let mut login = wire.recv().await;
        if login.id == LoginCompression::PACKET_ID {
            let mut reader = PacketReader::new(&login.payload);
            let threshold =
                usize::try_from(LoginCompression::decode(&mut reader).unwrap().threshold).unwrap();
            assert!(reader.is_empty());
            assert_eq!(io.compression_threshold(), Some(threshold));
            wire.framer.set_compression_threshold(Some(threshold));
            login = wire.recv().await;
        } else {
            assert_eq!(io.compression_threshold(), None);
        }
        assert_eq!(login.id, LoginFinished::PACKET_ID);
        let mut reader = PacketReader::new(&login.payload);
        let profile = LoginFinished::decode(&mut reader).unwrap();
        assert_eq!(
            (profile.uuid, profile.username.as_str(), profile.session_id),
            (uuid, name, session_id)
        );
        assert!(reader.is_empty());
        body.clear();
        LoginAcknowledged.encode(&mut body).unwrap();
        wire.send(LoginAcknowledged::PACKET_ID, &body).await;
        let LifecycleEvent::LoginComplete {
            conn: completed,
            player_id,
            conn_gen,
            ..
        } = self.event().await
        else {
            panic!("actual login completion missing");
        };
        assert_eq!((completed, player_id, conn_gen), (conn, player, generation));

        // Public wire sequence from the actual private PreparedConfiguration.
        // TCP may segment or coalesce independently of writes; no claim is
        // made about read boundaries or internal allocation/syscall counts.
        let features = wire.recv().await;
        assert_eq!(features.id, UpdateEnabledFeatures::PACKET_ID);
        assert_eq!(
            features.payload.as_ref(),
            official.enabled_features_wire_payload()
        );
        let offered = wire.recv().await;
        assert_eq!(offered.id, SelectKnownPacksS2C::PACKET_ID);
        let mut reader = PacketReader::new(&offered.payload);
        assert_eq!(
            reader.read_varint().unwrap(),
            i32::try_from(official.known_packs_offered().len()).unwrap()
        );
        for pack in official.known_packs_offered() {
            assert_eq!(reader.read_string(32767).unwrap(), pack.namespace);
            assert_eq!(reader.read_string(32767).unwrap(), pack.id);
            assert_eq!(reader.read_string(32767).unwrap(), pack.version);
        }
        assert!(reader.is_empty());
        ConnectedPeer {
            conn,
            player,
            generation,
            io,
            wire,
        }
    }

    async fn configure_finish(
        &self,
        official: &OfficialData,
        peer: &mut ConnectedPeer,
        packs: Vec<KnownPack>,
    ) {
        let mut body = BytesMut::new();
        SelectKnownPacksC2S { packs }.encode(&mut body).unwrap();
        peer.wire.send(SelectKnownPacksC2S::PACKET_ID, &body).await;
        // The actual capture is full NBT. Compare every real frame in order,
        // not a self-encoded expected substitute or just a packet count.
        assert_eq!(
            official.config_registries().len(),
            official.config_registry_wire_payloads().len()
        );
        for (registry, expected) in official
            .config_registries()
            .iter()
            .zip(official.config_registry_wire_payloads())
        {
            assert!(registry.entries.iter().all(|entry| entry.data.is_some()));
            let packet = peer.wire.recv().await;
            assert_eq!(packet.id, RegistryData::PACKET_ID);
            assert_eq!(packet.payload.as_ref(), expected.as_slice());
        }
        assert_eq!(official.config_tags_wire_payloads().len(), 1);
        let tags = peer.wire.recv().await;
        assert_eq!(tags.id, UpdateTags::PACKET_ID);
        assert_eq!(
            tags.payload.as_ref(),
            official.config_tags_wire_payloads()[0].as_slice()
        );
        let finish = peer.wire.recv().await;
        assert_eq!(finish.id, FinishConfiguration::PACKET_ID);
        assert!(finish.payload.is_empty());
        body.clear();
        ConfigurationAcknowledged.encode(&mut body).unwrap();
        peer.wire
            .send(ConfigurationAcknowledged::PACKET_ID, &body)
            .await;
        let LifecycleEvent::ConfigComplete {
            conn,
            player_id,
            conn_gen,
            ..
        } = self.event().await
        else {
            panic!("actual config completion missing");
        };
        assert_eq!(
            (conn, player_id, conn_gen),
            (peer.conn, peer.player, peer.generation)
        );
        timeout(DEADLINE, async {
            loop {
                if peer
                    .io
                    .delivery_counter()
                    .flushed_packet_count(peer.conn, peer.generation)
                    .is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("actual negotiated Play identity");
    }

    async fn shutdown(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        timeout(DEADLINE, self.task.take().unwrap())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
impl Drop for ListenerHarness {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

struct TestWire {
    socket: TcpStream,
    framer: PacketFramer,
    pending: BytesMut,
}
impl TestWire {
    async fn connect(addr: SocketAddr) -> Self {
        let socket = timeout(DEADLINE, TcpStream::connect(addr))
            .await
            .unwrap()
            .unwrap();
        Self {
            socket,
            framer: PacketFramer::new(),
            pending: BytesMut::new(),
        }
    }
    async fn send(&mut self, id: i32, payload: &[u8]) {
        let mut bytes = BytesMut::new();
        self.framer.encode_raw(id, payload, &mut bytes).unwrap();
        timeout(DEADLINE, self.socket.write_all(&bytes))
            .await
            .unwrap()
            .unwrap();
    }
    async fn recv(&mut self) -> RawPacket {
        timeout(DEADLINE, async {
            loop {
                if let Some(packet) = self.framer.try_decode_frame(&mut self.pending).unwrap() {
                    break packet;
                }
                assert_ne!(
                    self.socket.read_buf(&mut self.pending).await.unwrap(),
                    0,
                    "unexpected socket EOF"
                );
            }
        })
        .await
        .expect("actual framed packet timeout")
    }
}

struct ConnectedPeer {
    conn: ConnId,
    player: PlayerId,
    generation: ConnGen,
    io: ConnectionIo,
    wire: TestWire,
}

fn assert_active_miners(official: &OfficialData) {
    let player = PlayerId(1);
    let conn = ConnGen(1);
    let target = BlockPos::new(1, 64, 1);
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let mut world = WorldState::new_with_incarnation(4, NonZeroU64::MIN);
    world.insert_chunk(CENTER, Chunk::filled(stone)).unwrap();
    world.finish_startup_restore();
    let mut entities = EntityStore::new(EntityId(1));
    let mut players = PlayerStore::new();
    players
        .admit(
            player,
            PlayerRecord::new(
                Uuid::from_u128(111),
                "ActiveMiner".into(),
                entities.alloc_entity_id().unwrap(),
                Vec3d::new(0.5, 65.0, 0.5),
                Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                },
                conn,
            )
            .unwrap(),
            world.spatial_mut(),
        )
        .unwrap();
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(32);
    let inventory = players.get(player).unwrap().inventory();
    let begin = StateOp::BeginMining {
        player,
        target,
        expected_state: stone,
        start_tick: 10,
        held_slot: inventory.held_slot(),
        tool_epoch: inventory.tool_swap_epoch(),
        progress: 0.2,
    };
    let late_failure = StateOp::SetPlayerSlot {
        player: PlayerId(999),
        slot: SlotIndex(0),
        item: Some(ItemStack::new(
            official.item_by_name("minecraft:stone").unwrap(),
            1,
        )),
    };
    assert!(players.active_miners().next().is_none());
    // Actual stage of BeginMining then invalid late player op must roll back
    // the derived active index, not just the MiningSession.
    for (op, fail, expected) in [
        (begin.clone(), true, Vec::new()),
        (begin, false, vec![player]),
        (StateOp::ClearMining { player }, true, vec![player]),
        (StateOp::ClearMining { player }, false, Vec::new()),
    ] {
        let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
        plan.require(Precondition::ConnGenIs {
            player,
            expected: conn,
        });
        plan.require(Precondition::BlockStateIs {
            pos: target,
            expected: stone,
        });
        plan.push(op).unwrap();
        if fail {
            plan.push(late_failure.clone()).unwrap();
        }
        let before = players.get(player).unwrap().mining_session();
        let outcome = {
            let mut executor = CommitExecutor::new_with_official(
                &mut world,
                &mut players,
                &mut entities,
                &mut shared,
                &mut dispatcher,
                official,
            );
            FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoEvents)
        };
        if fail {
            let FlowOutcome::Rejected(reject) = outcome else {
                panic!("late native owner failure did not reject");
            };
            assert_eq!(reject.code, RejectCode::BackendRejected);
            assert!(reject.message.contains("MissingPlayer"), "{reject:?}");
            assert_eq!(players.get(player).unwrap().mining_session(), before);
        } else {
            assert!(matches!(outcome, FlowOutcome::Applied(_)), "{outcome:?}");
        }
        assert_eq!(players.active_miners().collect::<Vec<_>>(), expected);
        assert_eq!(
            players.get(player).unwrap().mining_session().state.target(),
            (!expected.is_empty()).then_some(target)
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn t2_n3a_outbound_byte_cap_and_player_active_miners() {
    let official = official();
    assert_active_miners(&official);
    assert_eq!(
        NetworkLimits::default().max_outbound_bytes,
        DEFAULT_MAX_OUTBOUND_BYTES
    );
    assert_eq!(NetworkLimits::default().max_outbound_bytes, 4 * 1024 * 1024);
    let harness = ListenerHarness::start(&official, None).await;
    let mut stalled = harness
        .configure_start(&official, "Stalled", PlayerId(1))
        .await;
    harness
        .configure_finish(&official, &mut stalled, Vec::new())
        .await;
    let mut healthy = harness
        .configure_start(&official, "Healthy", PlayerId(2))
        .await;
    harness
        .configure_finish(&official, &mut healthy, Vec::new())
        .await;

    // The stalled peer now deliberately stops reading. A synchronous
    // producer burst in this current-thread runtime guarantees real queued
    // logical bytes accumulate before the socket writer can drain them.
    // Every offered frame is an actual protocol-encoded SystemChat, no
    // arbitrary invalid packet, fake byte charge, or mocked disconnect.
    let big = stalled
        .io
        .encode_play(&SystemChat {
            content: NbtTag::String("x".repeat(48_000)),
            overlay: false,
        })
        .unwrap();
    let count = DEFAULT_MAX_OUTBOUND_BYTES / big.len();
    assert!(
        count > 1 && count + 1 < 128,
        "byte cap must precede frame-count cap"
    );
    assert!(count * big.len() <= DEFAULT_MAX_OUTBOUND_BYTES);
    assert!((count + 1) * big.len() > DEFAULT_MAX_OUTBOUND_BYTES);
    let mut metrics = InboxMetrics::default();
    for _ in 0..count {
        stalled
            .io
            .try_send_critical(big.clone(), &mut metrics)
            .unwrap();
    }
    assert_eq!(metrics.critical_overflows, 0);
    assert!(matches!(
        stalled.io.try_send_critical(big, &mut metrics),
        Err(OutboundError::Closed)
    ));
    assert_eq!(metrics.critical_overflows, 1);
    let LifecycleEvent::Disconnected { conn, reason } = harness.event().await else {
        panic!("actual outbound budget disconnect missing");
    };
    assert_eq!(conn, stalled.conn);
    assert_eq!(
        reason,
        DisconnectReason::Transport("outbound byte budget exceeded".into())
    );
    assert!(
        stalled
            .io
            .delivery_counter()
            .flushed_packet_count(stalled.conn, stalled.generation)
            .is_none()
    );

    let message = "healthy peer survives exact outbound budget isolation";
    let small = healthy
        .io
        .encode_play(&SystemChat {
            content: NbtTag::String(message.into()),
            overlay: false,
        })
        .unwrap();
    let before = healthy
        .io
        .delivery_counter()
        .flushed_system_chat_count(healthy.player, healthy.generation)
        .unwrap();
    healthy.io.try_send_critical(small, &mut metrics).unwrap();
    let packet = timeout(DEADLINE, async {
        loop {
            let packet = healthy.wire.recv().await;
            if packet.id != PlayKeepAliveS2C::PACKET_ID {
                break packet;
            }
            let mut reader = PacketReader::new(&packet.payload);
            let id = reader.read_i64().unwrap();
            assert!(reader.is_empty());
            let mut body = BytesMut::new();
            PlayKeepAliveC2S { id }.encode(&mut body).unwrap();
            healthy.wire.send(PlayKeepAliveC2S::PACKET_ID, &body).await;
        }
    })
    .await
    .expect("healthy peer actual chat frame");
    assert_eq!(packet.id, SystemChat::PACKET_ID);
    let mut reader = PacketReader::new(&packet.payload);
    let NbtTag::String(actual) = NbtTag::decode_network(&mut reader).unwrap() else {
        panic!("actual healthy feedback content");
    };
    assert_eq!(actual, message);
    assert!(!reader.read_bool().unwrap());
    assert!(reader.is_empty());
    timeout(DEADLINE, async {
        loop {
            if healthy
                .io
                .delivery_counter()
                .flushed_system_chat_count(healthy.player, healthy.generation)
                == Some(before + 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("healthy peer actual flushed receipt");
    assert_eq!(metrics.critical_overflows, 1);
    harness.shutdown().await;
}

#[tokio::test(flavor = "current_thread")]
async fn t2_n3a_fast_config_join_single_buffer_and_known_packs() {
    let official = official();
    let core = KnownPack::minecraft_core_26_3();
    assert_eq!(official.known_packs_offered(), std::slice::from_ref(&core));
    assert_eq!(
        (
            core.namespace.as_str(),
            core.id.as_str(),
            core.version.as_str()
        ),
        ("minecraft", "core", "26.3")
    );
    let harness = ListenerHarness::start(&official, Some(256)).await;

    // R445/R460: both selection branches must deliver the same exact full
    // captured registry NBT, tags and finish frame. The harness decodes the
    // ordered initial/finish wire frames through the public PacketFramer;
    // external TCP cannot observe internal write calls or buffer allocations.
    let mut empty = harness
        .configure_start(&official, "EmptyPack", PlayerId(1))
        .await;
    harness
        .configure_finish(&official, &mut empty, Vec::new())
        .await;
    let mut matched = harness
        .configure_start(&official, "CorePack", PlayerId(2))
        .await;
    harness
        .configure_finish(&official, &mut matched, vec![core.clone()])
        .await;

    for (name, player, packs) in [
        (
            "UnknownPack",
            PlayerId(3),
            vec![KnownPack {
                namespace: "minecraft".into(),
                id: "not_offered".into(),
                version: "26.3".into(),
            }],
        ),
        ("DuplicatePack", PlayerId(4), vec![core.clone(), core]),
    ] {
        let mut peer = harness.configure_start(&official, name, player).await;
        let mut body = BytesMut::new();
        SelectKnownPacksC2S { packs }.encode(&mut body).unwrap();
        peer.wire.send(SelectKnownPacksC2S::PACKET_ID, &body).await;
        let LifecycleEvent::Disconnected { conn, reason } = harness.event().await else {
            panic!("invalid known-pack selection must disconnect");
        };
        assert_eq!(conn, peer.conn);
        assert_eq!(
            reason,
            DisconnectReason::Protocol("unsupported or duplicate selected known packs".into())
        );
        assert!(
            peer.io
                .delivery_counter()
                .flushed_packet_count(peer.conn, peer.generation)
                .is_none()
        );
        assert!(
            peer.wire.pending.is_empty(),
            "invalid selection has no registry fallback"
        );
        let mut trailing = [0_u8; 1];
        assert_eq!(
            timeout(DEADLINE, peer.wire.socket.read(&mut trailing))
                .await
                .unwrap()
                .unwrap(),
            0,
            "invalid selection closes without registry/finish frames"
        );
    }
    harness.shutdown().await;
}
