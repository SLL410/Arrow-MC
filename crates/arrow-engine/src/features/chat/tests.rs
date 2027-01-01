use super::{ChatInput, ChatOutcome, ChatReject, decode_chat, handle_chat};
use crate::{
    publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient},
    sdk::{
        EventSubscriptions, PlayerSnapshotSource, SdkHost, SdkSnapshot, SnapshotBuilder,
        SnapshotError,
    },
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        world::WorldState,
    },
};
use arrow_game::types::{ConnGen, EntityId, PlayerId, Rotation, Vec3d};
use arrow_protocol::{
    ClientboundPacket, NbtTag, PacketFramer, PacketReader, ProtocolState,
    packets::{chat_commands::ChatMessage, play::SystemChat},
};
use arrow_sdk::{ChatText, EventAction, HostEvent, PluginContext, PluginEntry};
use bytes::BytesMut;
use uuid::Uuid;

#[derive(Default)]
struct CaptureSink {
    frames: Vec<(PlayerId, ConnGen, Vec<u8>)>,
}

impl PublishSink for CaptureSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        for frame in frames {
            match frame {
                OutboundFrame::Critical(packet) => {
                    self.frames
                        .push((player, conn_gen, packet.as_bytes().to_vec()))
                }
                OutboundFrame::Visual(_) => panic!("chat must not be silently droppable"),
            }
        }
        EnqueueProgress {
            consumed: frames.len(),
            visual_dropped: 0,
            stop: None,
        }
    }
}

struct CancelChat;

impl PluginEntry for CancelChat {
    fn id(&self) -> &str {
        "cancel_chat"
    }

    fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
        if let HostEvent::PlayerChat(chat) = event
            && chat.message.as_str() == "cancel me"
        {
            ctx.send_message(chat.player, ChatText::new("cancelled by plugin").unwrap());
            return EventAction::Cancel;
        }
        EventAction::Continue
    }
}

fn wire_message(message: &str) -> ChatMessage {
    let raw = ChatMessage {
        message: message.into(),
        timestamp: 0,
        salt: 0,
        signature: None,
        message_count: 0,
        acknowledged: [0; 3],
        checksum: 0,
    };
    let mut payload = BytesMut::new();
    raw.encode_body(&mut payload).unwrap();
    decode_chat(
        arrow_protocol::generated::packet_ids::play::serverbound::CHAT,
        &payload,
    )
    .unwrap()
    .unwrap()
}

#[test]
fn chat_slice_broadcasts_and_honors_sdk_cancel() {
    let generation = ConnGen(1);
    let mut world = WorldState::new(8);
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    for (player, name, x) in [(PlayerId(1), "Alex", 0.0), (PlayerId(2), "Steve", 1.0)] {
        let entity_id = entities.alloc_entity_id().unwrap();
        let record = PlayerRecord::new(
            Uuid::from_u128(u128::from(player.0)),
            name.into(),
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
    let sender = players.get(PlayerId(1)).unwrap();
    let recipients = players
        .iter()
        .map(|(player, record)| Recipient {
            player,
            conn_gen: record.conn_gen(),
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        })
        .collect::<Vec<_>>();
    let mut sdk = SdkHost::new(64);
    let mut sink = CaptureSink::default();
    let no_subscribers = |_: &mut SnapshotBuilder| -> Result<(), SnapshotError> {
        panic!("no subscriber must require no snapshot")
    };
    assert!(matches!(
        handle_chat(
            ChatInput {
                sender,
                conn_gen: generation,
                offline_login: false,
                message: wire_message("online unsigned")
            },
            &mut sdk,
            &no_subscribers,
            &recipients,
            &mut sink
        ),
        ChatOutcome::Rejected(ChatReject::OnlineSessionUnsupported)
    ));
    assert!(sink.frames.is_empty());
    let ChatOutcome::Broadcast {
        sdk: delivery,
        publication,
    } = handle_chat(
        ChatInput {
            sender,
            conn_gen: generation,
            offline_login: true,
            message: wire_message("hello"),
        },
        &mut sdk,
        &no_subscribers,
        &recipients,
        &mut sink,
    )
    else {
        panic!("valid chat did not broadcast")
    };
    assert_eq!(delivery.invoked_callbacks, 0);
    let publication = publication.unwrap();
    assert_eq!(publication.queued_frames, 2);
    assert!(publication.pending.is_empty());
    assert!(publication.unavailable.is_empty());
    assert_eq!(
        sink.frames
            .iter()
            .map(|(player, _, _)| *player)
            .collect::<Vec<_>>(),
        vec![PlayerId(1), PlayerId(2)]
    );
    for (_, received_generation, wire) in &sink.frames {
        assert_eq!(*received_generation, generation);
        let mut bytes = BytesMut::from(wire.as_slice());
        let received = PacketFramer::new()
            .try_decode_frame(&mut bytes)
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        assert_eq!(received.id, SystemChat::PACKET_ID);
        let mut reader = PacketReader::new(&received.payload);
        assert_eq!(
            NbtTag::decode_network(&mut reader).unwrap(),
            NbtTag::text_literal("<Alex> hello")
        );
        assert!(!reader.read_bool().unwrap());
        assert!(reader.is_empty());
    }

    let enable_batch = sdk
        .register_static(
            Box::new(CancelChat),
            EventSubscriptions::All,
            &SdkSnapshot::empty(),
        )
        .unwrap();
    assert!(enable_batch.commands().is_empty());
    // D-008: the real read-only adapter sees genuine owner state. This
    // wire-capture test has no flushed socket counter, so count is unavailable
    // (GetPlayer would return ARROW_ERR_REFUSED, never fabricated zero).
    let unavailable_delivery = |_: PlayerId, _: ConnGen| None::<u64>;
    let snapshot = PlayerSnapshotSource::new(&players, &unavailable_delivery);
    let ChatOutcome::Cancelled(dispatch) = handle_chat(
        ChatInput {
            sender,
            conn_gen: generation,
            offline_login: true,
            message: wire_message("cancel me"),
        },
        &mut sdk,
        &snapshot,
        &recipients,
        &mut sink,
    ) else {
        panic!("actual SDK cancellation was not honored")
    };
    assert_eq!(dispatch.invoked_callbacks, 1);
    assert_eq!(dispatch.action, EventAction::Cancel);
    assert_eq!(dispatch.batches.len(), 1);
    assert_eq!(dispatch.batches[0].batch.commands().len(), 1);
    assert_eq!(
        sink.frames.len(),
        2,
        "cancelled vanilla message must not be broadcast"
    );

    let ChatOutcome::RouteCommand(command) = handle_chat(
        ChatInput {
            sender,
            conn_gen: generation,
            offline_login: true,
            message: wire_message("/gamemode creative"),
        },
        &mut sdk,
        &snapshot,
        &recipients,
        &mut sink,
    ) else {
        panic!("command prefix entered chat instead of command routing")
    };
    assert_eq!(command, "gamemode creative");
    assert_eq!(sink.frames.len(), 2);
}
