use std::{collections::BTreeMap, path::Path};

use arrow_game::change::{PlannedTx, PostEventSpec, PreEventDecision, PreEventSpec, RejectCode};
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{
    BlockPos, BlockRead, ChunkPos, ConnGen, EntityId, GameMode, ItemRead, PlayerId, Rotation, Vec3d,
};
use arrow_protocol::packets::play::{ChatCommand, SystemChat};
use arrow_protocol::types::PacketReader;
use arrow_protocol::{
    ClientboundPacket, NbtTag, PacketFramer, ProtocolState, RawPacket, ServerboundPacket,
};
use bytes::BytesMut;
use uuid::Uuid;

use super::{CommandIngress, CommandMetadata, CommandOwners};
use crate::features::mining::MiningTables;
use crate::flow::{
    FlowOutcome, FlowReadView, PostCommitDispatcher, PostEventDelivery, PostEventHook, PreEventHook,
};
use crate::official::OfficialData;
use crate::publish::{EnqueueProgress, OutboundFrame, PublishSink, Recipient};
use crate::state::{
    entity::EntityStore,
    player::{PlayerRecord, PlayerStore},
    shared::SharedStore,
    world::{Chunk, SpatialId, WorldState},
};

#[derive(Default)]
struct RecordingSink {
    frames: Vec<(PlayerId, ConnGen, OutboundFrame)>,
}

impl PublishSink for RecordingSink {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        self.frames.extend(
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

struct NoEvents;

impl PreEventHook for NoEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        PreEventDecision::Continue
    }
}

impl PostEventHook for NoEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        PostEventDelivery::NotInvoked
    }
}

struct Fixture {
    official: OfficialData,
    metadata: CommandMetadata,
    loot: MiningTables,
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
    dispatcher: PostCommitDispatcher,
    sink: RecordingSink,
    player: PlayerId,
    generation: ConnGen,
}

impl Fixture {
    fn new() -> Self {
        let official = OfficialData::load_from_env_or_root(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        )
        .expect("pinned official 26.3 data");
        let metadata = CommandMetadata::from_official(&official).unwrap();
        let loot = MiningTables::compile(&official).unwrap();
        let player = PlayerId(1);
        let generation = ConnGen(1);
        let mut world = WorldState::new(4);
        let air = official.block_state_by_name("minecraft:air").unwrap();
        world
            .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(air))
            .unwrap();
        let mut entities = EntityStore::new(EntityId(1));
        let mut players = PlayerStore::new();
        let record = PlayerRecord::new(
            Uuid::from_u128(1),
            "CmdTester".to_owned(),
            entities.alloc_entity_id().unwrap(),
            Vec3d::new(0.5, 64.0, 0.5),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            generation,
        )
        .unwrap();
        players.admit(player, record, world.spatial_mut()).unwrap();
        world.finish_startup_restore();
        Self {
            official,
            metadata,
            loot,
            world,
            players,
            entities,
            shared: SharedStore::with_config(BTreeMap::new(), [player]),
            dispatcher: PostCommitDispatcher::new(64),
            sink: RecordingSink::default(),
            player,
            generation,
        }
    }

    /// Encodes and routes a real protocol-777 unsigned command body. Check the
    /// actual framed feedback independently of the owner-state assertions.
    fn run(&mut self, line: &str) -> FlowOutcome {
        let previous = self.sink.frames.len();
        let mut payload = BytesMut::new();
        ChatCommand {
            command: line.to_owned(),
        }
        .encode(&mut payload)
        .unwrap();
        let packet = RawPacket::new(ChatCommand::PACKET_ID, payload.freeze());
        let recipient = Recipient {
            player: self.player,
            conn_gen: self.generation,
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        };
        let ingress = CommandIngress::new(&self.official, &self.metadata, &self.loot, true);
        let mut owners = CommandOwners {
            world: &mut self.world,
            players: &mut self.players,
            entities: &mut self.entities,
            shared: &mut self.shared,
            dispatcher: &mut self.dispatcher,
        };
        let result = ingress
            .run_packet(
                &packet,
                recipient,
                123,
                &mut owners,
                &mut NoEvents,
                &mut self.sink,
            )
            .unwrap()
            .expect("command recognized");
        let report = result.feedback.expect("current player feedback").unwrap();
        assert_eq!(report.queued_frames, 1);
        assert_eq!(report.dropped_visual_frames, 0);
        assert!(report.pending.is_empty() && report.unavailable.is_empty());
        assert_eq!(self.sink.frames.len(), previous + 1);
        let (player, generation, frame) = &self.sink.frames[previous];
        assert_eq!((*player, *generation), (self.player, self.generation));
        let OutboundFrame::Critical(encoded) = frame else {
            panic!("command feedback must be critical")
        };
        let mut wire = BytesMut::from(encoded.0.as_ref());
        let decoded = PacketFramer::new()
            .try_decode_frame(&mut wire)
            .unwrap()
            .unwrap();
        assert!(wire.is_empty());
        assert_eq!(decoded.id, SystemChat::PACKET_ID);
        let mut reader = PacketReader::new(decoded.payload.as_ref());
        let content = NbtTag::decode_network(&mut reader).unwrap();
        assert!(!reader.read_bool().unwrap());
        assert!(reader.is_empty());
        let expected = match &result.outcome {
            FlowOutcome::Applied(_) => "Command completed".to_owned(),
            FlowOutcome::Rejected(reject) => format!("Command rejected: {}", reject.message),
            other => panic!("unexpected command result: {other:?}"),
        };
        assert_eq!(content, NbtTag::String(expected));
        result.outcome
    }
}

#[test]
fn command_resolver_and_ingress_wire_all_six_n2_commands() {
    let mut fixture = Fixture::new();
    let player = fixture.player;
    let pos = BlockPos::new(1, 64, 1);
    let dirt = fixture
        .official
        .block_state_by_name("minecraft:dirt")
        .unwrap();
    assert!(matches!(
        fixture.run("setblock 1 64 1 minecraft:dirt"),
        FlowOutcome::Applied(_)
    ));
    assert_eq!(fixture.world.block_state(pos), Some(dirt));

    assert!(matches!(
        fixture.run("tp @s 3.25 64 3.25 90 10"),
        FlowOutcome::Applied(_)
    ));
    let record = fixture.players.get(player).unwrap();
    assert_eq!(record.position(), Vec3d::new(3.25, 64.0, 3.25));
    assert_eq!(
        record.rotation(),
        Rotation {
            yaw: 90.0,
            pitch: 10.0
        }
    );

    assert!(matches!(
        fixture.run("gamemode creative @s"),
        FlowOutcome::Applied(_)
    ));
    let record = fixture.players.get(player).unwrap();
    assert_eq!(record.mode(), GameMode::Creative);
    assert!(record.allow_flight());
    assert!(!record.flying());

    let diamond = fixture.official.item_by_name("minecraft:diamond").unwrap();
    let revision = fixture.players.get(player).unwrap().inventory().revision();
    assert!(matches!(
        fixture.run("give @s minecraft:diamond 3"),
        FlowOutcome::Applied(_)
    ));
    let inventory = fixture.players.get(player).unwrap().inventory();
    let item = inventory.slot(SlotIndex(0)).unwrap();
    assert_eq!((item.item, item.count), (diamond, 3));
    assert!(inventory.revision() > revision);

    // Fill the actual 36 storage slots; the remaining three requested items
    // must be a real owner-affine drop, not a fabricated inventory success.
    let max_stack = fixture.official.max_stack_size(diamond).unwrap();
    let capacity = u32::from(max_stack) * 36;
    assert!(matches!(
        fixture.run(&format!("give @s minecraft:diamond {capacity}")),
        FlowOutcome::Applied(_)
    ));
    let inventory = fixture.players.get(player).unwrap().inventory();
    let retained: u32 = (0..36)
        .map(SlotIndex)
        .map(|slot| {
            let stack = inventory.slot(slot).unwrap();
            assert_eq!(stack.item, diamond);
            u32::from(stack.count)
        })
        .sum();
    assert_eq!(retained, capacity);
    assert_eq!(fixture.entities.len(), 1);
    let overflow = fixture.entities.iter().next().unwrap();
    assert_eq!((overflow.stack.item, overflow.stack.count), (diamond, 3));
    assert_eq!(overflow.pickup_owner, Some(player));
    assert_eq!(overflow.pickup_delay_ticks, 0);

    let haste = fixture.official.effect_by_name("minecraft:haste").unwrap();
    assert!(matches!(
        fixture.run("effect give @s minecraft:haste 5 0"),
        FlowOutcome::Applied(_)
    ));
    let effects = fixture.players.get(player).unwrap().effects();
    assert!(effects.iter().any(|effect| effect.effect == haste
        && effect.amplifier == 0
        && effect.remaining_ticks == 100));
    assert!(matches!(
        fixture.run("effect clear @s minecraft:haste"),
        FlowOutcome::Applied(_)
    ));
    assert!(
        fixture
            .players
            .get(player)
            .unwrap()
            .effects()
            .iter()
            .all(|effect| effect.effect != haste)
    );

    assert!(matches!(
        fixture.run("clear @s minecraft:diamond"),
        FlowOutcome::Applied(_)
    ));
    let inventory = fixture.players.get(player).unwrap().inventory();
    assert!(
        (0..41)
            .map(SlotIndex)
            .all(|slot| inventory.slot(slot).is_none())
    );
    assert_eq!(fixture.entities.len(), 1);
}

#[test]
fn setblock_destroy_uses_official_loot_and_drop_position() {
    let mut fixture = Fixture::new();
    let pos = BlockPos::new(1, 64, 1);
    let stone = fixture
        .official
        .block_state_by_name("minecraft:stone")
        .unwrap();
    let dirt_item = fixture.official.item_by_name("minecraft:dirt").unwrap();
    assert!(matches!(
        fixture.run("setblock 1 64 1 minecraft:dirt"),
        FlowOutcome::Applied(_)
    ));
    assert!(fixture.entities.is_empty());
    assert!(matches!(
        fixture.run("setblock 1 64 1 minecraft:stone destroy"),
        FlowOutcome::Applied(_)
    ));
    assert_eq!(fixture.world.block_state(pos), Some(stone));
    assert_eq!(fixture.entities.len(), 1);
    let drop = fixture.entities.iter().next().unwrap();
    assert_eq!((drop.stack.item, drop.stack.count), (dirt_item, 1));
    assert_eq!(drop.pickup_delay_ticks, 10);
    assert_eq!(drop.pickup_owner, None);
    assert!((1.25..1.75).contains(&drop.pos.x));
    assert!((64.125..64.625).contains(&drop.pos.y));
    assert!((1.25..1.75).contains(&drop.pos.z));
    assert!((-0.1..0.1).contains(&drop.velocity.x));
    assert_eq!(drop.velocity.y, 0.2);
    assert!((-0.1..0.1).contains(&drop.velocity.z));
    let query = fixture.world.spatial().query_radius(drop.pos, 0.1).unwrap();
    assert!(
        query
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(drop.key) && entry.position == drop.pos)
    );

    // R-295: a real official XP-bearing block must remain present when no
    // XP-orb owner exists. State revision and actual entity count cannot move.
    let coal_ore = fixture
        .official
        .block_state_by_name("minecraft:coal_ore")
        .unwrap();
    assert!(
        fixture
            .official
            .block_drops_experience(fixture.official.block_id(coal_ore).unwrap())
    );
    assert!(matches!(
        fixture.run("setblock 1 64 1 minecraft:coal_ore"),
        FlowOutcome::Applied(_)
    ));
    let revision = fixture.world.revision();
    let result = fixture.run("setblock 1 64 1 minecraft:stone destroy");
    assert!(
        matches!(result, FlowOutcome::Rejected(ref reject) if reject.code == RejectCode::RuleViolation)
    );
    assert_eq!(fixture.world.block_state(pos), Some(coal_ore));
    assert_eq!(fixture.world.revision(), revision);
    assert_eq!(fixture.entities.len(), 1);
}
