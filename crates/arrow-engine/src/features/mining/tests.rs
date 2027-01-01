use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    path::Path,
};

use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PreEventDecision, Reject, RejectCode, StateOp,
    },
    item::{
        ComponentPatchEntry, DamageOutcome, EnchantmentLevels, InventoryRead, ItemStack, SlotIndex,
    },
    mining::MiningState,
    types::{
        BlockId, BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, DeterministicRng, EntityId,
        ItemId, PlayerId, Rotation, Vec3d,
    },
};

use arrow_protocol::{
    BlockPos as WireBlockPos, ClientboundPacket, PacketFramer, PacketReader, ProtocolState,
    RawPacket,
    packets::{
        play::{
            BlockChangedAck, BlockFace, BlockUpdate, InteractionHand, PlayerAction,
            PlayerActionStatus, UseItemOn,
        },
        play_ext::BlockDestruction,
    },
};
use arrow_sdk::{
    EventAction, EventDispatchPolicy, EventPhase, HostEvent, PlayerRef, PluginContext, PluginEntry,
    abi::{WorldRef, opcode},
};
use bytes::BytesMut;
use uuid::Uuid;

use super::{
    BlockBreakFacts, CrackStage, DigPacket, MiningAckOutcome, MiningData, MiningDataError,
    MiningDigFacts, MiningFlowDispatch, MiningPlanningRead, MiningTables, MiningTransformFacts,
    block_break_event, decode_player_action, decode_use_item_on, publish_crack,
    publish_resync_then_ack, publish_sequence_ack, run_mining_plan, tool_transform_interact_event,
};
use crate::{
    flow::{CommitExecutor, FlowOutcome, FlowReadView, PostCommitDispatcher, PostEventDelivery},
    official::OfficialData,
    publish::{
        DeliveryStop, EnqueueProgress, OutboundFrame, PublishSink, Recipient, retry_pending,
    },
    sdk::{EventSubscriptions, INTERACT_ACTION_RIGHT_CLICK_BLOCK, SdkHost, SdkSnapshot},
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        shared::{GameRuleValue, SharedStore},
        world::{WorldIncarnationAllocator, WorldState},
    },
};

/// Actual OfficialData@v3 mining facts: dynamic registry binding, exact
/// official XP admission and armor predicate. No fabricated EnchantId.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn mining_adapter_official_v3_facts_and_xp_reject() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root)
        .expect("actual official MC 26.3 assets must be available");
    let tables = MiningTables::compile(&official).expect("compile actual official mining metadata");
    let mining = tables.read(&official);

    // Exact observed order from the pinned official wire capture (W8 seq195).
    // The test stack is built using the actual resolved IDs, not the scalars.
    let efficiency = official
        .enchantment_by_name("minecraft:efficiency")
        .unwrap();
    let fortune = official.enchantment_by_name("minecraft:fortune").unwrap();
    let silk_touch = official
        .enchantment_by_name("minecraft:silk_touch")
        .unwrap();
    let unbreaking = official
        .enchantment_by_name("minecraft:unbreaking")
        .unwrap();
    assert_eq!(
        (efficiency.0, fortune.0, silk_touch.0, unbreaking.0),
        (8, 13, 34, 40)
    );
    assert_eq!(
        official.enchantment_by_name("minecraft:not_a_real_enchantment"),
        None
    );
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let pickaxe = official.item_by_name("minecraft:diamond_pickaxe").unwrap();
    let mut stack = ItemStack::new(pickaxe, 1);
    stack.components.enchantments = ComponentPatchEntry::Add(EnchantmentLevels(BTreeMap::from([
        (efficiency, 3),
        (fortune, 2),
        (unbreaking, 1),
    ])));
    let equipment = mining
        .equipment(stone, Some(&stack))
        .expect("actual mining equipment");
    assert_eq!(equipment.efficiency_level, 3);
    assert_eq!(equipment.harvest.enchantments.fortune, 2);
    assert_eq!(equipment.harvest.enchantments.unbreaking, 1);
    assert!(!equipment.harvest.enchantments.silk_touch);
    assert!(!equipment.harvest.held_item_is_armor);

    // Silk Touch and Fortune use distinct actual keys. Do not conflate them.
    stack.components.enchantments = ComponentPatchEntry::Add(EnchantmentLevels(BTreeMap::from([
        (silk_touch, 1),
        (efficiency, 2),
    ])));
    let equipment = mining.equipment(stone, Some(&stack)).unwrap();
    assert!(equipment.harvest.enchantments.silk_touch);
    assert_eq!(equipment.harvest.enchantments.fortune, 0);
    assert_eq!(equipment.efficiency_level, 2);
    assert_eq!(equipment.harvest.enchantments.unbreaking, 0);

    stack.components.enchantments = ComponentPatchEntry::Remove;
    let equipment = mining.equipment(stone, Some(&stack)).unwrap();
    assert_eq!(equipment.efficiency_level, 0);
    assert_eq!(equipment.harvest.enchantments.fortune, 0);
    assert_eq!(equipment.harvest.enchantments.unbreaking, 0);
    assert!(!equipment.harvest.enchantments.silk_touch);

    // R331: unbreakable is a component presence marker, not its payload.
    stack.components.unbreakable = ComponentPatchEntry::Add(false);
    let marker = mining
        .equipment(stone, Some(&stack))
        .unwrap()
        .harvest
        .damage
        .unwrap();
    assert!(marker.unbreakable);
    assert!(marker.max_damage > 1);
    assert_eq!(
        stack.apply_damage(1, marker.max_damage),
        DamageOutcome::Unchanged
    );
    stack.components.unbreakable = ComponentPatchEntry::Remove;
    let removed = mining
        .equipment(stone, Some(&stack))
        .unwrap()
        .harvest
        .damage
        .unwrap();
    assert!(!removed.unbreakable);
    assert_eq!(removed.max_damage, marker.max_damage);
    let DamageOutcome::Survived(worn) = stack.apply_damage(1, removed.max_damage) else {
        panic!("removing the marker must permit actual tool wear");
    };
    assert_eq!(worn.damage(), 1);
    assert_eq!(worn.item, stack.item);
    assert_eq!(stack.damage(), 0);

    // Exact 18 independently class-verified MC 26.3 block names (R209).
    // Resolve through the actual registry, never fixed numeric state IDs.
    let expected_xp = BTreeSet::from([
        "minecraft:coal_ore",
        "minecraft:deepslate_coal_ore",
        "minecraft:diamond_ore",
        "minecraft:deepslate_diamond_ore",
        "minecraft:emerald_ore",
        "minecraft:deepslate_emerald_ore",
        "minecraft:lapis_ore",
        "minecraft:deepslate_lapis_ore",
        "minecraft:nether_gold_ore",
        "minecraft:nether_quartz_ore",
        "minecraft:redstone_ore",
        "minecraft:deepslate_redstone_ore",
        "minecraft:spawner",
        "minecraft:sculk",
        "minecraft:sculk_catalyst",
        "minecraft:sculk_sensor",
        "minecraft:calibrated_sculk_sensor",
        "minecraft:sculk_shrieker",
    ]);
    let mut rejected_xp = BTreeSet::new();
    for raw in 0..u32::try_from(official.block_count()).unwrap() {
        let block = BlockId(raw);
        let name = official.block_name(block).expect("known official block ID");
        let state = official
            .block_state_by_name(name)
            .expect("official default state");
        match mining.require_non_xp_break(state) {
            Ok(()) => assert!(
                !expected_xp.contains(name),
                "missed XP-bearing block {name}"
            ),
            Err(MiningDataError::ExperienceBlock(rejected)) => {
                assert_eq!(rejected, block);
                assert!(
                    expected_xp.contains(name),
                    "false XP classification for {name}"
                );
                rejected_xp.insert(name);
            }
            Err(error) => panic!("known official state {name} rejected incorrectly: {error}"),
        }
    }
    assert_eq!(rejected_xp.len(), 18);
    assert_eq!(rejected_xp, expected_xp);
    for name in [
        "minecraft:iron_ore",
        "minecraft:copper_ore",
        "minecraft:gold_ore",
        "minecraft:stone",
    ] {
        let state = official.block_state_by_name(name).unwrap();
        assert!(mining.require_non_xp_break(state).is_ok(), "{name}");
    }
    // Unknown owner input must fail closed, not be interpreted as zero XP.
    let unknown_state = BlockStateId(u32::MAX);
    assert!(matches!(mining.require_non_xp_break(unknown_state),
        Err(MiningDataError::MissingState(rejected)) if rejected == unknown_state));

    // Exact tag membership resolved from the official Unbreaking predicate
    // and JAR graph (board478). Exercise the same production adapter read
    // used by held-tool harvest calculation, not a fake boolean.
    let expected_armor = BTreeSet::from([
        "minecraft:chainmail_boots",
        "minecraft:chainmail_chestplate",
        "minecraft:chainmail_helmet",
        "minecraft:chainmail_leggings",
        "minecraft:copper_boots",
        "minecraft:copper_chestplate",
        "minecraft:copper_helmet",
        "minecraft:copper_leggings",
        "minecraft:diamond_boots",
        "minecraft:diamond_chestplate",
        "minecraft:diamond_helmet",
        "minecraft:diamond_leggings",
        "minecraft:golden_boots",
        "minecraft:golden_chestplate",
        "minecraft:golden_helmet",
        "minecraft:golden_leggings",
        "minecraft:iron_boots",
        "minecraft:iron_chestplate",
        "minecraft:iron_helmet",
        "minecraft:iron_leggings",
        "minecraft:leather_boots",
        "minecraft:leather_chestplate",
        "minecraft:leather_helmet",
        "minecraft:leather_leggings",
        "minecraft:netherite_boots",
        "minecraft:netherite_chestplate",
        "minecraft:netherite_helmet",
        "minecraft:netherite_leggings",
        "minecraft:turtle_helmet",
    ]);
    let mut actual_armor = BTreeSet::new();
    for raw in 0..u32::try_from(official.item_count()).unwrap() {
        let item = ItemId(raw);
        let name = official.item_name(item).expect("actual item registry");
        if mining
            .held_item_is_armor(item)
            .expect("known armor tag/item")
        {
            actual_armor.insert(name);
        }
    }
    assert_eq!(actual_armor.len(), 29);
    assert_eq!(actual_armor, expected_armor);
    for name in [
        "minecraft:diamond_pickaxe",
        "minecraft:elytra",
        "minecraft:wolf_armor",
    ] {
        let item = official.item_by_name(name).unwrap();
        assert!(!mining.held_item_is_armor(item).unwrap(), "{name}");
    }
    let unknown_item = ItemId(u32::MAX);
    assert!(matches!(mining.held_item_is_armor(unknown_item),
        Err(MiningDataError::MissingArmorFact(rejected)) if rejected == unknown_item));
}

// R328: isolated T2 scenario, not a live registry, socket, authentication or
// environment fact provider. Only the test primary scope ID (0) is assigned;
// generation is allocated by the actual world owner.
struct MiningFixture<'official> {
    official: &'official OfficialData,
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
    dispatcher: PostCommitDispatcher,
    host: SdkHost,
    player: PlayerId,
    conn: ConnGen,
    world_ref: WorldRef,
}

struct BreakListener {
    id: &'static str,
    phase: EventPhase,
    action: EventAction,
    expected_drops: bool,
}

impl PluginEntry for BreakListener {
    fn id(&self) -> &str {
        self.id
    }

    fn event_policy(&self, _opcode: u16) -> EventDispatchPolicy {
        EventDispatchPolicy {
            phase: self.phase,
            ..EventDispatchPolicy::default()
        }
    }

    fn on_event(&mut self, event: &HostEvent, _ctx: &mut PluginContext<'_>) -> EventAction {
        let HostEvent::BlockBreakEvent(break_event) = event else {
            panic!("expected actual typed block break");
        };
        assert_eq!(break_event.block_id.as_str(), "minecraft:torch");
        assert_eq!(break_event.exp_to_drop, 0);
        assert_eq!(break_event.drop_items, self.expected_drops);
        assert_eq!(
            (break_event.pos.x, break_event.pos.y, break_event.pos.z),
            (1, 65, 1)
        );
        self.action
    }
}

impl<'official> MiningFixture<'official> {
    fn new(
        official: &'official OfficialData,
        allocator: &mut WorldIncarnationAllocator,
        drop_rule: bool,
        pre_action: Option<EventAction>,
    ) -> Self {
        let mut world = allocator.create_world(4).unwrap();
        let world_ref = WorldRef::new(0, world.world_incarnation().unwrap().get()).unwrap();
        let stone = official.block_state_by_name("minecraft:stone").unwrap();
        // Ground surface y=64; seed the real chunk using official state data.
        world
            .seed_flat_chunk(
                ChunkPos::new(0, 0),
                &[(65 - arrow_world::types::MIN_Y, stone)],
            )
            .unwrap();
        world.finish_startup_restore();

        let mut host = SdkHost::new(4);
        if let Some(action) = pre_action {
            for (id, phase, action) in [
                ("mining-pre", EventPhase::PreCommit, action),
                ("mining-post", EventPhase::PostCommit, EventAction::Continue),
            ] {
                host.register_static(
                    Box::new(BreakListener {
                        id,
                        phase,
                        action,
                        expected_drops: drop_rule,
                    }),
                    EventSubscriptions::Only(BTreeSet::from([opcode::BLOCK_BREAK_EVENT])),
                    &SdkSnapshot::empty(),
                )
                .unwrap();
            }
        }
        let mut entities = EntityStore::new(EntityId(1));
        let wire_id = entities.alloc_entity_id().unwrap();
        let player = PlayerId(1);
        let conn = ConnGen(1);
        let mut players = PlayerStore::new();
        players
            .admit(
                player,
                PlayerRecord::new(
                    Uuid::from_u128(11),
                    "Miner".to_owned(),
                    wire_id,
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
        let shared = SharedStore::with_config(
            BTreeMap::from([(
                "minecraft:block_drops".to_owned(),
                GameRuleValue::Bool(drop_rule),
            )]),
            [],
        );
        Self {
            official,
            world,
            players,
            entities,
            shared,
            dispatcher: PostCommitDispatcher::new(64),
            host,
            player,
            conn,
            world_ref,
        }
    }

    fn view(&self) -> FlowReadView<'_> {
        FlowReadView {
            world: &self.world,
            players: &self.players,
            entities: &self.entities,
            shared: &self.shared,
        }
    }

    fn record(&self) -> &PlayerRecord {
        self.players.get(self.player).unwrap()
    }

    fn run(
        &mut self,
        plan: Result<PlannedTx, Reject>,
        payload: Option<&HostEvent>,
    ) -> MiningFlowDispatch {
        let mut executor = CommitExecutor::new_with_official(
            &mut self.world,
            &mut self.players,
            &mut self.entities,
            &mut self.shared,
            &mut self.dispatcher,
            self.official,
        );
        // In-process fixture has no flushed socket delivery counter.
        let delivery = |_: PlayerId, _: ConnGen| -> Option<u64> { None };
        run_mining_plan(&mut executor, plan, &mut self.host, &delivery, payload)
    }

    fn setup(&mut self, blocks: &[(BlockPos, BlockStateId)], held: Option<ItemStack>) {
        let mut tx = PlannedTxBuilder::new(MutationCause::Command);
        for &(pos, state) in blocks {
            tx.push(StateOp::SetBlock { pos, state }).unwrap();
        }
        tx.push(StateOp::SetPlayerSlot {
            player: self.player,
            slot: SlotIndex(0),
            item: held,
        })
        .unwrap();
        tx.push(StateOp::SetPlayerPosition {
            player: self.player,
            position: self.record().position(),
            rotation: self.record().rotation(),
            on_ground: Some(true),
        })
        .unwrap();
        let outcome = self.run(Ok(tx.build()), None).outcome;
        assert!(matches!(outcome, FlowOutcome::Applied(_)), "{outcome:?}");
        assert!(self.record().on_ground());
    }

    fn planning<'a>(&'a self, data: &'a MiningData<'a>, tick: u64) -> MiningPlanningRead<'a> {
        MiningPlanningRead::new(self.view(), data, self.player, self.conn, tick)
    }

    fn break_payload(&self, official: &OfficialData, plan: &PlannedTx, pos: BlockPos) -> HostEvent {
        let state = self.world.block_state(pos).unwrap();
        let record = self.record();
        let rule = self.shared.game_rule("minecraft:block_drops").unwrap();
        let drops = plan
            .operations()
            .iter()
            .any(|op| matches!(op, StateOp::SpawnItemDrop { .. }));
        let player = PlayerRef::from_host(*record.uuid().as_bytes(), record.conn_gen().0);
        // block_break_event independently rejects any official XP-bearing
        // block. These two scenarios exclusively use non-XP official blocks.
        block_break_event(
            official,
            BlockBreakFacts {
                world: self.world_ref,
                player,
                pos,
                state,
                exp_to_drop: 0,
                drop_items: drops && rule == GameRuleValue::Bool(true),
            },
        )
        .unwrap()
    }

    fn recipient(&self) -> Recipient {
        Recipient {
            player: self.player,
            conn_gen: self.record().conn_gen(),
            compression_threshold: Some(32),
            protocol_state: ProtocolState::Play,
        }
    }
}

fn scenario_dig_facts(target: BlockPos) -> MiningDigFacts {
    // Explicit deterministic scenario inputs; not claims of resolved live
    // reach, permissions, attributes, or medium.
    MiningDigFacts {
        target,
        reach: 4.5,
        may_break: true,
        mining_efficiency: 0.0,
        block_break_speed: 1.0,
        submerged_mining_speed: 0.2,
        eyes_underwater: false,
    }
}

fn wire_pos(pos: BlockPos) -> WireBlockPos {
    WireBlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

fn dig_packet(status: PlayerActionStatus, pos: BlockPos, sequence: i32) -> DigPacket {
    decode_player_action(PlayerAction {
        status,
        location: wire_pos(pos),
        face: BlockFace::Up,
        sequence,
    })
    .unwrap()
}

// Records the actual encoded frames the publish layer offers. No network
// flush, delivery count or client acceptance is manufactured.
struct RecordingSink {
    recipient: Recipient,
    blocked: bool,
    frames: Vec<OutboundFrame>,
}

impl PublishSink for RecordingSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        assert_eq!(
            (player, conn),
            (self.recipient.player, self.recipient.conn_gen)
        );
        if self.blocked {
            return EnqueueProgress {
                consumed: 0,
                visual_dropped: 0,
                stop: Some(DeliveryStop::Backpressure),
            };
        }
        self.frames.extend_from_slice(frames);
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}

fn decode_recorded(recipient: Recipient, frame: &OutboundFrame) -> RawPacket {
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(recipient.compression_threshold);
    let mut bytes = BytesMut::from(frame.packet().as_bytes());
    let packet = framer.try_decode_frame(&mut bytes).unwrap().unwrap();
    assert!(bytes.is_empty());
    packet
}

fn assert_resync_ack(sink: &RecordingSink, target: BlockPos, state: BlockStateId, sequence: i32) {
    assert_eq!(sink.frames.len(), 2);
    assert!(
        sink.frames
            .iter()
            .all(|frame| matches!(frame, OutboundFrame::Critical(_)))
    );
    let correction = decode_recorded(sink.recipient, &sink.frames[0]);
    assert_eq!(correction.id, BlockUpdate::PACKET_ID);
    let mut reader = PacketReader::new(&correction.payload);
    let block = BlockUpdate::decode(&mut reader).unwrap();
    assert!(reader.is_empty());
    assert_eq!(block.pos, wire_pos(target));
    assert_eq!(block.block_state_id, i32::try_from(state.0).unwrap());
    let ack = decode_recorded(sink.recipient, &sink.frames[1]);
    assert_eq!(ack.id, BlockChangedAck::PACKET_ID);
    let mut reader = PacketReader::new(&ack.payload);
    assert_eq!(
        BlockChangedAck::decode(&mut reader).unwrap().sequence,
        sequence
    );
    assert!(reader.is_empty());
}

#[test]
fn mining_sdk_pre_cancel_and_block_drops_override_suppression() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    let tables = MiningTables::compile(&official).unwrap();
    let data = tables.read(&official);
    let torch = official.block_state_by_name("minecraft:torch").unwrap();
    let torch_item = official.item_by_name("minecraft:torch").unwrap();
    let target = BlockPos::new(1, 65, 1);
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());

    let mut cancelled =
        MiningFixture::new(&official, &mut allocator, true, Some(EventAction::Cancel));
    cancelled.setup(&[(target, torch)], None);
    let action = dig_packet(PlayerActionStatus::StartDestroyBlock, target, 17);
    let plan = cancelled
        .planning(&data, 1)
        .plan_dig(
            action,
            scenario_dig_facts(target),
            DeterministicRng::from_seed(21),
        )
        .unwrap();
    // Prove the fixture actually has a real possible drop before cancellation.
    assert!(plan.operations().iter().any(|op| matches!(op,
        StateOp::SpawnItemDrop { item, .. } if item.item == torch_item && item.count == 1)));
    let before_session = cancelled.record().mining_session();
    let before_inventory = cancelled.record().inventory().revision();
    let before_world = cancelled.world.revision();
    let event = cancelled.break_payload(&official, &plan, target);
    let result = cancelled.run(Ok(plan), Some(&event));
    assert!(
        matches!(result.outcome, FlowOutcome::Rejected(ref reject) if reject.code == RejectCode::Cancelled)
    );
    let pre = result.pre.unwrap().unwrap();
    assert_eq!(pre.decision, PreEventDecision::Cancel);
    assert_eq!(pre.dispatch.invoked_callbacks, 1);
    assert!(pre.dispatch.faults.is_empty());
    assert!(result.post.is_none());
    assert_eq!(cancelled.world.block_state(target), Some(torch));
    assert_eq!(cancelled.world.revision(), before_world);
    assert_eq!(cancelled.record().mining_session(), before_session);
    assert_eq!(cancelled.record().inventory().revision(), before_inventory);
    assert!(cancelled.record().inventory().held_item().is_none());
    assert!(cancelled.entities.is_empty());
    let metrics = cancelled.host.snapshot_metrics();
    assert_eq!(
        (
            metrics.capture_attempts,
            metrics.capture_successes,
            metrics.overflow_failures
        ),
        (1, 1, 0)
    );

    // Actual rejected-state resync cannot be overtaken by its acknowledgement.
    let recipient = cancelled.recipient();
    let mut sink = RecordingSink {
        recipient,
        blocked: true,
        frames: Vec::new(),
    };
    let report = publish_resync_then_ack(
        &mut sink,
        recipient,
        target,
        cancelled.world.block_state(target).unwrap(),
        action.sequence,
    )
    .unwrap();
    assert_eq!(report.resync.queued_frames, 0);
    assert!(report.resync.unavailable.is_empty());
    assert_eq!(report.resync.pending.len(), 1);
    assert!(sink.frames.is_empty());
    assert!(
        matches!(report.ack, MiningAckOutcome::NotAttempted { recipient: owner, sequence }
        if owner == recipient && sequence == action.sequence)
    );
    let pending = report.resync.pending.into_iter().next().unwrap();
    assert_eq!(pending.reason, DeliveryStop::Backpressure);
    assert_eq!(pending.recipient, recipient);
    sink.blocked = false;
    let retried = retry_pending(&mut sink, pending);
    assert_eq!(retried.queued_frames, 1);
    assert!(retried.pending.is_empty());
    assert!(retried.unavailable.is_empty());
    let ack = publish_sequence_ack(&mut sink, &[recipient], action.sequence).unwrap();
    assert_eq!(ack.queued_frames, 1);
    assert!(ack.pending.is_empty());
    assert_resync_ack(&sink, target, torch, action.sequence);

    let mut suppressed = MiningFixture::new(
        &official,
        &mut allocator,
        false,
        Some(EventAction::Continue),
    );
    assert_ne!(
        suppressed.world_ref.generation(),
        cancelled.world_ref.generation()
    );
    suppressed.setup(&[(target, torch)], None);
    let plan = suppressed
        .planning(&data, 1)
        .plan_dig(
            action,
            scenario_dig_facts(target),
            DeterministicRng::from_seed(21),
        )
        .unwrap();
    assert!(plan.operations().iter().any(|op| matches!(op,
        StateOp::SpawnItemDrop { item, .. } if item.item == torch_item && item.count == 1)));
    let event = suppressed.break_payload(&official, &plan, target);
    let result = suppressed.run(Ok(plan), Some(&event));
    let pre = result.pre.unwrap().unwrap();
    assert_eq!(pre.dispatch.action, EventAction::Continue);
    assert_eq!(pre.decision, PreEventDecision::OverrideDrop(false));
    assert_eq!(pre.dispatch.invoked_callbacks, 1);
    assert!(pre.dispatch.faults.is_empty());
    let FlowOutcome::Applied(applied) = result.outcome else {
        panic!("expected committed break");
    };
    assert_eq!(applied.post_events().invocations.len(), 1);
    assert_eq!(
        applied.post_events().invocations[0].delivery,
        PostEventDelivery::Invoked
    );
    let post = result.post.unwrap().unwrap();
    assert_eq!(post.delivery, PostEventDelivery::Invoked);
    assert_eq!(post.dispatch.invoked_callbacks, 1);
    assert!(post.dispatch.faults.is_empty());
    assert_eq!(
        suppressed.world.block_state(target),
        Some(BlockStateId::AIR)
    );
    assert!(suppressed.entities.is_empty());
    let metrics = suppressed.host.snapshot_metrics();
    assert_eq!(
        (
            metrics.capture_attempts,
            metrics.capture_successes,
            metrics.overflow_failures
        ),
        (2, 2, 0)
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn mining_ingress_start_tick_finish_and_tool_transform() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    let tables = MiningTables::compile(&official).unwrap();
    let data = tables.read(&official);
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let log = official
        .block_state_by_name("minecraft:oak_log[axis=x]")
        .unwrap();
    let stripped = official
        .block_state_by_name("minecraft:stripped_oak_log[axis=x]")
        .unwrap();
    let pickaxe = official.item_by_name("minecraft:diamond_pickaxe").unwrap();
    let axe = official.item_by_name("minecraft:iron_axe").unwrap();
    let cobble = official.item_by_name("minecraft:cobblestone").unwrap();
    let target = BlockPos::new(1, 65, 1);
    let log_pos = BlockPos::new(2, 65, 1);
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let mut fixture = MiningFixture::new(&official, &mut allocator, true, None);
    fixture.setup(
        &[(target, stone), (log_pos, log)],
        Some(ItemStack::new(pickaxe, 1)),
    );
    let facts = scenario_dig_facts(target);

    let start = dig_packet(PlayerActionStatus::StartDestroyBlock, target, 31);
    let plan = fixture
        .planning(&data, 100)
        .plan_dig(start, facts, DeterministicRng::from_seed(22))
        .unwrap();
    assert!(plan.pre_event().is_none());
    assert!(
        plan.operations()
            .iter()
            .any(|op| matches!(op, StateOp::BeginMining { target: pos, .. } if *pos == target))
    );
    let outcome = fixture.run(Ok(plan), None).outcome;
    assert!(matches!(outcome, FlowOutcome::Applied(_)), "{outcome:?}");
    let MiningState::Mining {
        target: active,
        expected_state,
        progress: initial,
        start_tick,
        ..
    } = fixture.record().mining_session().state
    else {
        panic!("expected active owner mining state");
    };
    assert_eq!(active, target);
    assert_eq!(expected_state, stone);
    assert_eq!(start_tick, 100);
    assert!(initial > 0.0 && initial < 0.7);
    assert_eq!(fixture.world.block_state(target), Some(stone));

    let tick = fixture
        .planning(&data, 101)
        .plan_tick(facts, DeterministicRng::from_seed(23))
        .unwrap()
        .unwrap();
    let outcome = fixture.run(Ok(tick), None).outcome;
    assert!(matches!(outcome, FlowOutcome::Applied(_)), "{outcome:?}");
    let MiningState::Mining { progress, .. } = fixture.record().mining_session().state else {
        panic!("expected updated mining progress");
    };
    assert!(progress > initial && progress < 0.7);
    assert_eq!(fixture.world.block_state(target), Some(stone));
    assert!(fixture.entities.is_empty());

    let stop = dig_packet(PlayerActionStatus::StopDestroyBlock, target, 32);
    let plan = fixture
        .planning(&data, 103)
        .plan_dig(stop, facts, DeterministicRng::from_seed(24))
        .unwrap();
    assert!(
        plan.operations()
            .iter()
            .any(|op| matches!(op, StateOp::SpawnItemDrop {
        item, .. } if item.item == cobble && item.count == 1))
    );
    let event = fixture.break_payload(&official, &plan, target);
    let result = fixture.run(Ok(plan), Some(&event));
    assert!(
        matches!(result.outcome, FlowOutcome::Applied(_)),
        "{:?}",
        result.outcome
    );
    assert_eq!(result.pre.unwrap().unwrap().dispatch.invoked_callbacks, 0);
    assert_eq!(
        result.post.unwrap().unwrap().delivery,
        PostEventDelivery::NotInvoked
    );
    assert_eq!(fixture.world.block_state(target), Some(BlockStateId::AIR));
    assert!(matches!(
        fixture.record().mining_session().state,
        MiningState::Idle
    ));
    let held = fixture.record().inventory().held_item().unwrap();
    assert_eq!(held.item, pickaxe);
    assert_eq!(held.damage(), 1);
    assert_eq!(fixture.entities.len(), 1);
    let drop = fixture.entities.iter().next().unwrap();
    assert_eq!(drop.stack.item, cobble);
    assert_eq!(drop.stack.count, 1);
    assert_eq!(drop.pickup_delay_ticks, 10);
    assert_eq!(drop.pickup_owner, None);
    let drop_key = drop.key;
    assert_eq!(fixture.host.snapshot_metrics().capture_attempts, 0);

    // Equipping the second real tool is also an actual owner transaction.
    fixture.setup(&[], Some(ItemStack::new(axe, 1)));
    let candidate = decode_use_item_on(UseItemOn {
        hand: InteractionHand::MainHand,
        location: wire_pos(log_pos),
        face: BlockFace::Up,
        cursor_x: 0.5,
        cursor_y: 1.0,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: 33,
    });
    let plan = fixture
        .planning(&data, 104)
        .plan_transform(
            candidate,
            MiningTransformFacts {
                target: log_pos,
                reach: 4.5,
                may_use: true,
            },
            DeterministicRng::from_seed(25),
        )
        .unwrap()
        .unwrap();
    let event = tool_transform_interact_event(
        &official,
        fixture.view(),
        fixture.world_ref,
        fixture.player,
        fixture.conn,
        candidate,
    )
    .unwrap();
    let HostEvent::PlayerInteractEvent(interaction) = &event else {
        panic!("expected actual interaction payload");
    };
    assert_eq!(interaction.action, INTERACT_ACTION_RIGHT_CLICK_BLOCK);
    assert_eq!(interaction.hand, InteractionHand::MainHand as u8);
    assert_eq!(interaction.block_face, BlockFace::Up as u8);
    assert_eq!(interaction.item.item_id.as_str(), "minecraft:iron_axe");
    assert_eq!(
        (
            interaction.item.count,
            interaction.item.damage,
            interaction.item.component_count
        ),
        (1, 0, 0)
    );
    let result = fixture.run(Ok(plan), Some(&event));
    assert!(
        matches!(result.outcome, FlowOutcome::Applied(_)),
        "{:?}",
        result.outcome
    );
    assert_eq!(result.pre.unwrap().unwrap().dispatch.invoked_callbacks, 0);
    assert!(result.post.is_none());
    assert_eq!(fixture.world.block_state(log_pos), Some(stripped));
    let held = fixture.record().inventory().held_item().unwrap();
    assert_eq!(held.item, axe);
    assert_eq!(held.damage(), 1);
    assert_eq!(fixture.entities.len(), 1);
    assert!(fixture.entities.get(drop_key).is_some());

    let recipient = fixture.recipient();
    let mut sink = RecordingSink {
        recipient,
        blocked: false,
        frames: Vec::new(),
    };
    let report = publish_resync_then_ack(
        &mut sink,
        recipient,
        log_pos,
        fixture.world.block_state(log_pos).unwrap(),
        candidate.sequence,
    )
    .unwrap();
    assert_eq!(report.resync.queued_frames, 1);
    assert!(report.resync.pending.is_empty());
    let MiningAckOutcome::Attempted(Ok(ack)) = report.ack else {
        panic!("resync accepted, ack expected");
    };
    assert_eq!(ack.queued_frames, 1);
    assert!(ack.pending.is_empty());
    assert_resync_ack(&sink, log_pos, stripped, candidate.sequence);

    sink.frames.clear();
    let breaker = fixture.record().entity_id();
    let visible = publish_crack(
        &mut sink,
        &[recipient],
        breaker,
        target,
        CrackStage::Visible(3),
    )
    .unwrap();
    let clear = publish_crack(&mut sink, &[recipient], breaker, target, CrackStage::Clear).unwrap();
    assert_eq!((visible.queued_frames, clear.queued_frames), (1, 1));
    assert!(visible.pending.is_empty() && clear.pending.is_empty());
    assert_eq!(sink.frames.len(), 2);
    assert!(matches!(sink.frames[0], OutboundFrame::Visual(_)));
    assert!(matches!(sink.frames[1], OutboundFrame::Critical(_)));
    for (frame, stage) in sink.frames.iter().zip([3, u8::MAX]) {
        let raw = decode_recorded(recipient, frame);
        assert_eq!(raw.id, BlockDestruction::PACKET_ID);
        let packet = BlockDestruction::decode_payload(&raw.payload).unwrap();
        assert_eq!(packet.breaker_entity_id, i32::try_from(breaker.0).unwrap());
        assert_eq!(packet.pos, wire_pos(target));
        assert_eq!(packet.stage, stage);
    }
}

// Scoped N3 container-break contract: real owner placement/slot writes and
// the same mining read + SDK/FlowRunner path, not synthetic receipts.
fn place_break_container(
    fx: &mut MiningFixture<'_>,
    pos: BlockPos,
    state_name: &str,
    capacity: usize,
    stack: ItemStack,
) -> BlockStateId {
    let state = fx.official.block_state_by_name(state_name).unwrap();
    let kind = fx
        .official
        .block_entity_type_for_state(state)
        .and_then(|id| fx.official.block_entity_type_name(id))
        .unwrap()
        .to_owned();
    let mut place = PlannedTxBuilder::new(MutationCause::Command);
    place.require(arrow_game::change::Precondition::BlockStateIs {
        pos,
        expected: BlockStateId::AIR,
    });
    let mut nbt = arrow_world::nbt::TypedNbtCompound::new();
    if let Some(cooking) = arrow_game::container::FurnaceKind::from_block_name(&kind) {
        // R566: a used furnace is breakable; N4 owns the XP award.
        let recipe = fx.official.cooking_recipes(cooking).first().unwrap();
        let mut used = arrow_world::nbt::TypedNbtCompound::new();
        used.insert(
            recipe.recipe_id.clone(),
            arrow_world::nbt::TypedNbtValue::Int(1),
        );
        nbt.insert(
            "RecipesUsed",
            arrow_world::nbt::TypedNbtValue::Compound(used),
        );
    }
    place
        .push(StateOp::PlaceBlockEntity {
            pos,
            state,
            kind,
            container_capacity: Some(capacity),
            nbt,
        })
        .unwrap();
    assert!(matches!(
        fx.run(Ok(place.build()), None).outcome,
        FlowOutcome::Applied(_)
    ));
    let be = fx.world.block_entity(pos).unwrap();
    let mut fill = PlannedTxBuilder::new(MutationCause::Command);
    fill.require(arrow_game::change::Precondition::BlockEntityGenIs {
        pos,
        expected: be.r#gen,
    })
    .require(arrow_game::change::Precondition::ContainerRevIs {
        pos,
        expected: be.container_rev(),
    });
    fill.push(StateOp::SetContainerSlot {
        pos,
        slot: 0,
        item: Some(stack),
    })
    .unwrap();
    assert!(matches!(
        fx.run(Ok(fill.build()), None).outcome,
        FlowOutcome::Applied(_)
    ));
    state
}

fn prepared_container_mining_plan(
    fx: &mut MiningFixture<'_>,
    data: &MiningData<'_>,
    target: BlockPos,
    tool: &str,
) -> PlannedTx {
    let held = ItemStack::new(fx.official.item_by_name(tool).unwrap(), 1);
    fx.setup(&[], Some(held));
    let facts =
        super::derive_n2_mining_dig_facts(fx.official, &fx.world, fx.record(), target).unwrap();
    let start = fx
        .planning(data, 1)
        .plan_dig(
            dig_packet(PlayerActionStatus::StartDestroyBlock, target, 1),
            facts,
            DeterministicRng::from_seed(59),
        )
        .unwrap();
    if start.pre_event().is_some() {
        return start;
    }
    assert!(matches!(
        fx.run(Ok(start), None).outcome,
        FlowOutcome::Applied(_)
    ));
    let facts =
        super::derive_n2_mining_dig_facts(fx.official, &fx.world, fx.record(), target).unwrap();
    let finish = fx
        .planning(data, 1000)
        .plan_dig(
            dig_packet(PlayerActionStatus::StopDestroyBlock, target, 2),
            facts,
            DeterministicRng::from_seed(61),
        )
        .unwrap();
    assert!(
        finish
            .pre_event()
            .is_some_and(|event| event.name == "BlockBreak")
    );
    finish
}

fn assert_break_drops(
    fx: &MiningFixture<'_>,
    target: BlockPos,
    stack: &ItemStack,
    name: &str,
    drop_rule: bool,
) {
    let loot = fx.official.item_by_name(name).unwrap();
    let mut contents = 0_u32;
    let mut blocks = 0_u32;
    let mut scatter = None;
    for drop in fx.entities.iter() {
        if drop.stack.item == stack.item && drop.stack.components == stack.components {
            contents += u32::from(drop.stack.count);
            assert_eq!(drop.pickup_delay_ticks, 0);
            assert!(drop.stack.count <= 30);
            assert!(
                drop.pos.x >= f64::from(target.x) + 0.125
                    && drop.pos.x < f64::from(target.x) + 0.875
            );
            assert!(drop.pos.y >= f64::from(target.y) && drop.pos.y < f64::from(target.y) + 0.75);
            assert!(
                drop.pos.z >= f64::from(target.z) + 0.125
                    && drop.pos.z < f64::from(target.z) + 0.875
            );
            assert_eq!(*scatter.get_or_insert(drop.pos), drop.pos);
            assert!(drop.velocity.x.abs() <= 0.11485000171139836);
            assert!((drop.velocity.y - 0.2).abs() <= 0.11485000171139836);
            assert!(drop.velocity.z.abs() <= 0.11485000171139836);
        } else {
            assert_eq!(drop.stack, ItemStack::new(loot, 1));
            blocks += 1;
        }
    }
    assert_eq!(contents, u32::from(stack.count));
    assert_eq!(blocks, u32::from(drop_rule));
}

#[test]
fn mining_container_break_conserves_contents_and_detaches_each_chest_half() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    let tables = MiningTables::compile(&official).unwrap();
    let data = tables.read(&official);
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let target = BlockPos::new(1, 65, 1);
    let mut stack = ItemStack::new(official.item_by_name("minecraft:stone").unwrap(), 63);
    stack.components.custom_name =
        ComponentPatchEntry::Add(arrow_game::item::TextComponent::Plain("preserved".into()));
    for (state, capacity, tool, name, drop_rule, other) in [
        (
            "minecraft:chest[facing=north,type=single]",
            27,
            "diamond_axe",
            "chest",
            true,
            None,
        ),
        (
            "minecraft:chest[facing=north,type=single]",
            27,
            "diamond_axe",
            "chest",
            false,
            None,
        ),
        (
            "minecraft:trapped_chest[facing=north,type=single]",
            27,
            "diamond_axe",
            "trapped_chest",
            true,
            None,
        ),
        (
            "minecraft:furnace[lit=false]",
            3,
            "diamond_pickaxe",
            "furnace",
            true,
            None,
        ),
        (
            "minecraft:blast_furnace[lit=false]",
            3,
            "diamond_pickaxe",
            "blast_furnace",
            true,
            None,
        ),
        (
            "minecraft:smoker[lit=true]",
            3,
            "diamond_pickaxe",
            "smoker",
            true,
            None,
        ),
        (
            "minecraft:barrel[facing=up,open=false]",
            27,
            "diamond_axe",
            "barrel",
            true,
            None,
        ),
        (
            "minecraft:hopper[facing=east,enabled=true]",
            5,
            "diamond_pickaxe",
            "hopper",
            true,
            None,
        ),
        (
            "minecraft:chest[facing=north,type=left]",
            27,
            "diamond_axe",
            "chest",
            true,
            Some((
                BlockPos::new(2, 65, 1),
                "minecraft:chest[facing=north,type=right]",
            )),
        ),
        (
            "minecraft:chest[facing=north,type=right]",
            27,
            "diamond_axe",
            "chest",
            true,
            Some((
                BlockPos::new(0, 65, 1),
                "minecraft:chest[facing=north,type=left]",
            )),
        ),
    ] {
        let mut fx = MiningFixture::new(&official, &mut allocator, drop_rule, None);
        place_break_container(&mut fx, target, state, capacity, stack.clone());
        let other_before = other.map(|(pos, state)| {
            place_break_container(&mut fx, pos, state, 27, ItemStack::new(stack.item, 13));
            let be = fx.world.block_entity(pos).unwrap();
            (
                pos,
                be.r#gen,
                be.container_rev(),
                be.container().unwrap().snapshot_slots(),
            )
        });
        let plan = prepared_container_mining_plan(&mut fx, &data, target, tool);
        let event = fx.break_payload(&official, &plan, target);
        let result = fx.run(Ok(plan), Some(&event));
        assert!(
            matches!(result.outcome, FlowOutcome::Applied(_)),
            "{state}: {:?}",
            result.outcome
        );
        assert_eq!(fx.world.block_state(target), Some(BlockStateId::AIR));
        assert!(fx.world.block_entity(target).is_none());
        assert_break_drops(&fx, target, &stack, name, drop_rule);
        if let Some((pos, generation, rev, slots)) = other_before {
            let be = fx.world.block_entity(pos).unwrap();
            assert_eq!((be.r#gen, be.container_rev()), (generation, rev));
            assert_eq!(be.container().unwrap().snapshot_slots(), slots);
            let single = official
                .block_state_by_name("minecraft:chest[facing=north,type=single]")
                .unwrap();
            assert_eq!(fx.world.block_state(pos), Some(single));
            assert!(
                crate::features::container::discover_chest(
                    &fx.world,
                    &official,
                    pos,
                    &crate::features::container::stored_container_from_world
                )
                .unwrap()
                .secondary_pos()
                .is_none()
            );
        }
    }
}

#[test]
fn mining_container_break_cannot_substitute_optional_block_loot_for_contents() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    let tables = MiningTables::compile(&official).unwrap();
    let data = tables.read(&official);
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let mut fx = MiningFixture::new(&official, &mut allocator, true, None);
    let target = BlockPos::new(1, 65, 1);
    let stack = ItemStack::new(official.item_by_name("chest").unwrap(), 1);
    let state = place_break_container(&mut fx, target, "chest", 27, stack.clone());
    let plan = prepared_container_mining_plan(&mut fx, &data, target, "diamond_axe");
    let index = plan
        .operations()
        .iter()
        .position(|op| {
            matches!(op,
        StateOp::SpawnItemDrop { pickup_delay_ticks: 0, item, .. } if item == &stack)
        })
        .unwrap();
    let plan = plan
        .replace_required_operation(index, Vec::new(), Vec::new())
        .unwrap();
    let before = fx.world.revision();
    let be = fx.world.block_entity(target).unwrap();
    let before_be = (
        be.r#gen,
        be.container_rev(),
        be.container().unwrap().snapshot_slots(),
    );
    let before_session = fx.record().mining_session();
    let before_inventory = fx.record().inventory().revision();
    let event = fx.break_payload(&official, &plan, target);
    let result = fx.run(Ok(plan), Some(&event));
    assert!(matches!(result.outcome, FlowOutcome::Rejected(_)));
    assert_eq!(fx.world.revision(), before);
    assert_eq!(fx.world.block_state(target), Some(state));
    let be = fx.world.block_entity(target).unwrap();
    assert_eq!(
        (
            be.r#gen,
            be.container_rev(),
            be.container().unwrap().snapshot_slots()
        ),
        before_be
    );
    assert_eq!(fx.record().mining_session(), before_session);
    assert_eq!(fx.record().inventory().revision(), before_inventory);
    assert_eq!(
        fx.world
            .block_entity(target)
            .unwrap()
            .container()
            .unwrap()
            .slot(0),
        Some(&stack)
    );
    assert!(fx.entities.is_empty());
}

#[test]
fn mining_container_break_rejects_stale_hopper_slot_revision() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    let tables = MiningTables::compile(&official).unwrap();
    let data = tables.read(&official);
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let mut fx = MiningFixture::new(&official, &mut allocator, true, None);
    let target = BlockPos::new(1, 65, 1);
    let stack = ItemStack::new(official.item_by_name("stone").unwrap(), 2);
    let state = place_break_container(&mut fx, target, "hopper", 5, stack.clone());
    let plan = prepared_container_mining_plan(&mut fx, &data, target, "diamond_pickaxe");
    let be = fx.world.block_entity(target).unwrap();
    let mut racing = PlannedTxBuilder::new(MutationCause::Tick);
    racing
        .require(arrow_game::change::Precondition::BlockEntityGenIs {
            pos: target,
            expected: be.r#gen,
        })
        .require(arrow_game::change::Precondition::ContainerRevIs {
            pos: target,
            expected: be.container_rev(),
        });
    racing
        .push(StateOp::SetContainerSlot {
            pos: target,
            slot: 1,
            item: Some(stack.clone()),
        })
        .unwrap();
    assert!(matches!(
        fx.run(Ok(racing.build()), None).outcome,
        FlowOutcome::Applied(_)
    ));
    let before = fx.world.revision();
    let be = fx.world.block_entity(target).unwrap();
    let before_be = (
        be.r#gen,
        be.container_rev(),
        be.container().unwrap().snapshot_slots(),
    );
    let before_session = fx.record().mining_session();
    let before_inventory = fx.record().inventory().revision();
    let event = fx.break_payload(&official, &plan, target);
    let result = fx.run(Ok(plan), Some(&event));
    assert!(
        matches!(result.outcome, FlowOutcome::Rejected(ref reject) if reject.code == RejectCode::StalePrecondition)
    );
    assert_eq!(fx.world.revision(), before);
    assert_eq!(fx.world.block_state(target), Some(state));
    let be = fx.world.block_entity(target).unwrap();
    assert_eq!(
        (
            be.r#gen,
            be.container_rev(),
            be.container().unwrap().snapshot_slots()
        ),
        before_be
    );
    assert_eq!(fx.record().mining_session(), before_session);
    assert_eq!(fx.record().inventory().revision(), before_inventory);
    let slots = fx.world.block_entity(target).unwrap().container().unwrap();
    assert_eq!(slots.slot(0), Some(&stack));
    assert_eq!(slots.slot(1), Some(&stack));
    assert!(fx.entities.is_empty());
}
