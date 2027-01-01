//! Observable §9.1/§9.2 performance invariants on the real public owners.
//! Pointer reuse is a retained-buffer witness, not an encode-call counter.
//! Empty-drain behavior and idle state stability are not a timing benchmark
//! or direct instrumentation of the scheduler's internal visit count.

use std::{collections::BTreeMap, ptr, sync::Arc};

use arrow_engine::{
    net::{ConnId, InboundPacket, InboxConfig, InboxMetrics, InboxScheduler, OverloadAction},
    publish::{
        EnqueueProgress, OutboundFrame, PublishReport, PublishSink, Recipient, RecipientRead,
        publish_drop_spawn, publish_entity_move, publish_movement,
    },
    state::world::{
        Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME, SpatialCellGrid, SpatialEntry,
        SpatialId, WorldState,
    },
};
use arrow_game::types::{BlockStateId, ChunkPos, ConnGen, PlayerId, Vec3d};
use arrow_protocol::{
    Angle, ClientboundPacket, PacketFramer, PacketReader, ProtocolState, RawPacket,
    ServerboundPacket,
    packets::{
        display::{AddEntity, TeleportEntity},
        inventory::{DataComponentPatch, ItemStack},
        play::{MovePlayerFlags, MovePlayerPos, PlayerPositionFlags},
        play_ext::{
            ArrowWire26_3, METADATA_SERIALIZERS_26_3, MetadataValue, SET_ENTITY_DATA_ID,
            SetEntityMetadata, entity_id, entity_metadata_index,
        },
    },
};
use bytes::BytesMut;
use glam::DVec3;
use uuid::Uuid;

use super::common::shared_official_data;

/// The requested recording endpoint consumes and retains the actual frames
/// supplied by the public publisher. It measures this boundary only, never
/// fabricates a transport flush, timing sample, codec or gameplay receipt.
#[derive(Default)]
struct FrameRecorder {
    frames: Vec<(PlayerId, OutboundFrame)>,
    generations: Vec<ConnGen>,
}

impl PublishSink for FrameRecorder {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        let before = self.frames.len();
        for frame in frames {
            self.frames.push((player, frame.clone()));
            self.generations.push(conn_gen);
        }
        EnqueueProgress {
            consumed: self.frames.len() - before,
            visual_dropped: 0,
            stop: None,
        }
    }
}

struct Recipients(BTreeMap<PlayerId, Recipient>);
impl RecipientRead for Recipients {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        self.0.get(&player).copied()
    }
}

fn assert_report(report: &PublishReport, viewers: usize, frames_per_viewer: usize) {
    assert_eq!(report.queued_frames, viewers * frames_per_viewer);
    assert_eq!(report.dropped_visual_frames, 0);
    assert!(report.pending.is_empty() && report.unavailable.is_empty());
}

fn decode_frame(frame: &OutboundFrame, profile: Option<usize>) -> RawPacket {
    assert!(matches!(frame, OutboundFrame::Critical(_)));
    // These selected packets are smaller than 256 bytes. For threshold 1
    // the actual protocol frame must instead carry a positive compressed
    // data length. Both cases are checked, not inferred from profile names.
    if let Some(threshold) = profile {
        let mut header = PacketReader::new(frame.packet().as_bytes());
        assert!(header.read_varint().unwrap() > 0);
        let data_length = header.read_varint().unwrap();
        match threshold {
            256 => assert_eq!(data_length, 0, "actual below-threshold framing"),
            1 => assert!(data_length > 0, "actual compressed framing"),
            _ => panic!("unexpected framing profile in this contract"),
        }
    }
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(profile);
    let mut wire = BytesMut::from(frame.packet().as_bytes());
    let decoded = framer
        .try_decode_frame(&mut wire)
        .unwrap()
        .expect("actual complete wire frame");
    assert!(wire.is_empty());
    decoded
}

/// Assert one retained byte allocation *per frame position and profile*,
/// including both separate critical frames of a drop spawn. All captured
/// clones remain alive during comparisons, preventing pointer-reuse artifacts.
fn assert_frame_groups(
    sink: &FrameRecorder,
    recipients: &[Recipient],
    frames_per_viewer: usize,
) -> Vec<RawPacket> {
    let mut ordered = recipients.to_vec();
    ordered.sort_unstable_by_key(|r| r.player);
    assert_eq!(sink.frames.len(), ordered.len() * frames_per_viewer);
    assert_eq!(sink.generations.len(), sink.frames.len());
    let mut first = BTreeMap::<(Option<usize>, usize), &OutboundFrame>::new();
    for (index, (id, frame)) in sink.frames.iter().enumerate() {
        let recipient = ordered[index / frames_per_viewer];
        assert_eq!(*id, recipient.player, "actual deterministic delivery order");
        assert_eq!(sink.generations[index], recipient.conn_gen);
        assert!(matches!(frame, OutboundFrame::Critical(_)));
        let bytes = frame.packet().as_bytes();
        assert!(!bytes.is_empty());
        let key = (recipient.compression_threshold, index % frames_per_viewer);
        let representative = first.entry(key).or_insert(frame);
        let prior = representative.packet().as_bytes();
        assert!(
            ptr::eq(bytes.as_ptr(), prior.as_ptr()),
            "same frame/profile must share retained allocation"
        );
        assert_eq!(bytes.len(), prior.len());
        assert_eq!(bytes, prior);
    }

    let mut decoded = Vec::with_capacity(frames_per_viewer);
    for ordinal in 0..frames_per_viewer {
        let mut group = first.iter().filter(|((_, i), _)| *i == ordinal);
        let ((profile, _), frame) = group.next().expect("actual profile representative");
        let raw = decode_frame(frame, *profile);
        for ((other_profile, _), other) in group {
            assert_ne!(profile, other_profile);
            assert!(
                !ptr::eq(
                    frame.packet().as_bytes().as_ptr(),
                    other.packet().as_bytes().as_ptr()
                ),
                "different nonempty live profile frames cannot alias"
            );
            assert_ne!(
                frame.packet().as_bytes(),
                other.packet().as_bytes(),
                "different actual negotiated framing"
            );
            assert_eq!(
                decode_frame(other, *other_profile),
                raw,
                "same raw packet across framing profiles"
            );
        }
        decoded.push(raw);
    }
    decoded
}

fn assert_teleport(raw: &RawPacket, packet: &TeleportEntity) {
    assert_eq!(raw.id, TeleportEntity::PACKET_ID);
    let mut r = PacketReader::new(&raw.payload);
    assert_eq!(r.read_varint().unwrap(), packet.entity_id);
    assert_eq!(r.read_dvec3().unwrap(), packet.position);
    assert_eq!(r.read_dvec3().unwrap(), packet.delta_movement);
    assert_eq!(r.read_f32().unwrap(), packet.yaw);
    assert_eq!(r.read_f32().unwrap(), packet.pitch);
    assert_eq!(r.read_i32().unwrap(), packet.flags.bits());
    assert_eq!(r.read_bool().unwrap(), packet.on_ground);
    assert!(r.is_empty());
}

fn assert_drop_spawn(raw: &[RawPacket], spawn: &AddEntity, stack: &ItemStack) {
    assert_eq!(raw.len(), 2);
    assert_eq!(raw[0].id, AddEntity::PACKET_ID);
    let mut r = PacketReader::new(&raw[0].payload);
    assert_eq!(r.read_varint().unwrap(), spawn.entity_id);
    assert_eq!(r.read_uuid().unwrap(), spawn.entity_uuid);
    assert_eq!(r.read_varint().unwrap(), spawn.entity_type);
    assert_eq!(r.read_dvec3().unwrap(), spawn.position);
    assert_eq!(r.read_lp_vec3().unwrap(), spawn.velocity);
    assert_eq!(r.read_angle().unwrap(), spawn.pitch);
    assert_eq!(r.read_angle().unwrap(), spawn.yaw);
    assert_eq!(r.read_angle().unwrap(), spawn.head_yaw);
    assert_eq!(r.read_varint().unwrap(), spawn.data);
    assert!(r.is_empty());
    assert_eq!(raw[1].id, SET_ENTITY_DATA_ID);
    let metadata = SetEntityMetadata::decode_payload(
        &ArrowWire26_3,
        METADATA_SERIALIZERS_26_3,
        &raw[1].payload,
    )
    .unwrap();
    assert_eq!(metadata.entity_id, spawn.entity_id);
    assert_eq!(
        metadata
            .metadata
            .entries()
            .get(&entity_metadata_index::ITEM_ENTITY_STACK),
        Some(&MetadataValue::Slot(stack.clone()))
    );
}

#[test]
fn t2_shared_frame_pointer_reuse_across_identical_profiles() {
    let official = shared_official_data();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let stack = ItemStack::Present {
        count: 3,
        item_id: i32::try_from(stone.0).unwrap(),
        patch: DataComponentPatch::default(),
    };
    let subject = PlayerId(100);
    let center = Vec3d::new(0.0, 64.0, 0.0);
    let movement = TeleportEntity {
        entity_id: 80,
        position: DVec3::new(0.0, 64.0, 0.0),
        delta_movement: DVec3::new(0.125, -0.0392, 0.25),
        yaw: 15.0,
        pitch: -2.0,
        flags: PlayerPositionFlags::empty(),
        on_ground: false,
    };
    let spawn = AddEntity {
        entity_id: 81,
        entity_uuid: Uuid::new_v4(),
        entity_type: entity_id::ITEM,
        position: DVec3::new(1.0, 64.25, 1.0),
        velocity: DVec3::ZERO,
        pitch: Angle(0),
        yaw: Angle(0),
        head_yaw: Angle(0),
        data: 0,
    };
    let mut spatial = SpatialCellGrid::new();
    spatial
        .insert(SpatialEntry {
            id: SpatialId::Player(subject),
            position: center,
        })
        .unwrap();
    for id in 1_u64..=32 {
        spatial
            .insert(SpatialEntry {
                id: SpatialId::Player(PlayerId(id)),
                position: Vec3d::new(f64::from(u32::try_from(id).unwrap()), 64.0, 1.0),
            })
            .unwrap();
    }

    // Some(256) exercises below-threshold framing; Some(1) additionally
    // forces genuine compression for the same 24 viewers and same packets.
    for threshold in [256, 1] {
        let recipients = (1_u64..=32)
            .map(|id| Recipient {
                player: PlayerId(id),
                conn_gen: ConnGen(id + 100),
                compression_threshold: (id <= 24).then_some(threshold),
                protocol_state: ProtocolState::Play,
            })
            .collect::<Vec<_>>();
        let read = Recipients(recipients.iter().map(|&r| (r.player, r)).collect());

        let mut sink = FrameRecorder::default();
        let report =
            publish_movement(&mut sink, &spatial, &read, subject, center, &movement).unwrap();
        assert_report(&report, 32, 1);
        let stats = report.spatial.expect("real spatial query witness");
        assert_eq!(stats.matched_entries, 33); // subject excluded from recipients
        assert!(stats.examined_entries >= stats.matched_entries);
        assert_teleport(&assert_frame_groups(&sink, &recipients, 1)[0], &movement);

        // The direct single-profile fast path is distinct from the mixed
        // spatial call, and uses the identical actual wire packet.
        let mut sink = FrameRecorder::default();
        let report = publish_entity_move(&mut sink, &recipients[..24], &movement).unwrap();
        assert_report(&report, 24, 1);
        assert_teleport(
            &assert_frame_groups(&sink, &recipients[..24], 1)[0],
            &movement,
        );

        // Spawn and stack-metadata are two distinct critical frames, each
        // shared per profile. Reverse order also exercises generic sorting.
        let mut unsorted = recipients.clone();
        unsorted.reverse();
        let mut sink = FrameRecorder::default();
        let report = publish_drop_spawn(&mut sink, &unsorted, &spawn, &stack).unwrap();
        assert_report(&report, 32, 2);
        assert_drop_spawn(&assert_frame_groups(&sink, &recipients, 2), &spawn, &stack);
    }
}

#[test]
fn t2_idle_tick_inbox_o1_scaling_10_100_300_connections() {
    let official = shared_official_data();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let config = InboxConfig {
        capacity_per_connection: 2,
        max_per_conn_per_tick: 1,
        max_global_per_tick: 1,
    };
    for scale in [10_u64, 100, 300] {
        let mut inbox = InboxScheduler::new(config);
        let mut world = WorldState::new(4);
        for id in (1..=scale).rev() {
            assert!(inbox.register(ConnId(id)));
            world
                .spatial_mut()
                .insert(SpatialEntry {
                    id: SpatialId::Player(PlayerId(id)),
                    position: Vec3d::new(f64::from(u32::try_from(id).unwrap()), 64.0, 0.0),
                })
                .unwrap();
        }

        // Pin the actual supplied Arc allocations outside the world. This
        // independently detects a changed live section pointer even if the
        // public per-tick CoW metric were incorrectly left at zero.
        let air = Arc::clone(world.shared_air_section());
        let mut blocks = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
        blocks[0] = stone;
        let mixed = Arc::new(ChunkSection::from_blocks(blocks));
        let mut sections = vec![Arc::clone(&air); SECTION_COUNT];
        sections[7] = mixed;
        let pinned = [
            (ChunkPos::new(0, 0), vec![Arc::clone(&air); SECTION_COUNT]),
            (ChunkPos::new(1, 0), sections),
        ];
        for (pos, sections) in &pinned {
            world
                .insert_chunk(
                    *pos,
                    Chunk::new(sections.clone().into_boxed_slice(), BTreeMap::new()).unwrap(),
                )
                .unwrap();
        }
        let revision = world.revision();
        let chunk_revisions = pinned
            .iter()
            .map(|(pos, _)| world.chunk(*pos).unwrap().revision())
            .collect::<Vec<_>>();
        let index_before = world
            .spatial()
            .query_radius(Vec3d::new(0.0, 64.0, 0.0), 512.0)
            .unwrap();
        assert_eq!(index_before.entries.len(), usize::try_from(scale).unwrap());
        let indexed = index_before
            .entries
            .iter()
            .map(|entry| (entry.id, entry.position))
            .collect::<Vec<_>>();

        for id in 1..=scale {
            assert_eq!(
                inbox.remaining_capacity(ConnId(id)),
                Some(config.capacity_per_connection)
            );
        }

        // Prescribed 20 idle drains at each membership size. These assertions
        // exercise the real public no-work behavior; there is no measured
        // runtime threshold nor a public count of internal inbox visits.
        for tick in 1..=20 {
            world.begin_tick();
            assert!(
                inbox.drain_tick(tick).is_empty(),
                "idle scale={scale} tick={tick}"
            );
            assert_eq!(inbox.metrics(), &InboxMetrics::default());
            assert_eq!(world.revision(), revision);
            assert_eq!(world.metrics().sections_cloned_tick, 0);
            assert_eq!(world.metrics().blocks_changed_tick, 0);
            assert_eq!(world.metrics().pending_bg_jobs, 0);
            for ((pos, expected_sections), expected_revision) in pinned.iter().zip(&chunk_revisions)
            {
                let chunk = world.chunk(*pos).unwrap();
                assert_eq!(chunk.revision(), *expected_revision);
                for (index, expected) in expected_sections.iter().enumerate() {
                    assert!(
                        ptr::eq(chunk.section(index).unwrap(), expected.as_ref()),
                        "actual pinned section replaced at scale={scale} tick={tick} chunk={pos:?} index={index}"
                    );
                }
            }
        }
        let index_after = world
            .spatial()
            .query_radius(Vec3d::new(0.0, 64.0, 0.0), 512.0)
            .unwrap();
        assert_eq!(
            index_after
                .entries
                .iter()
                .map(|entry| (entry.id, entry.position))
                .collect::<Vec<_>>(),
            indexed
        );
        assert_eq!(
            world.loaded_chunk_positions(),
            [ChunkPos::new(0, 0), ChunkPos::new(1, 0)]
        );
        assert!(world.dirty_chunk_deltas().is_empty());
        for id in 1..=scale {
            assert_eq!(
                inbox.remaining_capacity(ConnId(id)),
                Some(config.capacity_per_connection)
            );
        }

        if scale == 300 {
            // A real typed player movement packet wakes one of the 300
            // registered idle inboxes. Its one-tick measured wait is a
            // positive metric control; it is not a deferred packet.
            let active = ConnId(300);
            let movement = MovePlayerPos {
                position: DVec3::new(300.25, 64.0, 0.0),
                flags: MovePlayerFlags::ON_GROUND,
            };
            let mut payload = BytesMut::new();
            movement.encode(&mut payload).unwrap();
            let input = InboundPacket {
                arrival_tick: 20,
                packet: RawPacket::new(MovePlayerPos::PACKET_ID, payload.freeze()),
            };
            inbox
                .enqueue(active, input.clone(), OverloadAction::DeferToNextTick)
                .unwrap();
            assert_eq!(inbox.remaining_capacity(active), Some(1));
            assert_eq!(inbox.drain_tick(21), vec![(active, input)]);
            assert_eq!(inbox.remaining_capacity(active), Some(2));
            let metrics = inbox.metrics();
            assert_eq!(
                (
                    metrics.deferred_count,
                    metrics.rejected_count,
                    metrics.kicked_flood_count
                ),
                (0, 0, 0)
            );
            assert_eq!((metrics.max_wait_ticks, metrics.p99_wait_ticks), (1, 1));
            assert!(inbox.drain_tick(22).is_empty());
            assert_eq!(
                (
                    inbox.metrics().max_wait_ticks,
                    inbox.metrics().p99_wait_ticks
                ),
                (1, 0)
            );
            assert_eq!(
                (
                    inbox.metrics().deferred_count,
                    inbox.metrics().rejected_count
                ),
                (0, 0)
            );
        }
    }
}
