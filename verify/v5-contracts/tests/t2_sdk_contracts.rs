//! SDK T2 boundaries: real engine stores, typed callbacks and actual loopback
//! net-v3 delivery receipts. No server rollout or T3 claim.
#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

use arrow_engine::{
    net::{
        ConfigurationPackets, ConnId, ConnectionIo, InboxMetrics, LifecycleEvent, ListenerConfig,
        LoginDecision, NetHandle, TcpServerListener,
    },
    official::OfficialData,
    sdk::{
        ConnDeliveryRead, EventSubscriptions, PlayerSnapshotSource, SdkHost, SdkSnapshot,
        SnapshotMetrics,
    },
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        world::SpatialCellGrid,
    },
};
use arrow_game::types::{ConnGen, EntityId, PlayerId, Rotation, Vec3d};
use arrow_protocol::{
    ClientboundPacket, Identifier, NbtTag, PacketReader,
    packets::play::{CommonPlayerSpawnInfo, PlayLogin, SystemChat},
};
use arrow_sdk::{
    ChatText, ContextFault, EventAction, GetPlayer, HostCommand, HostEvent, HostQuery,
    HostQueryPort, HostReply, Location, PlayerChat, PlayerJoin, PlayerName, PlayerRef,
    PluginContext, PluginEntry, abi::opcode, c_abi::ARROW_ERR_REFUSED,
};
use tokio::{
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(20);

fn load_official() -> OfficialData {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    OfficialData::load_from_env_or_root(root)
        .expect("pinned official 26.3 assets and config capture")
}

async fn next_lifecycle(net: &NetHandle) -> LifecycleEvent {
    timeout(WAIT, async {
        loop {
            if let Ok(event) = net.try_recv_lifecycle() {
                return event;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("actual socket lifecycle event")
}

struct SocketPeer {
    conn: ConnId,
    io: ConnectionIo,
    client: Option<TestClient>,
}

struct EndpointDelivery<'a>(&'a BTreeMap<PlayerId, SocketPeer>);

impl ConnDeliveryRead for EndpointDelivery<'_> {
    fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        self.0
            .get(&player)?
            .io
            .delivery_counter()
            .flushed_system_chat_count(player, generation)
    }
}

/// Minimal T2 lifecycle owner: real public listener, negotiated login/config,
/// actual PlayerStore and EntityStore admission. No private net test hooks or
/// fabricated delivery counters. The fixture sends only the Play Login DTO
/// required by the normal headless client; this is not full engine startup.
struct SocketFixture {
    addr: std::net::SocketAddr,
    net: NetHandle,
    shutdown: oneshot::Sender<()>,
    listener: JoinHandle<std::io::Result<()>>,
    players: PlayerStore,
    entities: EntityStore,
    spatial: SpatialCellGrid,
    endpoints: BTreeMap<PlayerId, SocketPeer>,
}

impl SocketFixture {
    async fn start(official: &OfficialData) -> Self {
        let config = ListenerConfig {
            max_connections: 2,
            packet_capacity: 16,
            critical_capacity: 16,
            visual_capacity: 4,
            negotiation_timeout: WAIT,
            compression_threshold: Some(256),
            offline_login: true,
        };
        let packets = ConfigurationPackets::new(
            official.config_registries().to_vec(),
            official.config_tags().clone(),
            official.enabled_features().clone(),
        )
        .expect("actual full configuration data");
        let (server, net) = TcpServerListener::bind("127.0.0.1:0", config, packets)
            .await
            .unwrap();
        let addr = server.local_addr().unwrap();
        let (shutdown, stop) = oneshot::channel();
        let listener = tokio::spawn(server.run(stop));
        Self {
            addr,
            net,
            shutdown,
            listener,
            players: PlayerStore::new(),
            entities: EntityStore::new(EntityId(1)),
            spatial: SpatialCellGrid::new(),
            endpoints: BTreeMap::new(),
        }
    }

    async fn admit(
        &mut self,
        official: &OfficialData,
        username: &str,
        player: PlayerId,
        generation: ConnGen,
    ) {
        let addr = self.addr;
        let name = username.to_owned();
        let client = tokio::spawn(async move { TestClient::connect_and_login(addr, &name).await });
        let LifecycleEvent::Connected { conn, peer, mut io } = next_lifecycle(&self.net).await
        else {
            panic!("expected actual Connected");
        };
        assert!(peer.ip().is_loopback());
        assert_eq!(
            io.delivery_counter()
                .flushed_system_chat_count(player, generation),
            None
        );

        let LifecycleEvent::LoginRequested {
            conn: login_conn,
            username: login_name,
            uuid,
            respond,
        } = next_lifecycle(&self.net).await
        else {
            panic!("expected actual LoginRequested");
        };
        assert_eq!((login_conn, login_name.as_str()), (conn, username));
        respond
            .send(LoginDecision::Accept {
                player_id: player,
                conn_gen: generation,
                session_id: Uuid::new_v4(),
            })
            .unwrap();
        let LifecycleEvent::LoginComplete {
            conn: login_conn,
            username: login_name,
            uuid: login_uuid,
            player_id,
            conn_gen,
        } = next_lifecycle(&self.net).await
        else {
            panic!("expected actual LoginComplete");
        };
        assert_eq!(
            (
                login_conn,
                login_name.as_str(),
                login_uuid,
                player_id,
                conn_gen
            ),
            (conn, username, uuid, player, generation)
        );
        let LifecycleEvent::ConfigComplete {
            conn: config_conn,
            player_id,
            conn_gen,
            ..
        } = next_lifecycle(&self.net).await
        else {
            panic!("expected actual ConfigComplete");
        };
        assert_eq!(
            (config_conn, player_id, conn_gen),
            (conn, player, generation)
        );
        timeout(WAIT, async {
            while io
                .delivery_counter()
                .flushed_system_chat_count(player, generation)
                != Some(0)
            {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("actual current Play identity");

        let entity = self.entities.alloc_entity_id().unwrap();
        let record = PlayerRecord::new(
            uuid,
            username.to_owned(),
            entity,
            Vec3d::new(0.0, 64.0, 0.0),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            generation,
        )
        .unwrap();
        self.players
            .admit(player, record, &mut self.spatial)
            .unwrap();
        let dimension = Identifier::new("minecraft", "overworld").unwrap();
        let login = PlayLogin {
            entity_id: i32::try_from(entity.0).unwrap(),
            is_hardcore: false,
            dimension_names: vec![dimension.clone()],
            max_players: 2,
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
        let frame = io.encode_play(&login).unwrap();
        io.try_send_critical(frame, &mut InboxMetrics::default())
            .unwrap();
        let mut client = timeout(WAIT, client).await.unwrap().unwrap().unwrap();
        assert_eq!(
            client.recv_packet_timeout(WAIT).await.unwrap().unwrap().id,
            PlayLogin::PACKET_ID
        );
        assert!(
            self.endpoints
                .insert(
                    player,
                    SocketPeer {
                        conn,
                        io,
                        client: Some(client)
                    }
                )
                .is_none()
        );
    }

    fn row(&self, player: PlayerId) -> &PlayerRecord {
        self.players.get(player).expect("actual admitted owner row")
    }

    fn join(&self, player: PlayerId) -> PlayerJoin {
        let row = self.row(player);
        let pos = row.position();
        let rot = row.rotation();
        PlayerJoin {
            player: PlayerRef::from_host(*row.uuid().as_bytes(), row.conn_gen().0),
            name: PlayerName::new(row.name()).unwrap(),
            location: Location::new(pos.x, pos.y, pos.z, rot.yaw, rot.pitch),
        }
    }

    async fn deliver_chat(&mut self, player: PlayerId, message: &str, expected: u64) {
        let generation = self.row(player).conn_gen();
        let peer = self.endpoints.get_mut(&player).unwrap();
        let packet = SystemChat {
            content: NbtTag::String(message.to_owned()),
            overlay: false,
        };
        let frame = peer.io.encode_play(&packet).unwrap();
        let mut metrics = InboxMetrics::default();
        peer.io.try_send_critical(frame, &mut metrics).unwrap();
        assert_eq!(metrics.critical_overflows, 0);
        let raw = peer
            .client
            .as_mut()
            .unwrap()
            .recv_packet_timeout(WAIT)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(raw.id, SystemChat::PACKET_ID);
        let mut reader = PacketReader::new(&raw.payload);
        assert_eq!(NbtTag::decode_network(&mut reader).unwrap(), packet.content);
        assert!(!reader.read_bool().unwrap());
        assert!(reader.is_empty());
        timeout(WAIT, async {
            while peer
                .io
                .delivery_counter()
                .flushed_system_chat_count(player, generation)
                != Some(expected)
            {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("actual flushed SystemChat receipt");
    }

    fn query(&self, uuid: [u8; 16]) -> Result<HostReply, ContextFault> {
        let delivery = EndpointDelivery(&self.endpoints);
        let source = PlayerSnapshotSource::new(&self.players, &delivery);
        let snapshot = SdkSnapshot::capture(&source, self.players.len()).unwrap();
        snapshot.query(&HostQuery::GetPlayer(GetPlayer { uuid }))
    }

    async fn finish(self) {
        let _ = self.shutdown.send(());
        timeout(WAIT, self.listener)
            .await
            .expect("listener shutdown")
            .unwrap()
            .unwrap();
    }
}

struct ChatCounterObserver;

impl PluginEntry for ChatCounterObserver {
    fn id(&self) -> &str {
        "chat-counter"
    }

    fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
        let HostEvent::PlayerChat(chat) = event else {
            panic!("unexpected subscribed event");
        };
        let row = ctx
            .get_player(chat.player.uuid())
            .expect("live player SDK query");
        assert_eq!(row.name, chat.name);
        assert_eq!(row.player, chat.player);
        ctx.send_message(
            chat.player,
            ChatText::new(row.messages_delivered.to_string()).unwrap(),
        );
        EventAction::Continue
    }
}

#[tokio::test]
async fn t2_sdk_zero_subscribers_captures_zero_snapshots() {
    let official = load_official();
    let mut fixture = SocketFixture::start(&official).await;
    let player = PlayerId(1);
    fixture
        .admit(&official, "Unsubscribed", player, ConnGen(1))
        .await;
    assert_eq!(fixture.players.len(), 1);

    // The same real store, actual delivered chat receipt, typed event and
    // host capacity must distinguish no subscriber from a real subscriber.
    fixture.deliver_chat(player, "positive-control", 1).await;
    let row = fixture.join(player);
    let event = PlayerChat {
        player: row.player,
        name: row.name,
        message: ChatText::new("contrast").unwrap(),
    };
    let delivery = EndpointDelivery(&fixture.endpoints);
    let source = PlayerSnapshotSource::new(&fixture.players, &delivery);
    let mut host = SdkHost::new(fixture.players.len());
    let result = host.dispatch_player_chat(event.clone(), &source).unwrap();
    assert_eq!(result.invoked_callbacks, 0);
    assert!(result.batches.is_empty() && result.faults.is_empty());
    assert_eq!(host.snapshot_metrics(), SnapshotMetrics::default());

    host.register_static(
        Box::new(ChatCounterObserver),
        EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_CHAT])),
        &SdkSnapshot::empty(),
    )
    .unwrap();
    let positive = host.dispatch_player_chat(event, &source).unwrap();
    assert_eq!(positive.invoked_callbacks, 1);
    assert_eq!(positive.action, EventAction::Continue);
    assert!(positive.faults.is_empty());
    assert_eq!(positive.batches.len(), 1);
    assert!(
        matches!(positive.batches[0].batch.commands(), [HostCommand::SendMessage(command)]
        if command.player == row.player && command.text.as_str() == "1")
    );
    assert_eq!(
        host.snapshot_metrics(),
        SnapshotMetrics {
            capture_attempts: 1,
            capture_successes: 1,
            overflow_failures: 0,
        }
    );
    fixture.finish().await;
}

#[tokio::test]
async fn t2_sdk_snapshot_metrics_zero_overflow_under_load() {
    let official = load_official();
    let mut fixture = SocketFixture::start(&official).await;
    let first = PlayerId(1);
    let second = PlayerId(2);
    fixture
        .admit(&official, "LoadFirst", first, ConnGen(1))
        .await;
    fixture
        .admit(&official, "LoadSecond", second, ConnGen(1))
        .await;
    fixture.deliver_chat(first, "actual-first", 1).await;
    fixture.deliver_chat(second, "actual-second-a", 1).await;
    fixture.deliver_chat(second, "actual-second-b", 2).await;
    assert_eq!(fixture.players.len(), 2);

    let mut host = SdkHost::new(fixture.players.len());
    host.register_static(
        Box::new(ChatCounterObserver),
        EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_CHAT])),
        &SdkSnapshot::empty(),
    )
    .unwrap();
    let delivery = EndpointDelivery(&fixture.endpoints);
    let source = PlayerSnapshotSource::new(&fixture.players, &delivery);
    // Deterministic, positive T2 event load: real queried rows, distinct actual
    // delivery counts and real collected command batches, not a TPS claim.
    const EVENTS: u64 = 128;
    for i in 0..EVENTS {
        let (id, expected) = if i % 2 == 0 {
            (first, "1")
        } else {
            (second, "2")
        };
        let row = fixture.join(id);
        let result = host
            .dispatch_player_chat(
                PlayerChat {
                    player: row.player,
                    name: row.name,
                    message: ChatText::new(format!("event-{i}")).unwrap(),
                },
                &source,
            )
            .unwrap();
        assert_eq!(result.invoked_callbacks, 1);
        assert_eq!(result.action, EventAction::Continue);
        assert!(result.faults.is_empty());
        assert_eq!(result.batches.len(), 1);
        assert!(
            matches!(result.batches[0].batch.commands(), [HostCommand::SendMessage(command)]
            if command.player == row.player && command.text.as_str() == expected)
        );
    }
    assert_eq!(
        host.snapshot_metrics(),
        SnapshotMetrics {
            capture_attempts: EVENTS,
            capture_successes: EVENTS,
            overflow_failures: 0,
        }
    );
    fixture.finish().await;
}

#[tokio::test]
async fn t2_sdk_conn_delivery_counter_parity_with_net_v3() {
    let official = load_official();
    let mut fixture = SocketFixture::start(&official).await;
    let player = PlayerId(1);
    let generation = ConnGen(1);
    fixture
        .admit(&official, "DeliveryParity", player, generation)
        .await;
    let uuid = *fixture.row(player).uuid().as_bytes();
    for (message, expected) in [("first", 1), ("second", 2)] {
        fixture.deliver_chat(player, message, expected).await;
        let HostReply::GetPlayer(Some(reply)) = fixture.query(uuid).unwrap() else {
            panic!("actual SDK player reply must be present");
        };
        let counter = fixture.endpoints[&player].io.delivery_counter();
        assert_eq!(reply.messages_delivered, expected);
        assert_eq!(
            Some(reply.messages_delivered),
            counter.flushed_system_chat_count(player, generation)
        );
        assert_eq!(
            counter.flushed_system_chat_count(player, generation.next()),
            None
        );
        assert_eq!(reply.player.generation(), generation.0);
    }

    // The transport retires its actual receipt before the lifecycle event is
    // delivered. The owner row is still present until the T2 owner removes it.
    let peer = fixture.endpoints.get_mut(&player).unwrap();
    let conn = peer.conn;
    drop(peer.client.take().expect("actual TCP client"));
    let LifecycleEvent::Disconnected {
        conn: closed_conn, ..
    } = next_lifecycle(&fixture.net).await
    else {
        panic!("expected actual socket close");
    };
    assert_eq!(closed_conn, conn);
    assert_eq!(
        fixture.endpoints[&player]
            .io
            .delivery_counter()
            .flushed_system_chat_count(player, generation),
        None
    );
    assert_eq!(
        fixture.query(uuid),
        Err(ContextFault::Query(ARROW_ERR_REFUSED))
    );
    fixture
        .players
        .remove(player, generation, &mut fixture.spatial)
        .unwrap();
    fixture.endpoints.remove(&player).unwrap();
    assert_eq!(fixture.query(uuid), Ok(HostReply::GetPlayer(None)));
    fixture.finish().await;
}
