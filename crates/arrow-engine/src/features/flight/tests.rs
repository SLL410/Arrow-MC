use super::{decode_flight, handle_flight, publish_current_abilities};
use crate::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, NeighborDelivery,
        PostCommitDispatcher, PostCommitSink, PostEventDelivery, PostEventHook, PreEventHook,
        PublicationOrigin,
    },
    publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient},
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        shared::SharedStore,
        world::WorldState,
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
        PublishHint, RejectCode, ResyncHint, StateOp,
    },
    types::{BlockPos, ChunkPos, ConnGen, EntityId, GameMode, PlayerId, Rotation, Vec3d},
};
use arrow_protocol::{
    ClientboundPacket, PacketFramer, PacketReader, ProtocolState,
    packets::{
        play::{PlayerAbilities, PlayerAbilityFlags},
        vanilla_play::PlayerAbilitiesC2S,
    },
};
use bytes::BytesMut;
use uuid::Uuid;

struct NoSubscribedEvents;

impl PreEventHook for NoSubscribedEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("flight must not invent a pre-event")
    }
}
impl PostEventHook for NoSubscribedEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("flight must not invent a post-event")
    }
}

struct CaptureSink<'a> {
    players: &'a PlayerStore,
    frames: Vec<(PlayerId, Vec<u8>)>,
    origins: Vec<(PlayerId, PublicationOrigin)>,
    dirty_players: Vec<PlayerId>,
}
impl PublishSink for CaptureSink<'_> {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        assert_eq!(generation, ConnGen(1));
        for frame in frames {
            match frame {
                OutboundFrame::Critical(packet) => {
                    self.frames.push((player, packet.as_bytes().to_vec()))
                }
                OutboundFrame::Visual(_) => panic!("abilities correction is critical"),
            }
        }
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}
impl PostCommitSink for CaptureSink<'_> {
    fn neighbor(&mut self, _: BlockPos) -> NeighborDelivery {
        panic!("flight must not invent neighbor work")
    }
    fn mark_chunk_dirty(&mut self, _: ChunkPos) -> bool {
        panic!("flight does not mutate chunk blocks")
    }
    fn mark_player_dirty(&mut self, player: PlayerId) -> bool {
        self.dirty_players.push(player);
        true
    }
    fn publish_current(
        &mut self,
        origin: PublicationOrigin,
        conn_gen: Option<ConnGen>,
        hint: &PublishHint,
    ) -> bool {
        let PublishHint::Resync(ResyncHint::PlayerAbilities(player)) = hint else {
            panic!("unexpected abilities publication: {hint:?}");
        };
        let generation = conn_gen.expect("D-006 abilities publication requires generation");
        let players = self.players;
        let record = players.get(*player).unwrap();
        let recipient = Recipient {
            player: *player,
            conn_gen: generation,
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        };
        let report =
            publish_current_abilities(*player, generation, record, recipient, self).unwrap();
        assert_eq!(report.queued_frames, 1);
        assert!(report.pending.is_empty() && report.unavailable.is_empty());
        self.origins.push((*player, origin));
        true
    }
}

fn toggle_wire() -> PlayerAbilitiesC2S {
    let packet = PlayerAbilitiesC2S::new(true);
    let mut payload = BytesMut::new();
    packet.encode_body(&mut payload).unwrap();
    decode_flight(PlayerAbilitiesC2S::PACKET_ID, &payload)
        .unwrap()
        .unwrap()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn flight_slice_permits_creative_and_rejects_survival_with_abilities_resync() {
    let creative = PlayerId(1);
    let survival = PlayerId(2);
    let generation = ConnGen(1);
    let mut world = WorldState::new(8);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1000));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    for player in [creative, survival] {
        let entity_id = entities.alloc_entity_id().unwrap();
        let record = PlayerRecord::new(
            Uuid::from_u128(u128::from(player.0)),
            format!("player{}", player.0),
            entity_id,
            Vec3d::new(player.0 as f64, 64.0, 0.0),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            generation,
        )
        .unwrap();
        players.admit(player, record, world.spatial_mut()).unwrap();
    }
    // Setup creative by the genuine game transaction, not by mutating or
    // mocking PlayerRecord. Survival remains the actual owner default.
    let mut command = PlannedTxBuilder::new(MutationCause::Command);
    command
        .push(StateOp::SetPlayerGameMode {
            player: creative,
            mode: GameMode::Creative,
        })
        .unwrap();
    command
        .push(StateOp::SetPlayerFlight {
            player: creative,
            allow_flight: true,
            flying: false,
        })
        .unwrap();
    let setup = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        FlowRunner::run(&mut executor, Ok(command.build()), &mut NoSubscribedEvents)
    };
    assert!(matches!(setup, FlowOutcome::Applied(_)));
    assert!(!players.get(creative).unwrap().flying());

    // Consume the actual setup publication before exercising the two inputs.
    {
        let mut sink = CaptureSink {
            players: &players,
            frames: Vec::new(),
            origins: Vec::new(),
            dirty_players: Vec::new(),
        };
        let _report = dispatcher.dispatch(&mut sink, 16);
        assert_eq!(dispatcher.pending_packet_hints(), 0);
        assert_eq!(sink.origins, vec![(creative, PublicationOrigin::Committed)]);
    }
    let result = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        handle_flight(
            creative,
            generation,
            toggle_wire(),
            &mut executor,
            &mut NoSubscribedEvents,
        )
    };
    assert!(matches!(result, FlowOutcome::Applied(_)));
    assert!(players.get(creative).unwrap().flying());
    assert!(players.get(creative).unwrap().allow_flight());

    let result = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        handle_flight(
            survival,
            generation,
            toggle_wire(),
            &mut executor,
            &mut NoSubscribedEvents,
        )
    };
    let FlowOutcome::Rejected(reject) = result else {
        panic!("survival flight must be rejected")
    };
    assert_eq!(reject.code, RejectCode::PermissionDenied);
    assert!(
        matches!(reject.resync, Some(ResyncHint::PlayerAbilities(player)) if player == survival)
    );
    assert!(!players.get(survival).unwrap().flying());
    assert!(!players.get(survival).unwrap().allow_flight());

    let mut sink = CaptureSink {
        players: &players,
        frames: Vec::new(),
        origins: Vec::new(),
        dirty_players: Vec::new(),
    };
    let _report = dispatcher.dispatch(&mut sink, 16);
    assert_eq!(dispatcher.pending_packet_hints(), 0);
    assert_eq!(sink.origins.len(), 2);
    assert!(
        sink.origins
            .contains(&(creative, PublicationOrigin::Committed))
    );
    assert!(
        sink.origins
            .contains(&(survival, PublicationOrigin::Rejected))
    );
    assert_eq!(sink.dirty_players, vec![creative]);
    assert_eq!(sink.frames.len(), 2);
    for (id, bytes) in &sink.frames {
        let is_creative = *id == creative;
        assert!(*id == creative || *id == survival);
        let mut data = BytesMut::from(bytes.as_slice());
        let frame = PacketFramer::new()
            .try_decode_frame(&mut data)
            .unwrap()
            .unwrap();
        assert!(data.is_empty());
        assert_eq!(frame.id, PlayerAbilities::PACKET_ID);
        let mut reader = PacketReader::new(&frame.payload);
        let flags = PlayerAbilityFlags::from_bits(reader.read_u8().unwrap()).unwrap();
        assert_eq!(flags.contains(PlayerAbilityFlags::FLYING), is_creative);
        assert_eq!(
            flags.contains(PlayerAbilityFlags::ALLOW_FLYING),
            is_creative
        );
        assert_eq!(
            flags.contains(PlayerAbilityFlags::CREATIVE_MODE),
            is_creative
        );
        assert_eq!(
            flags.contains(PlayerAbilityFlags::INVULNERABLE),
            is_creative
        );
        assert_eq!(
            reader.read_f32().unwrap(),
            PlayerAbilities::default().flying_speed
        );
        assert_eq!(
            reader.read_f32().unwrap(),
            PlayerAbilities::default().field_of_view_modifier
        );
        assert!(reader.is_empty());
    }
}
