use arrow_game::item::{InventoryRead, run_inventory_contract};
use arrow_game::types::{ConnGen, EntityId, InventoryRev, PlayerId, Rotation, Vec3d};
use uuid::Uuid;

use super::player::{PlayerRecord, PlayerStore};
use super::world::SpatialCellGrid;

#[test]
fn engine_inventory_obeys_shared_inventory_contract() {
    let id = PlayerId(1);
    let mut players = PlayerStore::new();
    let mut spatial = SpatialCellGrid::new();
    let mut entities = EntityStore::new(EntityId(1));
    let wire_id = entities.alloc_entity_id().expect("actual shared wire ID");
    let record = PlayerRecord::new(
        Uuid::from_u128(1),
        "ContractPlayer".into(),
        wire_id,
        Vec3d::new(0.0, 64.0, 0.0),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        ConnGen(1),
    )
    .expect("valid admitted identity");
    players
        .admit(id, record, &mut spatial)
        .expect("admit into actual store");
    run_inventory_contract(
        players
            .contract_inventory(id)
            .expect("actual owner's inventory"),
    );
    let inventory = players.get(id).expect("same admitted player").inventory();
    assert!(inventory.revision() > InventoryRev(0));
    assert!(inventory.snapshot_slots().iter().all(Option::is_none));
}

// The same production flow executor commits both structural owner scenarios;
// absent event specifications must not unexpectedly invoke a subscriber.
use super::entity::EntityStore;
use super::shared::SharedStore;
use super::world::{Chunk, SpatialId, WorldState};
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher, PostEventDelivery,
    PostEventHook, PreEventHook,
};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
    Precondition, Reject, StateOp,
};
use arrow_game::item::ItemStack;
use arrow_game::types::{BlockStateId, ChunkPos, EntityKey, ItemId, PlayerRead};

struct NoUnexpectedEvents;

impl PreEventHook for NoUnexpectedEvents {
    fn pre_event(
        &mut self,
        _event: &PreEventSpec,
        _plan: Option<&PlannedTx>,
        _view: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("no pre-event specified by this structural owner test");
    }
}
impl PostEventHook for NoUnexpectedEvents {
    fn post_event(&mut self, _event: &PostEventSpec, _view: FlowReadView<'_>) -> PostEventDelivery {
        panic!("no post-event specified by this structural owner test");
    }
}

fn run_plan(
    world: &mut WorldState,
    players: &mut PlayerStore,
    entities: &mut EntityStore,
    shared: &mut SharedStore,
    dispatcher: &mut PostCommitDispatcher,
    plan: Result<PlannedTx, Reject>,
) -> FlowOutcome {
    let mut executor = CommitExecutor::new(world, players, entities, shared, dispatcher);
    FlowRunner::run(&mut executor, plan, &mut NoUnexpectedEvents)
}

#[test]
fn entity_store_rejects_stale_generation_after_despawn() {
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .expect("actual chunk");
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    let pos = Vec3d::new(1.0, 64.0, 1.0);

    let spawn = || {
        let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
        plan.push(StateOp::SpawnItemDrop {
            position: pos,
            velocity: Vec3d::new(0.0, 0.0, 0.0),
            item: ItemStack::new(ItemId(1), 2),
            pickup_delay_ticks: 10,
            pickup_owner: None,
        })
        .expect("spawn plan");
        Ok(plan.build())
    };
    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            spawn()
        ),
        FlowOutcome::Applied(_)
    ));
    let original = entities.iter().next().expect("actual spawned entity").key;
    assert!(
        world
            .spatial()
            .query_radius(pos, 0.0)
            .expect("spatial query")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Entity(original))
    );

    let despawn = |key: EntityKey| {
        let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
        plan.require(Precondition::EntityAlive { entity: key });
        plan.push(StateOp::DespawnEntity { entity: key })
            .expect("despawn plan");
        Ok(plan.build())
    };
    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            despawn(original)
        ),
        FlowOutcome::Applied(_)
    ));
    assert!(!entities.is_alive(original));
    assert!(
        !world
            .spatial()
            .query_radius(pos, 0.0)
            .expect("spatial query")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Entity(original))
    );
    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            spawn()
        ),
        FlowOutcome::Applied(_)
    ));
    let replacement = entities.iter().next().expect("reused allocation").key;
    assert_eq!(replacement.id, original.id);
    assert_ne!(replacement.r#gen, original.r#gen);

    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            despawn(original)
        ),
        FlowOutcome::Rejected(_)
    ));
    assert!(!entities.is_alive(original));
    assert!(entities.is_alive(replacement));
    assert_eq!(
        entities
            .get(replacement)
            .expect("live replacement")
            .stack
            .count,
        2
    );
    assert!(
        world
            .spatial()
            .query_radius(pos, 0.0)
            .expect("spatial query")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Entity(replacement))
    );
}

#[test]
fn player_store_isolated_single_owner_updates_and_reads() {
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .expect("actual chunk");
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    let a = PlayerId(1);
    let b = PlayerId(2);
    let rot = Rotation {
        yaw: 0.0,
        pitch: 0.0,
    };
    let a_start = Vec3d::new(0.0, 64.0, 0.0);
    let b_start = Vec3d::new(3.0, 64.0, 3.0);
    for (id, uuid, name, pos) in [
        (a, Uuid::from_u128(1), "First", a_start),
        (b, Uuid::from_u128(2), "Second", b_start),
    ] {
        let entity_id = entities.alloc_entity_id().expect("actual shared wire ID");
        let record = PlayerRecord::new(uuid, name.into(), entity_id, pos, rot, ConnGen(1))
            .expect("valid record");
        players
            .admit(id, record, world.spatial_mut())
            .expect("admitted actual player");
    }

    let destination = Vec3d::new(2.0, 64.0, 2.0);
    let next_rot = Rotation {
        yaw: 30.0,
        pitch: 15.0,
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs {
        player: a,
        expected: ConnGen(1),
    });
    plan.require(Precondition::InventoryRevIs {
        player: a,
        expected: InventoryRev(0),
    });
    plan.push(StateOp::SetPlayerPosition {
        player: a,
        position: destination,
        rotation: next_rot,
        on_ground: Some(true),
    })
    .expect("move plan");
    plan.push(StateOp::SetPlayerSlot {
        player: a,
        slot: arrow_game::item::SlotIndex(0),
        item: Some(ItemStack::new(ItemId(1), 5)),
    })
    .expect("inventory plan");
    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            Ok(plan.build())
        ),
        FlowOutcome::Applied(_)
    ));

    assert_eq!(players.player_position(a), Some(destination));
    assert_eq!(players.player_rotation(a), Some(next_rot));
    assert!(players.get(a).expect("actual player").on_ground());
    assert_eq!(
        players
            .get(a)
            .expect("actual player")
            .inventory()
            .held_item()
            .expect("actual stack")
            .count,
        5
    );
    assert_eq!(
        players
            .get(a)
            .expect("actual player")
            .inventory()
            .revision(),
        InventoryRev(1)
    );
    assert_eq!(players.get(a).expect("actual player").menu_state_id(), 1);
    assert_eq!(players.player_position(b), Some(b_start));
    assert_eq!(players.player_rotation(b), Some(rot));
    assert_eq!(
        players
            .get(b)
            .expect("untouched player")
            .inventory()
            .revision(),
        InventoryRev(0)
    );
    assert_eq!(players.get(b).expect("untouched player").menu_state_id(), 0);
    assert_eq!(players.by_name("FIRST").map(|(id, _)| id), Some(a));
    assert!(
        world
            .spatial()
            .query_radius(destination, 0.0)
            .expect("actual index")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Player(a))
    );
    assert!(
        !world
            .spatial()
            .query_radius(a_start, 0.0)
            .expect("actual index")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Player(a))
    );
    assert!(
        world
            .spatial()
            .query_radius(b_start, 0.0)
            .expect("actual index")
            .entries
            .iter()
            .any(|e| e.id == SpatialId::Player(b))
    );
}

#[test]
fn player_restore_from_record_preserves_state_and_monotonic_save_gen() {
    use crate::persist::{PERSIST_SCHEMA_VERSION, PlayerSaveRecord, SavedEffect};
    use arrow_game::types::{GameMode, MobEffectId, SaveGen};
    use std::collections::BTreeMap;

    let uuid = Uuid::from_u128(0x1234);
    let id = PlayerId(17);
    let connection = ConnGen(9);
    let pos = Vec3d::new(11.5, 68.0, -3.25);
    let rot = Rotation {
        yaw: 45.0,
        pitch: -10.0,
    };
    let mut held = ItemStack::new(ItemId(7), 1);
    held.components.unknown_raw.insert(
        "minecraft:custom_data".into(),
        serde_json::json!({"restore": {"untouched": [1, 2, 3]}}),
    );
    let offhand = ItemStack::new(ItemId(8), 2);
    let saved = PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid,
        save_gen: SaveGen(41),
        pos,
        rot,
        gamemode: GameMode::Creative,
        allow_flight: true,
        flying: true,
        held_slot: 3,
        cursor_item: None,
        slots: BTreeMap::from([(3, held.clone()), (40, offhand.clone())]),
        effects: vec![SavedEffect {
            effect: MobEffectId(2),
            amplifier: 1,
            remaining_ticks: 240,
        }],
    };
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut spatial = SpatialCellGrid::new();
    let wire_id = entities
        .alloc_entity_id()
        .expect("actual lifecycle wire ID");
    let record = PlayerRecord::new(
        uuid,
        "RestoredPlayer".into(),
        wire_id,
        pos,
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        connection,
    )
    .expect("authenticated startup identity at saved indexed pose");
    players
        .admit_for_restore(id, record, &mut spatial)
        .expect("actual indexed startup admission");

    assert!(players.restore_from_record(&saved, ConnGen(8)).is_err());
    assert_eq!(
        players
            .restore_from_record(&saved, connection)
            .expect("actual restore"),
        id
    );
    let restored = players.get(id).expect("restored owner");
    assert_eq!(restored.uuid(), uuid);
    assert_eq!(restored.name(), "RestoredPlayer");
    assert_eq!(restored.entity_id(), wire_id);
    assert_eq!(restored.position(), pos);
    assert_eq!(restored.rotation(), rot);
    assert_eq!(restored.mode(), GameMode::Creative);
    assert!(restored.allow_flight());
    assert!(restored.flying());
    assert_eq!(
        restored.inventory().held_slot(),
        arrow_game::item::SlotIndex(3)
    );
    assert_eq!(restored.inventory().held_item(), Some(&held));
    assert_eq!(
        restored.inventory().slot(arrow_game::item::SlotIndex(40)),
        Some(&offhand)
    );
    assert_eq!(
        restored.effects(),
        &[arrow_game::effects::ActiveEffect {
            effect: MobEffectId(2),
            amplifier: 1,
            remaining_ticks: 240,
        }]
    );
    assert_eq!(restored.save_gen(), SaveGen(41));
    assert!(
        spatial
            .query_radius(pos, 0.0)
            .expect("indexed restored pose")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Player(id))
    );

    assert_eq!(
        players
            .next_save_gen(id, connection)
            .expect("first real save generation"),
        SaveGen(42)
    );
    assert!(players.next_save_gen(id, ConnGen(8)).is_err());
    assert_eq!(
        players
            .next_save_gen(id, connection)
            .expect("next real save generation"),
        SaveGen(43)
    );
    assert!(players.restore_from_record(&saved, connection).is_err());
    assert_eq!(players.get(id).expect("same owner").save_gen(), SaveGen(43));
}

#[test]
fn entity_restore_drops_advances_allocator_past_persisted_ids() {
    use crate::persist::{DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistedDrop};
    use arrow_game::types::{EntityGen, SaveGen};

    let high = EntityKey {
        id: EntityId(87),
        r#gen: EntityGen(5),
    };
    let low = EntityKey {
        id: EntityId(13),
        r#gen: EntityGen(2),
    };
    let pos = Vec3d::new(3.0, 64.0, 4.0);
    let velocity = Vec3d::new(0.05, 0.2, -0.05);
    let mut item = ItemStack::new(ItemId(9), 4);
    item.components.unknown_raw.insert(
        "minecraft:custom_data".into(),
        serde_json::json!({"drop":"saved"}),
    );
    let saved = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(14),
        drops: vec![
            PersistedDrop {
                entity: high,
                pos,
                velocity,
                item: item.clone(),
                age_ticks: 230,
                pickup_delay_ticks: 32767,
                pickup_owner: None,
                infinite_age: false,
            },
            PersistedDrop {
                entity: low,
                pos: Vec3d::new(-3.0, 68.0, 1.0),
                velocity: Vec3d::new(0.0, 0.1, 0.0),
                item: ItemStack::new(ItemId(10), 2),
                age_ticks: 3,
                pickup_delay_ticks: 7,
                pickup_owner: None,
                infinite_age: false,
            },
        ],
    };
    let mut entities = EntityStore::new(EntityId(1));
    let mut spatial = SpatialCellGrid::new();
    // The lower ID is inserted first. An actual collision on the higher ID
    // must roll it back before any entity slot or allocator is published.
    let conflict = super::world::SpatialEntry {
        id: SpatialId::Entity(high),
        position: pos,
    };
    spatial.insert(conflict).expect("existing indexed entry");
    assert!(
        entities
            .restore_drops_from_record(&saved)
            .expect("checked candidate")
            .install(&mut spatial)
            .is_err()
    );
    assert!(entities.is_empty());
    let low_pos = saved.drops[1].pos;
    assert!(
        !spatial
            .query_radius(low_pos, 0.0)
            .expect("actual index rollback")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(low))
    );
    assert!(
        spatial
            .query_radius(pos, 0.0)
            .expect("existing entry retained")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(high))
    );
    spatial
        .remove(conflict)
        .expect("remove existing entry before restore");
    let prepared = entities
        .restore_drops_from_record(&saved)
        .expect("real persisted candidate");
    assert_eq!(prepared.save_gen(), saved.save_gen);
    prepared
        .install(&mut spatial)
        .expect("real indexed restore");
    assert_eq!(entities.len(), 2);
    let restored = entities.get(high).expect("same restored generation");
    assert_eq!(restored.pos, pos);
    assert_eq!(restored.velocity, velocity);
    assert_eq!(restored.stack, item);
    assert_eq!(restored.age_ticks, 230);
    assert_eq!(restored.pickup_delay_ticks, 32767);
    assert!(restored.pickup_owner.is_none());
    assert!(
        entities
            .get(EntityKey {
                id: high.id,
                r#gen: EntityGen(4)
            })
            .is_none()
    );
    assert!(entities.is_alive(low));
    assert!(
        spatial
            .query_radius(pos, 0.0)
            .expect("actual restored index")
            .entries
            .iter()
            .any(|entry| entry.id == SpatialId::Entity(high))
    );
    assert_eq!(
        entities.alloc_entity_id().expect("fresh player wire ID"),
        EntityId(88)
    );
    assert_eq!(
        entities.alloc_entity_id().expect("next shared wire ID"),
        EntityId(89)
    );
    assert!(entities.restore_drops_from_record(&saved).is_err());
}

#[test]
fn singleton_signed_zero_move_is_unchanged_but_closes_startup_restore() {
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .expect("actual chunk");
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(16);
    let id = PlayerId(1);
    let pos = Vec3d::new(0.0, 64.0, 0.0);
    let rot = Rotation {
        yaw: 0.0,
        pitch: 0.0,
    };
    let wire_id = entities.alloc_entity_id().expect("actual shared wire ID");
    let record = PlayerRecord::new(
        Uuid::from_u128(1),
        "SignedZero".into(),
        wire_id,
        pos,
        rot,
        ConnGen(1),
    )
    .expect("valid record");
    players
        .admit(id, record, world.spatial_mut())
        .expect("admitted player");
    let before = players.get(id).expect("player");
    assert_eq!(before.position().x.to_bits(), 0.0_f64.to_bits());
    let ground = before.on_ground();
    world
        .seed_flat_chunk(ChunkPos::new(1, 0), &[(1, BlockStateId::AIR)])
        .expect("startup restore initially open");

    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.push(StateOp::SetPlayerPosition {
        player: id,
        position: Vec3d::new(-0.0, 64.0, 0.0),
        rotation: rot,
        on_ground: Some(ground),
    })
    .expect("singleton move plan");
    assert!(matches!(
        run_plan(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
            Ok(plan.build())
        ),
        FlowOutcome::Unchanged(_)
    ));
    let after = players.get(id).expect("same player");
    assert_eq!(after.position(), pos);
    assert_eq!(after.position().x.to_bits(), (-0.0_f64).to_bits());
    assert_eq!(after.rotation(), rot);
    assert_eq!(after.on_ground(), ground);
    assert!(matches!(
        world.seed_flat_chunk(ChunkPos::new(2, 0), &[(1, BlockStateId::AIR)]),
        Err(crate::state::world::WorldError::StartupRestoreClosed)
    ));
}
