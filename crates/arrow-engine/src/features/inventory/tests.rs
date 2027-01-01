use super::{
    decode_inventory_packet, publish_current_cursor, publish_current_held_slot,
    publish_current_inventory_slot, run_inventory_ingress, wire_to_game_stack,
};
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, NeighborDelivery, PostCommitDispatcher,
    PostCommitSink, PostEventDelivery, PostEventHook, PreEventHook, PublicationOrigin,
};
use crate::official::OfficialData;
use crate::publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient};
use crate::state::{
    entity::EntityStore,
    player::{PlayerRecord, PlayerStore},
    shared::SharedStore,
    world::{Chunk, WorldState},
};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
    PublishHint, RejectCode, ResyncHint, StateOp,
};
use arrow_game::item::{InventoryRead, ItemStack, SlotIndex};
use arrow_game::types::{
    BlockPos, BlockStateId, ChunkPos, ConnGen, EntityId, PlayerId, Rotation, Vec3d,
};
use arrow_protocol::packets::inventory::{
    ChangedSlot, ClickType, ContainerClickC2S, ContainerSetSlot, HashedStack, SetCarriedItemC2S,
    SetHeldSlot,
};
use arrow_protocol::packets::play_s2c_items_trade_map::{SetCursorItemS2C, StackSummary};
use arrow_protocol::{
    ClientboundPacket, PacketFramer, PacketReader, ProtocolState, RawPacket, ServerboundPacket,
};
use bytes::BytesMut;
use std::path::Path;
use uuid::Uuid;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn inventory_ingress_hotbar_cursor_and_stale_menu_state_resync() {
    struct NoEvents;
    impl PreEventHook for NoEvents {
        fn pre_event(
            &mut self,
            _: &PreEventSpec,
            _: Option<&PlannedTx>,
            _: FlowReadView<'_>,
        ) -> PreEventDecision {
            panic!("basic inventory ingress declares no pre-event")
        }
    }
    impl PostEventHook for NoEvents {
        fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
            panic!("basic inventory ingress declares no post-event")
        }
    }
    #[derive(Default)]
    struct FrameRecorder(Vec<OutboundFrame>);
    impl PublishSink for FrameRecorder {
        fn enqueue_frames(
            &mut self,
            _: PlayerId,
            _: ConnGen,
            frames: &[OutboundFrame],
        ) -> EnqueueProgress {
            self.0.extend_from_slice(frames);
            EnqueueProgress {
                consumed: frames.len(),
                visual_dropped: 0,
                stop: None,
            }
        }
    }
    // The real dispatcher will call the same actual owner-to-wire adapters.
    // The fixture records accepted framed bytes, not a socket-delivery claim.
    struct ResyncSink<'a> {
        players: &'a PlayerStore,
        official: &'a OfficialData,
        recipient: Recipient,
        wire: FrameRecorder,
        accepted: Vec<(PublicationOrigin, ConnGen, std::ops::Range<usize>)>,
    }
    impl PostCommitSink for ResyncSink<'_> {
        fn neighbor(&mut self, _: BlockPos) -> NeighborDelivery {
            NeighborDelivery::NotInvoked
        }
        fn mark_chunk_dirty(&mut self, _: ChunkPos) -> bool {
            false
        }
        fn mark_player_dirty(&mut self, _: PlayerId) -> bool {
            false
        }
        fn publish_current(
            &mut self,
            origin: PublicationOrigin,
            generation: Option<ConnGen>,
            hint: &PublishHint,
        ) -> bool {
            let player = self.recipient.player;
            assert_eq!(
                hint,
                &PublishHint::Resync(ResyncHint::PlayerInventory(player))
            );
            let generation = generation.expect("generation-fenced inventory hint");
            assert_eq!(generation, self.recipient.conn_gen);
            let start = self.wire.0.len();
            let slot = publish_current_inventory_slot(
                self.players,
                player,
                generation,
                self.recipient,
                SlotIndex(9),
                self.official,
                &mut self.wire,
            )
            .unwrap();
            let cursor = publish_current_cursor(
                self.players,
                player,
                generation,
                self.recipient,
                self.official,
                &mut self.wire,
            )
            .unwrap();
            let held = publish_current_held_slot(
                self.players,
                player,
                generation,
                self.recipient,
                &mut self.wire,
            )
            .unwrap();
            for report in [slot, cursor, held] {
                assert_eq!(report.queued_frames, 1);
                assert!(report.pending.is_empty());
            }
            self.accepted
                .push((origin, generation, start..self.wire.0.len()));
            true
        }
    }

    let official =
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .expect("the pinned real official assets");
    let item = official
        .item_by_name("minecraft:stone")
        .expect("real item registry");
    let wire_item = i32::try_from(item.0).unwrap();
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .unwrap();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    let player = PlayerId(1);
    let generation = ConnGen(7);
    let record = PlayerRecord::new(
        Uuid::from_u128(1),
        "MenuPlayer".into(),
        entities.alloc_entity_id().unwrap(),
        Vec3d::new(1.0, 64.0, 1.0),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        generation,
    )
    .unwrap();
    players.admit(player, record, world.spatial_mut()).unwrap();
    let mut hooks = NoEvents;

    let expected_state;
    {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        let mut seed = PlannedTxBuilder::new(MutationCause::PlayerAction);
        seed.push(StateOp::SetPlayerSlot {
            player,
            slot: SlotIndex(9),
            item: Some(ItemStack::new(item, 5)),
        })
        .unwrap();
        assert!(matches!(
            FlowRunner::run(&mut executor, Ok(seed.build()), &mut hooks),
            FlowOutcome::Applied(_)
        ));
        let record = executor.players().get(player).unwrap();
        let revision = record.inventory().revision();
        let epoch = record.inventory().tool_swap_epoch();
        let menu = record.menu_state_id();

        let mut bytes = BytesMut::new();
        SetCarriedItemC2S { slot: 2 }
            .encode_body(&mut bytes)
            .unwrap();
        let action = decode_inventory_packet(&RawPacket::new(
            SetCarriedItemC2S::PACKET_ID,
            bytes.freeze(),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(
            run_inventory_ingress(
                &mut executor,
                player,
                generation,
                &action,
                &official,
                &mut hooks
            ),
            FlowOutcome::Applied(_)
        ));
        let record = executor.players().get(player).unwrap();
        assert_eq!(record.inventory().held_slot(), SlotIndex(2));
        assert_eq!(record.inventory().revision(), revision);
        assert_eq!(record.inventory().tool_swap_epoch(), epoch + 1);
        assert_eq!(record.menu_state_id(), menu);

        // Deliberately false but structurally valid client predictions must
        // never become authoritative. Right click takes ceil(5 / 2) = 3.
        let packet = ContainerClickC2S {
            container_id: 0,
            state_id: menu,
            slot: 9,
            button: 1,
            click_type: ClickType::Pickup,
            changed_slots: vec![ChangedSlot {
                slot: 9,
                stack: HashedStack::Empty,
            }],
            carried_item: HashedStack::Present {
                item_id: wire_item,
                count: 99,
                added_hashes: Vec::new(),
                removed: Vec::new(),
            },
        };
        let mut bytes = BytesMut::new();
        packet.encode_body(&mut bytes).unwrap();
        let click = decode_inventory_packet(&RawPacket::new(
            ContainerClickC2S::PACKET_ID,
            bytes.freeze(),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(
            run_inventory_ingress(
                &mut executor,
                player,
                generation,
                &click,
                &official,
                &mut hooks
            ),
            FlowOutcome::Applied(_)
        ));
        let record = executor.players().get(player).unwrap();
        assert_eq!(
            record.inventory().slot(SlotIndex(9)),
            Some(&ItemStack::new(item, 2))
        );
        assert_eq!(record.cursor_item(), Some(&ItemStack::new(item, 3)));
        assert_eq!(record.inventory().revision().0, revision.0 + 1);
        expected_state = (menu + 1) & 0x7fff;
        assert_eq!(record.menu_state_id(), expected_state);

        // Replay the same actual packet carrying the old menu state.
        let FlowOutcome::Rejected(reject) = run_inventory_ingress(
            &mut executor,
            player,
            generation,
            &click,
            &official,
            &mut hooks,
        ) else {
            panic!("stale menu input must reject")
        };
        assert_eq!(reject.code, RejectCode::StalePrecondition);
        assert_eq!(reject.resync, Some(ResyncHint::PlayerInventory(player)));
        let record = executor.players().get(player).unwrap();
        assert_eq!(
            record.inventory().slot(SlotIndex(9)),
            Some(&ItemStack::new(item, 2))
        );
        assert_eq!(record.cursor_item(), Some(&ItemStack::new(item, 3)));
        assert_eq!(record.menu_state_id(), expected_state);
        assert_eq!(record.inventory().revision().0, revision.0 + 1);
    }

    let mut resync = ResyncSink {
        players: &players,
        official: &official,
        recipient: Recipient {
            player,
            conn_gen: generation,
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        },
        wire: FrameRecorder::default(),
        accepted: Vec::new(),
    };
    let report = dispatcher.dispatch(&mut resync, 0);
    // Committed and rejected hints are distinct but each deduplicates the
    // slot+cursor changes into the one current authoritative inventory state.
    assert_eq!(report.accepted_packets, 2);
    assert_eq!(dispatcher.pending_packet_hints(), 0);
    let (_, seen_generation, range) = resync
        .accepted
        .iter()
        .find(|(origin, _, _)| *origin == PublicationOrigin::Rejected)
        .unwrap();
    assert_eq!(*seen_generation, generation);
    let frames = &resync.wire.0[range.clone()];
    assert_eq!(frames.len(), 3);
    let decoded: Vec<_> = frames
        .iter()
        .map(|frame| {
            let OutboundFrame::Critical(encoded) = frame else {
                panic!("inventory resync must be critical")
            };
            PacketFramer::new()
                .try_decode_frame(&mut BytesMut::from(encoded.as_bytes()))
                .unwrap()
                .unwrap()
        })
        .collect();
    assert_eq!(decoded[0].id, ContainerSetSlot::PACKET_ID);
    let slot = ContainerSetSlot::decode_body(&mut PacketReader::new(&decoded[0].payload)).unwrap();
    assert_eq!(
        (slot.container_id, slot.state_id, slot.slot),
        (0, expected_state, 9)
    );
    assert_eq!(
        wire_to_game_stack(&slot.item, &official).unwrap(),
        Some(ItemStack::new(item, 2))
    );
    assert_eq!(decoded[1].id, SetCursorItemS2C::PACKET_ID);
    let cursor = SetCursorItemS2C::decode(&mut PacketReader::new(&decoded[1].payload)).unwrap();
    assert_eq!(
        cursor.contents.summary(),
        StackSummary::Present {
            item_id: wire_item,
            count: 3
        }
    );
    assert_eq!(decoded[2].id, SetHeldSlot::PACKET_ID);
    assert_eq!(
        SetHeldSlot::decode_body(&mut PacketReader::new(&decoded[2].payload))
            .unwrap()
            .slot,
        2
    );
}
