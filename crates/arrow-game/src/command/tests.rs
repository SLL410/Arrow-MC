use super::*;
use crate::change::{MutationCause, Precondition, StateOp};
use crate::item::{InventoryBox, InventoryRead, ItemStack, SlotIndex};
use crate::types::{
    BlockPos, BlockRead, BlockStateId, ConnGen, GameMode, ItemId, MobEffectId, PlayerRead,
    Rotation, Vec3d,
};
use std::collections::BTreeSet;

// Pinned 26.3 generated blocks.json and registries.json IDs used only in this
// read-only fixture. These T1 tests inspect plans; they do not claim engine commit.
const ALEX: PlayerId = PlayerId(7);
const CONNECTION: ConnGen = ConnGen(12);
const STONE: BlockStateId = BlockStateId(1);
const DIRT: BlockStateId = BlockStateId(10);
const DIAMOND: ItemId = ItemId(1012);
const STICK: ItemId = ItemId(1060);
const DIRT_ITEM: ItemId = ItemId(55);
const HASTE: MobEffectId = MobEffectId(2);
const INSTANT_HEALTH: MobEffectId = MobEffectId(5);
const POSITION: Vec3d = Vec3d {
    x: 0.25,
    y: 64.0,
    z: -1.75,
};
const ROTATION: Rotation = Rotation {
    yaw: 20.0,
    pitch: 10.0,
};
const BLOCK: BlockPos = BlockPos { x: 1, y: 64, z: -2 };
const AIR: BlockPos = BlockPos { x: 2, y: 64, z: -2 };

struct Fixture {
    permission: bool,
    inventory: InventoryBox,
    flying: bool,
}
impl Fixture {
    fn new() -> Self {
        let mut inventory = InventoryBox::new();
        inventory
            .set_slot(SlotIndex(0), Some(ItemStack::new(DIAMOND, 3)))
            .expect("fixture diamond");
        inventory
            .set_slot(SlotIndex(5), Some(ItemStack::new(STICK, 2)))
            .expect("fixture stick");
        Self {
            permission: true,
            inventory,
            flying: false,
        }
    }
}
impl BlockRead for Fixture {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        match pos {
            BLOCK => Some(DIRT),
            AIR => Some(BlockStateId::AIR),
            _ => None,
        }
    }
}
impl PlayerRead for Fixture {
    fn player_position(&self, id: PlayerId) -> Option<Vec3d> {
        (id == ALEX).then_some(POSITION)
    }
    fn player_rotation(&self, id: PlayerId) -> Option<Rotation> {
        (id == ALEX).then_some(ROTATION)
    }
    fn player_game_mode(&self, id: PlayerId) -> Option<GameMode> {
        (id == ALEX).then_some(GameMode::Survival)
    }
    fn player_allow_flight(&self, id: PlayerId) -> Option<bool> {
        (id == ALEX).then_some(self.flying)
    }
    fn player_is_flying(&self, id: PlayerId) -> Option<bool> {
        (id == ALEX).then_some(self.flying)
    }
    fn player_conn_gen(&self, id: PlayerId) -> Option<ConnGen> {
        (id == ALEX).then_some(CONNECTION)
    }
}
impl CommandResolver for Fixture {
    fn has_permission(&self, _: Option<PlayerId>, permission: &str) -> bool {
        self.permission && permission == "minecraft:command_level/gamemasters"
    }
    fn resolve_player(&self, _: Option<PlayerId>, target: &str) -> Option<PlayerId> {
        (target == "Alex").then_some(ALEX)
    }
    fn resolve_block(&self, name: &str) -> Option<BlockStateId> {
        match name {
            "stone" | "minecraft:stone" => Some(STONE),
            "dirt" | "minecraft:dirt" => Some(DIRT),
            "air" | "minecraft:air" => Some(BlockStateId::AIR),
            _ => None,
        }
    }
    fn is_air(&self, state: BlockStateId) -> Option<bool> {
        match state {
            BlockStateId::AIR | BlockStateId(18649) | BlockStateId(18650) => Some(true),
            STONE | DIRT => Some(false),
            _ => None,
        }
    }
    fn destroyed_block_drops(
        &self,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Result<Vec<CommandDrop>, Reject> {
        if pos != BLOCK || state != DIRT {
            return Err(Reject::new(
                RejectCode::RuleViolation,
                "Loot unavailable in fixture",
                None,
            ));
        }
        Ok(vec![CommandDrop {
            item: ItemStack::new(DIRT_ITEM, 1),
            position: Vec3d {
                x: 1.5,
                y: 64.5,
                z: -1.5,
            },
            velocity: Vec3d {
                x: 0.01,
                y: 0.2,
                z: -0.02,
            },
            pickup_delay_ticks: 10,
        }])
    }
    fn resolve_item(&self, name: &str) -> Option<(ItemId, u16)> {
        match name {
            "diamond" | "minecraft:diamond" => Some((DIAMOND, 64)),
            "stick" | "minecraft:stick" => Some((STICK, 64)),
            _ => None,
        }
    }
    fn resolve_effect(&self, name: &str) -> Option<MobEffectId> {
        match name {
            "haste" | "minecraft:haste" => Some(HASTE),
            "instant_health" | "minecraft:instant_health" => Some(INSTANT_HEALTH),
            _ => None,
        }
    }
    fn effect_is_instant(&self, effect: MobEffectId) -> Option<bool> {
        match effect {
            HASTE => Some(false),
            INSTANT_HEALTH => Some(true),
            _ => None,
        }
    }
    fn inventory_box(&self, player: PlayerId) -> Option<&InventoryBox> {
        (player == ALEX).then_some(&self.inventory)
    }
    fn give_overflow_drop(
        &self,
        player: PlayerId,
        item: &ItemStack,
    ) -> Result<CommandDrop, Reject> {
        let position = self.player_position(player).ok_or_else(|| {
            Reject::new(RejectCode::RuleViolation, "Missing fixture player", None)
        })?;
        Ok(CommandDrop {
            item: item.clone(),
            position,
            velocity: Vec3d::new(0.01, 0.2, -0.02),
            pickup_delay_ticks: 0,
        })
    }
}

fn reject(issuer: Option<PlayerId>, line: &str, f: &Fixture) -> RejectCode {
    dispatch(issuer, line, f)
        .expect_err("command rejected")
        .code
}

#[test]
fn registry_has_six_unique_names_and_no_duplicate_aliases() {
    let mut registered = BTreeSet::new();
    for spec in command_specs() {
        assert!(registered.insert(spec.name), "duplicate name {}", spec.name);
        for &alias in spec.aliases {
            assert!(registered.insert(alias), "duplicate alias {alias}");
        }
    }
    assert_eq!(
        registered,
        BTreeSet::from([
            "tp", "teleport", "gamemode", "setblock", "clear", "give", "effect"
        ])
    );
    assert_eq!(
        lookup("tp").expect("tp").name,
        lookup("teleport").expect("alias").name
    );
    assert_eq!(help(Some(ALEX), &Fixture::new()).count(), 6);
}

#[test]
fn setblock_relative_coordinates_and_destroy_produce_actual_operations() {
    let f = Fixture::new();
    let plan = dispatch(Some(ALEX), "/setblock ~1 ~ ~ stone destroy", &f).expect("destroy plan");
    assert!(matches!(plan.cause(), MutationCause::Command));
    assert!(
        matches!(plan.operations(), [StateOp::SetBlock { pos, state }, StateOp::SpawnItemDrop { item, .. }] if *pos == BLOCK && *state == STONE && item.item == DIRT_ITEM && item.count == 1)
    );
    assert!(plan.preconditions().iter().any(|p| matches!(p, Precondition::BlockStateIs { pos, expected } if *pos == BLOCK && *expected == DIRT)));
    assert!(plan.footprint().contains_block(BLOCK));
    assert_eq!(f.block_state(BLOCK), Some(DIRT));
    let plan = dispatch(Some(ALEX), "setblock ~2 ~ ~ stone keep", &f).expect("keep empty");
    assert!(
        matches!(plan.operations(), [StateOp::SetBlock { pos, state }] if *pos == AIR && *state == STONE)
    );
}

#[test]
fn setblock_rejects_height_boundary_unknown_block_keep_occupied_and_no_source() {
    let f = Fixture::new();
    assert!(matches!(
        reject(Some(ALEX), "setblock 1 320 -2 stone", &f),
        RejectCode::InvalidInput
    ));
    assert!(matches!(
        reject(Some(ALEX), "setblock 1 -65 -2 stone", &f),
        RejectCode::InvalidInput
    ));
    assert!(matches!(
        reject(Some(ALEX), "setblock 1 64 -2 unknown", &f),
        RejectCode::InvalidInput
    ));
    assert!(matches!(
        reject(Some(ALEX), "setblock 1 64 -2 stone keep", &f),
        RejectCode::RuleViolation
    ));
    assert!(matches!(
        reject(None, "setblock ~ ~ ~ stone", &f),
        RejectCode::InvalidInput
    ));
}

#[test]
fn tp_resolves_target_center_and_rotation_and_alias_keeps_relative_source() {
    let f = Fixture::new();
    let plan = dispatch(None, "tp Alex 10 70 -2 90 45", &f).expect("teleport plan");
    assert!(
        matches!(plan.operations(), [StateOp::SetPlayerPosition { player, position, rotation, .. }] if *player == ALEX && *position == Vec3d::new(10.5, 70.0, -1.5) && *rotation == (Rotation { yaw: 90.0, pitch: 45.0 }))
    );
    assert!(plan.preconditions().iter().any(|p| matches!(p, Precondition::ConnGenIs { player, expected } if *player == ALEX && *expected == CONNECTION)));
    let plan = dispatch(Some(ALEX), "teleport ~ ~1 ~", &f).expect("relative teleport");
    assert!(
        matches!(plan.operations(), [StateOp::SetPlayerPosition { player, position, rotation, .. }] if *player == ALEX && *position == Vec3d::new(0.25, 65.0, -1.75) && *rotation == ROTATION)
    );
    assert!(matches!(
        reject(Some(ALEX), "tp NaN 70 0", &f),
        RejectCode::InvalidInput
    ));
    assert!(matches!(
        reject(None, "tp Alex 0 70", &f),
        RejectCode::InvalidInput
    ));
}

#[test]
fn gamemode_updates_mode_and_flight_together() {
    let mut f = Fixture::new();
    for (mode, expected_mode, expected_allow, expected_flying) in [
        ("creative", GameMode::Creative, true, false),
        ("spectator", GameMode::Spectator, true, true),
        ("adventure", GameMode::Adventure, false, false),
    ] {
        let plan = dispatch(Some(ALEX), &format!("gamemode {mode}"), &f).expect("mode plan");
        assert!(
            matches!(plan.operations(), [StateOp::SetPlayerGameMode { player, mode }, StateOp::SetPlayerFlight { player: flight_player, allow_flight, flying }] if *player == ALEX && *flight_player == ALEX && *mode == expected_mode && *allow_flight == expected_allow && *flying == expected_flying)
        );
    }
    f.flying = true;
    let plan = dispatch(None, "gamemode survival Alex", &f).expect("disable flight");
    assert!(matches!(
        plan.operations(),
        [
            StateOp::SetPlayerGameMode {
                mode: GameMode::Survival,
                ..
            },
            StateOp::SetPlayerFlight {
                allow_flight: false,
                flying: false,
                ..
            }
        ]
    ));
    assert!(matches!(
        reject(Some(ALEX), "gamemode wrong", &f),
        RejectCode::InvalidInput
    ));
}

#[test]
fn clear_item_targets_only_matching_slots_and_guards_actual_revision() {
    let f = Fixture::new();
    let plan = dispatch(None, "clear Alex diamond", &f).expect("filtered clear");
    assert!(
        matches!(plan.operations(), [StateOp::SetPlayerSlot { player, slot: SlotIndex(0), item: None }] if *player == ALEX)
    );
    assert!(plan.preconditions().iter().any(|p| matches!(p, Precondition::InventoryRevIs { player, expected } if *player == ALEX && *expected == f.inventory.revision())));
    assert_eq!(
        f.inventory
            .slot(SlotIndex(0))
            .expect("diamond unchanged while planning")
            .count,
        3
    );
    assert_eq!(f.inventory.slot(SlotIndex(5)).expect("stick").count, 2);
    let plan = dispatch(Some(ALEX), "clear", &f).expect("all clear");
    assert!(
        matches!(plan.operations(), [StateOp::ClearPlayerInventory { player }] if *player == ALEX)
    );
    assert!(matches!(
        reject(None, "clear", &f),
        RejectCode::InvalidInput
    ));
    assert!(matches!(
        reject(None, "clear Alex unknown", &f),
        RejectCode::InvalidInput
    ));
}

#[test]
fn permissions_fail_closed_before_any_command_plan() {
    let mut f = Fixture::new();
    f.permission = false;
    for cmd in [
        "tp 1 64 1",
        "gamemode creative",
        "clear",
        "give Alex diamond",
        "effect give Alex haste",
        "setblock 1 64 -2 stone",
    ] {
        assert!(matches!(
            reject(Some(ALEX), cmd, &f),
            RejectCode::PermissionDenied
        ));
    }
    assert_eq!(help(Some(ALEX), &f).count(), 0);
}

#[test]
fn give_plans_inventory_changes_with_revision_and_preserves_count() {
    let f = Fixture::new();
    let plan = dispatch(None, "give Alex diamond 64", &f).expect("give plan");
    assert!(
        matches!(plan.operations(), [StateOp::SetPlayerSlot { player, slot: SlotIndex(0), item: Some(first) }, StateOp::SetPlayerSlot { player: second_player, slot: SlotIndex(1), item: Some(second) }] if *player == ALEX && *second_player == ALEX && first.item == DIAMOND && second.item == DIAMOND && first.count == 64 && second.count == 3)
    );
    assert!(plan.preconditions().iter().any(|p| matches!(p, Precondition::InventoryRevIs { player, expected } if *player == ALEX && *expected == f.inventory.revision())));
    assert_eq!(
        f.inventory.slot(SlotIndex(0)).expect("source intact").count,
        3
    );
    assert!(f.inventory.slot(SlotIndex(1)).is_none());
}

#[test]
fn give_overflow_plans_real_drop_without_losing_items() {
    let mut f = Fixture::new();
    for index in 0..36 {
        f.inventory
            .set_slot(SlotIndex(index), Some(ItemStack::new(STICK, 64)))
            .expect("full storage");
    }
    let plan = dispatch(None, "give Alex diamond 65", &f).expect("give overflow");
    assert!(
        matches!(plan.operations(), [StateOp::SpawnItemDrop { item: first, pickup_delay_ticks: 0, .. }, StateOp::SpawnItemDrop { item: second, pickup_delay_ticks: 0, .. }] if first.item == DIAMOND && first.count == 64 && second.item == DIAMOND && second.count == 1)
    );
    assert!(plan.preconditions().iter().any(|p| matches!(p, Precondition::InventoryRevIs { player, expected } if *player == ALEX && *expected == f.inventory.revision())));
    assert!(f.inventory.slot(SlotIndex(40)).is_none());
}

#[test]
fn give_rejects_unknown_item_nonpositive_count_and_limit() {
    let f = Fixture::new();
    for cmd in [
        "give Alex unknown",
        "give Alex diamond 0",
        "give Alex diamond -1",
        "give Alex diamond 6401",
        "give Missing diamond",
    ] {
        assert!(matches!(reject(None, cmd, &f), RejectCode::InvalidInput));
    }
}

#[test]
fn effect_give_and_clear_plan_real_effect_operations() {
    let f = Fixture::new();
    let plan = dispatch(None, "effect give Alex haste 5 2", &f).expect("haste");
    assert!(
        matches!(plan.operations(), [StateOp::ApplyMobEffect { player, effect, amplifier: 2, duration_ticks: 100 }] if *player == ALEX && *effect == HASTE)
    );
    let plan = dispatch(None, "effect give Alex instant_health", &f).expect("instant effect");
    assert!(
        matches!(plan.operations(), [StateOp::ApplyMobEffect { effect, amplifier: 0, duration_ticks: 1, .. }] if *effect == INSTANT_HEALTH)
    );
    let plan = dispatch(None, "effect clear Alex haste", &f).expect("clear haste");
    assert!(
        matches!(plan.operations(), [StateOp::RemoveMobEffect { player, effect: Some(effect) }] if *player == ALEX && *effect == HASTE)
    );
    let plan = dispatch(None, "effect clear Alex", &f).expect("clear all");
    assert!(
        matches!(plan.operations(), [StateOp::RemoveMobEffect { player, effect: None }] if *player == ALEX)
    );
    for cmd in [
        "effect give Alex haste 0",
        "effect give Alex haste 1000001",
        "effect give Alex haste 1 256",
        "effect clear Alex unknown",
        "effect clear",
    ] {
        assert!(matches!(reject(None, cmd, &f), RejectCode::InvalidInput));
    }
}
