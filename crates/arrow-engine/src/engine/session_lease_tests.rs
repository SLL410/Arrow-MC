#[cfg(test)]
use std::{net::SocketAddr, path::PathBuf, time::Duration};

#[cfg(test)]
use arrow_game::{
    change::{MutationCause, PlannedTxBuilder, Precondition, StateOp},
    item::{InventoryRead, ItemStack, SlotIndex},
    types::{ConnGen, ItemId, PlayerId},
};
#[cfg(test)]
use arrow_protocol::{
    Flate2Compressor, PROTOCOL_VERSION, PacketFramer, PacketReader, ProtocolResult, RawPacket,
    ServerboundPacket,
    generated::packet_ids::login,
    offline_player_uuid,
    packets::{
        handshake::{Intention, IntentionNextState},
        login::{LoginFinished, LoginHello},
    },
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
use uuid::Uuid;

#[cfg(test)]
use super::{
    ArrowEngine,
    connections::{
        CompletionDisposition, LifecycleObservations, drain_lifecycle,
        drain_persistence_completions,
    },
    packets::EventFreeHooks,
};
#[cfg(test)]
use crate::{
    config::EngineConfig,
    flow::{CommitExecutor, FlowOutcome, FlowRunner},
    net::{ConnId, DisconnectReason},
    persist::{PersistCommand, PersistEvent, PersistKey, PersistRecord, PlayerSaveRecord},
};

#[cfg(test)]
const WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const NAME: &str = "LeaseOwner";

#[cfg(test)]
struct TestRoot(PathBuf);

#[cfg(test)]
impl TestRoot {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-session-lease-{}", Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("session lease scratch cleanup: {error}");
        }
    }
}

/// Real login packets; deliberately stop at login admission, never invent a
/// Ready connection or ACK configuration. W11 owns the separate Play test.
#[cfg(test)]
struct LoginWire {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    received: BytesMut,
}

#[cfg(test)]
impl LoginWire {
    async fn begin(addr: SocketAddr) -> Self {
        let mut peer = Self {
            stream: TcpStream::connect(addr).await.unwrap(),
            framer: PacketFramer::new(),
            received: BytesMut::new(),
        };
        peer.send(
            &Intention {
                protocol_version: PROTOCOL_VERSION,
                server_address: addr.ip().to_string(),
                server_port: addr.port(),
                next_state: IntentionNextState::Login,
            },
            Intention::encode,
        )
        .await;
        peer.send(
            &LoginHello {
                username: NAME.into(),
                player_uuid: offline_player_uuid(NAME),
            },
            LoginHello::encode,
        )
        .await;
        peer
    }

    async fn send<P: ServerboundPacket>(
        &mut self,
        packet: &P,
        encode: fn(&P, &mut BytesMut) -> ProtocolResult<()>,
    ) {
        let mut body = BytesMut::new();
        encode(packet, &mut body).unwrap();
        let mut frame = BytesMut::new();
        self.framer
            .encode_raw(P::PACKET_ID, &body, &mut frame)
            .unwrap();
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn recv(&mut self) -> RawPacket {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(packet) = self.framer.try_decode_frame(&mut self.received).unwrap() {
                    return packet;
                }
                assert_ne!(self.stream.read_buf(&mut self.received).await.unwrap(), 0);
            }
        })
        .await
        .expect("real login packet deadline")
    }
}

#[cfg(test)]
fn transport(engine: &mut ArrowEngine) -> LifecycleObservations {
    drain_lifecycle(
        engine.next_tick,
        &engine.config,
        &engine.state,
        &engine.net,
        &mut engine.connections,
        &mut engine.persistence,
    )
    .unwrap()
}

#[cfg(test)]
fn completions(engine: &mut ArrowEngine) -> Vec<(PersistEvent, CompletionDisposition)> {
    let mut observed = drain_persistence_completions(
        &engine.config,
        &engine.official,
        &mut engine.state,
        &mut engine.connections,
        &mut engine.persistence,
    );
    assert!(observed.fatal.take().is_none());
    assert!(observed.disconnected.is_empty());
    observed
        .completions
        .into_iter()
        .map(|c| (c.event, c.disposition))
        .collect()
}

#[cfg(test)]
fn dispatch_loads(engine: &mut ArrowEngine) {
    engine
        .persistence
        .dispatch_ready_loads(&engine.connections.ids, &engine.post_commit)
        .unwrap();
}

#[cfg(test)]
async fn admitted(
    engine: &mut ArrowEngine,
    peer: &mut LoginWire,
    uuid: Uuid,
) -> (PlayerId, ConnGen, Option<PlayerSaveRecord>) {
    let loaded = tokio::time::timeout(WAIT, async {
        loop {
            transport(engine);
            dispatch_loads(engine);
            let mut found: Option<Option<PlayerSaveRecord>> = None;
            for (event, disposition) in completions(engine) {
                match event {
                    PersistEvent::Loaded {
                        key: PersistKey::Player(id),
                        record,
                    } if id == uuid => {
                        assert!(matches!(
                            disposition,
                            CompletionDisposition::PlayerLoadHandled
                        ));
                        let saved = match record {
                            Some(PersistRecord::Player(saved)) => Some(saved),
                            None => None,
                            other => panic!("wrong actual login load: {other:?}"),
                        };
                        assert!(found.replace(saved).is_none());
                    }
                    other => panic!("unexpected login completion: {other:?}"),
                }
            }
            if let Some(saved) = found {
                return saved;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("real login load deadline");
    let (player, current) = engine.state.players.by_uuid(uuid).expect("admission owner");
    let generation = current.conn_gen();
    let packet = peer.recv().await;
    assert_eq!(packet.id, login::clientbound::LOGIN_FINISHED);
    let mut reader = PacketReader::new(&packet.payload);
    assert_eq!(LoginFinished::decode(&mut reader).unwrap().username, NAME);
    assert!(reader.is_empty());
    (player, generation, loaded)
}

#[cfg(test)]
async fn wait_disconnected(engine: &mut ArrowEngine, conn: ConnId) {
    tokio::time::timeout(WAIT, async {
        loop {
            if transport(engine)
                .disconnected
                .iter()
                .any(|(id, _, _)| *id == conn)
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual closed socket lifecycle deadline");
}

#[cfg(test)]
async fn deny_duplicate(engine: &mut ArrowEngine, prior: Option<ConnId>) -> ConnId {
    let mut peer = LoginWire::begin(engine.bound_addr().unwrap()).await;
    let denied = tokio::time::timeout(WAIT, async {
        loop {
            // The owner disposition and later socket-close event can both
            // report LoginDenied. Never mistake the previous ConnId for this peer.
            for (conn, reason, _) in transport(engine).disconnected {
                if reason == DisconnectReason::LoginDenied && Some(conn) != prior {
                    return conn;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual duplicate admission denial deadline");
    assert_eq!(peer.recv().await.id, login::clientbound::LOGIN_DISCONNECT);
    denied
}

#[cfg(test)]
fn write_slot(
    engine: &mut ArrowEngine,
    player: PlayerId,
    generation: ConnGen,
    item: ItemId,
    count: u16,
) {
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::ConnGenIs {
        player,
        expected: generation,
    });
    plan.push(StateOp::SetPlayerSlot {
        player,
        slot: SlotIndex(9),
        item: Some(ItemStack::new(item, count)),
    })
    .unwrap();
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
}

#[cfg(test)]
async fn wait_save(engine: &mut ArrowEngine) -> PersistEvent {
    tokio::time::timeout(WAIT, async {
        loop {
            let mut events = completions(engine);
            if !events.is_empty() {
                assert_eq!(events.len(), 1);
                let (event, disposition) = events.pop().unwrap();
                assert!(matches!(disposition, CompletionDisposition::SaveHandled));
                return event;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual persistence completion deadline")
}

#[cfg(test)]
async fn load_current(engine: &mut ArrowEngine, uuid: Uuid) -> PlayerSaveRecord {
    engine
        .persistence
        .enqueue(PersistCommand::Load(PersistKey::Player(uuid)))
        .unwrap();
    dispatch_loads(engine);
    tokio::time::timeout(WAIT, async {
        loop {
            let mut events = completions(engine);
            if !events.is_empty() {
                assert_eq!(events.len(), 1);
                let (event, disposition) = events.pop().unwrap();
                assert!(matches!(disposition, CompletionDisposition::Unrouted));
                let PersistEvent::Loaded {
                    key: PersistKey::Player(id),
                    record: Some(PersistRecord::Player(saved)),
                } = event
                else {
                    panic!("expected actual durable player image: {event:?}");
                };
                assert_eq!(id, uuid);
                return saved;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual durable record read deadline")
}

#[cfg(test)]
#[tokio::test]
async fn session_lease_closing_pending_save_and_stale_completion_fenced() {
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
    let uuid = offline_player_uuid(NAME);
    let item = engine.official.item_by_name("minecraft:stone").unwrap();

    let mut first = LoginWire::begin(engine.bound_addr().unwrap()).await;
    let (player, old_gen, initial) = admitted(&mut engine, &mut first, uuid).await;
    assert!(initial.is_none());
    write_slot(&mut engine, player, old_gen, item, 3);
    let conn = engine.connections.active_by_player[&player];
    drop(first);
    wait_disconnected(&mut engine, conn).await;
    // Transport owner has removed the connection; final owner remains closing.
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        1
    );
    assert_eq!(
        engine.state.players.by_uuid(uuid).unwrap().1.conn_gen(),
        old_gen
    );
    assert!(!engine.persistence.has_unsettled_player_save(uuid));
    let first_denied = deny_duplicate(&mut engine, None).await;
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        1
    );
    assert_eq!(
        engine.state.players.by_uuid(uuid).unwrap().1.conn_gen(),
        old_gen
    );

    // Run actual final snapshot owner, then actual submission without observing
    // the completion yet. The logical lease remains unsettled independently of
    // whether the disk thread has already produced its completion.
    engine.finish_closing().unwrap();
    assert!(engine.state.players.by_uuid(uuid).is_none());
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        0
    );
    assert!(engine.persistence.has_unsettled_player_save(uuid));
    engine.persist_dispatch(engine.next_tick, false).unwrap();
    assert!(engine.persistence.has_unsettled_player_save(uuid));
    let second_denied = deny_duplicate(&mut engine, Some(first_denied)).await;
    assert_ne!(first_denied, second_denied);
    assert!(engine.state.players.by_uuid(uuid).is_none());
    let old_save = match wait_save(&mut engine).await {
        PersistEvent::Saved {
            key: PersistKey::Player(id),
            generation,
        } if id == uuid => generation,
        other => panic!("actual old final save missing: {other:?}"),
    };
    assert!(!engine.persistence.has_unsettled_player_save(uuid));

    let mut next = LoginWire::begin(engine.bound_addr().unwrap()).await;
    let (same_player, new_gen, loaded) = admitted(&mut engine, &mut next, uuid).await;
    assert_eq!(same_player, player);
    assert!(new_gen > old_gen);
    let old_image = loaded.expect("actual older durable player image");
    assert_eq!(old_image.save_gen, old_save);
    assert_eq!(old_image.slots[&9], ItemStack::new(item, 3));

    write_slot(&mut engine, player, new_gen, item, 11);
    assert!(
        engine
            .persistence
            .queue_periodic_player_save(&mut engine.state.players, player, new_gen,)
            .unwrap()
    );
    engine.persist_dispatch(engine.next_tick, false).unwrap();
    let new_save = match wait_save(&mut engine).await {
        PersistEvent::Saved {
            key: PersistKey::Player(id),
            generation,
        } if id == uuid => generation,
        other => panic!("actual replacement save missing: {other:?}"),
    };
    assert!(new_save > old_save);
    let new_image = load_current(&mut engine, uuid).await;
    assert_eq!(new_image.save_gen, new_save);
    assert_eq!(new_image.slots[&9], ItemStack::new(item, 11));

    // Adversarial stale command is a real previously loaded image, not a
    // fabricated/replayed receipt. The genuine disk worker must refuse it.
    engine
        .persistence
        .enqueue(PersistCommand::SavePlayer(old_image))
        .unwrap();
    engine.persist_dispatch(engine.next_tick, false).unwrap();
    assert!(matches!(wait_save(&mut engine).await,
        PersistEvent::Stale { key: PersistKey::Player(id), generation, newest_seen }
            if id == uuid && generation == old_save && newest_seen == new_save));
    assert_eq!(load_current(&mut engine, uuid).await, new_image);
    let live = engine.state.players.by_uuid(uuid).unwrap().1;
    assert_eq!(live.conn_gen(), new_gen);
    assert_eq!(
        live.inventory().slot(SlotIndex(9)),
        Some(&ItemStack::new(item, 11))
    );
    assert_eq!(live.save_gen(), new_save);
    assert!(!engine.persistence.has_unsettled_player_save(uuid));

    let conn = engine.connections.active_by_player[&player];
    drop(next);
    wait_disconnected(&mut engine, conn).await;
    engine.finish_closing().unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let report = engine.shutdown().await.unwrap();
    assert_eq!(report.persistence.metrics.pending_saves, 0);
    assert_eq!(report.persistence.metrics.unresolved_failed_saves, 0);
    assert_eq!(report.persistence.metrics.failed, 0);
}

// ARW final saves are complete coupled epochs; use only the actual login,
// receipt, checkpoint and completion owners. No direct worker write bypass.
#[cfg(test)]
#[cfg(unix)]
fn arw_lease_config(root: &TestRoot) -> EngineConfig {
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
    config.network.compression_threshold = None;
    config.runtime.stop_timeout_ms = 30_000;
    config
}

#[cfg(test)]
#[cfg(unix)]
fn arw_player_completion(event: &PersistEvent, uuid: Uuid) -> (u64, arrow_game::types::SaveGen) {
    let PersistEvent::CoupledSaved { tx_id, generations } = event else {
        panic!("expected actual coupled player ACK: {event:?}");
    };
    let [(PersistKey::Player(id), generation)] = generations.as_slice() else {
        panic!("unexpected coupled epoch owners: {generations:?}");
    };
    assert_eq!(*id, uuid);
    (*tx_id, *generation)
}

#[cfg(test)]
#[cfg(unix)]
fn assert_arw_lease_flight(engine: &ArrowEngine, uuid: Uuid, acknowledged: u64) {
    assert_eq!(engine.persistence.pending_save_commands(), 0);
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    assert!(engine.persistence.has_unsettled_player_save(uuid));
    assert_eq!(
        engine.persistence.checkpoint_stats().acknowledged,
        acknowledged
    );
}

/// Request the actual final epoch, hand it to the worker, then retire the
/// closing owner without consuming its completion. The UUID lease is now
/// held by the accepted coupled save, not by a live or closing player.
#[cfg(test)]
#[cfg(unix)]
fn arw_lease_submit_final(engine: &mut ArrowEngine, uuid: Uuid, acknowledged: u64) {
    engine.finish_closing().unwrap();
    assert!(engine.state.players.by_uuid(uuid).is_some());
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        1
    );
    engine.dispatch_receipts().unwrap();
    engine.persist_dispatch(engine.next_tick, false).unwrap();
    assert_arw_lease_flight(engine, uuid, acknowledged);
    engine.finish_closing().unwrap();
    assert!(engine.state.players.by_uuid(uuid).is_none());
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        0
    );
    assert_arw_lease_flight(engine, uuid, acknowledged);
}

#[cfg(test)]
#[cfg(unix)]
async fn arw_lease_stop(engine: ArrowEngine) {
    let report = engine.shutdown().await.unwrap();
    assert_eq!(report.persistence.metrics.pending_saves, 0);
    assert_eq!(report.persistence.metrics.unresolved_failed_saves, 0);
    assert_eq!(report.persistence.metrics.failed, 0);
}

#[cfg(test)]
#[cfg(unix)]
#[tokio::test]
async fn session_lease_arw_closing_coupled_save_and_stale_completion_fenced() {
    let root = TestRoot::new();
    let mut engine = ArrowEngine::boot(arw_lease_config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    let listener = engine.listener.take().unwrap();
    let (stop, receiver) = oneshot::channel();
    let task = tokio::spawn(listener.run(receiver));
    let uuid = offline_player_uuid(NAME);
    let item = engine.official.item_by_name("minecraft:stone").unwrap();

    let mut first = LoginWire::begin(engine.bound_addr().unwrap()).await;
    let (player, old_gen, initial) = admitted(&mut engine, &mut first, uuid).await;
    assert!(initial.is_none());
    write_slot(&mut engine, player, old_gen, item, 3);
    engine.dispatch_receipts().unwrap();
    let conn = engine.connections.active_by_player[&player];
    drop(first);
    wait_disconnected(&mut engine, conn).await;
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        1
    );
    assert!(!engine.persistence.has_unsettled_player_save(uuid));
    let closing_denied = deny_duplicate(&mut engine, None).await;
    assert_eq!(
        engine.state.players.by_uuid(uuid).unwrap().1.conn_gen(),
        old_gen
    );
    assert_eq!(
        engine
            .connections
            .closing_nonisolated_count(&engine.post_commit),
        1
    );

    arw_lease_submit_final(&mut engine, uuid, 0);
    let flight_denied = deny_duplicate(&mut engine, Some(closing_denied)).await;
    assert_ne!(flight_denied, closing_denied);
    assert!(engine.state.players.by_uuid(uuid).is_none());
    assert_arw_lease_flight(&engine, uuid, 0);
    let old_ack = wait_save(&mut engine).await;
    let (old_tx, old_save) = arw_player_completion(&old_ack, uuid);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 1);
    assert!(!engine.persistence.has_unsettled_player_save(uuid));

    let mut next = LoginWire::begin(engine.bound_addr().unwrap()).await;
    let (same_player, new_gen, loaded) = admitted(&mut engine, &mut next, uuid).await;
    assert_eq!(same_player, player);
    assert!(new_gen > old_gen);
    let old_image = loaded.expect("real durable coupled player image");
    assert_eq!(old_image.save_gen, old_save);
    assert_eq!(old_image.slots[&9], ItemStack::new(item, 3));
    assert_eq!(
        engine
            .state
            .players
            .by_uuid(uuid)
            .unwrap()
            .1
            .inventory()
            .slot(SlotIndex(9)),
        Some(&ItemStack::new(item, 3))
    );

    write_slot(&mut engine, player, new_gen, item, 11);
    engine.dispatch_receipts().unwrap();
    // The production 100-tick ordinary ARW checkpoint boundary.
    engine.persist_dispatch(100, false).unwrap();
    assert_arw_lease_flight(&engine, uuid, 1);

    // A legitimate older ACK cannot still be outstanding: admission required
    // its earlier flight to settle. Challenge the owner's exact tx/key/gen
    // check with that genuine already-observed ACK; no fabricated completion
    // and no forged worker submission. The replacement flight must survive.
    assert!(matches!(
        engine.persistence.observe_save_completion(&old_ack),
        Err(super::persistence::PersistQueueError::FinalSaveFenceMismatch)
    ));
    assert_arw_lease_flight(&engine, uuid, 1);
    assert_eq!(
        engine.state.players.by_uuid(uuid).unwrap().1.conn_gen(),
        new_gen
    );
    let new_ack = wait_save(&mut engine).await;
    let (new_tx, new_save) = arw_player_completion(&new_ack, uuid);
    assert!(new_tx > old_tx);
    assert!(new_save > old_save);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 2);

    // Unlike JSON, direct individual player-save commands are forbidden on
    // ARW. The old actual durable image must be returned unchanged on refusal.
    let rejected = engine
        .persistence
        .enqueue(PersistCommand::SavePlayer(old_image.clone()))
        .unwrap_err();
    let PersistCommand::SavePlayer(rejected_image) = *rejected else {
        panic!("unexpected returned stale command");
    };
    assert_eq!(rejected_image, old_image);
    let new_image = load_current(&mut engine, uuid).await;
    assert_eq!(new_image.save_gen, new_save);
    assert_eq!(new_image.slots[&9], ItemStack::new(item, 11));
    let live = engine.state.players.by_uuid(uuid).unwrap().1;
    assert_eq!(live.conn_gen(), new_gen);
    assert_eq!(live.save_gen(), new_save);
    assert_eq!(
        live.inventory().slot(SlotIndex(9)),
        Some(&ItemStack::new(item, 11))
    );
    assert!(!engine.persistence.has_unsettled_player_save(uuid));

    let conn = engine.connections.active_by_player[&player];
    drop(next);
    wait_disconnected(&mut engine, conn).await;
    arw_lease_submit_final(&mut engine, uuid, 2);
    let final_ack = wait_save(&mut engine).await;
    let (final_tx, final_save) = arw_player_completion(&final_ack, uuid);
    assert!(final_tx > new_tx);
    assert!(final_save > new_save);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 3);
    assert!(!engine.persistence.has_unsettled_player_save(uuid));
    let mut expected_final = new_image;
    expected_final.save_gen = final_save;
    assert_eq!(load_current(&mut engine, uuid).await, expected_final);

    stop.send(()).unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    arw_lease_stop(engine).await;
    let mut reboot = ArrowEngine::boot(arw_lease_config(&root)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    assert_eq!(load_current(&mut reboot, uuid).await, expected_final);
    arw_lease_stop(reboot).await;
}

#[cfg(test)]
#[cfg(unix)]
fn commit_arw_chunk_block(
    engine: &mut ArrowEngine,
    pos: arrow_game::types::BlockPos,
    before: arrow_game::types::BlockStateId,
    after: arrow_game::types::BlockStateId,
) {
    assert_eq!(engine.world_block_state(pos), Some(before));
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::BlockStateIs {
        pos,
        expected: before,
    });
    plan.push(StateOp::SetBlock { pos, state: after }).unwrap();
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
    assert_eq!(engine.world_block_state(pos), Some(after));
    engine.dispatch_receipts().unwrap();
}

#[cfg(test)]
#[cfg(unix)]
fn arw_chunk_completion(
    event: &PersistEvent,
    expected: arrow_game::types::ChunkPos,
) -> (u64, arrow_game::types::SaveGen) {
    let PersistEvent::CoupledSaved { tx_id, generations } = event else {
        panic!("expected actual durable chunk checkpoint: {event:?}");
    };
    let [(PersistKey::Chunk { chunk, .. }, generation)] = generations.as_slice() else {
        panic!("unexpected coupled epoch owners: {generations:?}");
    };
    assert_eq!(*chunk, expected);
    (*tx_id, *generation)
}

#[cfg(test)]
#[cfg(unix)]
#[tokio::test]
async fn arw_chunk_save_rising_generations_and_stale_ack_fenced() {
    use arrow_game::types::{BlockPos, BlockStateId};

    let root = TestRoot::new();
    let mut engine = ArrowEngine::boot(arw_lease_config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    let a = BlockPos::new(8, 100, 8);
    let b = BlockPos::new(9, 100, 8);
    let chunk = a.chunk_pos();
    assert_eq!(b.chunk_pos(), chunk);
    let stone = engine
        .official
        .block_state_by_name("minecraft:stone")
        .unwrap();

    commit_arw_chunk_block(&mut engine, a, BlockStateId::AIR, stone);
    assert_eq!(engine.persistence.dirty_key_count(), 1);
    engine.persist_dispatch(100, false).unwrap();
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 0);

    // Edit the same real chunk during the first still-unobserved epoch.
    commit_arw_chunk_block(&mut engine, b, BlockStateId::AIR, stone);
    assert_eq!(engine.persistence.dirty_key_count(), 2);
    engine.persist_dispatch(200, false).unwrap();
    assert_eq!(engine.persistence.pending_save_commands(), 0);
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    let first_ack = wait_save(&mut engine).await;
    let (tx1, gen1) = arw_chunk_completion(&first_ack, chunk);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 1);
    assert_eq!(engine.persistence.dirty_key_count(), 1);

    engine.persist_dispatch(200, false).unwrap();
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    // A third live edit explicitly reverts the earlier block while the second
    // epoch flies. Attack the new actual flight with the observed old ACK.
    commit_arw_chunk_block(&mut engine, a, stone, BlockStateId::AIR);
    assert_eq!(engine.persistence.dirty_key_count(), 2);
    assert!(matches!(
        engine.persistence.observe_save_completion(&first_ack),
        Err(super::persistence::PersistQueueError::FinalSaveFenceMismatch)
    ));
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 1);
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    assert_eq!(engine.persistence.dirty_key_count(), 2);

    let second_ack = wait_save(&mut engine).await;
    let (tx2, gen2) = arw_chunk_completion(&second_ack, chunk);
    assert!(tx2 > tx1 && gen2 > gen1);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 2);
    assert_eq!(engine.persistence.dirty_key_count(), 1);
    engine.persist_dispatch(300, false).unwrap();
    assert_eq!(engine.persistence.metrics().pending_saves, 1);
    let third_ack = wait_save(&mut engine).await;
    let (tx3, gen3) = arw_chunk_completion(&third_ack, chunk);
    assert!(tx3 > tx2 && gen3 > gen2);
    assert_eq!(engine.persistence.checkpoint_stats().acknowledged, 3);
    assert_eq!(engine.persistence.checkpoint_stats().total_keys, 3);
    assert_eq!(engine.persistence.dirty_key_count(), 0);
    assert_eq!(engine.world_block_state(a), Some(BlockStateId::AIR));
    assert_eq!(engine.world_block_state(b), Some(stone));
    arw_lease_stop(engine).await;

    let reboot = ArrowEngine::boot(arw_lease_config(&root)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    assert_eq!(reboot.world_block_state(a), Some(BlockStateId::AIR));
    assert_eq!(reboot.world_block_state(b), Some(stone));
    arw_lease_stop(reboot).await;
}
