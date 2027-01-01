//! Independent structural scaling observations of the actual N1/N2 owners.
//! These are not live TCP, tick-p99, or full §9.4 load acceptance. Execute
//! only in the coordinator's exclusive lane after dependency integration.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::Path;

use arrow_engine::features::mining::MiningTables;
use arrow_engine::flow::{
    CommitExecutor, FlowApplied, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
    PostEventDelivery, PostEventHook, PreEventHook,
};
use arrow_engine::official::OfficialData;
use arrow_engine::publish::{
    EnqueueProgress, OutboundFrame, PublishSink, Recipient, RecipientRead, publish_movement,
};
use arrow_engine::sdk::{
    EventSubscriptions, PlayerSnapshotSource, SdkHost, SdkSnapshot, SnapshotError, SnapshotMetrics,
};
use arrow_engine::state::{
    entity::EntityStore,
    player::{PlayerRecord, PlayerStore},
    shared::SharedStore,
    world::{
        BackgroundCompletion, BackgroundKind, BackgroundRequest, Chunk, LightResult, SECTION_COUNT,
        SECTION_VOLUME, WorldState,
    },
};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
    Precondition, StateOp,
};
use arrow_game::item::InventoryRead;
use arrow_game::mining::{
    DigStartInput, MiningActor, MiningSpeedInput, MiningState, plan_start_metered,
};
use arrow_game::movement::{MoveInput, plan_move};
use arrow_game::types::{
    BlockPos, BlockRead, BlockStateId, ChunkPos, ConnGen, CountingBlockRead, DeterministicRng,
    EntityId, GameMode, PlayerId, Rotation, Vec3d,
};
use arrow_protocol::{
    ClientboundPacket, PacketFramer, PacketReader, ProtocolState,
    packets::{display::TeleportEntity, play::PlayerPositionFlags},
};
use arrow_sdk::abi::{BlockBreakEvent, BlockCoord, NamespacedId, WorldRef, opcode};
use arrow_sdk::{EventAction, HostEvent, PlayerRef, PluginContext, PluginEntry};
use bytes::{Bytes, BytesMut};
use glam::DVec3;
use uuid::Uuid;

fn official_data() -> OfficialData {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    OfficialData::load_from_env_or_root(workspace).expect("pinned official MC 26.3 data")
}

// Each fixture has actual owner stores and the production transaction flow.
// Initial identity/position is structural lifecycle setup, not TCP admission.
struct Owners {
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
    dispatcher: PostCommitDispatcher,
}

struct NoDeclaredEvents;
impl PreEventHook for NoDeclaredEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("this workload declares no pre-event")
    }
}
impl PostEventHook for NoDeclaredEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("this workload declares no post-event")
    }
}

impl Owners {
    fn new() -> Self {
        Self {
            world: WorldState::new_with_incarnation(4, NonZeroU64::MIN),
            players: PlayerStore::new(),
            entities: EntityStore::new(EntityId(1)),
            shared: SharedStore::new(),
            dispatcher: PostCommitDispatcher::new(4096),
        }
    }

    fn admit(&mut self, raw: u32, position: Vec3d) -> PlayerId {
        let id = PlayerId(u64::from(raw) + 1);
        let entity_id = self
            .entities
            .alloc_entity_id()
            .expect("global wire identity");
        let record = PlayerRecord::new(
            Uuid::from_u128(u128::from(id.0)),
            format!("Load{}", id.0),
            entity_id,
            position,
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            ConnGen(id.0),
        )
        .expect("valid structural identity");
        self.players
            .admit(id, record, self.world.spatial_mut())
            .expect("actual indexed player admission");
        id
    }

    fn apply(&mut self, plan: PlannedTx, official: Option<&OfficialData>) -> FlowApplied {
        let mut executor = if let Some(official) = official {
            CommitExecutor::new_with_official(
                &mut self.world,
                &mut self.players,
                &mut self.entities,
                &mut self.shared,
                &mut self.dispatcher,
                official,
            )
        } else {
            CommitExecutor::new(
                &mut self.world,
                &mut self.players,
                &mut self.entities,
                &mut self.shared,
                &mut self.dispatcher,
            )
        };
        let result = FlowRunner::run(&mut executor, Ok(plan), &mut NoDeclaredEvents);
        match result {
            FlowOutcome::Applied(applied) => {
                assert!(applied.post_events().invocations.is_empty());
                applied
            }
            other => panic!("actual owner commit did not apply: {other:?}"),
        }
    }
}

// Explicit fixture framing profile; the recipient identity comes from the
// actual current player owner. The observation boundary is PublishSink, not
// a socket or a network-backpressure simulation.
struct LoadRecipients<'a>(&'a PlayerStore);
impl RecipientRead for LoadRecipients<'_> {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        let record = self.0.get(player)?;
        Some(Recipient {
            player,
            conn_gen: record.conn_gen(),
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        })
    }
}

#[derive(Default)]
struct FrameObservation {
    frames: BTreeMap<PlayerId, (ConnGen, Bytes)>,
}

impl PublishSink for FrameObservation {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        let [OutboundFrame::Critical(packet)] = frames else {
            panic!("movement publication must enqueue a distinct critical frame")
        };
        assert!(
            self.frames
                .insert(player, (conn_gen, packet.0.clone()))
                .is_none()
        );
        // This observer really retains each accepted frame. It is not a
        // network overflow/delivery measurement; no socket exists here.
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}

fn observe_movement(population: u32, grouped: bool) -> (usize, usize) {
    let mut owners = Owners::new();
    for i in 0..population {
        let x = if grouped {
            f64::from(i % 20)
        } else {
            f64::from(i / 2) * 512.0 + f64::from(i % 2)
        };
        let z = if grouped { f64::from(i / 20) } else { 0.0 };
        owners.admit(i, Vec3d::new(x, 64.0, z));
    }
    assert_eq!(owners.players.len(), population as usize);

    let mut published_frames = 0usize;
    let mut examined_entries = 0usize;
    for raw in 0..population {
        let id = PlayerId(u64::from(raw) + 1);
        let record = owners.players.get(id).expect("admitted mover");
        let old = record.position();
        let target = Vec3d::new(old.x, old.y, old.z + 0.25);
        let plan = plan_move(
            MoveInput {
                player: id,
                conn_gen: record.conn_gen(),
                target_pos: target,
                target_rot: record.rotation(),
                on_ground: true,
            },
            &owners.players,
        )
        .expect("real movement planner");
        let applied = owners.apply(plan, None);
        assert!(applied.footprint().contains_player(id));
        let current = owners.players.get(id).expect("committed mover");
        assert_eq!(current.position(), target);
        let packet = TeleportEntity {
            entity_id: i32::try_from(current.entity_id().0).expect("actual wire ID"),
            position: DVec3::new(target.x, target.y, target.z),
            delta_movement: DVec3::ZERO,
            yaw: current.rotation().yaw,
            pitch: current.rotation().pitch,
            flags: PlayerPositionFlags::empty(),
            on_ground: current.on_ground(),
        };
        let mut observed = FrameObservation::default();
        let report = publish_movement(
            &mut observed,
            owners.world.spatial(),
            &LoadRecipients(&owners.players),
            id,
            target,
            &packet,
        )
        .expect("actual spatial movement publisher");
        let expected: BTreeSet<_> = if grouped {
            (0..population)
                .filter(|raw_id| *raw_id != raw)
                .map(|raw_id| PlayerId(u64::from(raw_id) + 1))
                .collect()
        } else {
            BTreeSet::from([PlayerId(u64::from(raw ^ 1) + 1)])
        };
        assert_eq!(
            observed.frames.keys().copied().collect::<BTreeSet<_>>(),
            expected
        );
        assert_eq!(report.queued_frames, expected.len());
        assert!(report.pending.is_empty());
        assert!(report.unavailable.is_empty());
        assert_eq!(report.dropped_visual_frames, 0);
        let stats = report.spatial.expect("real spatial query counters");
        assert_eq!(stats.matched_entries, expected.len() + 1);
        assert_eq!(stats.examined_entries, expected.len() + 1);

        let first = &observed
            .frames
            .values()
            .next()
            .expect("nonzero recipient")
            .1;
        for (&recipient, (generation, frame)) in &observed.frames {
            assert_eq!(
                *generation,
                owners.players.get(recipient).unwrap().conn_gen()
            );
            assert_eq!(
                frame.as_ptr(),
                first.as_ptr(),
                "one actual Bytes allocation per profile"
            );
            assert_eq!(frame.len(), first.len());
        }
        // Check the one retained encoded allocation contains the actual
        // committed mover and position, so sharing an empty/placeholder frame fails.
        let mut encoded = BytesMut::from(first.as_ref());
        let decoded = PacketFramer::new()
            .try_decode_frame(&mut encoded)
            .expect("wire framing")
            .expect("complete movement frame");
        assert!(encoded.is_empty());
        assert_eq!(decoded.id, TeleportEntity::PACKET_ID);
        let mut reader = PacketReader::new(&decoded.payload);
        assert_eq!(
            reader.read_varint().expect("wire identity"),
            packet.entity_id
        );
        assert_eq!(reader.read_dvec3().expect("wire position"), packet.position);
        published_frames += report.queued_frames;
        examined_entries += stats.examined_entries;
    }
    assert_eq!(owners.dispatcher.reservation_faults(), 0);
    (published_frames, examined_entries)
}

#[test]
fn n1_spatial_movement_grouped_vs_spread_128b_culling() {
    // Same real movement work at three scales, every actor completes. In
    // spread layout there is exactly one legitimate recipient even at 300.
    for population in [10, 100, 300] {
        let (grouped_frames, grouped_entries) = observe_movement(population, true);
        let (spread_frames, spread_entries) = observe_movement(population, false);
        let n = population as usize;
        assert_eq!(grouped_frames, n * (n - 1));
        assert_eq!(grouped_entries, n * n);
        assert_eq!(spread_frames, n);
        assert_eq!(spread_entries, 2 * n);
        eprintln!(
            "movement players={n} grouped_frames={grouped_frames} grouped_examined={grouped_entries} spread_frames={spread_frames} spread_examined={spread_entries}"
        );
    }
}

// Four distinct touched sections, round-robin edits; unlike the W9
// low-level same-section test, all installs use production FlowRunner.
fn section_pos(index: usize) -> BlockPos {
    let section = index % 4;
    let local = index / 4;
    BlockPos {
        x: (local % 16) as i32,
        y: -64 + (16 * section + local / 256) as i32,
        z: ((local / 16) % 16) as i32,
    }
}

fn apply_blocks(
    owners: &mut Owners,
    positions: &[BlockPos],
    state: BlockStateId,
    official: &OfficialData,
) {
    let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
    for &pos in positions {
        let expected = owners.world.block_state(pos).expect("loaded preimage");
        plan.require(Precondition::BlockStateIs { pos, expected });
        plan.push(StateOp::SetBlock { pos, state })
            .expect("valid staged edit");
    }
    let applied = owners.apply(plan.build(), Some(official));
    assert_eq!(applied.footprint().blocks().len(), positions.len());
    for &pos in positions {
        assert!(applied.footprint().contains_block(pos));
    }
    assert!(owners.dispatcher.isolated_transactions().is_empty());
    assert_eq!(owners.dispatcher.reservation_faults(), 0);
}

fn valid_light_payload(value: u8) -> LightResult {
    // Fixed valid returned-image witness for stamp acceptance/rejection, not
    // a measurement or a claim of numerical vanilla lighting parity.
    LightResult {
        sky_light: vec![vec![value; SECTION_VOLUME / 2]; SECTION_COUNT],
        block_light: vec![vec![value; SECTION_VOLUME / 2]; SECTION_COUNT],
    }
}

#[test]
fn n1_cow_chunk_stager_1000_edits_at_most_one_clone_per_section() {
    let official = official_data();
    let stone = official
        .block_state_by_name("minecraft:stone")
        .expect("official stone state");
    assert_ne!(stone, BlockStateId::AIR);
    let center = ChunkPos { x: 0, z: 0 };
    // Keep the previous load-context light-stamp witness; the current test
    // increases edited positions to 1,000 and exercises multiple sections.
    for edit_count in [10, 100, 1000] {
        let mut owners = Owners::new();
        for z in -1..=1 {
            for x in -1..=1 {
                owners
                    .world
                    .insert_chunk(ChunkPos { x, z }, Chunk::filled(BlockStateId::AIR))
                    .expect("load actual chunk");
            }
        }
        let previous = match owners
            .world
            .request_background(center, BackgroundKind::Encode)
        {
            BackgroundRequest::Started(job) => job,
            other => panic!("actual old section snapshot unavailable: {other:?}"),
        };
        let positions: Vec<_> = (0..edit_count).map(section_pos).collect();
        owners.world.begin_tick();
        apply_blocks(&mut owners, &positions, stone, &official);
        let world = &mut owners.world;
        assert_eq!(world.metrics().sections_cloned_tick, 4);
        assert_eq!(world.metrics().blocks_changed_tick, edit_count);
        assert_eq!(owners.dispatcher.pending_neighbors(), edit_count);
        assert_eq!(owners.dispatcher.pending_dirty_chunks(), 1);
        let previous_chunk = &previous.snapshots()[0].1;
        let current_chunk = world.chunk(center).expect("current chunk");
        assert!(std::ptr::eq(
            previous_chunk.section(4).expect("old untouched section"),
            current_chunk.section(4).expect("new untouched section")
        ));
        for section in 0..4 {
            assert!(!std::ptr::eq(
                previous_chunk.section(section).unwrap(),
                current_chunk.section(section).unwrap()
            ));
        }
        for pos in positions {
            let local = pos.local_pos().expect("valid position");
            assert_eq!(world.block_state(pos), Some(stone));
            assert_eq!(
                previous_chunk
                    .section(local.section_index().unwrap())
                    .unwrap()
                    .get(local.section_block_index().unwrap()),
                BlockStateId::AIR
            );
        }
        assert_eq!(
            world.block_state(section_pos(edit_count)),
            Some(BlockStateId::AIR)
        );
        assert_eq!(
            world
                .finish_background(*previous)
                .expect("consume original encode job"),
            BackgroundCompletion::Completed {
                current: false,
                refresh_required: true
            }
        );
        eprintln!(
            "cow edits={edit_count} sections_cloned={} blocks_changed={}",
            world.metrics().sections_cloned_tick,
            world.metrics().blocks_changed_tick
        );

        if edit_count != 1000 {
            continue;
        }
        let baseline = match world.request_background(center, BackgroundKind::Lighting) {
            BackgroundRequest::Started(job) => job,
            other => panic!("actual baseline lighting job unavailable: {other:?}"),
        };
        assert_eq!(
            world
                .finish_lighting(*baseline, valid_light_payload(0x11))
                .expect("accept baseline"),
            BackgroundCompletion::LightAccepted {
                refresh_required: false
            }
        );
        assert_eq!(world.light(center).expect("baseline visible").0[0][0], 0x11);

        let stale = match world.request_background(center, BackgroundKind::Lighting) {
            BackgroundRequest::Started(job) => job,
            other => panic!("actual pending lighting job unavailable: {other:?}"),
        };
        let before_stamp = stale.ticket().light_stamp().expect("nine-chunk stamp");
        let center_revision = world.chunk(center).expect("center loaded").revision();
        let neighbor = BlockPos {
            x: 16,
            y: -64,
            z: 16,
        };
        world.begin_tick();
        apply_blocks(&mut owners, &[neighbor], stone, &official);
        let world = &mut owners.world;
        assert_eq!(world.metrics().blocks_changed_tick, 1);
        assert_eq!(
            world.chunk(center).expect("center still loaded").revision(),
            center_revision
        );
        assert_ne!(
            world.light_stamp(center).expect("new nine-chunk stamp"),
            before_stamp
        );
        assert!(
            world.light(center).is_none(),
            "neighbor change invalidates the old light image"
        );
        let discards_before = world.metrics().revision_mismatch_discards;
        assert_eq!(
            world
                .finish_lighting(*stale, valid_light_payload(0x22))
                .expect("consume stale job"),
            BackgroundCompletion::LightDiscarded {
                refresh_required: true
            }
        );
        assert_eq!(
            world.metrics().revision_mismatch_discards,
            discards_before + 1
        );
        assert!(
            world.light(center).is_none(),
            "stale returned image must not become current"
        );
        assert_eq!(world.block_state(neighbor), Some(stone));

        let fresh = match world.request_background(center, BackgroundKind::Lighting) {
            BackgroundRequest::Started(job) => job,
            other => panic!("actual fresh lighting job unavailable: {other:?}"),
        };
        assert_eq!(
            world
                .finish_lighting(*fresh, valid_light_payload(0x33))
                .expect("accept current stamp"),
            BackgroundCompletion::LightAccepted {
                refresh_required: false
            }
        );
        let (sky, block) = world.light(center).expect("fresh light visible");
        assert_eq!(sky[0][0], 0x33);
        assert_eq!(block[0][0], 0x33);
    }
}

struct BreakObserver {
    seen: BTreeSet<[u8; 16]>,
}

impl PluginEntry for BreakObserver {
    fn id(&self) -> &str {
        "load-observer"
    }

    fn on_event(&mut self, event: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        let HostEvent::BlockBreakEvent(event) = event else {
            panic!("expected actual subscribed break event")
        };
        assert_eq!(event.block_id.as_str(), "minecraft:stone");
        assert!(self.seen.insert(event.player.uuid()));
        EventAction::Continue
    }

    fn export_state(&self) -> Vec<u8> {
        self.seen.iter().flatten().copied().collect()
    }
}

#[test]
fn n2_sdk_snapshot_zero_overflow_under_100_players() {
    let official = official_data();
    let stone = official
        .block_state_by_name("minecraft:stone")
        .expect("official state");
    let block_name = NamespacedId::new("minecraft:stone").expect("official stone");
    for population in [10u32, 50, 100] {
        let mut owners = Owners::new();
        owners
            .world
            .seed_flat_chunk(
                ChunkPos { x: 0, z: 0 },
                &[(128, BlockStateId::AIR), (1, stone)],
            )
            .expect("actual flat target chunk");
        for i in 0..population {
            owners.admit(
                i,
                Vec3d::new(f64::from(i % 16) + 0.5, 65.0, f64::from(i / 16) + 0.5),
            );
        }
        assert_eq!(owners.players.len(), population as usize);
        // No actual sockets exist in this structural test; use the public
        // production adapter's truthful absent-counter boundary, never a
        // fabricated delivered-message count. The callback does not query it.
        let unavailable_delivery = |_: PlayerId, _: ConnGen| None;
        let source = PlayerSnapshotSource::new(&owners.players, &unavailable_delivery);
        let mut host = SdkHost::new(population as usize);
        let startup = host
            .register_static(
                Box::new(BreakObserver {
                    seen: BTreeSet::new(),
                }),
                EventSubscriptions::Only(BTreeSet::from([opcode::BLOCK_BREAK_EVENT])),
                &SdkSnapshot::empty(),
            )
            .expect("actual plugin registration");
        assert!(startup.commands().is_empty());
        let mut unsubscribed = SdkHost::new(population as usize);
        let startup = unsubscribed
            .register_static(
                Box::new(BreakObserver {
                    seen: BTreeSet::new(),
                }),
                EventSubscriptions::Only(BTreeSet::new()),
                &SdkSnapshot::empty(),
            )
            .expect("actual unsubscribed registration");
        assert!(startup.commands().is_empty());
        let world_ref = WorldRef::new(
            0,
            owners
                .world
                .world_incarnation()
                .expect("structural world")
                .get(),
        )
        .expect("actual owner incarnation");
        for (_, actor) in owners.players.iter() {
            let pos = actor.position();
            let block_pos = BlockPos {
                x: pos.x as i32,
                y: pos.y as i32 - 1,
                z: pos.z as i32,
            };
            assert_eq!(owners.world.block_state(block_pos), Some(stone));
            // Typed structurally valid pre-event from actual player/world
            // observations. No break, drop production, or live receipt is claimed.
            let event = HostEvent::BlockBreakEvent(BlockBreakEvent {
                world: world_ref,
                pos: BlockCoord::new(block_pos.x, block_pos.y, block_pos.z).expect("valid target"),
                block_id: block_name.clone(),
                state_id: stone.0,
                player: PlayerRef::from_host(*actor.uuid().as_bytes(), actor.conn_gen().0),
                exp_to_drop: 0,
                drop_items: true,
            });
            let dispatch = host
                .dispatch_pre_event(&event, &source)
                .expect("real host dispatch");
            assert_eq!(dispatch.action, EventAction::Continue);
            assert_eq!(dispatch.invoked_callbacks, 1);
            assert!(dispatch.faults.is_empty() && dispatch.batches.is_empty());
            let skipped = unsubscribed
                .dispatch_pre_event(&event, &source)
                .expect("subscription filter");
            assert_eq!(skipped.invoked_callbacks, 0);
            assert!(skipped.faults.is_empty() && skipped.batches.is_empty());
        }
        assert_eq!(
            host.snapshot_metrics(),
            SnapshotMetrics {
                capture_attempts: u64::from(population),
                capture_successes: u64::from(population),
                overflow_failures: 0,
            }
        );
        assert_eq!(unsubscribed.snapshot_metrics(), SnapshotMetrics::default());
        eprintln!(
            "sdk players={population} subscribed={:?} unsubscribed={:?}",
            host.snapshot_metrics(),
            unsubscribed.snapshot_metrics()
        );

        // Actual lifecycle export observes all distinct callback identities,
        // without interior mutation, a shadow player map, or a synthetic counter.
        let expected: BTreeSet<_> = owners
            .players
            .iter()
            .map(|(_, actor)| *actor.uuid().as_bytes())
            .collect();
        let expected_bytes: Vec<_> = expected.iter().flatten().copied().collect();
        let mut shutdown = host.shutdown();
        assert_eq!(shutdown.len(), 1);
        let observed = shutdown.pop().expect("real plugin shutdown");
        assert_eq!(observed.plugin_id, "load-observer");
        assert_eq!(
            observed.state.expect("actual callback state"),
            expected_bytes
        );
        assert!(observed.disable.is_ok());
        let mut shutdown = unsubscribed.shutdown();
        assert_eq!(shutdown.len(), 1);
        let skipped = shutdown.pop().expect("unsubscribed plugin shutdown");
        assert!(skipped.state.expect("actual callback state").is_empty());
        assert!(skipped.disable.is_ok());

        // Separate capacity-boundary witness against the same real source.
        // It must observe every player, not silently truncate a snapshot.
        // This rejection is deliberately NOT part of the measured 100-player host.
        assert!(matches!(
            SdkSnapshot::capture(&source, population as usize - 1),
            Err(SnapshotError::CapacityExceeded { capacity }) if capacity == population as usize - 1
        ));
    }
}

#[test]
fn n2_counting_block_read_linear_scaling_10_100_1000() {
    let official = official_data();
    let stone = official
        .block_state_by_name("minecraft:stone")
        .expect("official stone state");
    // W11's actual immutable official-data compiler / LootRead implementation.
    // This dependency must be integrated before the test target is built.
    let tables = MiningTables::compile(&official).expect("actual official mining tables");
    let data = tables.read(&official);
    let mut observations = Vec::new();
    for population in [10u32, 100, 1000] {
        let mut owners = Owners::new();
        let mut targets = BTreeMap::new();
        let mut chunks = BTreeSet::new();
        for i in 0..population {
            let target = BlockPos {
                x: (i % 32) as i32,
                y: 64,
                z: (i / 32) as i32,
            };
            if chunks.insert(target.chunk_pos()) {
                owners
                    .world
                    .seed_flat_chunk(target.chunk_pos(), &[(128, BlockStateId::AIR), (1, stone)])
                    .expect("actual flat target chunk");
            }
            let player = owners.admit(
                i,
                Vec3d::new(
                    f64::from(target.x) + 0.5,
                    f64::from(target.y) + 1.0,
                    f64::from(target.z) + 0.5,
                ),
            );
            targets.insert(player, target);
        }
        assert_eq!(owners.players.len(), population as usize);
        assert_eq!(targets.len(), population as usize);

        // One metered view of the actual world for this complete planning
        // workload, not one manual counter increment or read per outer loop.
        // Every plan goes through the real W4 START function and subsequently
        // through production FlowRunner with real owner preimages.
        let (plans, lookups) = {
            let mut reader = CountingBlockRead::new(&owners.world);
            let mut plans = Vec::new();
            for (&player, &target) in &targets {
                let record = owners.players.get(player).expect("actual actor");
                let inventory = record.inventory();
                let actor = MiningActor {
                    player,
                    conn_gen: record.conn_gen(),
                    inventory_rev: inventory.revision(),
                    held_slot: inventory.held_slot(),
                    tool_epoch: inventory.tool_swap_epoch(),
                    game_mode: record.mode(),
                    allow_flight: record.allow_flight(),
                    eye: Vec3d::new(record.position().x, record.eye_y(), record.position().z),
                    // R-332 verified base survival reach for this standing
                    // structural fixture, not a live attribute-store claim.
                    reach: 4.5,
                };
                assert_eq!(actor.game_mode, GameMode::Survival);
                let session = record.mining_session();
                assert!(matches!(session.state, MiningState::Idle));
                let plan = plan_start_metered(
                    &mut reader,
                    target,
                    session,
                    |observed| {
                        assert_eq!(observed, stone);
                        let equipment = data
                            .equipment(observed, inventory.held_item())
                            .expect("actual held-equipment data");
                        let hardness = data.block_hardness(observed).expect("official hardness");
                        let (haste_amp, fatigue_amp) = data.speed_effects(record.effects());
                        Ok((
                            DigStartInput {
                                actor,
                                target,
                                block_state: observed,
                                block_is_air: data.is_air(observed),
                                tick: 1,
                                may_break: matches!(
                                    actor.game_mode,
                                    GameMode::Survival | GameMode::Creative
                                ),
                                speed: MiningSpeedInput {
                                    hardness,
                                    tool_speed: equipment.tool_speed,
                                    correct_for_drops: equipment.correct_for_drops,
                                    mining_efficiency: 0.0,
                                    haste_amp,
                                    fatigue_amp,
                                    block_break_speed: 1.0,
                                    submerged_mining_speed: 0.2,
                                    eyes_underwater: false,
                                    on_ground: record.on_ground(),
                                },
                            },
                            equipment.harvest,
                        ))
                    },
                    &data,
                    DeterministicRng::from_seed(player.0),
                )
                .expect("actual metered mining START plan");
                assert!(matches!(plan.operations(), [StateOp::BeginMining {
                    player: planned_player, target: planned_target, expected_state,
                    progress, ..
                }] if *planned_player == player && *planned_target == target && *expected_state == stone
                    && *progress > 0.0 && *progress < 1.0));
                assert!(plan.preconditions().iter().any(|condition| matches!(condition,
                    Precondition::BlockStateIs { pos, expected } if *pos == target && *expected == stone)));
                plans.push((player, target, plan));
            }
            (plans, reader.lookups())
        };
        assert_eq!(plans.len(), population as usize);
        assert_eq!(
            lookups,
            plans.len(),
            "real nonzero target reads for every planned START"
        );
        let mut committed = 0;
        for (player, target, plan) in plans {
            let applied = owners.apply(plan, None);
            assert!(applied.footprint().contains_player(player));
            assert!(applied.footprint().contains_block(target));
            let record = owners.players.get(player).expect("committed actor");
            assert!(
                matches!(record.mining_session().state, MiningState::Mining {
                target: stored_target, expected_state, progress, ..
            } if stored_target == target && expected_state == stone && progress > 0.0 && progress < 1.0)
            );
            assert_eq!(owners.world.block_state(target), Some(stone));
            committed += 1;
        }
        assert_eq!(committed, population as usize);
        assert_eq!(owners.dispatcher.reservation_faults(), 0);
        eprintln!("mining_start actors={population} completed={committed} block_lookups={lookups}");
        observations.push(lookups);
    }
    assert_eq!(observations.as_slice(), &[10, 100, 1000]);
}
