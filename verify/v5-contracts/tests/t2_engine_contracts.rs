//! Cross-module T2 contracts against the actual state, flow and SDK owners.
//! Test hooks observe the public callback boundaries; only the real executor
//! owns the permission to install staged mutations.

use arrow_engine::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, NeighborDelivery,
        PostCommitDispatcher, PostCommitSink, PostEventDelivery, PostEventHook,
        PreEventHook, PublicationOrigin,
    },
    sdk::{EventSubscriptions, PlayerSnapshotSource, SdkHost, SdkSnapshot},
    state::{
        entity::{DropEntityRecord, EntityStore},
        player::{PlayerRecord, PlayerStore},
        shared::SharedStore,
        world::{Chunk, SpatialId, WorldIncarnationAllocator, WorldState},
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision,
        PreEventSpec, Precondition, PublishHint, RejectCode, ResyncHint, StateOp,
    },
    item::{InventoryRead, ItemStack, SlotIndex, run_inventory_contract},
    types::{
        BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, EntityId, EntityKey,
        InventoryRev, ItemId, LocalPos, PlayerId, Rotation, Vec3d, WorldRev,
    },
};
use arrow_sdk::{
    EventAction, EventContextState, EventDispatchPolicy, EventPhase, HostEvent,
    PlayerRef, PluginContext, PluginEntry,
    abi::{BlockBreakEvent, BlockCoord, NamespacedId, WorldRef, opcode},
};
use std::{collections::{BTreeMap, BTreeSet}, num::NonZeroU64};
use uuid::Uuid;

const PLAYER: PlayerId = PlayerId(1);
const CONN: ConnGen = ConnGen(1);
const CHUNK: ChunkPos = ChunkPos { x: 0, z: 0 };
const TARGET: BlockPos = BlockPos { x: 1, y: 64, z: 1 };
const STONE: BlockStateId = BlockStateId(1); // pinned 26.3 block report
const COBBLE: ItemId = ItemId(62); // pinned 26.3 item report
const START: Vec3d = Vec3d { x: 0.5, y: 64.0, z: 0.5 };
const MOVED: Vec3d = Vec3d { x: 17.5, y: 64.0, z: 0.5 };
const DROP_POS: Vec3d = Vec3d { x: 1.5, y: 64.0, z: 1.5 };
const ROTATION: Rotation = Rotation { yaw: 25.0, pitch: -10.0 };

struct EngineFixture {
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
    dispatcher: PostCommitDispatcher,
}

impl EngineFixture {
    fn new() -> Self {
        // This is an isolated structural world, not a production restart.
        // Its fixture-local allocator issues the actual owner incarnation.
        let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(263).unwrap());
        let mut world = allocator.create_world(8).unwrap();
        world.insert_chunk(CHUNK, Chunk::filled(STONE)).unwrap();
        world.insert_chunk(ChunkPos::new(1, 0), Chunk::filled(BlockStateId::AIR)).unwrap();
        world.finish_startup_restore();
        let mut entities = EntityStore::new(EntityId(1));
        let wire_id = entities.alloc_entity_id().unwrap();
        let mut players = PlayerStore::new();
        let player = PlayerRecord::new(
            Uuid::from_u128(0x26_03), "T2Miner".into(), wire_id, START,
            Rotation { yaw: 0.0, pitch: 0.0 }, CONN,
        ).unwrap();
        players.admit(PLAYER, player, world.spatial_mut()).unwrap();
        Self {
            world, players, entities, shared: SharedStore::new(),
            dispatcher: PostCommitDispatcher::new(32),
        }
    }

    fn executor(&mut self) -> CommitExecutor<'_> {
        CommitExecutor::new(
            &mut self.world, &mut self.players, &mut self.entities,
            &mut self.shared, &mut self.dispatcher,
        )
    }

    fn run(&mut self, plan: PlannedTx) -> FlowOutcome {
        FlowRunner::run(&mut self.executor(), Ok(plan), &mut NoEvents)
    }

    fn player(&self) -> &PlayerRecord {
        self.players.get(PLAYER).expect("admitted owner")
    }

    fn snapshot(&self) -> OwnerSnapshot {
        let player = self.player();
        OwnerSnapshot {
            block: self.world.block_state(TARGET),
            revision: self.world.revision(),
            overlay: self.world.dirty_chunk_deltas(),
            slots: player.inventory().snapshot_slots(),
            inventory_rev: player.inventory().revision(),
            held_slot: player.inventory().held_slot(),
            tool_epoch: player.inventory().tool_swap_epoch(),
            cursor: player.cursor_item().cloned(),
            menu: player.menu_state_id(),
            position: player.position(),
            rotation: player.rotation(),
            on_ground: player.on_ground(),
            drops: self.entities.iter().cloned().collect(),
            spatial: spatial_entries(&self.world),
        }
    }

    fn pending(&self) -> (usize, usize, usize, usize) {
        (
            self.dispatcher.pending_neighbors(),
            self.dispatcher.pending_dirty_chunks(),
            self.dispatcher.pending_dirty_players(),
            self.dispatcher.pending_packet_hints(),
        )
    }
}

#[derive(Debug, PartialEq)]
struct OwnerSnapshot {
    block: Option<BlockStateId>,
    revision: WorldRev,
    overlay: Vec<(ChunkPos, BTreeMap<LocalPos, BlockStateId>)>,
    slots: Vec<Option<ItemStack>>,
    inventory_rev: InventoryRev,
    held_slot: SlotIndex,
    tool_epoch: u64,
    cursor: Option<ItemStack>,
    menu: i32,
    position: Vec3d,
    rotation: Rotation,
    on_ground: bool,
    drops: Vec<DropEntityRecord>,
    // SpatialEntry equality compares identity alone. Compare position as well
    // so a prematurely installed relocation cannot escape the assertion.
    spatial: Vec<(SpatialId, Vec3d)>,
}

fn spatial_entries(world: &WorldState) -> Vec<(SpatialId, Vec3d)> {
    world.spatial().query_radius(START, 64.0).unwrap().entries
        .into_iter().map(|entry| (entry.id, entry.position)).collect()
}

struct NoEvents;

impl PreEventHook for NoEvents {
    fn pre_event(&mut self, _: &PreEventSpec, _: Option<&PlannedTx>, _: FlowReadView<'_>) -> PreEventDecision {
        panic!("unexpected pre event")
    }
}

impl PostEventHook for NoEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("unexpected post event")
    }
}

fn spawn_drop(position: Vec3d, count: u16, delay: u32, owner: Option<PlayerId>) -> StateOp {
    StateOp::SpawnItemDrop {
        position, velocity: Vec3d::new(0.0, 0.2, 0.0),
        item: ItemStack::new(COBBLE, count), pickup_delay_ticks: delay, pickup_owner: owner,
    }
}

fn rollback_prefix(existing: EntityKey) -> PlannedTxBuilder {
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.require(Precondition::ConnGenIs { player: PLAYER, expected: CONN });
    builder.require(Precondition::BlockStateIs { pos: TARGET, expected: STONE });
    builder.require(Precondition::EntityAlive { entity: existing });
    builder.push(StateOp::SetBlock { pos: TARGET, state: BlockStateId::AIR }).unwrap();
    builder.push(StateOp::SetPlayerSlot {
        player: PLAYER, slot: SlotIndex(4), item: Some(ItemStack::new(COBBLE, 7)),
    }).unwrap();
    builder.push(StateOp::SetPlayerPosition {
        player: PLAYER, position: MOVED, rotation: ROTATION, on_ground: Some(true),
    }).unwrap();
    builder.push(StateOp::SetDropStack {
        entity: existing, item: ItemStack::new(COBBLE, 3),
        pickup_delay_ticks: Some(2), age_ticks: Some(5),
    }).unwrap();
    builder.push(spawn_drop(MOVED, 2, 10, Some(PLAYER))).unwrap();
    builder
}

#[test]
fn t2_multi_owner_tx_rollback_preserves_world_player_entity_and_spatial() {
    let mut engine = EngineFixture::new();
    let mut seed = PlannedTxBuilder::new(MutationCause::PlayerAction);
    seed.push(spawn_drop(DROP_POS, 1, 10, None)).unwrap();
    assert!(matches!(engine.run(seed.build()), FlowOutcome::Applied(_)));
    let existing = engine.entities.iter().next().unwrap().key;
    let before = engine.snapshot();
    let pending = engine.pending();

    let mut impossible = rollback_prefix(existing);
    // This last operation passes the plan's structural checks and has no
    // missing-player precondition. The actual PlayerStage must reject it
    // after the preceding world, player and entity operations were staged.
    impossible.push(StateOp::SetPlayerSlot {
        player: PlayerId(99), slot: SlotIndex(0), item: Some(ItemStack::new(COBBLE, 1)),
    }).unwrap();
    let FlowOutcome::Rejected(reject) = engine.run(impossible.build()) else {
        panic!("late owner failure did not reject")
    };
    assert_eq!(reject.code, RejectCode::BackendRejected);
    assert!(reject.message.contains("MissingPlayer"), "{reject:?}");
    assert_eq!(engine.snapshot(), before);
    assert_eq!(engine.pending(), pending);
    assert_eq!(engine.dispatcher.reservation_faults(), 0);
    assert!(engine.dispatcher.isolated_transactions().is_empty());

    // The identical valid prefix now really installs. This checks that the
    // rejected plan's earlier operations were not inert or invalid.
    let FlowOutcome::Applied(applied) = engine.run(rollback_prefix(existing).build()) else {
        panic!("valid multi-owner prefix did not commit")
    };
    assert!(applied.footprint().contains_block(TARGET));
    assert!(applied.footprint().contains_player(PLAYER));
    assert!(applied.footprint().contains_entity(existing.id));
    assert_eq!(engine.world.block_state(TARGET), Some(BlockStateId::AIR));
    assert!(engine.world.revision() > before.revision);
    assert_eq!(engine.player().position(), MOVED);
    assert_eq!(engine.player().inventory().slot(SlotIndex(4)), Some(&ItemStack::new(COBBLE, 7)));
    assert_eq!(engine.entities.get(existing).unwrap().stack.count, 3);
    assert_eq!(engine.entities.len(), 2);
    let new_drop = engine.entities.iter().find(|drop| drop.key != existing).unwrap();
    assert!(applied.footprint().contains_entity(new_drop.key.id));
    let spatial = spatial_entries(&engine.world);
    assert!(spatial.contains(&(SpatialId::Player(PLAYER), MOVED)));
    assert!(!spatial.contains(&(SpatialId::Player(PLAYER), START)));
    assert!(spatial.contains(&(SpatialId::Entity(existing), DROP_POS)));
    assert!(spatial.contains(&(SpatialId::Entity(new_drop.key), MOVED)));
}

#[derive(Default)]
struct ObservedEvents {
    pre: usize,
    post: usize,
}

impl PreEventHook for ObservedEvents {
    fn pre_event(&mut self, _: &PreEventSpec, plan: Option<&PlannedTx>, view: FlowReadView<'_>) -> PreEventDecision {
        assert!(plan.is_some());
        assert_eq!(view.world.block_state(TARGET), Some(STONE));
        self.pre += 1;
        PreEventDecision::Continue
    }
}

impl PostEventHook for ObservedEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        self.post += 1;
        PostEventDelivery::Invoked
    }
}

// The public dispatch boundary is observed, not replaced with a transaction
// backend or a simulated network; this test makes no TCP-delivery claim.
#[derive(Default)]
struct RejectionOutput {
    hints: Vec<(PublicationOrigin, Option<ConnGen>, PublishHint)>,
}

impl PostCommitSink for RejectionOutput {
    fn neighbor(&mut self, _: BlockPos) -> NeighborDelivery {
        panic!("rejected plan queued neighbor work")
    }

    fn mark_chunk_dirty(&mut self, _: ChunkPos) -> bool {
        panic!("rejected plan queued dirty chunk")
    }

    fn mark_player_dirty(&mut self, _: PlayerId) -> bool {
        panic!("rejected plan queued dirty player")
    }

    fn publish_current(&mut self, origin: PublicationOrigin, generation: Option<ConnGen>, hint: &PublishHint) -> bool {
        self.hints.push((origin, generation, hint.clone()));
        true
    }
}

#[test]
fn t2_rejected_tx_emits_resync_without_mutating_state_or_firing_post_events() {
    let mut engine = EngineFixture::new();
    let before = engine.snapshot();
    let resync = ResyncHint::Batch(vec![
        ResyncHint::Block(TARGET), ResyncHint::PlayerInventory(PLAYER),
    ]);
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::ConnGenIs { player: PLAYER, expected: CONN })
        // A stale client observation must fail actual world-owner validation.
        .require(Precondition::BlockStateIs { pos: TARGET, expected: BlockStateId::AIR })
        .resync(resync.clone())
        .pre_event(PreEventSpec { name: "BlockBreak".into() })
        .post_event(PostEventSpec { name: "BlockBreak".into() });
    plan.push(StateOp::SetBlock { pos: TARGET, state: BlockStateId::AIR }).unwrap();
    plan.push(StateOp::SetPlayerSlot {
        player: PLAYER, slot: SlotIndex(0), item: Some(ItemStack::new(COBBLE, 4)),
    }).unwrap();
    plan.push(spawn_drop(DROP_POS, 1, 10, None)).unwrap();

    let mut hooks = ObservedEvents::default();
    let FlowOutcome::Rejected(reject) = FlowRunner::run(&mut engine.executor(), Ok(plan.build()), &mut hooks) else {
        panic!("stale transaction committed")
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(resync));
    assert_eq!((hooks.pre, hooks.post), (1, 0));
    assert_eq!(engine.snapshot(), before);
    assert_eq!(engine.pending(), (0, 0, 0, 2));

    let mut output = RejectionOutput::default();
    let report = engine.dispatcher.dispatch(&mut output, 32);
    assert_eq!(report.accepted_packets, 2);
    assert_eq!(output.hints.len(), 2);
    assert!(output.hints.contains(&(PublicationOrigin::Rejected, None, PublishHint::Resync(ResyncHint::Block(TARGET)))));
    assert!(output.hints.contains(&(
        PublicationOrigin::Rejected, Some(engine.player().conn_gen()),
        PublishHint::Resync(ResyncHint::PlayerInventory(PLAYER)),
    )));
    assert_eq!(engine.pending(), (0, 0, 0, 0));
    assert_eq!(engine.snapshot(), before);
    assert_eq!((hooks.pre, hooks.post), (1, 0));
}

struct CancelFirstBreak { first: bool }

impl PluginEntry for CancelFirstBreak {
    fn id(&self) -> &str { "t2-pre-cancel" }

    fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        panic!("state-aware callback required")
    }

    fn on_event_with_state(&mut self, event: &HostEvent, state: EventContextState, _: &mut PluginContext<'_>) -> EventAction {
        assert_eq!(state.phase, EventPhase::PreCommit);
        assert!(!state.cancelled);
        let HostEvent::BlockBreakEvent(event) = event else { panic!("wrong event") };
        assert_eq!(event.state_id, STONE.0);
        if self.first {
            self.first = false;
            EventAction::Cancel
        } else {
            EventAction::Continue
        }
    }
}

struct ObserveCommittedBreak;

impl PluginEntry for ObserveCommittedBreak {
    fn id(&self) -> &str { "t2-post-observe" }

    fn event_policy(&self, _: u16) -> EventDispatchPolicy {
        EventDispatchPolicy { phase: EventPhase::PostCommit, ignore_cancelled: true, ..EventDispatchPolicy::default() }
    }

    fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        panic!("state-aware callback required")
    }

    fn on_event_with_state(&mut self, event: &HostEvent, state: EventContextState, _: &mut PluginContext<'_>) -> EventAction {
        assert_eq!(state.phase, EventPhase::PostCommit);
        assert!(!state.cancelled);
        let HostEvent::BlockBreakEvent(event) = event else { panic!("wrong event") };
        assert_eq!(event.block_id.as_str(), "minecraft:stone");
        EventAction::Continue
    }
}

struct SdkFlowHooks {
    host: SdkHost,
    event: HostEvent,
    pre_callbacks: u32,
    post_callbacks: u32,
}

impl PreEventHook for SdkFlowHooks {
    fn pre_event(&mut self, event: &PreEventSpec, plan: Option<&PlannedTx>, view: FlowReadView<'_>) -> PreEventDecision {
        assert_eq!(event.name, "BlockBreak");
        assert!(plan.is_some());
        assert_eq!(view.world.block_state(TARGET), Some(STONE));
        assert!(view.entities.is_empty());
        // The fixture has no socket. Missing delivery data is explicitly None;
        // no plugin queries it in this flow-ordering contract.
        let no_delivery = |_: PlayerId, _: ConnGen| None;
        let source = PlayerSnapshotSource::new(view.players, &no_delivery);
        let dispatch = self.host.dispatch_pre_event(&self.event, &source).unwrap();
        assert!(dispatch.faults.is_empty() && dispatch.batches.is_empty());
        assert_eq!(dispatch.invoked_callbacks, 1);
        self.pre_callbacks += dispatch.invoked_callbacks;
        dispatch.pre_event_decision()
    }
}

impl PostEventHook for SdkFlowHooks {
    fn post_event(&mut self, event: &PostEventSpec, view: FlowReadView<'_>) -> PostEventDelivery {
        assert_eq!(event.name, "BlockBreak");
        assert_eq!(view.world.block_state(TARGET), Some(BlockStateId::AIR));
        assert_eq!(view.entities.len(), 1);
        let drop = view.entities.iter().next().unwrap();
        assert!(spatial_entries(view.world).contains(&(SpatialId::Entity(drop.key), drop.pos)));
        let no_delivery = |_: PlayerId, _: ConnGen| None;
        let source = PlayerSnapshotSource::new(view.players, &no_delivery);
        let dispatch = self.host.dispatch_post_event(&self.event, &source).unwrap();
        assert!(dispatch.faults.is_empty() && dispatch.batches.is_empty());
        assert_eq!(dispatch.invoked_callbacks, 1);
        self.post_callbacks += dispatch.invoked_callbacks;
        PostEventDelivery::Invoked
    }
}

fn block_break_plan(actor: &PlayerRecord) -> PlannedTx {
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.require(Precondition::ConnGenIs { player: PLAYER, expected: actor.conn_gen() })
        .require(Precondition::BlockStateIs { pos: TARGET, expected: STONE })
        .pre_event(PreEventSpec { name: "BlockBreak".into() })
        .post_event(PostEventSpec { name: "BlockBreak".into() })
        .resync(ResyncHint::Block(TARGET));
    builder.push(StateOp::SetBlock { pos: TARGET, state: BlockStateId::AIR }).unwrap();
    builder.push_drop(spawn_drop(DROP_POS, 1, 10, None)).unwrap();
    builder.build()
}

#[test]
fn t2_same_tick_pre_commit_cancel_suppresses_post_commit_sdk_listener() {
    let mut host = SdkHost::new(8);
    let subscriptions = EventSubscriptions::Only(BTreeSet::from([opcode::BLOCK_BREAK_EVENT]));
    assert!(host.register_static(
        Box::new(CancelFirstBreak { first: true }), subscriptions.clone(), &SdkSnapshot::empty(),
    ).unwrap().commands().is_empty());
    assert!(host.register_static(
        Box::new(ObserveCommittedBreak), subscriptions, &SdkSnapshot::empty(),
    ).unwrap().commands().is_empty());

    let mut engine = EngineFixture::new();
    // Exactly one logical tick; the two synchronous ingress transactions are
    // processed in order without a tick boundary in between.
    engine.world.begin_tick();
    let player = engine.player();
    let typed = HostEvent::BlockBreakEvent(BlockBreakEvent {
        // R302 assigns primary Overworld ID 0; generation comes from actual
        // fixture WorldState, not from a constant invented for the event.
        world: WorldRef::new(0, engine.world.world_incarnation().unwrap().get()).unwrap(),
        pos: BlockCoord::new(TARGET.x, TARGET.y, TARGET.z).unwrap(),
        block_id: NamespacedId::new("minecraft:stone").unwrap(),
        state_id: STONE.0,
        player: PlayerRef::from_host(*player.uuid().as_bytes(), player.conn_gen().0),
        exp_to_drop: 0,
        drop_items: true,
    });
    let mut hooks = SdkFlowHooks { host, event: typed, pre_callbacks: 0, post_callbacks: 0 };
    let before = engine.snapshot();
    let first = block_break_plan(engine.player());
    let rejected = FlowRunner::run(&mut engine.executor(), Ok(first), &mut hooks);
    assert!(matches!(rejected, FlowOutcome::Rejected(ref error) if error.code == RejectCode::Cancelled));
    assert_eq!(engine.snapshot(), before);
    assert_eq!((hooks.pre_callbacks, hooks.post_callbacks), (1, 0));

    let second = block_break_plan(engine.player());
    let FlowOutcome::Applied(applied) = FlowRunner::run(&mut engine.executor(), Ok(second), &mut hooks) else {
        panic!("uncancelled control transaction failed to commit")
    };
    assert!(applied.footprint().contains_block(TARGET));
    assert_eq!(applied.post_events().invocations.len(), 1);
    assert_eq!(applied.post_events().invocations[0].delivery, PostEventDelivery::Invoked);
    assert_eq!(engine.world.block_state(TARGET), Some(BlockStateId::AIR));
    assert!(engine.world.revision() > before.revision);
    assert_eq!(engine.entities.len(), 1);
    assert_eq!((hooks.pre_callbacks, hooks.post_callbacks), (2, 1));
}

#[test]
fn t2_engine_inventory_satisfies_shared_r20_inventory_contract() {
    let mut engine = EngineFixture::new();
    let before = engine.snapshot();
    {
        // R251: the public cross-crate adapter is the actual PlayerStage
        // inventory, not an unrestricted live mutator or detached fake store.
        let mut stage = engine.players.stage();
        run_inventory_contract(stage.inventory(PLAYER).unwrap());
        assert!(stage.has_changes());
    }
    // Shared R20's mutations were actually staged and must not leak before
    // the one executor installs a commit.
    assert_eq!(engine.snapshot(), before);

    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::InventoryRevIs { player: PLAYER, expected: before.inventory_rev });
    plan.push(StateOp::SetPlayerSlot {
        player: PLAYER, slot: SlotIndex(0), item: Some(ItemStack::new(COBBLE, 5)),
    }).unwrap();
    assert!(matches!(engine.run(plan.build()), FlowOutcome::Applied(_)));
    assert_eq!(engine.player().inventory().slot(SlotIndex(0)), Some(&ItemStack::new(COBBLE, 5)));
    assert_eq!(engine.player().inventory().revision(), before.inventory_rev.next());
}

#[test]
fn t2_change_tx_v3_hotbar_cursor_and_drop_timers_commit_end_to_end() {
    let mut engine = EngineFixture::new();
    let sentinel_pos = Vec3d::new(4.0, 64.0, 2.0);
    let mut seed = PlannedTxBuilder::new(MutationCause::PlayerAction);
    seed.push(StateOp::SetPlayerSlot {
        player: PLAYER, slot: SlotIndex(0), item: Some(ItemStack::new(COBBLE, 5)),
    }).unwrap();
    seed.push(StateOp::SetPlayerSlot {
        player: PLAYER, slot: SlotIndex(2), item: Some(ItemStack::new(COBBLE, 7)),
    }).unwrap();
    seed.push(spawn_drop(DROP_POS, 2, 3, Some(PLAYER))).unwrap();
    seed.push(spawn_drop(sentinel_pos, 1, 32767, None)).unwrap();
    assert!(matches!(engine.run(seed.build()), FlowOutcome::Applied(_)));

    let finite = engine.entities.iter().find(|drop| drop.pos == DROP_POS).unwrap().key;
    let infinite = engine.entities.iter().find(|drop| drop.pos == sentinel_pos).unwrap().key;
    let mut immortal = PlannedTxBuilder::new(MutationCause::Command);
    immortal.push(StateOp::SetDropStack {
        entity: infinite, item: ItemStack::new(COBBLE, 1),
        pickup_delay_ticks: Some(32767), age_ticks: Some(-32768),
    }).unwrap();
    assert!(matches!(engine.run(immortal.build()), FlowOutcome::Applied(_)));
    let before = engine.snapshot();
    let carried = ItemStack::new(COBBLE, 2);

    let mut batch = PlannedTxBuilder::new(MutationCause::Tick);
    batch.require(Precondition::ConnGenIs { player: PLAYER, expected: CONN })
        .require(Precondition::InventoryRevIs { player: PLAYER, expected: before.inventory_rev })
        .require(Precondition::PlayerCursorIs { player: PLAYER, expected: None })
        .require(Precondition::EntityAlive { entity: finite })
        .require(Precondition::EntityAlive { entity: infinite });
    batch.push(StateOp::SelectPlayerHotbar { player: PLAYER, slot: 2 }).unwrap();
    // A repeated selection in the same batch must not bump the tool epoch twice.
    batch.push(StateOp::SelectPlayerHotbar { player: PLAYER, slot: 2 }).unwrap();
    batch.push(StateOp::SetPlayerCursor { player: PLAYER, item: Some(carried.clone()) }).unwrap();
    batch.push(StateOp::TickDropTimers { entity: finite, age_ticks: 1, pickup_delay_ticks: 2 }).unwrap();
    batch.push(StateOp::TickDropTimers { entity: infinite, age_ticks: -32768, pickup_delay_ticks: 32767 }).unwrap();

    let FlowOutcome::Applied(applied) = engine.run(batch.build()) else {
        panic!("v3 cross-owner commit failed")
    };
    assert!(applied.footprint().contains_player(PLAYER));
    assert!(applied.footprint().contains_entity(finite.id));
    assert!(applied.footprint().contains_entity(infinite.id));
    let player = engine.player();
    assert_eq!(player.inventory().held_slot(), SlotIndex(2));
    assert_eq!(player.inventory().held_item(), Some(&ItemStack::new(COBBLE, 7)));
    assert_eq!(player.inventory().tool_swap_epoch(), before.tool_epoch + 1);
    assert_eq!(player.inventory().revision(), before.inventory_rev);
    assert_eq!(player.inventory().snapshot_slots(), before.slots);
    assert_eq!(player.cursor_item(), Some(&carried));
    assert_eq!(player.menu_state_id(), (before.menu + 1) & 0x7fff);
    let finite_drop = engine.entities.get(finite).unwrap();
    assert_eq!((finite_drop.age_ticks, finite_drop.pickup_delay_ticks), (1, 2));
    assert_eq!(finite_drop.pickup_owner, Some(PLAYER));
    assert_eq!(finite_drop.stack, ItemStack::new(COBBLE, 2));
    let infinite_drop = engine.entities.get(infinite).unwrap();
    assert_eq!((infinite_drop.age_ticks, infinite_drop.pickup_delay_ticks), (-32768, 32767));
    assert_eq!(infinite_drop.pickup_owner, None);
    assert_eq!(infinite_drop.stack, ItemStack::new(COBBLE, 1));
    assert_eq!(engine.entities.len(), 2);
    assert_eq!(spatial_entries(&engine.world), before.spatial);
}
