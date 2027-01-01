use super::*;
use crate::official::OfficialData;
use crate::state::{
    entity::EntityStore,
    player::{PlayerRecord, PlayerStore},
    shared::SharedStore,
    world::{Chunk, SpatialId, WorldState},
};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
    Precondition, PublishHint, Reject, RejectCode, ResyncHint, StateOp,
};
use arrow_game::item::{InventoryRead, ItemStack, SlotIndex};
use arrow_game::types::{
    BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityGen, EntityId, EntityKey, ItemId,
    PlayerId, Rotation, Vec3d,
};
use uuid::Uuid;

const POS: BlockPos = BlockPos { x: 1, y: 64, z: 1 };
const PLAYER: PlayerId = PlayerId(1);
const CONN: ConnGen = ConnGen(1);
const STONE: BlockStateId = BlockStateId(1);

fn point(x: f64, y: f64, z: f64) -> Vec3d {
    Vec3d { x, y, z }
}

/// The actual owners, real derived spatial index and real transaction executor.
/// No fake TransactionBackend, manual receipt, or production-path bypass.
struct Fixture {
    official: OfficialData,
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
    dispatcher: PostCommitDispatcher,
}

impl Fixture {
    fn new() -> Self {
        let mut world = WorldState::new(4);
        world
            .insert_chunk(ChunkPos { x: 0, z: 0 }, Chunk::filled(BlockStateId::AIR))
            .expect("initial real chunk");
        let mut players = PlayerStore::new();
        let mut entities = EntityStore::new(EntityId(1));
        let wire_id = entities
            .alloc_entity_id()
            .expect("registered player wire ID");
        let record = PlayerRecord::new(
            Uuid::from_u128(1),
            "FlowTester".into(),
            wire_id,
            point(0.5, 64.0, 0.5),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            CONN,
        )
        .expect("valid player");
        players
            .admit(PLAYER, record, world.spatial_mut())
            .expect("real admission");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let official =
            OfficialData::load_from_env_or_root(root).expect("actual official MC 26.3 assets");
        Self {
            official,
            world,
            players,
            entities,
            shared: SharedStore::new(),
            dispatcher: PostCommitDispatcher::new(16),
        }
    }

    fn executor(&mut self) -> CommitExecutor<'_> {
        CommitExecutor::new_with_official(
            &mut self.world,
            &mut self.players,
            &mut self.entities,
            &mut self.shared,
            &mut self.dispatcher,
            &self.official,
        )
    }
}

struct RecordingHooks {
    decision: PreEventDecision,
    pre: Vec<Option<BlockStateId>>,
    post: Vec<Option<BlockStateId>>,
    delivery: PostEventDelivery,
}

impl RecordingHooks {
    fn new(decision: PreEventDecision, delivery: PostEventDelivery) -> Self {
        Self {
            decision,
            pre: Vec::new(),
            post: Vec::new(),
            delivery,
        }
    }
}
impl PreEventHook for RecordingHooks {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        view: FlowReadView<'_>,
    ) -> PreEventDecision {
        self.pre.push(view.world.block_state(POS));
        self.decision
    }
}
impl PostEventHook for RecordingHooks {
    fn post_event(&mut self, _: &PostEventSpec, view: FlowReadView<'_>) -> PostEventDelivery {
        self.post.push(view.world.block_state(POS));
        self.delivery
    }
}

fn block_and_item(expected: BlockStateId) -> PlannedTxBuilder {
    let mut b = PlannedTxBuilder::new(MutationCause::PlayerAction);
    b.require(Precondition::BlockStateIs { pos: POS, expected })
        .require(Precondition::ConnGenIs {
            player: PLAYER,
            expected: CONN,
        });
    b.resync(ResyncHint::Block(POS));
    b.pre_event(PreEventSpec { name: "pre".into() });
    b.post_event(PostEventSpec {
        name: "post".into(),
    });
    b.push(StateOp::SetBlock {
        pos: POS,
        state: STONE,
    })
    .expect("valid block op");
    b.push(StateOp::SetPlayerSlot {
        player: PLAYER,
        slot: SlotIndex(0),
        item: Some(ItemStack::new(ItemId(1), 3)),
    })
    .expect("valid item op");
    b
}

#[test]
fn flow_executes_typestate_commit_and_emits_post_commit_work() {
    let mut fx = Fixture::new();
    let mut hooks = RecordingHooks::new(PreEventDecision::Continue, PostEventDelivery::Invoked);

    // Fail a later owner stage after block/inventory candidates have been
    // computed: neither candidate may become live or emit post-event work.
    let mut invalid = block_and_item(BlockStateId::AIR);
    invalid
        .push(StateOp::DespawnEntity {
            entity: EntityKey {
                id: EntityId(999),
                r#gen: EntityGen(0),
            },
        })
        .expect("well-formed but missing owner");
    assert!(matches!(
        FlowRunner::run(&mut fx.executor(), Ok(invalid.build()), &mut hooks),
        FlowOutcome::Rejected(_)
    ));
    assert_eq!(fx.world.block_state(POS), Some(BlockStateId::AIR));
    assert!(
        fx.players
            .get(PLAYER)
            .expect("admitted")
            .inventory()
            .slot(SlotIndex(0))
            .is_none()
    );
    assert_eq!(fx.dispatcher.pending_neighbors(), 0);
    assert!(hooks.post.is_empty());

    let mut valid = block_and_item(BlockStateId::AIR);
    let spawn = point(1.5, 64.0, 1.5);
    valid
        .push(StateOp::SpawnItemDrop {
            position: spawn,
            velocity: point(0.0, 0.0, 0.0),
            item: ItemStack::new(ItemId(2), 1),
            pickup_delay_ticks: 10,
            pickup_owner: None,
        })
        .expect("valid drop");
    let FlowOutcome::Applied(applied) =
        FlowRunner::run(&mut fx.executor(), Ok(valid.build()), &mut hooks)
    else {
        panic!("valid transaction did not apply");
    };
    assert_eq!(fx.world.block_state(POS), Some(STONE));
    assert_eq!(
        fx.players
            .get(PLAYER)
            .expect("admitted")
            .inventory()
            .slot(SlotIndex(0)),
        Some(&ItemStack::new(ItemId(1), 3))
    );
    let drop = fx.entities.iter().next().expect("actual allocated drop");
    assert_eq!(fx.entities.len(), 1);
    assert_eq!(drop.pos, spawn);
    assert!(
        fx.world
            .spatial()
            .query_radius(spawn, 0.1)
            .expect("query")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(drop.key))
    );
    assert!(applied.footprint().contains_block(POS));
    assert!(applied.footprint().contains_player(PLAYER));
    assert!(applied.footprint().contains_entity(drop.key.id));
    assert_eq!(
        hooks.pre,
        vec![Some(BlockStateId::AIR), Some(BlockStateId::AIR)]
    );
    assert_eq!(hooks.post, vec![Some(STONE)]);
    assert_eq!(applied.post_events().invocations.len(), 1);
    assert_eq!(fx.dispatcher.pending_neighbors(), 1);
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 1);
    assert_eq!(fx.dispatcher.pending_dirty_players(), 1);
}

#[test]
fn flow_pre_event_cancel_aborts_without_mutation_and_returns_resync() {
    let mut fx = Fixture::new();
    let mut hooks = RecordingHooks::new(PreEventDecision::Cancel, PostEventDelivery::Invoked);
    let FlowOutcome::Rejected(reject) = FlowRunner::run(
        &mut fx.executor(),
        Ok(block_and_item(BlockStateId::AIR).build()),
        &mut hooks,
    ) else {
        panic!("cancelled transaction applied");
    };
    assert_eq!(reject.code, RejectCode::Cancelled);
    assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    assert_eq!(hooks.pre, vec![Some(BlockStateId::AIR)]);
    assert!(hooks.post.is_empty());
    assert_eq!(fx.world.block_state(POS), Some(BlockStateId::AIR));
    assert!(
        fx.players
            .get(PLAYER)
            .expect("admitted")
            .inventory()
            .slot(SlotIndex(0))
            .is_none()
    );
    assert_eq!(fx.dispatcher.pending_neighbors(), 0);
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 0);
    assert_eq!(fx.dispatcher.pending_packet_hints(), 1);
}

#[test]
fn flow_precondition_mismatch_rejects_without_refiring_pre_event() {
    let mut fx = Fixture::new();
    let mut hooks = RecordingHooks::new(PreEventDecision::Continue, PostEventDelivery::Invoked);
    let FlowOutcome::Rejected(reject) = FlowRunner::run(
        &mut fx.executor(),
        Ok(block_and_item(STONE).build()),
        &mut hooks,
    ) else {
        panic!("stale transaction applied");
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    assert_eq!(hooks.pre, vec![Some(BlockStateId::AIR)]);
    assert!(hooks.post.is_empty());
    assert_eq!(fx.world.block_state(POS), Some(BlockStateId::AIR));
    assert_eq!(fx.dispatcher.pending_neighbors(), 0);
    assert_eq!(fx.dispatcher.pending_dirty_players(), 0);
}

#[derive(Default)]
struct RecordingSink {
    ready: bool,
    neighbor_attempts: usize,
    hints: Vec<(PublicationOrigin, Option<ConnGen>, PublishHint)>,
}
impl PostCommitSink for RecordingSink {
    fn neighbor(&mut self, _: BlockPos) -> NeighborDelivery {
        self.neighbor_attempts += 1;
        if self.ready {
            NeighborDelivery::Indeterminate
        } else {
            NeighborDelivery::NotInvoked
        }
    }
    fn mark_chunk_dirty(&mut self, _: ChunkPos) -> bool {
        self.ready
    }
    fn mark_player_dirty(&mut self, _: PlayerId) -> bool {
        self.ready
    }
    fn publish_current(
        &mut self,
        origin: PublicationOrigin,
        conn: Option<ConnGen>,
        hint: &PublishHint,
    ) -> bool {
        if self.ready {
            self.hints.push((origin, conn, hint.clone()));
        }
        self.ready
    }
}

#[test]
fn flow_post_commit_isolates_four_recovery_buckets() {
    let mut fx = Fixture::new();
    let mut hooks =
        RecordingHooks::new(PreEventDecision::Continue, PostEventDelivery::Indeterminate);
    let FlowOutcome::Applied(applied) = FlowRunner::run(
        &mut fx.executor(),
        Ok(block_and_item(BlockStateId::AIR).build()),
        &mut hooks,
    ) else {
        panic!("valid transaction did not apply");
    };
    assert_eq!(
        applied.post_events().invocations[0].delivery,
        PostEventDelivery::Indeterminate
    );
    let correction = Reject::new(
        RejectCode::InvalidInput,
        "resync",
        Some(ResyncHint::PlayerInventory(PLAYER)),
    );
    assert!(matches!(
        FlowRunner::run(&mut fx.executor(), Err(correction), &mut hooks),
        FlowOutcome::Rejected(_)
    ));
    assert_eq!(hooks.post, vec![Some(STONE)]);

    let mut sink = RecordingSink::default();
    let blocked = fx.dispatcher.dispatch(&mut sink, 8);
    assert_eq!(
        blocked.accepted_neighbors
            + blocked.accepted_dirty_chunks
            + blocked.accepted_dirty_players
            + blocked.accepted_packets,
        0
    );
    assert_eq!(fx.dispatcher.pending_neighbors(), 1);
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 1);
    assert_eq!(fx.dispatcher.pending_dirty_players(), 1);
    assert_eq!(fx.dispatcher.pending_packet_hints(), 3);

    sink.ready = true;
    let delivered = fx.dispatcher.dispatch(&mut sink, 8);
    assert_eq!(delivered.uncertain_neighbors, vec![POS]);
    assert_eq!(delivered.accepted_dirty_chunks, 1);
    assert_eq!(delivered.accepted_dirty_players, 1);
    assert_eq!(delivered.accepted_packets, 3);
    let player_hint = PublishHint::Resync(ResyncHint::PlayerInventory(PLAYER));
    assert!(sink.hints.contains(&(
        PublicationOrigin::Committed,
        Some(CONN),
        player_hint.clone()
    )));
    assert!(
        sink.hints
            .contains(&(PublicationOrigin::Rejected, Some(CONN), player_hint))
    );
    assert!(sink.hints.contains(&(
        PublicationOrigin::Committed,
        None,
        PublishHint::Resync(ResyncHint::Block(POS))
    )));
    let attempts = sink.neighbor_attempts;
    fx.dispatcher.dispatch(&mut sink, 8);
    assert_eq!(sink.neighbor_attempts, attempts);
    assert_eq!(hooks.post, vec![Some(STONE)]);

    // Lifecycle evicts ONLY generation-bound hints for the departing player.
    let correction = Reject::new(
        RejectCode::InvalidInput,
        "resync",
        Some(ResyncHint::Batch(vec![
            ResyncHint::PlayerInventory(PLAYER),
            ResyncHint::Block(POS),
        ])),
    );
    assert!(matches!(
        FlowRunner::run(&mut fx.executor(), Err(correction), &mut hooks),
        FlowOutcome::Rejected(_)
    ));
    assert_eq!(fx.dispatcher.evict_player(PLAYER), 1);
    assert_eq!(fx.dispatcher.pending_packet_hints(), 1);
    assert_eq!(fx.dispatcher.stale_player_hints(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn indeterminate_isolation_blocks_only_overlapping_footprint() {
    let mut fx = Fixture::new();
    let other_player = PlayerId(2);
    let other_pos = BlockPos { x: 33, y: 64, z: 1 };
    fx.world
        .insert_chunk(other_pos.chunk_pos(), Chunk::filled(BlockStateId::AIR))
        .expect("disjoint real chunk");
    let wire_id = fx
        .entities
        .alloc_entity_id()
        .expect("other player's wire ID");
    let record = PlayerRecord::new(
        Uuid::from_u128(2),
        "SecondFlowTester".into(),
        wire_id,
        point(33.5, 64.0, 1.5),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        CONN,
    )
    .expect("valid second player");
    fx.players
        .admit(other_player, record, fx.world.spatial_mut())
        .expect("real second admission");
    let mut hooks = RecordingHooks::new(PreEventDecision::Continue, PostEventDelivery::Invoked);

    // Actual structural and timer-only drop changes are not terrain writes.
    let mut spawn = PlannedTxBuilder::new(MutationCause::Tick);
    spawn
        .push(StateOp::SpawnItemDrop {
            position: point(1.5, 64.0, 1.5),
            velocity: point(0.0, 0.0, 0.0),
            item: ItemStack::new(ItemId(2), 1),
            pickup_delay_ticks: 10,
            pickup_owner: None,
        })
        .unwrap();
    assert!(matches!(
        FlowRunner::run(&mut fx.executor(), Ok(spawn.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    let key = fx.entities.iter().next().expect("real drop").key;
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 0);
    let mut sink = RecordingSink {
        ready: true,
        ..RecordingSink::default()
    };
    fx.dispatcher.dispatch(&mut sink, 16);
    let mut timer = PlannedTxBuilder::new(MutationCause::Tick);
    timer
        .push(StateOp::TickDropTimers {
            entity: key,
            age_ticks: 1,
            pickup_delay_ticks: 9,
        })
        .unwrap();
    assert!(matches!(
        FlowRunner::run(&mut fx.executor(), Ok(timer.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    assert_eq!(fx.entities.get(key).unwrap().age_ticks, 1);
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 0);
    assert_eq!(fx.dispatcher.pending_packet_hints(), 0);

    // Seed the quarantine using the exact production isolation record
    // procedure and a genuine prepared transaction/allocated grant. We
    // deliberately do not manufacture a receipt or induce an owner panic.
    let mut uncertain = block_and_item(BlockStateId::AIR);
    uncertain
        .push(StateOp::DespawnEntity { entity: key })
        .unwrap();
    let prepared = {
        let mut executor = fx.executor();
        uncertain
            .build()
            .approve(PreEventDecision::Continue)
            .unwrap()
            .validate(&executor)
            .unwrap()
            .prepare_with(&mut executor)
            .unwrap()
    };
    let ticket = prepared.reservations().ticket();
    fx.dispatcher
        .isolate_transaction(ticket, &prepared, &arrow_game::types::Footprint::new());
    assert!(fx.dispatcher.is_footprint_isolated(prepared.footprint()));
    assert!(fx.dispatcher.is_player_isolated(PLAYER));
    assert!(fx.dispatcher.is_chunk_isolated(POS.chunk_pos()));
    assert!(fx.dispatcher.is_entity_isolated(key));
    assert!(fx.dispatcher.has_isolated_entities());
    assert!(!fx.dispatcher.is_player_isolated(other_player));
    assert!(!fx.dispatcher.is_chunk_isolated(other_pos.chunk_pos()));

    let mut overlap = PlannedTxBuilder::new(MutationCause::PlayerAction);
    overlap
        .push(StateOp::SetBlock {
            pos: POS,
            state: STONE,
        })
        .unwrap();
    overlap
        .push(StateOp::SetPlayerSlot {
            player: PLAYER,
            slot: SlotIndex(0),
            item: Some(ItemStack::new(ItemId(1), 3)),
        })
        .unwrap();
    overlap
        .push(StateOp::DespawnEntity { entity: key })
        .unwrap();
    let FlowOutcome::Rejected(reject) =
        FlowRunner::run(&mut fx.executor(), Ok(overlap.build()), &mut hooks)
    else {
        panic!("isolated owner write was allowed");
    };
    assert_eq!(reject.code, RejectCode::IsolatedFootprint);
    assert_eq!(fx.world.block_state(POS), Some(BlockStateId::AIR));
    assert!(
        fx.players
            .get(PLAYER)
            .unwrap()
            .inventory()
            .slot(SlotIndex(0))
            .is_none()
    );
    assert!(fx.entities.is_alive(key));

    let mut disjoint = PlannedTxBuilder::new(MutationCause::PlayerAction);
    disjoint
        .push(StateOp::SetBlock {
            pos: other_pos,
            state: STONE,
        })
        .unwrap();
    let item = ItemStack::new(ItemId(1), 2);
    disjoint
        .push(StateOp::SetPlayerSlot {
            player: other_player,
            slot: SlotIndex(0),
            item: Some(item.clone()),
        })
        .unwrap();
    let FlowOutcome::Applied(applied) =
        FlowRunner::run(&mut fx.executor(), Ok(disjoint.build()), &mut hooks)
    else {
        panic!("disjoint owners were globally frozen");
    };
    assert!(!fx.dispatcher.is_footprint_isolated(applied.footprint()));
    assert_eq!(fx.world.block_state(other_pos), Some(STONE));
    assert_eq!(
        fx.players
            .get(other_player)
            .unwrap()
            .inventory()
            .slot(SlotIndex(0)),
        Some(&item)
    );
    assert_eq!(fx.dispatcher.pending_dirty_chunks(), 1);
    assert_eq!(fx.dispatcher.pending_dirty_players(), 1);
    assert!(fx.dispatcher.isolated_transactions().contains(&ticket));
}
