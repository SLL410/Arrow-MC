use arrow_game::types::{EntityGen, EntityId, EntityKey, Vec3d};
use arrow_protocol::packets::display::{AddEntity, TeleportEntity};
use arrow_protocol::packets::inventory::{ContainerSetSlot, DataComponentPatch, ItemStack};
use arrow_protocol::packets::play::{BlockUpdate, PlayerPositionFlags, SystemChat};
use arrow_protocol::packets::play_ext::{
    ArrowWire26_3, METADATA_SERIALIZERS_26_3, MetadataValue, SetEntityMetadata, entity_id,
    entity_metadata_index,
};
use arrow_protocol::packets::play_s2c_combat_effects::TakeItemEntityS2C;
use arrow_protocol::{Angle, BlockPos, NbtTag, PROTOCOL_VERSION, PacketReader, RawPacket};
use bytes::BytesMut;
use glam::DVec3;
use uuid::Uuid;

use crate::state::world::{SpatialCellGrid, SpatialEntry, SpatialId};

use super::*;

#[derive(Default)]
struct RecordingSink {
    calls: Vec<(PlayerId, ConnGen, Vec<OutboundFrame>)>,
    block_after_visual: Option<PlayerId>,
}

impl PublishSink for RecordingSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        self.calls.push((player, conn_gen, frames.to_vec()));
        if self.block_after_visual == Some(player) {
            assert!(matches!(frames.first(), Some(OutboundFrame::Visual(_))));
            assert!(matches!(frames.get(1), Some(OutboundFrame::Critical(_))));
            EnqueueProgress {
                consumed: 1,
                visual_dropped: 1,
                stop: Some(DeliveryStop::Backpressure),
            }
        } else {
            EnqueueProgress {
                consumed: frames.len(),
                visual_dropped: 0,
                stop: None,
            }
        }
    }
}

struct TestRecipients(BTreeMap<PlayerId, Recipient>);
impl RecipientRead for TestRecipients {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        self.0.get(&player).copied()
    }
}

fn recipient(id: u64, threshold: Option<usize>) -> Recipient {
    Recipient {
        player: PlayerId(id),
        conn_gen: ConnGen(id + 1),
        compression_threshold: threshold,
        protocol_state: ProtocolState::Play,
    }
}

fn decode_frame(frame: &OutboundFrame, threshold: Option<usize>) -> RawPacket {
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(threshold);
    let mut bytes = BytesMut::from(frame.packet().as_bytes());
    let raw = framer
        .try_decode_frame(&mut bytes)
        .expect("valid wire framing")
        .expect("complete wire frame");
    assert!(
        bytes.is_empty(),
        "one distinct frame, no appended packet blob"
    );
    raw
}

fn stack(count: i32) -> ItemStack {
    // Pinned official 26.3 item registry, minecraft:stone = 1.
    ItemStack::Present {
        count,
        item_id: 1,
        patch: DataComponentPatch::default(),
    }
}

#[test]
fn movement_publish_queries_128_block_spatial_neighbors_and_shares_encoded_bytes() {
    let center = Vec3d::new(0.0, 64.0, 0.0);
    let subject = PlayerId(50);
    let mut grid = SpatialCellGrid::new();
    let mut read = TestRecipients(BTreeMap::new());
    for (id, position, threshold) in [
        (50, center, None),
        (9, Vec3d::new(128.0, 64.0, 0.0), Some(0)),
        (3, Vec3d::new(0.0, 74.0, 0.0), None),
        (2, Vec3d::new(-12.0, 64.0, 0.0), Some(0)),
        (100, Vec3d::new(128.5, 64.0, 0.0), Some(0)),
        (101, Vec3d::new(0.0, 193.0, 0.0), None),
    ] {
        grid.insert(SpatialEntry {
            id: SpatialId::Player(PlayerId(id)),
            position,
        })
        .expect("valid real index entry");
        read.0.insert(PlayerId(id), recipient(id, threshold));
    }
    grid.insert(SpatialEntry {
        id: SpatialId::Player(PlayerId(4)),
        position: Vec3d::new(2.0, 64.0, 0.0),
    })
    .expect("indexed player without active recipient");
    grid.insert(SpatialEntry {
        id: SpatialId::Entity(EntityKey {
            id: EntityId(1),
            r#gen: EntityGen(0),
        }),
        position: center,
    })
    .expect("non-player candidate");
    for id in 200..250 {
        grid.insert(SpatialEntry {
            id: SpatialId::Player(PlayerId(id)),
            position: Vec3d::new(10_000.0 + id as f64, 64.0, 0.0),
        })
        .expect("unrelated indexed player");
        read.0.insert(PlayerId(id), recipient(id, None));
    }
    let packet = TeleportEntity {
        entity_id: 44,
        position: DVec3::new(0.0, 64.0, 0.0),
        delta_movement: DVec3::ZERO,
        yaw: 30.0,
        pitch: 0.0,
        flags: PlayerPositionFlags::empty(),
        on_ground: true,
    };
    let mut sink = RecordingSink::default();
    let report = publish_movement(&mut sink, &grid, &read, subject, center, &packet)
        .expect("actual indexed publication");
    assert_eq!(
        sink.calls.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        vec![PlayerId(2), PlayerId(3), PlayerId(9)]
    );
    assert_eq!(report.queued_frames, 3);
    assert_eq!(report.unavailable, vec![PlayerId(4)]);
    assert!(report.pending.is_empty());
    let stats = report.spatial.expect("actual spatial query counters");
    assert_eq!(stats.matched_entries, 6);
    assert!(
        stats.examined_entries < 20,
        "distant players were not scanned: {stats:?}"
    );
    let first = &sink.calls[0].2[0];
    let second = &sink.calls[1].2[0];
    let third = &sink.calls[2].2[0];
    assert!(matches!(first, OutboundFrame::Critical(_)));
    assert_eq!(
        first.packet().0.as_ptr(),
        third.packet().0.as_ptr(),
        "same profile shares exact Bytes allocation"
    );
    assert_ne!(first.packet().as_bytes(), second.packet().as_bytes());
    let one = decode_frame(first, Some(0));
    let two = decode_frame(second, None);
    assert_eq!(one.id, 128, "official 777 teleport_entity");
    assert_eq!(one, two, "different compression profiles carry same packet");
}

#[test]
fn publish_keeps_critical_and_visual_frames_separate_in_deterministic_order() {
    let recipients = [recipient(9, None), recipient(2, None)];
    let packet = TakeItemEntityS2C {
        item_id: 44,
        player_id: 12,
        amount: 2,
    };
    let remaining = stack(8);
    let mut sink = RecordingSink {
        block_after_visual: Some(PlayerId(2)),
        ..Default::default()
    };
    let mut report = publish_drop_pickup(
        &mut sink,
        &recipients,
        &packet,
        PickupAfter::Remaining(&remaining),
    )
    .expect("real pickup publication");
    assert_eq!(
        sink.calls.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        vec![PlayerId(2), PlayerId(9)]
    );
    for (_, _, frames) in &sink.calls {
        assert_eq!(frames.len(), 2);
        assert!(matches!(frames[0], OutboundFrame::Visual(_)));
        assert!(matches!(frames[1], OutboundFrame::Critical(_)));
        assert_eq!(decode_frame(&frames[0], None).id, 127);
        assert_eq!(decode_frame(&frames[1], None).id, 101);
    }
    assert_eq!(report.queued_frames, 2);
    assert_eq!(report.dropped_visual_frames, 1);
    assert_eq!(report.pending.len(), 1);
    let pending = report.pending.pop().expect("unqueued critical retained");
    assert_eq!(pending.recipient, recipients[1]);
    assert_eq!(pending.reason, DeliveryStop::Backpressure);
    assert_eq!(pending.frames, vec![sink.calls[0].2[1].clone()]);
    sink.block_after_visual = None;
    let retry = retry_pending(&mut sink, pending);
    assert_eq!(retry.queued_frames, 1);
    assert!(retry.pending.is_empty());
    assert_eq!(sink.calls[2].0, PlayerId(2));
    assert_eq!(sink.calls[2].1, recipients[1].conn_gen);
    assert_eq!(sink.calls[2].2, vec![sink.calls[0].2[1].clone()]);
}

#[test]
fn block_inventory_entity_and_chat_publishers_encode_valid_protocol_777_frames() {
    assert_eq!(PROTOCOL_VERSION, 777);
    let target = [recipient(2, Some(32))];
    let mut sink = RecordingSink::default();
    let block = BlockUpdate {
        pos: BlockPos::new(-15, 64, 31),
        block_state_id: 1,
    };
    let inventory = ContainerSetSlot {
        container_id: 0,
        state_id: 7,
        slot: 36,
        item: stack(5),
    };
    let spawn = AddEntity {
        entity_id: 42,
        entity_uuid: Uuid::from_u128(1),
        entity_type: entity_id::ITEM,
        position: DVec3::new(-15.5, 64.0, 31.0),
        velocity: DVec3::ZERO,
        pitch: Angle(0),
        yaw: Angle(0),
        head_yaw: Angle(0),
        data: 0,
    };
    let drop_stack = stack(5);
    let chat = SystemChat {
        content: NbtTag::String("Arrow-MC".into()),
        overlay: false,
    };
    for report in [
        publish_block_update(&mut sink, &target, &block).expect("block"),
        publish_inventory_slot(&mut sink, &target, &inventory).expect("inventory"),
        publish_drop_spawn(&mut sink, &target, &spawn, &drop_stack)
            .expect("drop spawn and actual item metadata"),
        publish_system_chat(&mut sink, &target, &chat).expect("chat"),
    ] {
        assert!(report.pending.is_empty());
        assert_eq!(report.dropped_visual_frames, 0);
    }
    let raw: Vec<_> = sink
        .calls
        .iter()
        .flat_map(|(_, _, frames)| frames.iter())
        .map(|frame| {
            assert!(matches!(frame, OutboundFrame::Critical(_)));
            decode_frame(frame, Some(32))
        })
        .collect();
    // Exact independently inspected generated/reports/packets.json IDs for 26.3.
    assert_eq!(
        raw.iter().map(|frame| frame.id).collect::<Vec<_>>(),
        vec![8, 20, 1, 101, 124]
    );
    let mut reader = PacketReader::new(&raw[0].payload);
    assert_eq!(
        BlockUpdate::decode(&mut reader).expect("block payload"),
        block
    );
    assert_eq!(reader.remaining(), 0);
    let mut reader = PacketReader::new(&raw[1].payload);
    assert_eq!(
        ContainerSetSlot::decode_body(&mut reader).expect("inventory payload"),
        inventory
    );
    assert_eq!(reader.remaining(), 0);
    let mut reader = PacketReader::new(&raw[2].payload);
    assert_eq!(reader.read_varint().expect("entity ID"), spawn.entity_id);
    assert_eq!(reader.read_uuid().expect("UUID"), spawn.entity_uuid);
    assert_eq!(reader.read_varint().expect("entity type"), 72);
    assert_eq!(reader.read_dvec3().expect("position"), spawn.position);
    assert_eq!(reader.read_lp_vec3().expect("velocity"), spawn.velocity);
    assert_eq!(reader.read_angle().expect("pitch"), spawn.pitch);
    assert_eq!(reader.read_angle().expect("yaw"), spawn.yaw);
    assert_eq!(reader.read_angle().expect("head yaw"), spawn.head_yaw);
    assert_eq!(reader.read_varint().expect("data"), spawn.data);
    assert_eq!(reader.remaining(), 0);
    let metadata = SetEntityMetadata::decode_payload(
        &ArrowWire26_3,
        METADATA_SERIALIZERS_26_3,
        &raw[3].payload,
    )
    .expect("item metadata payload");
    assert_eq!(metadata.entity_id, spawn.entity_id);
    assert_eq!(
        metadata
            .metadata
            .entries()
            .get(&entity_metadata_index::ITEM_ENTITY_STACK),
        Some(&MetadataValue::Slot(drop_stack))
    );
    let mut reader = PacketReader::new(&raw[4].payload);
    assert_eq!(
        NbtTag::decode_network(&mut reader).expect("chat component"),
        chat.content
    );
    assert_eq!(reader.read_bool().expect("overlay"), chat.overlay);
    assert_eq!(reader.remaining(), 0);
}
