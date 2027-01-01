use super::{
    decode_movement, handle_movement, publish_committed_movement, publish_position_correction,
};
use crate::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, NeighborDelivery, PostCommitDispatcher,
        PostCommitSink, PostEventDelivery, PostEventHook, PreEventHook, PublicationOrigin,
    },
    publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient, RecipientRead},
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        shared::SharedStore,
        world::{SpatialId, WorldState},
    },
};
use arrow_game::{
    change::{
        PlannedTx, PostEventSpec, PreEventDecision, PreEventSpec, PublishHint, RejectCode,
        ResyncHint,
    },
    types::{BlockPos, ChunkPos, ConnGen, EntityId, PlayerId, Rotation, Vec3d},
};
use arrow_protocol::{
    ClientboundPacket, PacketFramer, PacketReader, ProtocolState, ServerboundPacket,
    packets::{
        display::TeleportEntity,
        play::{MovePlayerFlags, MovePlayerPosRot, PlayerPosition, PlayerPositionFlags},
    },
};
use bytes::BytesMut;
use glam::DVec3;
use uuid::Uuid;

struct NoSubscribedEvents;

impl PreEventHook for NoSubscribedEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("movement must not invent a pre-event")
    }
}
impl PostEventHook for NoSubscribedEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("movement must not invent a post-event")
    }
}

struct SessionRecipients([PlayerId; 3]);

impl RecipientRead for SessionRecipients {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        self.0.contains(&player).then_some(Recipient {
            player,
            conn_gen: ConnGen(1),
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        })
    }
}

struct CaptureSink<'a> {
    players: &'a PlayerStore,
    spatial: &'a crate::state::world::SpatialCellGrid,
    recipients: &'a SessionRecipients,
    correction_id: Option<i32>,
    frames: Vec<(PlayerId, Vec<u8>)>,
    origins: Vec<PublicationOrigin>,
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
                OutboundFrame::Visual(_) => panic!("movement/correction is critical"),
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
        panic!("movement must not invent neighbor work")
    }
    fn mark_chunk_dirty(&mut self, _: ChunkPos) -> bool {
        panic!("movement does not change a chunk block")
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
        let PublishHint::Resync(ResyncHint::PlayerPosition(player)) = hint else {
            panic!("unexpected movement publication: {hint:?}");
        };
        let generation = conn_gen.expect("D-006 player publication requires generation");
        let players = self.players;
        let spatial = self.spatial;
        let recipients = self.recipients;
        let record = players.get(*player).unwrap();
        let report = match origin {
            PublicationOrigin::Committed => {
                publish_committed_movement(*player, generation, record, spatial, recipients, self)
            }
            PublicationOrigin::Rejected => publish_position_correction(
                *player,
                generation,
                record,
                recipients.recipient(*player).unwrap(),
                self.correction_id
                    .expect("fixture connection supplied the reserved correction ID"),
                self,
            ),
        }
        .unwrap();
        assert_eq!(report.queued_frames, 1);
        assert!(report.pending.is_empty() && report.unavailable.is_empty());
        self.origins.push(origin);
        true
    }
}

fn move_wire(x: f64) -> super::MovementPacket {
    let packet = MovePlayerPosRot {
        position: DVec3::new(x, 64.0, 0.0),
        yaw: 45.0,
        pitch: 0.0,
        flags: MovePlayerFlags::ON_GROUND,
    };
    let mut bytes = BytesMut::new();
    packet.encode(&mut bytes).unwrap();
    decode_movement(MovePlayerPosRot::PACKET_ID, &bytes)
        .unwrap()
        .unwrap()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn movement_slice_commits_valid_move_and_resyncs_rejected_step() {
    let mover = PlayerId(1);
    let near = PlayerId(2);
    let far = PlayerId(3);
    let generation = ConnGen(1);
    let mut world = WorldState::new(8);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1000));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    for (player, x) in [(mover, 0.0), (near, 5.0), (far, 200.0)] {
        let entity_id = entities.alloc_entity_id().unwrap();
        let record = PlayerRecord::new(
            Uuid::from_u128(u128::from(player.0)),
            format!("player{}", player.0),
            entity_id,
            Vec3d::new(x, 64.0, 0.0),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            generation,
        )
        .unwrap();
        players.admit(player, record, world.spatial_mut()).unwrap();
    }
    let outcome = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        handle_movement(
            mover,
            generation,
            move_wire(1.0),
            &mut executor,
            &mut NoSubscribedEvents,
        )
    };
    assert!(matches!(outcome, FlowOutcome::Applied(_)));
    let committed = Vec3d::new(1.0, 64.0, 0.0);
    assert_eq!(players.get(mover).unwrap().position(), committed);
    assert_eq!(players.get(mover).unwrap().rotation().yaw, 45.0);
    let spatial = world.spatial().query_radius(committed, 0.0).unwrap();
    assert_eq!(spatial.entries.len(), 1);
    assert_eq!(spatial.entries[0].id, SpatialId::Player(mover));
    assert_eq!(spatial.entries[0].position, committed);
    assert!(
        dispatcher.pending_packet_hints() > 0,
        "real commit must enqueue current-state publication"
    );

    let recipients = SessionRecipients([mover, near, far]);
    let committed_frames = {
        let mut sink = CaptureSink {
            players: &players,
            spatial: world.spatial(),
            recipients: &recipients,
            correction_id: None,
            frames: Vec::new(),
            origins: Vec::new(),
            dirty_players: Vec::new(),
        };
        let _report = dispatcher.dispatch(&mut sink, 16);
        assert_eq!(dispatcher.pending_packet_hints(), 0);
        assert_eq!(sink.origins, vec![PublicationOrigin::Committed]);
        assert_eq!(sink.dirty_players, vec![mover]);
        assert_eq!(sink.frames.len(), 1);
        assert_eq!(sink.frames[0].0, near);
        sink.frames
    };
    let mut bytes = BytesMut::from(committed_frames[0].1.as_slice());
    let frame = PacketFramer::new()
        .try_decode_frame(&mut bytes)
        .unwrap()
        .unwrap();
    assert!(bytes.is_empty());
    assert_eq!(frame.id, TeleportEntity::PACKET_ID);
    let mut wire = PacketReader::new(&frame.payload);
    assert_eq!(
        wire.read_varint().unwrap(),
        i32::try_from(players.get(mover).unwrap().entity_id().0).unwrap()
    );
    assert_eq!(wire.read_dvec3().unwrap(), DVec3::new(1.0, 64.0, 0.0));
    assert_eq!(wire.read_dvec3().unwrap(), DVec3::ZERO);
    assert_eq!(wire.read_f32().unwrap(), 45.0);
    assert_eq!(wire.read_f32().unwrap(), 0.0);
    let relative_delta =
        PlayerPositionFlags::DELTA_X | PlayerPositionFlags::DELTA_Y | PlayerPositionFlags::DELTA_Z;
    assert_eq!(wire.read_i32().unwrap(), relative_delta.bits());
    assert!(wire.read_bool().unwrap());
    assert!(wire.is_empty());

    let outcome = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        handle_movement(
            mover,
            generation,
            move_wire(200.0),
            &mut executor,
            &mut NoSubscribedEvents,
        )
    };
    let FlowOutcome::Rejected(reject) = outcome else {
        panic!("oversized step must be rejected")
    };
    assert_eq!(reject.code, RejectCode::RuleViolation);
    assert!(matches!(reject.resync, Some(ResyncHint::PlayerPosition(player)) if player == mover));
    assert_eq!(players.get(mover).unwrap().position(), committed);
    assert_eq!(
        world
            .spatial()
            .query_radius(committed, 0.0)
            .unwrap()
            .entries[0]
            .id,
        SpatialId::Player(mover)
    );

    // The test supplies the boundary's reserved teleport ID. Connection ACK
    // ownership is not part of this feature test; the same wire ID must survive.
    let correction_id = 17;
    let rejected_frames = {
        assert!(
            dispatcher.pending_packet_hints() > 0,
            "rejection must enqueue current correction"
        );
        let mut sink = CaptureSink {
            players: &players,
            spatial: world.spatial(),
            recipients: &recipients,
            correction_id: Some(correction_id),
            frames: Vec::new(),
            origins: Vec::new(),
            dirty_players: Vec::new(),
        };
        let _report = dispatcher.dispatch(&mut sink, 16);
        assert_eq!(dispatcher.pending_packet_hints(), 0);
        assert_eq!(sink.origins, vec![PublicationOrigin::Rejected]);
        assert!(sink.dirty_players.is_empty());
        assert_eq!(sink.frames.len(), 1);
        assert_eq!(sink.frames[0].0, mover);
        sink.frames
    };
    let mut bytes = BytesMut::from(rejected_frames[0].1.as_slice());
    let frame = PacketFramer::new()
        .try_decode_frame(&mut bytes)
        .unwrap()
        .unwrap();
    assert!(bytes.is_empty());
    assert_eq!(frame.id, PlayerPosition::PACKET_ID);
    let mut wire = PacketReader::new(&frame.payload);
    assert_eq!(wire.read_varint().unwrap(), correction_id);
    assert_eq!(wire.read_dvec3().unwrap(), DVec3::new(1.0, 64.0, 0.0));
    assert_eq!(wire.read_dvec3().unwrap(), DVec3::ZERO);
    assert_eq!(wire.read_f32().unwrap(), 45.0);
    assert_eq!(wire.read_f32().unwrap(), 0.0);
    assert_eq!(wire.read_i32().unwrap(), relative_delta.bits());
    assert!(wire.is_empty());

    // D-006: a stale request does not enqueue a correction for a successor.
    let stale = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        handle_movement(
            mover,
            ConnGen(0),
            move_wire(2.0),
            &mut executor,
            &mut NoSubscribedEvents,
        )
    };
    let FlowOutcome::Rejected(reject) = stale else {
        panic!("old generation must not move the new session")
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert!(reject.resync.is_none());
    assert_eq!(dispatcher.pending_packet_hints(), 0);
    assert_eq!(players.get(mover).unwrap().position(), committed);
}
