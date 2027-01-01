//! Immutable MC 26.3 valid-blocks ownership, resolved against verified reports.

use arrow_game::types::{BlockId, BlockStateId};

use super::{OfficialData, OfficialError, Registry, blocks::Blocks, invalid};

// Exact name relationships from the pinned nested MC 26.3 JAR
// a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
// BlockEntityTypes.class <clinit> (49 registrations) SHA-256:
// dd606cf53ad426802dadb4737513f2a170639d1ae918b5141e33731d0e51ee3e.
// Resolved resource names through BlockEntityTypeIds, Blocks, BlockItemIds,
// BlockIds and the exact ColorCollection/DyeColor and WeatheringCopperCollection
// expansions. Sorted (block name, type name) pair SHA-256:
// 66fc12bcfeaec9a6408ed0208f0a3ea7fe3a21ce4e62dfc11d8305a63ba8f55a.
// These are validBlocks relations, not a promise of a default entity factory.
// E.g. moving_piston belongs to piston even though setblock cannot create it.
// Protocol IDs are deliberately absent; only the verified reports assign IDs.
const VALID_BLOCKS: &[(&str, &[&str])] = &[
    (
        "minecraft:banner",
        &[
            "minecraft:black_banner",
            "minecraft:black_wall_banner",
            "minecraft:blue_banner",
            "minecraft:blue_wall_banner",
            "minecraft:brown_banner",
            "minecraft:brown_wall_banner",
            "minecraft:cyan_banner",
            "minecraft:cyan_wall_banner",
            "minecraft:gray_banner",
            "minecraft:gray_wall_banner",
            "minecraft:green_banner",
            "minecraft:green_wall_banner",
            "minecraft:light_blue_banner",
            "minecraft:light_blue_wall_banner",
            "minecraft:light_gray_banner",
            "minecraft:light_gray_wall_banner",
            "minecraft:lime_banner",
            "minecraft:lime_wall_banner",
            "minecraft:magenta_banner",
            "minecraft:magenta_wall_banner",
            "minecraft:orange_banner",
            "minecraft:orange_wall_banner",
            "minecraft:pink_banner",
            "minecraft:pink_wall_banner",
            "minecraft:purple_banner",
            "minecraft:purple_wall_banner",
            "minecraft:red_banner",
            "minecraft:red_wall_banner",
            "minecraft:white_banner",
            "minecraft:white_wall_banner",
            "minecraft:yellow_banner",
            "minecraft:yellow_wall_banner",
        ],
    ),
    ("minecraft:barrel", &["minecraft:barrel"]),
    ("minecraft:beacon", &["minecraft:beacon"]),
    (
        "minecraft:beehive",
        &["minecraft:bee_nest", "minecraft:beehive"],
    ),
    ("minecraft:bell", &["minecraft:bell"]),
    ("minecraft:blast_furnace", &["minecraft:blast_furnace"]),
    ("minecraft:brewing_stand", &["minecraft:brewing_stand"]),
    (
        "minecraft:brushable_block",
        &["minecraft:suspicious_gravel", "minecraft:suspicious_sand"],
    ),
    (
        "minecraft:calibrated_sculk_sensor",
        &["minecraft:calibrated_sculk_sensor"],
    ),
    (
        "minecraft:campfire",
        &["minecraft:campfire", "minecraft:soul_campfire"],
    ),
    (
        "minecraft:chest",
        &[
            "minecraft:chest",
            "minecraft:copper_chest",
            "minecraft:exposed_copper_chest",
            "minecraft:oxidized_copper_chest",
            "minecraft:waxed_copper_chest",
            "minecraft:waxed_exposed_copper_chest",
            "minecraft:waxed_oxidized_copper_chest",
            "minecraft:waxed_weathered_copper_chest",
            "minecraft:weathered_copper_chest",
        ],
    ),
    (
        "minecraft:chiseled_bookshelf",
        &["minecraft:chiseled_bookshelf"],
    ),
    (
        "minecraft:command_block",
        &[
            "minecraft:chain_command_block",
            "minecraft:command_block",
            "minecraft:repeating_command_block",
        ],
    ),
    ("minecraft:comparator", &["minecraft:comparator"]),
    ("minecraft:conduit", &["minecraft:conduit"]),
    (
        "minecraft:copper_golem_statue",
        &[
            "minecraft:copper_golem_statue",
            "minecraft:exposed_copper_golem_statue",
            "minecraft:oxidized_copper_golem_statue",
            "minecraft:waxed_copper_golem_statue",
            "minecraft:waxed_exposed_copper_golem_statue",
            "minecraft:waxed_oxidized_copper_golem_statue",
            "minecraft:waxed_weathered_copper_golem_statue",
            "minecraft:weathered_copper_golem_statue",
        ],
    ),
    ("minecraft:crafter", &["minecraft:crafter"]),
    ("minecraft:creaking_heart", &["minecraft:creaking_heart"]),
    (
        "minecraft:daylight_detector",
        &["minecraft:daylight_detector"],
    ),
    ("minecraft:decorated_pot", &["minecraft:decorated_pot"]),
    ("minecraft:dispenser", &["minecraft:dispenser"]),
    ("minecraft:dropper", &["minecraft:dropper"]),
    (
        "minecraft:enchanting_table",
        &["minecraft:enchanting_table"],
    ),
    ("minecraft:end_gateway", &["minecraft:end_gateway"]),
    ("minecraft:end_portal", &["minecraft:end_portal"]),
    ("minecraft:ender_chest", &["minecraft:ender_chest"]),
    ("minecraft:furnace", &["minecraft:furnace"]),
    (
        "minecraft:hanging_sign",
        &[
            "minecraft:acacia_hanging_sign",
            "minecraft:acacia_wall_hanging_sign",
            "minecraft:bamboo_hanging_sign",
            "minecraft:bamboo_wall_hanging_sign",
            "minecraft:birch_hanging_sign",
            "minecraft:birch_wall_hanging_sign",
            "minecraft:cherry_hanging_sign",
            "minecraft:cherry_wall_hanging_sign",
            "minecraft:crimson_hanging_sign",
            "minecraft:crimson_wall_hanging_sign",
            "minecraft:dark_oak_hanging_sign",
            "minecraft:dark_oak_wall_hanging_sign",
            "minecraft:jungle_hanging_sign",
            "minecraft:jungle_wall_hanging_sign",
            "minecraft:mangrove_hanging_sign",
            "minecraft:mangrove_wall_hanging_sign",
            "minecraft:oak_hanging_sign",
            "minecraft:oak_wall_hanging_sign",
            "minecraft:pale_oak_hanging_sign",
            "minecraft:pale_oak_wall_hanging_sign",
            "minecraft:poplar_hanging_sign",
            "minecraft:poplar_wall_hanging_sign",
            "minecraft:spruce_hanging_sign",
            "minecraft:spruce_wall_hanging_sign",
            "minecraft:warped_hanging_sign",
            "minecraft:warped_wall_hanging_sign",
        ],
    ),
    ("minecraft:hopper", &["minecraft:hopper"]),
    ("minecraft:jigsaw", &["minecraft:jigsaw"]),
    ("minecraft:jukebox", &["minecraft:jukebox"]),
    ("minecraft:lectern", &["minecraft:lectern"]),
    ("minecraft:mob_spawner", &["minecraft:spawner"]),
    ("minecraft:piston", &["minecraft:moving_piston"]),
    ("minecraft:potent_sulfur", &["minecraft:potent_sulfur"]),
    ("minecraft:sculk_catalyst", &["minecraft:sculk_catalyst"]),
    ("minecraft:sculk_sensor", &["minecraft:sculk_sensor"]),
    ("minecraft:sculk_shrieker", &["minecraft:sculk_shrieker"]),
    (
        "minecraft:shelf",
        &[
            "minecraft:acacia_shelf",
            "minecraft:bamboo_shelf",
            "minecraft:birch_shelf",
            "minecraft:cherry_shelf",
            "minecraft:crimson_shelf",
            "minecraft:dark_oak_shelf",
            "minecraft:jungle_shelf",
            "minecraft:mangrove_shelf",
            "minecraft:oak_shelf",
            "minecraft:pale_oak_shelf",
            "minecraft:poplar_shelf",
            "minecraft:spruce_shelf",
            "minecraft:warped_shelf",
        ],
    ),
    (
        "minecraft:shulker_box",
        &[
            "minecraft:black_shulker_box",
            "minecraft:blue_shulker_box",
            "minecraft:brown_shulker_box",
            "minecraft:cyan_shulker_box",
            "minecraft:gray_shulker_box",
            "minecraft:green_shulker_box",
            "minecraft:light_blue_shulker_box",
            "minecraft:light_gray_shulker_box",
            "minecraft:lime_shulker_box",
            "minecraft:magenta_shulker_box",
            "minecraft:orange_shulker_box",
            "minecraft:pink_shulker_box",
            "minecraft:purple_shulker_box",
            "minecraft:red_shulker_box",
            "minecraft:shulker_box",
            "minecraft:white_shulker_box",
            "minecraft:yellow_shulker_box",
        ],
    ),
    (
        "minecraft:sign",
        &[
            "minecraft:acacia_sign",
            "minecraft:acacia_wall_sign",
            "minecraft:bamboo_sign",
            "minecraft:bamboo_wall_sign",
            "minecraft:birch_sign",
            "minecraft:birch_wall_sign",
            "minecraft:cherry_sign",
            "minecraft:cherry_wall_sign",
            "minecraft:crimson_sign",
            "minecraft:crimson_wall_sign",
            "minecraft:dark_oak_sign",
            "minecraft:dark_oak_wall_sign",
            "minecraft:jungle_sign",
            "minecraft:jungle_wall_sign",
            "minecraft:mangrove_sign",
            "minecraft:mangrove_wall_sign",
            "minecraft:oak_sign",
            "minecraft:oak_wall_sign",
            "minecraft:pale_oak_sign",
            "minecraft:pale_oak_wall_sign",
            "minecraft:poplar_sign",
            "minecraft:poplar_wall_sign",
            "minecraft:spruce_sign",
            "minecraft:spruce_wall_sign",
            "minecraft:warped_sign",
            "minecraft:warped_wall_sign",
        ],
    ),
    (
        "minecraft:skull",
        &[
            "minecraft:creeper_head",
            "minecraft:creeper_wall_head",
            "minecraft:dragon_head",
            "minecraft:dragon_wall_head",
            "minecraft:piglin_head",
            "minecraft:piglin_wall_head",
            "minecraft:player_head",
            "minecraft:player_wall_head",
            "minecraft:skeleton_skull",
            "minecraft:skeleton_wall_skull",
            "minecraft:wither_skeleton_skull",
            "minecraft:wither_skeleton_wall_skull",
            "minecraft:zombie_head",
            "minecraft:zombie_wall_head",
        ],
    ),
    ("minecraft:smoker", &["minecraft:smoker"]),
    ("minecraft:structure_block", &["minecraft:structure_block"]),
    ("minecraft:test_block", &["minecraft:test_block"]),
    (
        "minecraft:test_instance_block",
        &["minecraft:test_instance_block"],
    ),
    ("minecraft:trapped_chest", &["minecraft:trapped_chest"]),
    ("minecraft:trial_spawner", &["minecraft:trial_spawner"]),
    ("minecraft:vault", &["minecraft:vault"]),
];

pub(super) struct BlockEntities {
    types: Registry,
    by_block: Vec<Option<i32>>,
}

impl BlockEntities {
    pub(super) fn load(types: Registry, blocks: &Blocks) -> Result<Self, OfficialError> {
        if types.len() != VALID_BLOCKS.len() {
            return Err(invalid(
                "block entity registry/validBlocks type count mismatch",
            ));
        }
        let mut seen_types = vec![false; types.len()];
        let mut by_block = vec![None; blocks.block_count()];
        for &(type_name, block_names) in VALID_BLOCKS {
            let id = types.id(type_name).ok_or_else(|| {
                invalid(format!("unknown official block entity type {type_name}"))
            })?;
            let protocol_id = i32::try_from(id).map_err(|_| {
                invalid(format!("block entity protocol ID exceeds i32: {type_name}"))
            })?;
            let seen = seen_types
                .get_mut(id as usize)
                .ok_or_else(|| invalid(format!("invalid block entity protocol ID: {type_name}")))?;
            if *seen || block_names.is_empty() {
                return Err(invalid(format!(
                    "duplicate or empty validBlocks type {type_name}"
                )));
            }
            *seen = true;
            for &block_name in block_names {
                let block = blocks.id(block_name).ok_or_else(|| {
                    invalid(format!("unknown official block entity block {block_name}"))
                })?;
                if blocks
                    .default_state(block)
                    .and_then(|state| blocks.block_id(state))
                    != Some(block)
                {
                    return Err(invalid(format!(
                        "missing official block state report: {block_name}"
                    )));
                }
                let entry = by_block
                    .get_mut(block.0 as usize)
                    .ok_or_else(|| invalid(format!("invalid official block ID: {block_name}")))?;
                if entry.replace(protocol_id).is_some() {
                    return Err(invalid(format!(
                        "duplicate validBlocks relation: {block_name}"
                    )));
                }
            }
        }
        if seen_types.contains(&false) {
            return Err(invalid("incomplete official validBlocks type coverage"));
        }
        Ok(Self { types, by_block })
    }

    fn for_block(&self, block: BlockId) -> Option<i32> {
        self.by_block.get(block.0 as usize).copied().flatten()
    }
}

impl OfficialData {
    pub fn block_entity_type_id(&self, name: &str) -> Option<i32> {
        self.block_entities
            .types
            .id(name)
            .and_then(|id| i32::try_from(id).ok())
    }

    pub fn block_entity_type_name(&self, protocol_id: i32) -> Option<&str> {
        self.block_entities
            .types
            .name(u32::try_from(protocol_id).ok()?)
    }

    /// Lookup the official validBlocks relationship for this state.
    pub fn block_entity_type_for_state(&self, state: BlockStateId) -> Option<i32> {
        self.block_entities.for_block(self.blocks.block_id(state)?)
    }

    /// Presence of a validBlocks relation, not setblock factory availability.
    pub fn block_requires_block_entity(&self, state: BlockStateId) -> bool {
        self.block_entity_type_for_state(state).is_some()
    }

    pub fn block_entity_type_count(&self) -> usize {
        self.block_entities.types.len()
    }
}
