use super::run_drop_tick;
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher, PostEventDelivery,
    PostEventHook, PreEventHook,
};
use crate::official::OfficialData;
use crate::publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient, RecipientRead};
use crate::state::{
    entity::EntityStore,
    player::{PlayerRecord, PlayerStore},
    shared::SharedStore,
    world::{Chunk, SpatialId, WorldState},
};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
    StateOp,
};
use arrow_game::item::ItemStack;
use arrow_game::types::{
    BlockStateId, ChunkPos, ConnGen, EntityId, ItemRead, PlayerId, Rotation, Vec3d,
};
use arrow_protocol::packets::play_s2c_combat_effects::TakeItemEntityS2C;
use arrow_protocol::{ClientboundPacket, PacketFramer, PacketReader, ProtocolState};
use bytes::BytesMut;
use std::path::Path;
use uuid::Uuid;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn drops_tick_advances_timers_merges_and_picks_up_with_owner_gate() {
    struct NoEvents;
    impl PreEventHook for NoEvents {
        fn pre_event(
            &mut self,
            _: &PreEventSpec,
            _: Option<&PlannedTx>,
            _: FlowReadView<'_>,
        ) -> PreEventDecision {
            panic!("ordinary drop tick declares no pre-event")
        }
    }
    impl PostEventHook for NoEvents {
        fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
            panic!("ordinary drop tick declares no post-event")
        }
    }
    // Recording publication boundary only: actual flow, stores, staging,
    // official metadata and packet encoding below remain production owners.
    struct Recipients([Recipient; 2]);
    impl RecipientRead for Recipients {
        fn recipient(&self, player: PlayerId) -> Option<Recipient> {
            self.0
                .iter()
                .copied()
                .find(|recipient| recipient.player == player)
        }
    }
    #[derive(Default)]
    struct WireSink(Vec<(PlayerId, ConnGen, OutboundFrame)>);
    impl PublishSink for WireSink {
        fn enqueue_frames(
            &mut self,
            player: PlayerId,
            conn_gen: ConnGen,
            frames: &[OutboundFrame],
        ) -> EnqueueProgress {
            self.0.extend(
                frames
                    .iter()
                    .cloned()
                    .map(|frame| (player, conn_gen, frame)),
            );
            EnqueueProgress {
                consumed: frames.len(),
                visual_dropped: 0,
                stop: None,
            }
        }
    }

    let official =
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .expect("the pinned real official assets");
    let item = official
        .item_by_name("minecraft:stone")
        .expect("real item registry");
    assert!(official.max_stack_size(item).expect("official stack size") >= 11);
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .unwrap();
    let mut entities = EntityStore::new(EntityId(1));
    let mut players = PlayerStore::new();
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(32);
    let a = PlayerId(1);
    let b = PlayerId(2);
    let generation = ConnGen(1);
    let pos = Vec3d::new(2.0, 64.0, 2.0);
    for (id, name) in [(a, "First"), (b, "Owner")] {
        let wire = entities.alloc_entity_id().expect("real wire ID allocation");
        let record = PlayerRecord::new(
            Uuid::from_u128(u128::from(id.0)),
            name.into(),
            wire,
            pos,
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            generation,
        )
        .unwrap();
        players.admit(id, record, world.spatial_mut()).unwrap();
    }
    let owner_wire = i32::try_from(players.get(b).unwrap().entity_id().0).unwrap();
    let positions = [
        pos,
        Vec3d::new(2.2, 64.0, 2.0),
        Vec3d::new(8.0, 64.0, 8.0),
        Vec3d::new(8.2, 64.0, 8.0),
        Vec3d::new(12.0, 64.0, 12.0),
        Vec3d::new(14.0, 64.0, 14.0),
    ];
    let mut hooks = NoEvents;
    let mut executor = CommitExecutor::new(
        &mut world,
        &mut players,
        &mut entities,
        &mut shared,
        &mut dispatcher,
    );
    let mut seed = PlannedTxBuilder::new(MutationCause::Tick);
    for (i, count, delay, owner) in [
        (0, 3, 1, Some(b)),
        (1, 4, 1, Some(b)),
        (2, 5, 2, None),
        (3, 6, 2, None),
        (4, 1, 0, None),
        (5, 1, 32767, None),
    ] {
        seed.push(StateOp::SpawnItemDrop {
            position: positions[i],
            velocity: Vec3d::new(0.0, 0.0, 0.0),
            item: ItemStack::new(item, count),
            pickup_delay_ticks: delay,
            pickup_owner: owner,
        })
        .unwrap();
    }
    assert!(matches!(
        FlowRunner::run(&mut executor, Ok(seed.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    let keys: Vec<_> = positions
        .iter()
        .map(|pos| {
            executor
                .entities()
                .iter()
                .find(|drop| drop.pos == *pos)
                .expect("spawned owner record")
                .key
        })
        .collect();
    let owned_survivor = keys[0].min(keys[1]);
    let ordinary_survivor = keys[2].min(keys[3]);
    let ordinary_donor = keys[2].max(keys[3]);
    let mut age = PlannedTxBuilder::new(MutationCause::Tick);
    for (key, ticks) in [(keys[4], 5999), (keys[5], -32768)] {
        let stack = executor.entities().get(key).unwrap().stack.clone();
        age.push(StateOp::SetDropStack {
            entity: key,
            item: stack,
            pickup_delay_ticks: None,
            age_ticks: Some(ticks),
        })
        .unwrap();
    }
    assert!(matches!(
        FlowRunner::run(&mut executor, Ok(age.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));

    let recipients = Recipients([a, b].map(|player| Recipient {
        player,
        conn_gen: generation,
        compression_threshold: None,
        protocol_state: ProtocolState::Play,
    }));
    let mut wire = WireSink::default();
    let tick = run_drop_tick(&mut executor, &official, &mut hooks, &recipients, &mut wire);
    assert!(tick.interrupted.is_none(), "{:?}", tick.interrupted);
    assert!(tick.rejected_pickups.is_empty());
    assert_eq!(
        (
            tick.timer_updates,
            tick.expired,
            tick.merges,
            tick.pickups,
            tick.items_picked_up
        ),
        (4, 1, 2, 1, 7)
    );
    assert!(!executor.entities().is_alive(keys[0]));
    assert!(!executor.entities().is_alive(keys[1]));
    assert!(!executor.entities().is_alive(ordinary_donor));
    assert!(!executor.entities().is_alive(keys[4]));
    let survivor = executor.entities().get(ordinary_survivor).unwrap();
    assert_eq!(
        (
            survivor.stack.count,
            survivor.age_ticks,
            survivor.pickup_delay_ticks
        ),
        (11, 1, 1)
    );
    let sentinel = executor.entities().get(keys[5]).unwrap();
    assert_eq!(
        (sentinel.age_ticks, sentinel.pickup_delay_ticks),
        (-32768, 32767)
    );
    assert!(
        executor
            .world()
            .spatial()
            .query_radius(survivor.pos, 0.0)
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(ordinary_survivor))
    );
    assert!(!executor.world().spatial().query_radius(pos, 0.5).unwrap().entries.iter()
        .any(|entry| matches!(entry.id, SpatialId::Entity(key) if key == keys[0] || key == keys[1])));
    let count = |id| {
        executor
            .players()
            .get(id)
            .unwrap()
            .inventory()
            .snapshot_slots()
            .iter()
            .flatten()
            .map(|stack| u32::from(stack.count))
            .sum::<u32>()
    };
    // Player a is iterated first and is equally close, but cannot pick up
    // the owner-gated drop; player b obtains the exact merged amount once.
    assert_eq!((count(a), count(b)), (0, 7));
    assert_eq!(tick.pickup_publications.len(), 1);
    let published = tick.pickup_publications[0].as_ref().unwrap();
    assert_eq!(published.queued_frames, 2);
    assert!(published.pending.is_empty());
    assert_eq!(wire.0.len(), 2);
    for (target, conn, frame) in wire.0 {
        assert!(target == a || target == b);
        assert_eq!(conn, generation);
        let OutboundFrame::Visual(encoded) = frame else {
            panic!("pickup is visual-only")
        };
        let raw = PacketFramer::new()
            .try_decode_frame(&mut BytesMut::from(encoded.as_bytes()))
            .unwrap()
            .unwrap();
        assert_eq!(raw.id, TakeItemEntityS2C::PACKET_ID);
        let packet = TakeItemEntityS2C::decode(&mut PacketReader::new(&raw.payload)).unwrap();
        assert_eq!(
            (packet.item_id, packet.player_id, packet.amount),
            (i32::try_from(owned_survivor.id.0).unwrap(), owner_wire, 7)
        );
    }
}
