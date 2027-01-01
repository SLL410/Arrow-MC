use super::{MiningSpeedInput, destroy_progress, destroy_speed, progress_at_tick};

fn stone_with_diamond_pickaxe() -> MiningSpeedInput {
    MiningSpeedInput {
        hardness: 1.5,
        tool_speed: 8.0,
        correct_for_drops: true,
        mining_efficiency: 0.0,
        haste_amp: None,
        fatigue_amp: None,
        block_break_speed: 1.0,
        submerged_mining_speed: 0.2,
        eyes_underwater: false,
        on_ground: true,
    }
}

fn near(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.000_001,
        "expected {expected}, observed {actual}"
    );
}

#[test]
fn jump_and_water_apply_263_speed_penalties() {
    let base = stone_with_diamond_pickaxe();
    let grounded = destroy_progress(base).expect("known official inputs");
    near(grounded, 8.0 / 1.5 / 30.0);
    let jump = MiningSpeedInput {
        on_ground: false,
        ..base
    };
    near(destroy_progress(jump).expect("jump"), grounded / 5.0);
    let water = MiningSpeedInput {
        eyes_underwater: true,
        ..base
    };
    near(destroy_progress(water).expect("submerged"), grounded * 0.2);
    let combined = MiningSpeedInput {
        eyes_underwater: true,
        on_ground: false,
        ..base
    };
    near(
        destroy_progress(combined).expect("submerged airborne"),
        grounded * 0.04,
    );
    let aqua_affinity = MiningSpeedInput {
        submerged_mining_speed: 1.0,
        ..water
    };
    near(
        destroy_progress(aqua_affinity).expect("aqua affinity"),
        grounded,
    );

    // The current speed is recomputed for all elapsed ticks, rather than
    // summing previous grounded and airborne deltas.
    near(
        progress_at_tick(base, 10, 13).expect("four elapsed ticks"),
        grounded * 4.0,
    );
    near(
        progress_at_tick(jump, 10, 13).expect("current jump"),
        grounded / 5.0 * 4.0,
    );
    near(
        progress_at_tick(water, 10, 13).expect("current water"),
        grounded * 0.2 * 4.0,
    );
}

#[test]
fn haste_and_mining_fatigue_scale_progress() {
    let base = stone_with_diamond_pickaxe();
    let haste = MiningSpeedInput {
        haste_amp: Some(0),
        ..base
    };
    near(destroy_speed(haste).expect("Haste I"), 8.0 * 1.2);
    let fatigue = MiningSpeedInput {
        fatigue_amp: Some(2),
        ..base
    };
    near(
        destroy_speed(fatigue).expect("Mining Fatigue III"),
        8.0 * 0.027,
    );
    let both = MiningSpeedInput {
        haste_amp: Some(1),
        fatigue_amp: Some(2),
        mining_efficiency: 5.0, // Efficiency II: 2*2+1.
        ..base
    };
    near(
        destroy_speed(both).expect("both effects"),
        (8.0 + 5.0) * 1.4 * 0.027,
    );
    near(
        destroy_progress(both).expect("both effects progress"),
        (8.0 + 5.0) * 1.4 * 0.027 / 1.5 / 30.0,
    );

    // Pinned 26.3 adds mining efficiency only when the effective tool speed
    // exceeds one. An unsuitable tool cannot receive the efficiency bonus.
    let unsuitable = MiningSpeedInput {
        tool_speed: 1.0,
        correct_for_drops: false,
        ..both
    };
    near(
        destroy_speed(unsuitable).expect("unsuitable tool"),
        1.4 * 0.027,
    );
    near(
        destroy_progress(unsuitable).expect("unsuitable progress"),
        1.4 * 0.027 / 1.5 / 100.0,
    );
}

#[test]
fn tool_damage_per_block_is_data_driven_and_zero_hardness_is_free() {
    use super::{
        DurabilityCost, HeldToolDamage, correct_for_drops, mining_durability_cost, should_drop,
    };
    use crate::types::GameMode;

    let tool = HeldToolDamage {
        damage_per_block: 2,
        max_damage: 250,
        unbreakable: false,
    };
    let expected = Some(DurabilityCost {
        delta: 2,
        max_damage: 250,
    });
    assert_eq!(
        mining_durability_cost(GameMode::Survival, 1.5, Some(tool)),
        expected
    );

    // Incorrect tools do not yield loot, but their effective TOOL metadata
    // still governs the actual use cost.
    assert!(!should_drop(
        GameMode::Survival,
        correct_for_drops(true, false)
    ));
    assert_eq!(
        mining_durability_cost(GameMode::Survival, 3.0, Some(tool)),
        expected
    );
    assert_eq!(
        mining_durability_cost(GameMode::Survival, 0.0, Some(tool)),
        None
    );
    assert_eq!(mining_durability_cost(GameMode::Survival, 1.5, None), None);
    assert_eq!(
        mining_durability_cost(GameMode::Creative, 1.5, Some(tool)),
        None
    );
    assert_eq!(
        mining_durability_cost(
            GameMode::Survival,
            1.5,
            Some(HeldToolDamage {
                unbreakable: true,
                ..tool
            }),
        ),
        None,
    );
}

use super::{
    ClickedFace, DigCancelInput, DigFinishInput, DigStartInput, DigTickInput, HeldToolDamage,
    LootRead, MiningActor, MiningEnchantments, MiningHarvestInput, MiningLootCondition,
    MiningLootCount, MiningLootEntry, MiningLootPool, MiningLootTable, MiningSession, MiningState,
    ResolvedTransform, ToolTransformInput, TransformRead, advance_progress, plan_break,
    plan_cancel, plan_start, plan_tool_transform,
};
use crate::change::{CommitOutcome, PreEventDecision, RejectCode};
use crate::item::{InventoryContractStore, InventoryRead, ItemStack, SlotIndex};
use crate::movement::{MoveInput, plan_move};
use crate::test_support::{MemoryPlayer, MemoryTxRunner};
use crate::types::{
    BlockPos, BlockRead, BlockStateId, ConnGen, DeterministicRng, GameMode, ItemId, PlayerId,
    Rotation, ToolKind, Vec3d,
};

// Pinned server-26.3 generated reports: stone state 1, cobblestone item 62,
// diamond pickaxe item 1052 (speed 8, max damage 1561); the actual normal
// stone loot is silk-touch stone or otherwise cobblestone.
const STONE: BlockStateId = BlockStateId(1);
const COBBLESTONE: ItemId = ItemId(62);
const DIAMOND_PICKAXE: ItemId = ItemId(1052);
const DIAMOND_AXE: ItemId = ItemId(1053);
const DIAMOND_HOE: ItemId = ItemId(1054);
const DIAMOND_SHOVEL: ItemId = ItemId(1051);
const DIRT: BlockStateId = BlockStateId(10);
const GRASS: BlockStateId = BlockStateId(9);
const OAK_LOG_X: BlockStateId = BlockStateId(139);
const STRIPPED_OAK_LOG_X: BlockStateId = BlockStateId(198);
const FARMLAND_DRY: BlockStateId = BlockStateId(6875);
const DIRT_PATH: BlockStateId = BlockStateId(16796);
const TARGET: BlockPos = BlockPos { x: 1, y: 64, z: 0 };
const P1: PlayerId = PlayerId(1);
const P2: PlayerId = PlayerId(2);

struct ShowcaseRules {
    stone_loot: MiningLootTable,
}

impl ShowcaseRules {
    fn new() -> Self {
        Self {
            stone_loot: MiningLootTable::SingleRollPools(vec![MiningLootPool {
                condition: MiningLootCondition::Always,
                entry: MiningLootEntry::Alternatives {
                    condition: MiningLootCondition::Always,
                    children: vec![
                        MiningLootEntry::Item {
                            item: ItemId(1),
                            condition: MiningLootCondition::SilkTouch,
                            count: MiningLootCount::Fixed(1),
                        },
                        MiningLootEntry::Item {
                            item: COBBLESTONE,
                            condition: MiningLootCondition::Always,
                            count: MiningLootCount::Fixed(1),
                        },
                    ],
                },
            }]),
        }
    }
}

impl LootRead for ShowcaseRules {
    fn block_loot(&self, state: BlockStateId) -> Option<&MiningLootTable> {
        (state == STONE).then_some(&self.stone_loot)
    }

    fn max_stack_size(&self, item: ItemId) -> Option<u16> {
        (item == COBBLESTONE || item == ItemId(1)).then_some(64)
    }
}

impl TransformRead for ShowcaseRules {
    fn transform(&self, tool: ItemId, original: BlockStateId) -> Option<ResolvedTransform> {
        let (kind, replacement, requires_air_above) =
            if tool == DIAMOND_AXE && original == OAK_LOG_X {
                (ToolKind::Axe, STRIPPED_OAK_LOG_X, false)
            } else if tool == DIAMOND_HOE && (original == DIRT || original == GRASS) {
                (ToolKind::Hoe, FARMLAND_DRY, true)
            } else if tool == DIAMOND_SHOVEL && (original == DIRT || original == GRASS) {
                (ToolKind::Shovel, DIRT_PATH, true)
            } else {
                return None;
            };
        Some(ResolvedTransform {
            kind,
            replacement,
            requires_air_above,
            damage_per_use: 1,
        })
    }

    fn is_air(&self, state: BlockStateId) -> bool {
        state == BlockStateId::AIR
    }
}

fn tool_damage() -> HeldToolDamage {
    HeldToolDamage {
        damage_per_block: 1,
        max_damage: 1561,
        unbreakable: false,
    }
}

fn harvest() -> MiningHarvestInput {
    MiningHarvestInput {
        damage: Some(tool_damage()),
        enchantments: MiningEnchantments::default(),
        held_item_is_armor: false,
    }
}

fn fixture() -> MemoryTxRunner {
    let mut runner = MemoryTxRunner::default();
    runner.world.put_block(TARGET, STONE);
    runner.world.put_block(
        TARGET.offset(0, 1, 0).expect("above target"),
        BlockStateId::AIR,
    );
    for id in [P1, P2] {
        let mut p = MemoryPlayer::new(
            ConnGen(1),
            Vec3d {
                x: 0.0,
                y: 64.0,
                z: 0.0,
            },
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            GameMode::Survival,
            false,
        );
        p.on_ground = true;
        p.inventory
            .set_slot(SlotIndex(0), Some(ItemStack::new(DIAMOND_PICKAXE, 1)))
            .expect("fixture held tool");
        runner.players.insert(id, p);
    }
    runner
}

fn actor(runner: &MemoryTxRunner, id: PlayerId) -> MiningActor {
    let p = runner.players.get(id).expect("player");
    MiningActor {
        player: id,
        conn_gen: p.conn_gen,
        inventory_rev: p.inventory.revision(),
        held_slot: p.inventory.held_slot(),
        tool_epoch: p.inventory.tool_swap_epoch(),
        game_mode: p.mode,
        allow_flight: p.allow_flight,
        eye: Vec3d {
            x: p.position.x,
            y: p.position.y + 1.62,
            z: p.position.z,
        },
        reach: 5.5,
    }
}

fn session(runner: &MemoryTxRunner, id: PlayerId) -> MiningSession {
    let p = runner.players.get(id).expect("player");
    let state = match p.mining_session {
        None => MiningState::Idle,
        Some(ref active) if active.delayed => MiningState::DelayedDestroy {
            target: active.target,
            expected_state: active.expected_state,
            start_tick: active.start_tick,
            held_slot: active.held_slot,
            tool_epoch: active.tool_epoch,
            progress: active.progress,
        },
        Some(ref active) => MiningState::Mining {
            target: active.target,
            expected_state: active.expected_state,
            start_tick: active.start_tick,
            held_slot: active.held_slot.0,
            tool_epoch: active.tool_epoch,
            progress: active.progress,
        },
    };
    MiningSession {
        state,
        epoch: p.mining_epoch,
    }
}

fn seed() -> DeterministicRng {
    DeterministicRng::from_seed(263)
}

fn start(runner: &mut MemoryTxRunner, id: PlayerId, rules: &ShowcaseRules, tick: u64) {
    let input = DigStartInput {
        actor: actor(runner, id),
        target: TARGET,
        block_state: STONE,
        block_is_air: false,
        tick,
        speed: stone_with_diamond_pickaxe(),
        may_break: true,
    };
    let plan =
        plan_start(input, session(runner, id), harvest(), rules, seed()).expect("start plan");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
}

fn tick(runner: &mut MemoryTxRunner, id: PlayerId, rules: &ShowcaseRules, tick: u64) {
    let mut speed = stone_with_diamond_pickaxe();
    speed.on_ground = runner.players.get(id).expect("player").on_ground;
    let input = DigTickInput {
        actor: actor(runner, id),
        target: TARGET,
        block_state: STONE,
        block_is_air: false,
        tick,
        speed,
        may_break: true,
    };
    let plan =
        advance_progress(input, session(runner, id), harvest(), rules, seed()).expect("tick plan");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
}

fn finish(
    runner: &MemoryTxRunner,
    id: PlayerId,
    rules: &ShowcaseRules,
    tick: u64,
) -> crate::change::PlannedTx {
    let input = DigFinishInput {
        actor: actor(runner, id),
        target: TARGET,
        block_state: STONE,
        block_is_air: false,
        tick,
        speed: stone_with_diamond_pickaxe(),
        may_break: true,
    };
    plan_break(input, session(runner, id), harvest(), rules, seed()).expect("finish plan")
}

fn held_damage(runner: &MemoryTxRunner, id: PlayerId) -> u32 {
    runner
        .players
        .get(id)
        .expect("player")
        .inventory
        .held_item()
        .expect("tool")
        .damage()
}

#[test]
fn moving_within_reach_preserves_mining_progress() {
    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    start(&mut runner, P1, &rules, 100);
    let move_plan = plan_move(
        MoveInput {
            player: P1,
            conn_gen: ConnGen(1),
            target_pos: Vec3d {
                x: 0.4,
                y: 64.0,
                z: 0.2,
            },
            target_rot: Rotation {
                yaw: 12.0,
                pitch: 0.0,
            },
            on_ground: true,
        },
        &runner.players,
    )
    .expect("real movement plan");
    assert!(matches!(
        runner.run(move_plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    tick(&mut runner, P1, &rules, 102);
    let p = runner.players.get(P1).expect("player");
    let mining = p
        .mining_session
        .as_ref()
        .expect("movement preserves mining");
    assert_eq!(mining.target, TARGET);
    near(mining.progress, (8.0 / 1.5 / 30.0) * 3.0);
    assert_eq!(held_damage(&runner, P1), 0);
    assert_eq!(runner.world.block_state(TARGET), Some(STONE));
}

#[test]
fn look_rotation_preserves_mining_progress() {
    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    start(&mut runner, P1, &rules, 200);
    let pos = runner.players.get(P1).expect("player").position;
    let move_plan = plan_move(
        MoveInput {
            player: P1,
            conn_gen: ConnGen(1),
            target_pos: pos,
            target_rot: Rotation {
                yaw: 132.0,
                pitch: -25.0,
            },
            on_ground: true,
        },
        &runner.players,
    )
    .expect("real look plan");
    assert!(matches!(
        runner.run(move_plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    tick(&mut runner, P1, &rules, 201);
    let p = runner.players.get(P1).expect("player");
    let mining = p.mining_session.as_ref().expect("looking preserves mining");
    assert_eq!(p.rotation.yaw, 132.0);
    assert_eq!(mining.target, TARGET);
    near(mining.progress, (8.0 / 1.5 / 30.0) * 2.0);
}

#[test]
fn changing_tool_or_swap_away_and_back_cancels_mining() {
    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    start(&mut runner, P1, &rules, 100);
    let inventory = &mut runner.players.get_mut(P1).expect("player").inventory;
    inventory.select_hotbar(SlotIndex(1)).expect("swap away");
    inventory.select_hotbar(SlotIndex(0)).expect("swap back");
    tick(&mut runner, P1, &rules, 101);
    assert!(
        runner
            .players
            .get(P1)
            .expect("player")
            .mining_session
            .is_none()
    );
    assert_eq!(held_damage(&runner, P1), 0);

    start(&mut runner, P1, &rules, 103);
    let inventory = &mut runner.players.get_mut(P1).expect("player").inventory;
    inventory
        .set_slot(SlotIndex(0), Some(ItemStack::new(DIAMOND_AXE, 1)))
        .expect("replace selected tool");
    inventory
        .set_slot(SlotIndex(0), Some(ItemStack::new(DIAMOND_PICKAXE, 1)))
        .expect("replace with original");
    tick(&mut runner, P1, &rules, 104);
    assert!(
        runner
            .players
            .get(P1)
            .expect("player")
            .mining_session
            .is_none()
    );
    assert_eq!(held_damage(&runner, P1), 0);
    assert_eq!(runner.world.block_state(TARGET), Some(STONE));
    assert_eq!(runner.entities.drops().count(), 0);
}

#[test]
fn cancelled_mining_preserves_durability() {
    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    start(&mut runner, P1, &rules, 100);
    let rev = runner.players.get(P1).expect("player").inventory.revision();
    let ready = finish(&runner, P1, &rules, 104);
    let result = runner.run(ready, PreEventDecision::Cancel);
    assert!(
        matches!(result, CommitOutcome::Rejected(ref error) if error.code == RejectCode::Cancelled)
    );
    assert_eq!(runner.world.block_state(TARGET), Some(STONE));
    assert_eq!(held_damage(&runner, P1), 0);
    assert_eq!(
        runner.players.get(P1).expect("player").inventory.revision(),
        rev
    );
    assert_eq!(runner.entities.drops().count(), 0);

    let cancel = plan_cancel(
        DigCancelInput {
            actor: actor(&runner, P1),
            target: TARGET,
        },
        session(&runner, P1),
    )
    .expect("abort plan");
    assert!(matches!(
        runner.run(cancel, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    assert!(
        runner
            .players
            .get(P1)
            .expect("player")
            .mining_session
            .is_none()
    );
    assert_eq!(held_damage(&runner, P1), 0);
    assert_eq!(runner.entities.drops().count(), 0);
}

#[test]
fn two_players_breaking_same_block_spawn_loot_once() {
    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    start(&mut runner, P1, &rules, 100);
    start(&mut runner, P2, &rules, 100);
    let first = finish(&runner, P1, &rules, 104);
    let second = finish(&runner, P2, &rules, 104);
    assert!(matches!(
        runner.run(first, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let rejected = runner.run(second, PreEventDecision::Continue);
    assert!(
        matches!(rejected, CommitOutcome::Rejected(ref error) if error.code == RejectCode::StalePrecondition)
    );
    assert_eq!(runner.world.block_state(TARGET), Some(BlockStateId::AIR));
    assert_eq!(held_damage(&runner, P1), 1);
    assert_eq!(held_damage(&runner, P2), 0);
    let drops: Vec<_> = runner.entities.drops().collect();
    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].item.item, COBBLESTONE);
    assert_eq!(drops[0].item.count, 1);
    assert_eq!(drops[0].pickup_delay_ticks, 10);
    assert!((1.25..1.75).contains(&drops[0].position.x));
    assert!((64.125..64.625).contains(&drops[0].position.y));
    assert!((0.25..0.75).contains(&drops[0].position.z));
}

#[test]
fn axe_hoe_shovel_right_click_transforms_plan_atomically() {
    let rules = ShowcaseRules::new();
    let above = TARGET.offset(0, 1, 0).expect("above target");
    for (item, before, after) in [
        (DIAMOND_AXE, OAK_LOG_X, STRIPPED_OAK_LOG_X),
        (DIAMOND_HOE, GRASS, FARMLAND_DRY),
        (DIAMOND_SHOVEL, DIRT, DIRT_PATH),
    ] {
        let mut runner = fixture();
        runner.world.put_block(TARGET, before);
        runner
            .players
            .get_mut(P1)
            .expect("player")
            .inventory
            .set_slot(SlotIndex(0), Some(ItemStack::new(item, 1)))
            .expect("tool");
        let input = ToolTransformInput {
            actor: actor(&runner, P1),
            target: TARGET,
            block_state: before,
            face: ClickedFace::Up,
            may_use: true,
        };
        let plan = plan_tool_transform(
            input,
            &runner.world,
            &runner.players.get(P1).expect("player").inventory,
            &rules,
            Some(tool_damage()),
            MiningEnchantments::default(),
            seed(),
        )
        .expect("official transform plan");
        assert!(matches!(
            runner.run(plan, PreEventDecision::Continue),
            CommitOutcome::Applied(_)
        ));
        assert_eq!(runner.world.block_state(TARGET), Some(after));
        assert_eq!(held_damage(&runner, P1), 1);
        assert_eq!(runner.entities.drops().count(), 0);
    }

    let mut runner = fixture();
    runner.world.put_block(TARGET, DIRT);
    runner
        .players
        .get_mut(P1)
        .expect("player")
        .inventory
        .set_slot(SlotIndex(0), Some(ItemStack::new(DIAMOND_HOE, 1)))
        .expect("hoe");
    let input = ToolTransformInput {
        actor: actor(&runner, P1),
        target: TARGET,
        block_state: DIRT,
        face: ClickedFace::Up,
        may_use: true,
    };
    let plan = plan_tool_transform(
        input,
        &runner.world,
        &runner.players.get(P1).expect("player").inventory,
        &rules,
        Some(tool_damage()),
        MiningEnchantments::default(),
        seed(),
    )
    .expect("valid until above block changes");
    runner.world.put_block(above, STONE);
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Rejected(_)
    ));
    assert_eq!(runner.world.block_state(TARGET), Some(DIRT));
    assert_eq!(held_damage(&runner, P1), 0);
}

#[test]
fn mining_plan_works_with_counting_block_read() {
    use super::plan_start_metered;
    use crate::types::CountingBlockRead;

    let rules = ShowcaseRules::new();
    let mut runner = fixture();
    let actor = actor(&runner, P1);
    let session = session(&runner, P1);
    let mut reader = CountingBlockRead::new(&runner.world);
    let plan = plan_start_metered(
        &mut reader,
        TARGET,
        session,
        |state| {
            assert_eq!(state, STONE);
            Ok((
                DigStartInput {
                    actor,
                    target: TARGET,
                    block_state: state,
                    block_is_air: rules.is_air(state),
                    tick: 100,
                    speed: stone_with_diamond_pickaxe(),
                    may_break: true,
                },
                harvest(),
            ))
        },
        &rules,
        seed(),
    )
    .expect("metered production start");
    assert_eq!(reader.lookups(), 1);
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let active = runner
        .players
        .get(P1)
        .expect("player")
        .mining_session
        .as_ref()
        .expect("actual mining session");
    assert_eq!(active.target, TARGET);
    assert_eq!(active.expected_state, STONE);
    near(active.progress, 8.0 / 1.5 / 30.0);
}
