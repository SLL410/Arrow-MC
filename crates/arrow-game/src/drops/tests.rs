use super::*;
use crate::item::ItemStack;
use crate::types::{DeterministicRng, EntityGen, EntityId, EntityKey, ItemId, Rotation, Vec3d};

fn key(id: u64) -> EntityKey {
    EntityKey {
        id: EntityId(id),
        r#gen: EntityGen(1),
    }
}

fn block_drop(id: u64, count: u16, x: f64) -> DropEntitySnapshot {
    plan_drop_spawn(
        key(id),
        ItemStack::new(ItemId(1), count),
        Vec3d::new(x, 64.0, 0.0),
        DropSpawnKind::BlockBreak,
        64,
        &mut DeterministicRng::from_seed(123),
    )
    .expect("valid block drop")
}

#[test]
fn seeded_drop_velocity_is_deterministic_and_toss_faces_forward() {
    let first = block_drop(1, 1, 0.0);
    let second = block_drop(1, 1, 0.0);
    assert_eq!(first.velocity, second.velocity);
    assert!((-0.1..0.1).contains(&first.velocity.x));
    assert!((-0.1..0.1).contains(&first.velocity.z));
    assert_eq!(first.velocity.y, 0.2);

    let toss = |seed| {
        plan_drop_spawn(
            key(1),
            ItemStack::new(ItemId(1), 1),
            Vec3d::new(0.0, 64.0, 0.0),
            DropSpawnKind::PlayerToss {
                rotation: Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                },
            },
            64,
            &mut DeterministicRng::from_seed(seed),
        )
        .expect("valid directed toss")
    };
    assert_eq!(toss(42).velocity, toss(42).velocity);
    assert_ne!(toss(42).velocity, toss(43).velocity);
    assert!(toss(42).velocity.z > 0.27);
    assert!(toss(42).velocity.x.abs() < 0.021);
}

#[test]
fn merge_uses_lowest_id_and_real_stack_cap_preserving_remainder() {
    let mut low = block_drop(2, 10, 0.0);
    let mut high = block_drop(9, 7, 0.49);
    low.pickup_delay = 2;
    high.pickup_delay = 9;
    low.age = 80;
    high.age = 10;
    let merged = plan_drop_merge(&high, &low, 12).expect("can merge two items");
    assert_eq!(merged, plan_drop_merge(&low, &high, 12).unwrap());
    assert_eq!(merged.survivor_after.entity, low.entity);
    assert_eq!(merged.survivor_after.stack.count, 12);
    let remainder = merged.donor_after.as_ref().unwrap();
    assert_eq!(remainder.entity, high.entity);
    assert_eq!(remainder.stack.count, 5);
    assert_eq!(
        merged.survivor_after.stack.count + remainder.stack.count,
        17
    );
    assert_eq!(merged.survivor_after.pickup_delay, 9);
    assert_eq!(merged.survivor_after.age, 10);
    assert!(plan_drop_merge(&merged.survivor_after, remainder, 12).is_none());
    assert!(plan_drop_merge(&low, &block_drop(3, 7, 0.51), 12).is_none());
    let mut different_item = high.clone();
    different_item.stack.item = ItemId(2);
    assert!(plan_drop_merge(&low, &different_item, 12).is_none());
    let same_id = low.clone();
    assert!(plan_drop_merge(&low, &same_id, 12).is_none());
}

#[test]
fn pickup_delay_blocks_both_spawn_kinds_until_zero() {
    use crate::item::InventoryBox;
    use crate::types::{ConnGen, PlayerId};

    let mut block = block_drop(1, 1, 0.0);
    let mut toss = plan_drop_spawn(
        key(2),
        ItemStack::new(ItemId(1), 1),
        Vec3d::new(0.0, 64.0, 0.0),
        DropSpawnKind::PlayerToss {
            rotation: Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
        },
        64,
        &mut DeterministicRng::from_seed(123),
    )
    .expect("valid toss");
    assert_eq!(block.pickup_delay, 10);
    assert_eq!(toss.pickup_delay, 40);
    let inventory = InventoryBox::new();
    for drop in [&mut block, &mut toss] {
        assert!(
            plan_drop_pickup(
                DropPickupInput {
                    player: PlayerId(1),
                    conn_gen: ConnGen(1),
                    drop,
                    max_stack: 64,
                },
                &inventory
            )
            .is_err()
        );
        drop.pickup_delay = 1;
        assert!(
            plan_drop_pickup(
                DropPickupInput {
                    player: PlayerId(1),
                    conn_gen: ConnGen(1),
                    drop,
                    max_stack: 64,
                },
                &inventory
            )
            .is_err()
        );
        drop.pickup_delay = 0;
        assert!(matches!(
            plan_drop_pickup(
                DropPickupInput {
                    player: PlayerId(1),
                    conn_gen: ConnGen(1),
                    drop,
                    max_stack: 64,
                },
                &inventory
            ),
            Ok(Some(_))
        ));
    }
}

#[test]
fn partial_pickup_preserves_inventory_and_drop_counts() {
    use crate::change::{CommitOutcome, PreEventDecision};
    use crate::item::{InventoryContractStore, InventoryRead, SlotIndex};
    use crate::test_support::{MemoryDrop, MemoryPlayer, MemoryTxRunner};
    use crate::types::{ConnGen, GameMode, PlayerId};

    let mut runner = MemoryTxRunner::default();
    let player_id = PlayerId(19);
    let conn_gen = ConnGen(3);
    let mut player = MemoryPlayer::new(
        conn_gen,
        Vec3d::new(0.0, 64.0, 0.0),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        GameMode::Survival,
        false,
    );
    let mut drop = block_drop(7, 10, 0.0);
    drop.pickup_delay = 0;
    drop.age = 25;
    drop.stack
        .components
        .unknown_raw
        .insert("test:opaque".into(), serde_json::json!({"n":7}));
    let mut selected = drop.stack.clone();
    selected.count = 62;
    assert!(
        player
            .inventory
            .set_slot(SlotIndex(0), Some(selected))
            .unwrap()
    );
    for slot in 1..36 {
        assert!(
            player
                .inventory
                .set_slot(SlotIndex(slot), Some(ItemStack::new(ItemId(2), 64)))
                .unwrap()
        );
    }
    assert!(runner.players.insert(player_id, player).is_none());
    assert!(runner.entities.insert_drop(MemoryDrop {
        entity: drop.entity,
        item: drop.stack.clone(),
        position: drop.position,
        velocity: drop.velocity,
        pickup_delay_ticks: 0,
        age_ticks: i32::from(drop.age),
        pickup_owner: None,
    }));
    let live = runner.entities.drop(drop.entity).unwrap();
    let input = DropEntitySnapshot {
        entity: live.entity,
        stack: live.item.clone(),
        position: live.position,
        velocity: live.velocity,
        pickup_delay: u16::try_from(live.pickup_delay_ticks).unwrap(),
        age: u16::try_from(live.age_ticks).unwrap(),
    };
    let inventory = runner.players.get(player_id).unwrap().inventory.as_box();
    let plan = plan_drop_pickup(
        DropPickupInput {
            player: player_id,
            conn_gen,
            drop: &input,
            max_stack: 64,
        },
        inventory,
    )
    .unwrap()
    .expect("pickup planned");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let inv = &runner.players.get(player_id).unwrap().inventory;
    let picked_slot = inv.slot(SlotIndex(0)).unwrap();
    let remainder = runner.entities.drop(input.entity).unwrap();
    assert_eq!(picked_slot.count, 64);
    assert_eq!(remainder.item.count, 8);
    assert_eq!(
        u32::from(picked_slot.count) + u32::from(remainder.item.count),
        72
    );
    assert_eq!(picked_slot.components, input.stack.components);
    assert_eq!(remainder.item.components, input.stack.components);
    assert_eq!(remainder.pickup_delay_ticks, 0);
    assert_eq!(remainder.age_ticks, 25);
    assert_eq!(remainder.entity, input.entity);
    assert!(inv.slot(SlotIndex(40)).is_none());
    for slot in 1..36 {
        assert_eq!(
            inv.slot(SlotIndex(slot)),
            Some(&ItemStack::new(ItemId(2), 64))
        );
    }
}

#[test]
fn concurrent_drop_pickups_reject_stale_plan_and_conserve_items() {
    use crate::change::{CommitOutcome, PreEventDecision, RejectCode};
    use crate::item::{InventoryContractStore, InventoryRead, SlotIndex};
    use crate::test_support::{MemoryDrop, MemoryPlayer, MemoryTxRunner};
    use crate::types::{ConnGen, GameMode, PlayerId};

    let mut runner = MemoryTxRunner::default();
    let player_a = PlayerId(1);
    let player_b = PlayerId(2);
    let conn_a = ConnGen(10);
    let conn_b = ConnGen(11);
    let create_player = |conn_gen| {
        MemoryPlayer::new(
            conn_gen,
            Vec3d::new(0.0, 64.0, 0.0),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            GameMode::Survival,
            false,
        )
    };
    let mut a = create_player(conn_a);
    assert!(
        a.inventory
            .set_slot(SlotIndex(0), Some(ItemStack::new(ItemId(1), 62)))
            .unwrap()
    );
    for slot in 1..36 {
        assert!(
            a.inventory
                .set_slot(SlotIndex(slot), Some(ItemStack::new(ItemId(2), 64)))
                .unwrap()
        );
    }
    assert!(runner.players.insert(player_a, a).is_none());
    assert!(
        runner
            .players
            .insert(player_b, create_player(conn_b))
            .is_none()
    );
    let mut original = block_drop(9, 10, 0.0);
    original.pickup_delay = 0;
    assert!(runner.entities.insert_drop(MemoryDrop {
        entity: original.entity,
        item: original.stack,
        position: original.position,
        velocity: original.velocity,
        pickup_delay_ticks: 0,
        age_ticks: 12,
        pickup_owner: None,
    }));
    let read_drop = |runner: &MemoryTxRunner| {
        let live = runner.entities.drop(key(9)).unwrap();
        DropEntitySnapshot {
            entity: live.entity,
            stack: live.item.clone(),
            position: live.position,
            velocity: live.velocity,
            pickup_delay: u16::try_from(live.pickup_delay_ticks).unwrap(),
            age: u16::try_from(live.age_ticks).unwrap(),
        }
    };
    let snapshot = read_drop(&runner);
    let before_b = runner.players.get(player_b).unwrap().inventory.revision();
    let plan_a = plan_drop_pickup(
        DropPickupInput {
            player: player_a,
            conn_gen: conn_a,
            drop: &snapshot,
            max_stack: 64,
        },
        runner.players.get(player_a).unwrap().inventory.as_box(),
    )
    .unwrap()
    .expect("pickup planned");
    let plan_b = plan_drop_pickup(
        DropPickupInput {
            player: player_b,
            conn_gen: conn_b,
            drop: &snapshot,
            max_stack: 64,
        },
        runner.players.get(player_b).unwrap().inventory.as_box(),
    )
    .unwrap()
    .expect("pickup planned");
    assert!(matches!(
        runner.run(plan_a, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    assert_eq!(runner.entities.drop(snapshot.entity).unwrap().item.count, 8);
    assert!(matches!(runner.run(plan_b, PreEventDecision::Continue),
        CommitOutcome::Rejected(reject) if reject.code == RejectCode::StalePrecondition));
    assert_eq!(
        runner.players.get(player_b).unwrap().inventory.revision(),
        before_b
    );
    assert!(
        runner
            .players
            .get(player_b)
            .unwrap()
            .inventory
            .slot(SlotIndex(0))
            .is_none()
    );
    assert_eq!(runner.entities.drop(snapshot.entity).unwrap().item.count, 8);

    let current = read_drop(&runner);
    let retry = plan_drop_pickup(
        DropPickupInput {
            player: player_b,
            conn_gen: conn_b,
            drop: &current,
            max_stack: 64,
        },
        runner.players.get(player_b).unwrap().inventory.as_box(),
    )
    .unwrap()
    .expect("pickup planned");
    assert!(matches!(
        runner.run(retry, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    assert!(runner.entities.drop(snapshot.entity).is_none());
    let a_count = runner
        .players
        .get(player_a)
        .unwrap()
        .inventory
        .slot(SlotIndex(0))
        .unwrap()
        .count;
    let b_count = runner
        .players
        .get(player_b)
        .unwrap()
        .inventory
        .slot(SlotIndex(0))
        .unwrap()
        .count;
    assert_eq!(a_count, 64);
    assert_eq!(b_count, 8);
    assert_eq!(u32::from(a_count) + u32::from(b_count), 72);
}
