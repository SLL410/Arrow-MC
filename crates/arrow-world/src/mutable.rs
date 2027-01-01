#![forbid(unsafe_code)]
//! Instance-local, single tick-owner mutable block overlay for [`LoadedDimension`].
//!
//! Connects directly to `arrow-world`'s shared [`BlockStateRead`] collision kernels
//! ([`is_solid_in`], [`block_aabbs_in`], [`move_aabb_in`], [`check_fluid_contacts_in`],
//! [`raycast_los_in`]) with zero heap overhead on the immutable fast path, and extracts
//! real Minecraft 26.3 Anvil `block_entities` into [`BlockEntityData`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, OnceLock};

use arrow_protocol::generated::blocks::BLOCK_STATE_COUNT;
use arrow_protocol::generated::registries::block_entity_type;
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use arrow_protocol::packets::chunk::BlockEntityData;
use bytes::Bytes;
use glam::DVec3;

use crate::collision::{
    BlockStateRead, ChunkCollisionData, CollisionSection, FluidContacts, MoveOutcome, RaycastHit,
    WorldAabb, block_aabbs_in, check_fluid_contacts_in, is_solid_in, move_aabb_in, raycast_los_in,
};
use crate::map::LoadedDimension;
use crate::types::{MIN_Y, SECTION_COUNT};

/// Alias for `arrow_protocol::packets::chunk::BlockEntityData`.
pub type BlockEntityEntry = BlockEntityData;

pub type ChunkPos = (i32, i32);
pub type BlockPos = (i32, i32, i32);

/// Inclusive minimum/maximum Y and the exact block-state override map.
pub type OverrideNeighborhood = (i32, i32, BTreeMap<BlockPos, u32>);

/// Official 26.3 BlockEntityType.validBlocks mapping, derived from the pinned
/// Mojang BlockEntityTypes registration and verified by iterating actual
/// registry entries with isValid(defaultBlockState()).
/// 191 valid block keys, 49 type IDs (moving piston is not setblock-created).
pub fn block_entity_type_for_block_key(key: &str) -> Option<i32> {
    let key = key.strip_prefix("minecraft:")?;
    let type_key = match key {
        "furnace" => "minecraft:furnace",
        "chest"
        | "copper_chest"
        | "exposed_copper_chest"
        | "oxidized_copper_chest"
        | "waxed_copper_chest"
        | "waxed_exposed_copper_chest"
        | "waxed_oxidized_copper_chest"
        | "waxed_weathered_copper_chest"
        | "weathered_copper_chest" => "minecraft:chest",
        "trapped_chest" => "minecraft:trapped_chest",
        "ender_chest" => "minecraft:ender_chest",
        "jukebox" => "minecraft:jukebox",
        "dispenser" => "minecraft:dispenser",
        "dropper" => "minecraft:dropper",
        "acacia_sign" | "acacia_wall_sign" | "bamboo_sign" | "bamboo_wall_sign" | "birch_sign"
        | "birch_wall_sign" | "cherry_sign" | "cherry_wall_sign" | "crimson_sign"
        | "crimson_wall_sign" | "dark_oak_sign" | "dark_oak_wall_sign" | "jungle_sign"
        | "jungle_wall_sign" | "mangrove_sign" | "mangrove_wall_sign" | "oak_sign"
        | "oak_wall_sign" | "pale_oak_sign" | "pale_oak_wall_sign" | "poplar_sign"
        | "poplar_wall_sign" | "spruce_sign" | "spruce_wall_sign" | "warped_sign"
        | "warped_wall_sign" => "minecraft:sign",
        "acacia_hanging_sign"
        | "acacia_wall_hanging_sign"
        | "bamboo_hanging_sign"
        | "bamboo_wall_hanging_sign"
        | "birch_hanging_sign"
        | "birch_wall_hanging_sign"
        | "cherry_hanging_sign"
        | "cherry_wall_hanging_sign"
        | "crimson_hanging_sign"
        | "crimson_wall_hanging_sign"
        | "dark_oak_hanging_sign"
        | "dark_oak_wall_hanging_sign"
        | "jungle_hanging_sign"
        | "jungle_wall_hanging_sign"
        | "mangrove_hanging_sign"
        | "mangrove_wall_hanging_sign"
        | "oak_hanging_sign"
        | "oak_wall_hanging_sign"
        | "pale_oak_hanging_sign"
        | "pale_oak_wall_hanging_sign"
        | "poplar_hanging_sign"
        | "poplar_wall_hanging_sign"
        | "spruce_hanging_sign"
        | "spruce_wall_hanging_sign"
        | "warped_hanging_sign"
        | "warped_wall_hanging_sign" => "minecraft:hanging_sign",
        "spawner" => "minecraft:mob_spawner",
        "creaking_heart" => "minecraft:creaking_heart",
        "moving_piston" => "minecraft:piston",
        "brewing_stand" => "minecraft:brewing_stand",
        "enchanting_table" => "minecraft:enchanting_table",
        "end_portal" => "minecraft:end_portal",
        "beacon" => "minecraft:beacon",
        "creeper_head"
        | "creeper_wall_head"
        | "dragon_head"
        | "dragon_wall_head"
        | "piglin_head"
        | "piglin_wall_head"
        | "player_head"
        | "player_wall_head"
        | "skeleton_skull"
        | "skeleton_wall_skull"
        | "wither_skeleton_skull"
        | "wither_skeleton_wall_skull"
        | "zombie_head"
        | "zombie_wall_head" => "minecraft:skull",
        "daylight_detector" => "minecraft:daylight_detector",
        "hopper" => "minecraft:hopper",
        "comparator" => "minecraft:comparator",
        "black_banner"
        | "black_wall_banner"
        | "blue_banner"
        | "blue_wall_banner"
        | "brown_banner"
        | "brown_wall_banner"
        | "cyan_banner"
        | "cyan_wall_banner"
        | "gray_banner"
        | "gray_wall_banner"
        | "green_banner"
        | "green_wall_banner"
        | "light_blue_banner"
        | "light_blue_wall_banner"
        | "light_gray_banner"
        | "light_gray_wall_banner"
        | "lime_banner"
        | "lime_wall_banner"
        | "magenta_banner"
        | "magenta_wall_banner"
        | "orange_banner"
        | "orange_wall_banner"
        | "pink_banner"
        | "pink_wall_banner"
        | "purple_banner"
        | "purple_wall_banner"
        | "red_banner"
        | "red_wall_banner"
        | "white_banner"
        | "white_wall_banner"
        | "yellow_banner"
        | "yellow_wall_banner" => "minecraft:banner",
        "structure_block" => "minecraft:structure_block",
        "end_gateway" => "minecraft:end_gateway",
        "chain_command_block" | "command_block" | "repeating_command_block" => {
            "minecraft:command_block"
        }
        "black_shulker_box"
        | "blue_shulker_box"
        | "brown_shulker_box"
        | "cyan_shulker_box"
        | "gray_shulker_box"
        | "green_shulker_box"
        | "light_blue_shulker_box"
        | "light_gray_shulker_box"
        | "lime_shulker_box"
        | "magenta_shulker_box"
        | "orange_shulker_box"
        | "pink_shulker_box"
        | "purple_shulker_box"
        | "red_shulker_box"
        | "shulker_box"
        | "white_shulker_box"
        | "yellow_shulker_box" => "minecraft:shulker_box",
        "conduit" => "minecraft:conduit",
        "barrel" => "minecraft:barrel",
        "smoker" => "minecraft:smoker",
        "blast_furnace" => "minecraft:blast_furnace",
        "lectern" => "minecraft:lectern",
        "bell" => "minecraft:bell",
        "jigsaw" => "minecraft:jigsaw",
        "campfire" | "soul_campfire" => "minecraft:campfire",
        "bee_nest" | "beehive" => "minecraft:beehive",
        "sculk_sensor" => "minecraft:sculk_sensor",
        "calibrated_sculk_sensor" => "minecraft:calibrated_sculk_sensor",
        "sculk_catalyst" => "minecraft:sculk_catalyst",
        "sculk_shrieker" => "minecraft:sculk_shrieker",
        "chiseled_bookshelf" => "minecraft:chiseled_bookshelf",
        "acacia_shelf" | "bamboo_shelf" | "birch_shelf" | "cherry_shelf" | "crimson_shelf"
        | "dark_oak_shelf" | "jungle_shelf" | "mangrove_shelf" | "oak_shelf" | "pale_oak_shelf"
        | "poplar_shelf" | "spruce_shelf" | "warped_shelf" => "minecraft:shelf",
        "suspicious_gravel" | "suspicious_sand" => "minecraft:brushable_block",
        "decorated_pot" => "minecraft:decorated_pot",
        "crafter" => "minecraft:crafter",
        "trial_spawner" => "minecraft:trial_spawner",
        "vault" => "minecraft:vault",
        "test_block" => "minecraft:test_block",
        "test_instance_block" => "minecraft:test_instance_block",
        "copper_golem_statue"
        | "exposed_copper_golem_statue"
        | "oxidized_copper_golem_statue"
        | "waxed_copper_golem_statue"
        | "waxed_exposed_copper_golem_statue"
        | "waxed_oxidized_copper_golem_statue"
        | "waxed_weathered_copper_golem_statue"
        | "weathered_copper_golem_statue" => "minecraft:copper_golem_statue",
        "potent_sulfur" => "minecraft:potent_sulfur",
        _ => return None,
    };
    block_entity_type::by_name(type_key)
}

pub fn block_entity_type_for_state(state_id: u32) -> Option<i32> {
    let key =
        arrow_protocol::generated::blocks::block_name_for_state(i32::try_from(state_id).ok()?)?;
    block_entity_type_for_block_key(key)
}

/// Actual default full and public update NBT from Mojang 26.3 constructors,
/// captured after VanillaRegistries.createWorldLookup and binding official
/// item data components. Inner JAR SHA-256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
/// Capture SHA-256 a4d5807d7303ce63f0e5bdbed5f66ce83504d5abee944f6eb0f554d953284ac2.
/// All 190 default factories agree on one full/update pair per 48 type IDs.
/// Kept as canonical anonymous network NBT, not a generic placeholder.
fn default_block_entity_tags(
    type_id: i32,
) -> Result<(NbtCompound, Option<NbtCompound>), EditError> {
    let key = block_entity_type::by_id(type_id).ok_or(EditError::InvalidBlockEntity)?;
    let (full, update) = match key {
        "minecraft:furnace" => (
            concat!(
                "0a03000e6c69745f746f74616c5f74696d65000000000a000a636f6d706f6e656e747300030012636f6f6b696e675f74696d",
                "655f7370656e740000000005001073706565645f6d756c7469706c6965723f80000003000178000000000300017900000000",
                "030012636f6f6b696e675f746f74616c5f74696d65000000000900054974656d7300000000000300017a0000000008000269",
                "6400116d696e6563726166743a6675726e6163650300126c69745f74696d655f72656d61696e696e67000000000a000b5265",
                "6369706573557365640000",
            ),
            "0a00",
        ),
        "minecraft:chest" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "00000800026964000f6d696e6563726166743a636865737400",
            ),
            "0a00",
        ),
        "minecraft:trapped_chest" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "0000080002696400176d696e6563726166743a747261707065645f636865737400",
            ),
            "0a00",
        ),
        "minecraft:ender_chest" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400156d696e65",
                "63726166743a656e6465725f636865737400",
            ),
            "0a00",
        ),
        "minecraft:jukebox" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400116d696e65",
                "63726166743a6a756b65626f7800",
            ),
            "0a00",
        ),
        "minecraft:dispenser" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "0000080002696400136d696e6563726166743a64697370656e73657200",
            ),
            "0a00",
        ),
        "minecraft:dropper" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "0000080002696400116d696e6563726166743a64726f7070657200",
            ),
            "0a00",
        ),
        "minecraft:sign" => (
            concat!(
                "0a0a00096261636b5f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900",
                "086d6573736167657308000000040000000000000000000a000a636f6d706f6e656e74730001000869735f77617865640003",
                "0001780000000003000179000000000300017a000000000800026964000e6d696e6563726166743a7369676e0a000a66726f",
                "6e745f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900086d65737361",
                "676573080000000400000000000000000000",
            ),
            concat!(
                "0a0a00096261636b5f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900",
                "086d65737361676573080000000400000000000000000001000869735f7761786564000a000a66726f6e745f746578740100",
                "106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900086d65737361676573080000000400",
                "000000000000000000",
            ),
        ),
        "minecraft:hanging_sign" => (
            concat!(
                "0a0a00096261636b5f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900",
                "086d6573736167657308000000040000000000000000000a000a636f6d706f6e656e74730001000869735f77617865640003",
                "0001780000000003000179000000000300017a00000000080002696400166d696e6563726166743a68616e67696e675f7369",
                "676e0a000a66726f6e745f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b",
                "0900086d65737361676573080000000400000000000000000000",
            ),
            concat!(
                "0a0a00096261636b5f746578740100106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900",
                "086d65737361676573080000000400000000000000000001000869735f7761786564000a000a66726f6e745f746578740100",
                "106861735f676c6f77696e675f7465787400080005636f6c6f720005626c61636b0900086d65737361676573080000000400",
                "000000000000000000",
            ),
        ),
        "minecraft:mob_spawner" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000200114d61784e6561726279456e74697469657300060200135265717569726564506c",
                "6179657252616e6765001002000a537061776e436f756e74000402000d4d6178537061776e44656c6179032002000544656c",
                "61790014030001780000000003000179000000000300017a00000000080002696400156d696e6563726166743a6d6f625f73",
                "7061776e657202000a537061776e52616e6765000402000d4d696e537061776e44656c617900c809000f537061776e506f74",
                "656e7469616c73000000000000",
            ),
            concat!(
                "0a0200114d61784e6561726279456e74697469657300060200135265717569726564506c6179657252616e6765001002000a",
                "537061776e436f756e74000402000d4d6178537061776e44656c6179032002000a537061776e52616e676500040200054465",
                "6c6179001402000d4d696e537061776e44656c617900c800",
            ),
        ),
        "minecraft:creaking_heart" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400186d696e65",
                "63726166743a637265616b696e675f686561727400",
            ),
            "0a00",
        ),
        "minecraft:brewing_stand" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000300044675656c0000000005001073706565645f6d756c7469706c6965723f80000003",
                "0001780000000003000179000000000900054974656d7300000000000300017a00000000080002696400176d696e65637261",
                "66743a62726577696e675f7374616e640300084272657754696d650000000003000f746f74616c5f627265775f74696d6500",
                "00000003000a746f74616c5f6675656c0000000000",
            ),
            "0a00",
        ),
        "minecraft:enchanting_table" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a000000000800026964001a6d696e65",
                "63726166743a656e6368616e74696e675f7461626c6500",
            ),
            "0a00",
        ),
        "minecraft:end_portal" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400146d696e65",
                "63726166743a656e645f706f7274616c00",
            ),
            "0a00",
        ),
        "minecraft:beacon" => (
            concat!(
                "0a0a000a636f6d706f6e656e74730003000178000000000300064c6576656c730000000003000179000000000300017a0000",
                "0000080002696400106d696e6563726166743a626561636f6e00",
            ),
            "0a0300064c6576656c730000000000",
        ),
        "minecraft:skull" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a000000000800026964000f6d696e65",
                "63726166743a736b756c6c00",
            ),
            "0a00",
        ),
        "minecraft:daylight_detector" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a000000000800026964001b6d696e65",
                "63726166743a6461796c696768745f6465746563746f7200",
            ),
            "0a00",
        ),
        "minecraft:hopper" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000300105472616e73666572436f6f6c646f776effffffff030001780000000003000179",
                "000000000900054974656d7300000000000300017a00000000080002696400106d696e6563726166743a686f7070657200",
            ),
            "0a00",
        ),
        "minecraft:comparator" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400146d696e65",
                "63726166743a636f6d70617261746f7203000c4f75747075745369676e616c0000000000",
            ),
            "0a00",
        ),
        "minecraft:banner" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400106d696e65",
                "63726166743a62616e6e657200",
            ),
            "0a0a000a636f6d706f6e656e74730000",
        ),
        "minecraft:structure_block" => (
            concat!(
                "0a0800086d6574616461746100000800066d6972726f7200044e4f4e450a000a636f6d706f6e656e74730001000e69676e6f",
                "7265456e74697469657301010007706f776572656400040004736565640000000000000000080006617574686f7200000800",
                "08726f746174696f6e00044e4f4e45030004706f7358000000000800046d6f646500044c4f4144030004706f735900000001",
                "03000573697a655800000000030004706f735a00000000050009696e746567726974793f80000001000773686f7761697200",
                "0800046e616d650000030001780000000003000179000000000300017a00000000080002696400196d696e6563726166743a",
                "7374727563747572655f626c6f636b0100067374726963740003000573697a65590000000003000573697a655a0000000001",
                "000f73686f77626f756e64696e67626f780100",
            ),
            concat!(
                "0a0800086d6574616461746100000800066d6972726f7200044e4f4e4501000e69676e6f7265456e74697469657301010007",
                "706f776572656400040004736565640000000000000000080006617574686f720000080008726f746174696f6e00044e4f4e",
                "45030004706f7358000000000800046d6f646500044c4f4144030004706f73590000000103000573697a6558000000000300",
                "04706f735a00000000050009696e746567726974793f80000001000773686f77616972000800046e616d6500000100067374",
                "726963740003000573697a65590000000003000573697a655a0000000001000f73686f77626f756e64696e67626f780100",
            ),
        ),
        "minecraft:end_gateway" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400156d696e65",
                "63726166743a656e645f67617465776179040003416765000000000000000000",
            ),
            "0a040003416765000000000000000000",
        ),
        "minecraft:command_block" => (
            concat!(
                "0a01000c636f6e646974696f6e4d6574000100046175746f000a000a636f6d706f6e656e747300010007706f776572656400",
                "080007436f6d6d616e640000030001780000000003000179000000000300017a00000000080002696400176d696e65637261",
                "66743a636f6d6d616e645f626c6f636b03000c53756363657373436f756e740000000001000b547261636b4f757470757401",
                "0100135570646174654c617374457865637574696f6e0100",
            ),
            "0a00",
        ),
        "minecraft:shulker_box" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400156d696e65",
                "63726166743a7368756c6b65725f626f7800",
            ),
            "0a00",
        ),
        "minecraft:conduit" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400116d696e65",
                "63726166743a636f6e6475697400",
            ),
            "0a00",
        ),
        "minecraft:barrel" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "0000080002696400106d696e6563726166743a62617272656c00",
            ),
            "0a00",
        ),
        "minecraft:smoker" => (
            concat!(
                "0a03000e6c69745f746f74616c5f74696d65000000000a000a636f6d706f6e656e747300030012636f6f6b696e675f74696d",
                "655f7370656e740000000005001073706565645f6d756c7469706c6965723f80000003000178000000000300017900000000",
                "030012636f6f6b696e675f746f74616c5f74696d65000000000900054974656d7300000000000300017a0000000008000269",
                "6400106d696e6563726166743a736d6f6b65720300126c69745f74696d655f72656d61696e696e67000000000a000b526563",
                "69706573557365640000",
            ),
            "0a00",
        ),
        "minecraft:blast_furnace" => (
            concat!(
                "0a03000e6c69745f746f74616c5f74696d65000000000a000a636f6d706f6e656e747300030012636f6f6b696e675f74696d",
                "655f7370656e740000000005001073706565645f6d756c7469706c6965723f80000003000178000000000300017900000000",
                "030012636f6f6b696e675f746f74616c5f74696d65000000000900054974656d7300000000000300017a0000000008000269",
                "6400176d696e6563726166743a626c6173745f6675726e6163650300126c69745f74696d655f72656d61696e696e67000000",
                "000a000b52656369706573557365640000",
            ),
            "0a00",
        ),
        "minecraft:lectern" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400116d696e65",
                "63726166743a6c65637465726e00",
            ),
            "0a00",
        ),
        "minecraft:bell" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a000000000800026964000e6d696e65",
                "63726166743a62656c6c00",
            ),
            "0a00",
        ),
        "minecraft:jigsaw" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000800056a6f696e740008726f6c6c61626c650800046e616d65000f6d696e6563726166",
                "743a656d707479080004706f6f6c000f6d696e6563726166743a656d70747908000b66696e616c5f7374617465000d6d696e",
                "6563726166743a616972030012706c6163656d656e745f7072696f7269747900000000030001780000000003001273656c65",
                "6374696f6e5f7072696f726974790000000003000179000000000300017a00000000080002696400106d696e656372616674",
                "3a6a6967736177080006746172676574000f6d696e6563726166743a656d70747900",
            ),
            concat!(
                "0a0800056a6f696e740008726f6c6c61626c650800046e616d65000f6d696e6563726166743a656d707479080004706f6f6c",
                "000f6d696e6563726166743a656d70747908000b66696e616c5f7374617465000d6d696e6563726166743a61697203001270",
                "6c6163656d656e745f7072696f726974790000000003001273656c656374696f6e5f7072696f726974790000000008000674",
                "6172676574000f6d696e6563726166743a656d70747900",
            ),
        ),
        "minecraft:campfire" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000900054974656d7300000000000300017a0000",
                "00000b000c436f6f6b696e6754696d657300000004000000000000000000000000000000000b0011436f6f6b696e67546f74",
                "616c54696d65730000000400000000000000000000000000000000080002696400126d696e6563726166743a63616d706669",
                "726500",
            ),
            "0a0900054974656d73000000000000",
        ),
        "minecraft:beehive" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400116d696e65",
                "63726166743a6265656869766509000462656573000000000000",
            ),
            "0a00",
        ),
        "minecraft:sculk_sensor" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000300186c6173745f766962726174696f6e5f6672657175656e6379000000000a00086c",
                "697374656e65720a000873656c6563746f720400047469636bffffffffffffffff0003000b6576656e745f64656c61790000",
                "000000030001780000000003000179000000000300017a00000000080002696400166d696e6563726166743a7363756c6b5f",
                "73656e736f7200",
            ),
            "0a00",
        ),
        "minecraft:calibrated_sculk_sensor" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000300186c6173745f766962726174696f6e5f6672657175656e6379000000000a00086c",
                "697374656e65720a000873656c6563746f720400047469636bffffffffffffffff0003000b6576656e745f64656c61790000",
                "000000030001780000000003000179000000000300017a00000000080002696400216d696e6563726166743a63616c696272",
                "617465645f7363756c6b5f73656e736f7200",
            ),
            "0a00",
        ),
        "minecraft:sculk_catalyst" => (
            concat!(
                "0a090007637572736f727300000000000a000a636f6d706f6e656e747300030001780000000003000179000000000300017a",
                "00000000080002696400186d696e6563726166743a7363756c6b5f636174616c79737400",
            ),
            "0a00",
        ),
        "minecraft:sculk_shrieker" => (
            concat!(
                "0a03000d7761726e696e675f6c6576656c000000000a000a636f6d706f6e656e7473000a00086c697374656e65720a000873",
                "656c6563746f720400047469636bffffffffffffffff0003000b6576656e745f64656c617900000000000300017800000000",
                "03000179000000000300017a00000000080002696400186d696e6563726166743a7363756c6b5f73687269656b657200",
            ),
            "0a00",
        ),
        "minecraft:chiseled_bookshelf" => (
            concat!(
                "0a0300146c6173745f696e74657261637465645f736c6f74ffffffff0a000a636f6d706f6e656e7473000300017800000000",
                "03000179000000000900054974656d7300000000000300017a000000000800026964001c6d696e6563726166743a63686973",
                "656c65645f626f6f6b7368656c6600",
            ),
            "0a00",
        ),
        "minecraft:shelf" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300010015616c69676e5f6974656d735f746f5f626f74746f6d0003000178000000000300",
                "0179000000000900054974656d7300000000000300017a000000000800026964000f6d696e6563726166743a7368656c6600",
            ),
            "0a010015616c69676e5f6974656d735f746f5f626f74746f6d000900054974656d73000000000000",
        ),
        "minecraft:brushable_block" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400196d696e65",
                "63726166743a627275736861626c655f626c6f636b00",
            ),
            "0a00",
        ),
        "minecraft:decorated_pot" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400176d696e65",
                "63726166743a6465636f72617465645f706f7400",
            ),
            "0a00",
        ),
        "minecraft:crafter" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000300186372616674696e675f7469636b735f72656d61696e696e670000000003000974",
                "72696767657265640000000003000178000000000b000e64697361626c65645f736c6f747300000000030001790000000009",
                "00054974656d7300000000000300017a00000000080002696400116d696e6563726166743a6372616674657200",
            ),
            "0a00",
        ),
        "minecraft:trial_spawner" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a00000000080002696400176d696e65",
                "63726166743a747269616c5f737061776e657200",
            ),
            "0a00",
        ),
        "minecraft:vault" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000a000b7365727665725f6461746100030001780000000003000179000000000300017a",
                "000000000800026964000f6d696e6563726166743a7661756c740a0006636f6e6669670a00086b65795f6974656d03000563",
                "6f756e7400000001080002696400136d696e6563726166743a747269616c5f6b657900000a000b7368617265645f64617461",
                "0000",
            ),
            "0a0a000b7368617265645f646174610000",
        ),
        "minecraft:test_block" => (
            concat!(
                "0a0800046d6f6465000573746172740a000a636f6d706f6e656e747300010007706f77657265640003000178000000000300",
                "0179000000000300017a00000000080002696400146d696e6563726166743a746573745f626c6f636b0800076d6573736167",
                "65000000",
            ),
            "0a0800046d6f646500057374617274010007706f7765726564000800076d657373616765000000",
        ),
        "minecraft:test_instance_block" => (
            concat!(
                "0a0a000a636f6d706f6e656e7473000a0004646174610b000473697a650000000300000000000000000000000001000f6967",
                "6e6f72655f656e74697469657300080008726f746174696f6e00046e6f6e650800067374617475730007636c656172656400",
                "030001780000000003000179000000000300017a000000000800026964001d6d696e6563726166743a746573745f696e7374",
                "616e63655f626c6f636b00",
            ),
            concat!(
                "0a0a0004646174610b000473697a650000000300000000000000000000000001000f69676e6f72655f656e74697469657300",
                "080008726f746174696f6e00046e6f6e650800067374617475730007636c65617265640000",
            ),
        ),
        "minecraft:copper_golem_statue" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030001780000000003000179000000000300017a000000000800026964001d6d696e65",
                "63726166743a636f707065725f676f6c656d5f73746174756500",
            ),
            "0a00",
        ),
        "minecraft:potent_sulfur" => (
            concat!(
                "0a0a000a636f6d706f6e656e747300030009636f756e74646f776effffffff03000178000000000300017900000000030001",
                "7a00000000080002696400176d696e6563726166743a706f74656e745f73756c66757200",
            ),
            "0a00",
        ),
        _ => return Err(EditError::InvalidBlockEntity),
    };
    let full = decode_default_compound(full)?;
    let update = decode_default_compound(update)?;
    Ok((full, (!update.is_empty()).then_some(update)))
}

fn decode_default_compound(hex: &str) -> Result<NbtCompound, EditError> {
    fn nibble(c: u8) -> Result<u8, EditError> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            _ => Err(EditError::InvalidBlockEntity),
        }
    }
    if !hex.len().is_multiple_of(2) {
        return Err(EditError::InvalidBlockEntity);
    }
    let mut data = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().as_chunks::<2>().0 {
        data.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    let mut reader = arrow_protocol::types::PacketReader::new(&data);
    let compound = arrow_protocol::nbt::decode_network_compound(&mut reader)
        .map_err(|_| EditError::InvalidBlockEntity)?;
    if !reader.is_empty() {
        return Err(EditError::InvalidBlockEntity);
    }
    Ok(compound)
}

fn is_sign_type(key: &str) -> bool {
    matches!(key, "minecraft:sign" | "minecraft:hanging_sign")
}

/// Pinned 26.3 classfile audit: all these container classes and their
/// actual parent chain inherit BlockEntity.getUpdateTag, whose bytecode
/// only constructs a new empty CompoundTag. Campfire/Shelf override it
/// with native ContainerHelper.saveAllItems for visible items; they are
/// deliberately NOT in this family.
fn private_inventory_type(key: &str) -> bool {
    matches!(
        key,
        "minecraft:chest"
            | "minecraft:trapped_chest"
            | "minecraft:barrel"
            | "minecraft:ender_chest"
            | "minecraft:hopper"
            | "minecraft:furnace"
            | "minecraft:smoker"
            | "minecraft:blast_furnace"
            | "minecraft:dispenser"
            | "minecraft:dropper"
            | "minecraft:shulker_box"
            | "minecraft:brewing_stand"
            | "minecraft:crafter"
            | "minecraft:lectern"
            | "minecraft:chiseled_bookshelf"
    )
}

fn sign_messages(tag: &NbtTag) -> bool {
    matches!(tag, NbtTag::List(lines) if lines.len() == 4
        && lines.iter().all(|line| matches!(line, NbtTag::String(_) | NbtTag::Compound(_) | NbtTag::List(_))))
}

/// Project the real SignText codec fields; do not accept a caller-provided
/// arbitrary public NBT compound. For imported wire-only rows preserve
/// available valid fields, without filling missing data from guessed text.
fn sign_public_tag(full: &NbtCompound, require_complete: bool) -> Option<NbtCompound> {
    let mut out = NbtCompound::new();
    for field in ["back_text", "is_waxed", "front_text"] {
        if field == "is_waxed" {
            match full.get(field) {
                Some(NbtTag::Byte(value)) if matches!(*value, 0 | 1) => {
                    out.insert(field, NbtTag::Byte(*value))
                }
                _ if require_complete => return None,
                _ => {}
            }
            continue;
        }
        let Some(text) = full.get_compound(field) else {
            if require_complete {
                return None;
            }
            continue;
        };
        let mut public = NbtCompound::new();
        for key in ["has_glowing_text", "color", "messages", "filtered_messages"] {
            let value = text.get(key);
            let valid = match (key, value) {
                ("has_glowing_text", Some(NbtTag::Byte(0 | 1))) => true,
                ("color", Some(NbtTag::String(color))) => matches!(
                    color.as_str(),
                    "white"
                        | "orange"
                        | "magenta"
                        | "light_blue"
                        | "yellow"
                        | "lime"
                        | "pink"
                        | "gray"
                        | "light_gray"
                        | "cyan"
                        | "purple"
                        | "blue"
                        | "brown"
                        | "green"
                        | "red"
                        | "black"
                ),
                ("messages" | "filtered_messages", Some(value)) => sign_messages(value),
                _ => false,
            };
            if valid {
                public.insert(key, value?.clone());
            } else if require_complete && (key != "filtered_messages" || value.is_some()) {
                return None;
            }
        }
        if !public.is_empty() {
            out.insert(field, NbtTag::Compound(public));
        }
    }
    Some(out)
}

/// Last wire-boundary protection also applies to imported/generated rows.
/// Their legacy NBT is not a trusted full owner postimage. Never pass
/// server-private container inventory fields into the chunk packet.
pub(crate) fn public_block_entity_row(row: &BlockEntityData) -> BlockEntityData {
    let mut row = row.clone();
    let Some(key) = block_entity_type::by_id(row.block_entity_type) else {
        row.nbt = None;
        return row;
    };
    if private_inventory_type(key) {
        row.nbt = None;
        return row;
    }
    let Some(NbtTag::Compound(tag)) = row.nbt.as_ref() else {
        row.nbt = None;
        return row;
    };
    if is_sign_type(key) {
        row.nbt = sign_public_tag(tag, false)
            .filter(|n| !n.is_empty())
            .map(NbtTag::Compound);
        return row;
    }
    let mut public = NbtCompound::new();
    for (field, value) in tag.entries() {
        let visible_items = matches!(key, "minecraft:campfire" | "minecraft:shelf");
        if matches!(
            field.as_str(),
            "LootTable"
                | "LootTableSeed"
                | "loot_table"
                | "loot_table_seed"
                | "Lock"
                | "lock"
                | "Inventory"
                | "inventory"
                | "server_data"
                | "serverData"
                | "bees"
        ) || (matches!(field.as_str(), "Items" | "items") && !visible_items)
            || (key == "minecraft:decorated_pot" && field == "item")
        {
            continue;
        }
        public.insert(field.clone(), value.clone());
    }
    row.nbt = (!public.is_empty()).then_some(NbtTag::Compound(public));
    row
}

/// A real block-entity postimage. Full owner data is distinct from the
/// type-specific public update tag; private inventory/lock data is not
/// automatically copied into a client packet.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockEntityReplacement {
    pub type_id: i32,
    pub full: NbtCompound,
}

impl BlockEntityReplacement {
    pub fn vanilla_default(state_id: u32, pos: BlockPos) -> Result<Option<Self>, EditError> {
        let Some(type_id) = block_entity_type_for_state(state_id) else {
            return Ok(None);
        };
        if block_entity_type::by_id(type_id) == Some("minecraft:piston") {
            return Ok(None);
        }
        let (mut full, _) = default_block_entity_tags(type_id)?;
        full.insert("x", NbtTag::Int(pos.0));
        full.insert("y", NbtTag::Int(pos.1));
        full.insert("z", NbtTag::Int(pos.2));
        Ok(Some(Self { type_id, full }))
    }

    fn wire(&self, state_id: u32, pos: BlockPos) -> Result<BlockEntityData, EditError> {
        let key = block_entity_type::by_id(self.type_id).ok_or(EditError::InvalidBlockEntity)?;
        if block_entity_type_for_state(state_id) != Some(self.type_id)
            || self.full.get_str("id") != Some(key)
            || self.full.get_int("x") != Some(pos.0)
            || self.full.get_int("y") != Some(pos.1)
            || self.full.get_int("z") != Some(pos.2)
        {
            return Err(EditError::InvalidBlockEntity);
        }
        // Verify both roots can actually be encoded. An owner replacement is
        // rejected before a block or its existing block entity can change.
        let mut full_bytes = bytes::BytesMut::new();
        arrow_protocol::nbt::encode_network_compound(&self.full, &mut full_bytes)
            .map_err(|_| EditError::InvalidBlockEntity)?;
        let (mut default_full, default_update) = default_block_entity_tags(self.type_id)?;
        default_full.insert("x", NbtTag::Int(pos.0));
        default_full.insert("y", NbtTag::Int(pos.1));
        default_full.insert("z", NbtTag::Int(pos.2));
        let update = if is_sign_type(key) {
            Some(sign_public_tag(&self.full, true).ok_or(EditError::InvalidBlockEntity)?)
        } else {
            // Actual official default update tags are available for all 48
            // constructors. Nondefault changes require a real type-specific
            // projection; only proven private container payloads may differ
            // while their chunk tag remains empty.
            if self.full != default_full && !private_inventory_type(key) {
                return Err(EditError::InvalidBlockEntity);
            }
            if private_inventory_type(key) {
                None
            } else {
                default_update
            }
        };
        if let Some(update) = &update {
            let mut bytes = bytes::BytesMut::new();
            arrow_protocol::nbt::encode_network_compound(update, &mut bytes)
                .map_err(|_| EditError::InvalidBlockEntity)?;
        }
        Ok(BlockEntityData {
            local_x: pos.0.rem_euclid(16) as u8,
            y: i16::try_from(pos.1).map_err(|_| EditError::OutsideDimension)?,
            local_z: pos.2.rem_euclid(16) as u8,
            block_entity_type: self.type_id,
            nbt: update.filter(|n| !n.is_empty()).map(NbtTag::Compound),
        })
    }
}

/// World section coordinate (`block_coord.div_euclid(16)`), NOT offset from `MIN_SECTION_Y`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SectionPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PendingBlockEdit {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub state_id: u32,
}

impl PendingBlockEdit {
    pub const fn new(x: i32, y: i32, z: i32, state_id: u32) -> Self {
        Self { x, y, z, state_id }
    }

    pub const fn pos(self) -> BlockPos {
        (self.x, self.y, self.z)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockChangeRecord {
    pub pos: BlockPos,
    pub old_state_id: u32,
    pub new_state_id: u32,
    pub section: SectionPos,
    /// `SectionBlocksUpdate` relative position: X bits `11..8`, Z bits `7..4`, Y bits `3..0`.
    pub packed_section_pos: u16,
    pub revision: u64,
    pub block_entity_changed: bool,
}

impl BlockChangeRecord {
    pub fn changed(self) -> bool {
        self.old_state_id != self.new_state_id || self.block_entity_changed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    OutsideDimension,
    MissingBaseChunk,
    UnknownStateId,
    InvalidBlockEntity,
    RevisionExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    UnpublishedEdits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectedEdit {
    Invalid(EditError),
    /// The write was NOT applied because a player's AABB overlaps the proposed solid shape.
    PlayerOverlap,
    /// Invalid (NaN, non-finite, empty/inverted) supplied player bounds.
    InvalidPlayerBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditRejection {
    pub edit: PendingBlockEdit,
    pub reason: RejectedEdit,
}

fn max_y_exclusive() -> i64 {
    i64::from(MIN_Y) + (SECTION_COUNT as i64) * 16
}

#[inline]
pub fn chunk_and_local_key(x: i32, y: i32, z: i32) -> Option<(ChunkPos, u32)> {
    let dy = i64::from(y) - i64::from(MIN_Y);
    if dy < 0 || i64::from(y) >= max_y_exclusive() {
        return None;
    }
    let y_bits = u32::try_from(dy).ok()?.checked_mul(256)?;
    let key = y_bits | ((z.rem_euclid(16) as u32) << 4) | x.rem_euclid(16) as u32;
    Some(((x.div_euclid(16), z.div_euclid(16)), key))
}

fn unpack_local_key(chunk: ChunkPos, key: u32) -> Option<BlockPos> {
    let x = i64::from(chunk.0) * 16 + i64::from(key & 15);
    let z = i64::from(chunk.1) * 16 + i64::from((key >> 4) & 15);
    let y = i64::from(MIN_Y) + i64::from(key >> 8);
    if y >= max_y_exclusive() {
        return None;
    }
    Some((
        i32::try_from(x).ok()?,
        i32::try_from(y).ok()?,
        i32::try_from(z).ok()?,
    ))
}

#[inline]
fn section_pos(x: i32, y: i32, z: i32) -> SectionPos {
    SectionPos {
        x: x.div_euclid(16),
        y: y.div_euclid(16),
        z: z.div_euclid(16),
    }
}

#[inline]
fn section_relative(x: i32, y: i32, z: i32) -> u16 {
    ((x.rem_euclid(16) as u16) << 8) | ((z.rem_euclid(16) as u16) << 4) | y.rem_euclid(16) as u16
}

/// Collision kernel interface backed by `arrow-world`'s shared [`BlockStateRead`] physics.
pub trait CollisionKernel: Send + Sync {
    fn is_known_state(&self, state_id: u32) -> bool;
    fn is_solid(&self, source: &dyn BlockStateRead, x: i32, y: i32, z: i32) -> bool;
    fn move_aabb(
        &self,
        source: &dyn BlockStateRead,
        aabb: WorldAabb,
        delta: DVec3,
        step_height: f64,
    ) -> MoveOutcome;
    fn raycast_los(
        &self,
        source: &dyn BlockStateRead,
        origin: DVec3,
        target: DVec3,
    ) -> Option<RaycastHit>;
    fn placement_conflicts(
        &self,
        candidate: &dyn BlockStateRead,
        edit: PendingBlockEdit,
        players: &[WorldAabb],
    ) -> bool;
}

/// Production Arrow 26.3 collision kernel delegating directly to `arrow-world`'s shared
/// [`is_solid_in`], [`block_aabbs_in`], [`move_aabb_in`], and [`raycast_los_in`] algorithms.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArrowCollisionKernel;

impl CollisionKernel for ArrowCollisionKernel {
    #[inline]
    fn is_known_state(&self, state_id: u32) -> bool {
        (state_id as usize) < BLOCK_STATE_COUNT
    }

    #[inline]
    fn is_solid(&self, source: &dyn BlockStateRead, x: i32, y: i32, z: i32) -> bool {
        is_solid_in(source, x, y, z)
    }

    #[inline]
    fn move_aabb(
        &self,
        source: &dyn BlockStateRead,
        aabb: WorldAabb,
        delta: DVec3,
        step_height: f64,
    ) -> MoveOutcome {
        move_aabb_in(source, aabb, delta, step_height)
    }

    #[inline]
    fn raycast_los(
        &self,
        source: &dyn BlockStateRead,
        origin: DVec3,
        target: DVec3,
    ) -> Option<RaycastHit> {
        raycast_los_in(source, origin, target)
    }

    fn placement_conflicts(
        &self,
        candidate: &dyn BlockStateRead,
        edit: PendingBlockEdit,
        players: &[WorldAabb],
    ) -> bool {
        let mut aabbs = Vec::with_capacity(4);
        block_aabbs_in(candidate, edit.x, edit.y, edit.z, &mut aabbs);
        if aabbs.is_empty() {
            return false;
        }
        players
            .iter()
            .any(|p| aabbs.iter().any(|shape| shape.intersects(p)))
    }
}

/// Optional strongly-typed closure adapter for custom collision kernels.
pub struct SharedCollisionKernel<S, I, M, R, P> {
    pub known_state: S,
    pub solid: I,
    pub sweep: M,
    pub raycast: R,
    pub placement: P,
}

impl<S, I, M, R, P> CollisionKernel for SharedCollisionKernel<S, I, M, R, P>
where
    S: Fn(u32) -> bool + Send + Sync,
    I: Fn(&dyn BlockStateRead, i32, i32, i32) -> bool + Send + Sync,
    M: Fn(&dyn BlockStateRead, WorldAabb, DVec3, f64) -> MoveOutcome + Send + Sync,
    R: Fn(&dyn BlockStateRead, DVec3, DVec3) -> Option<RaycastHit> + Send + Sync,
    P: Fn(&dyn BlockStateRead, PendingBlockEdit, &[WorldAabb]) -> bool + Send + Sync,
{
    fn is_known_state(&self, id: u32) -> bool {
        (self.known_state)(id)
    }

    fn is_solid(&self, s: &dyn BlockStateRead, x: i32, y: i32, z: i32) -> bool {
        (self.solid)(s, x, y, z)
    }

    fn move_aabb(&self, s: &dyn BlockStateRead, a: WorldAabb, d: DVec3, h: f64) -> MoveOutcome {
        (self.sweep)(s, a, d, h)
    }

    fn raycast_los(&self, s: &dyn BlockStateRead, o: DVec3, t: DVec3) -> Option<RaycastHit> {
        (self.raycast)(s, o, t)
    }

    fn placement_conflicts(
        &self,
        s: &dyn BlockStateRead,
        e: PendingBlockEdit,
        p: &[WorldAabb],
    ) -> bool {
        (self.placement)(s, e, p)
    }
}

/// Overlay preview for validating one edit without mutating live state.
struct CandidateView<'a> {
    layer: &'a MutableDimensionLayer,
    edit: PendingBlockEdit,
}

impl BlockStateRead for CandidateView<'_> {
    #[inline]
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        if (x, y, z) == self.edit.pos() {
            self.edit.state_id
        } else {
            self.layer.get_block_state(x, y, z)
        }
    }
}

/// Complete postimage preview for multi-cell placement/shape checks.
struct BatchCandidateView<'a> {
    layer: &'a MutableDimensionLayer,
    edits: &'a BTreeMap<BlockPos, u32>,
}

impl BlockStateRead for BatchCandidateView<'_> {
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        self.edits
            .get(&(x, y, z))
            .copied()
            .unwrap_or_else(|| self.layer.get_block_state(x, y, z))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanoutKind {
    BlockUpdate,
    SectionBlocksUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionBlockDelta {
    pub packed_pos: u16,
    pub state_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionDelta {
    pub section: SectionPos,
    /// Sorted by protocol relative position. One final state per position.
    pub entries: Vec<SectionBlockDelta>,
}

impl SectionDelta {
    pub fn kind(&self) -> FanoutKind {
        if self.entries.len() == 1 {
            FanoutKind::BlockUpdate
        } else {
            FanoutKind::SectionBlocksUpdate
        }
    }

    pub fn absolute_position(&self, entry: SectionBlockDelta) -> Option<BlockPos> {
        if entry.packed_pos > 0xfff {
            return None;
        }
        let pos = entry.packed_pos;
        Some((
            i32::try_from(i64::from(self.section.x) * 16 + i64::from((pos >> 8) & 15)).ok()?,
            i32::try_from(i64::from(self.section.y) * 16 + i64::from(pos & 15)).ok()?,
            i32::try_from(i64::from(self.section.z) * 16 + i64::from((pos >> 4) & 15)).ok()?,
        ))
    }
}

struct PendingFanout {
    first_state_id: u32,
    final_state_id: u32,
}

#[derive(Clone, Debug)]
pub struct MutableTickBatch {
    pub from_revision: u64,
    pub to_revision: u64,
    pub attempted: usize,
    pub applied: usize,
    pub unchanged: usize,
    pub rejected: Vec<EditRejection>,
    pub remaining: usize,
    pub sections: Vec<SectionDelta>,
    pub dirty_chunks: BTreeSet<ChunkPos>,
    pub derived_data_invalidated: bool,
}

#[derive(Clone, Debug)]
pub struct ChunkPacketPlan {
    pub base_packet: Arc<Bytes>,
    pub sections: Vec<SectionDelta>,
    pub revision: u64,
    pub derived_data: DerivedDataRequirement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivedDataRequirement {
    BaseExact,
    ValidateOrRebuild,
}

/// Authoritative per-section cell counts; a section has 4096 cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SectionActivity {
    pub non_air: u16,
    /// States with a real consumer in the native random-tick path.
    pub randomly_ticking: u16,
}

#[derive(Clone, Copy, Default)]
struct StateActivity {
    non_air: bool,
    randomly_ticking: bool,
}

fn state_activity(state: u32) -> StateActivity {
    // Build once from the pinned state registry and its real properties.
    // This is the currently implemented native random-tick subset, not
    // a claim that all Java random-ticking block behaviors are implemented.
    // LeavesBlock.isRandomlyTicking: distance=7 and !persistent.
    // CropBlock.isRandomlyTicking: !isMaxAge (these crops have max age 7).
    // Blocks.FARMLAND registration calls Properties.randomTicks.
    static FLAGS: OnceLock<Box<[StateActivity]>> = OnceLock::new();
    let flags = FLAGS.get_or_init(|| {
        use arrow_protocol::generated::blocks::{block_name_for_state, block_state_property};
        (0..BLOCK_STATE_COUNT)
            .map(|id| {
                let raw = id as i32;
                let Some(physics) = crate::block_props::official_block_physics_26_3(id as u32)
                else {
                    return StateActivity::default();
                };
                let randomly_ticking = if physics.is_leaves() {
                    block_state_property(raw, "persistent") == Some("false")
                        && block_state_property(raw, "distance") == Some("7")
                } else {
                    match block_name_for_state(raw) {
                        Some("minecraft:wheat" | "minecraft:carrots" | "minecraft:potatoes") => {
                            block_state_property(raw, "age")
                                .and_then(|v| v.parse::<u8>().ok())
                                .is_some_and(|age| age < 7)
                        }
                        Some("minecraft:beetroots") => block_state_property(raw, "age")
                            .and_then(|v| v.parse::<u8>().ok())
                            .is_some_and(|age| age < 3),
                        Some("minecraft:ice" | "minecraft:snow") => true,
                        Some("minecraft:farmland") => true,
                        _ => false,
                    }
                };
                StateActivity {
                    non_air: !physics.is_air(),
                    randomly_ticking,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice()
    });
    flags.get(state as usize).copied().unwrap_or_default()
}

/// Shared native random-tick eligibility for section counts and the real
/// block handler. Unsupported Java random-tick behaviors are not invented.
#[inline]
pub fn is_randomly_ticking_state(state: u32) -> bool {
    state_activity(state).randomly_ticking
}

impl SectionActivity {
    fn change(&mut self, old: StateActivity, new: StateActivity) {
        if old.non_air != new.non_air {
            if new.non_air {
                self.non_air += 1;
            } else {
                self.non_air -= 1;
            }
        }
        if old.randomly_ticking != new.randomly_ticking {
            if new.randomly_ticking {
                self.randomly_ticking += 1;
            } else {
                self.randomly_ticking -= 1;
            }
        }
    }

    fn from_section(section: &CollisionSection) -> Self {
        match section {
            CollisionSection::Uniform(raw) => {
                let flags = state_activity(*raw);
                Self {
                    non_air: if flags.non_air { 4096 } else { 0 },
                    randomly_ticking: if flags.randomly_ticking { 4096 } else { 0 },
                }
            }
            _ => {
                let mut counts = Self::default();
                for i in 0..4096 {
                    counts.change(StateActivity::default(), state_activity(section.get(i)));
                }
                counts
            }
        }
    }
}

type ChunkActivity = [SectionActivity; SECTION_COUNT];

fn chunk_activity(column: &ChunkCollisionData) -> ChunkActivity {
    std::array::from_fn(|i| SectionActivity::from_section(&column.sections[i]))
}

pub struct MutableDimensionLayer {
    base: Arc<LoadedDimension>,
    dynamic_chunks: BTreeMap<ChunkPos, (Arc<Bytes>, ChunkCollisionData, Vec<BlockEntityData>)>,
    kernel: Arc<dyn CollisionKernel>,
    overrides: HashMap<ChunkPos, HashMap<u32, u32>>,
    section_activity: BTreeMap<ChunkPos, ChunkActivity>,
    pending: VecDeque<PendingBlockEdit>,
    dirty: BTreeMap<SectionPos, BTreeMap<u16, PendingFanout>>,
    // Runtime rows overlay the imported/generated rows at the same native world
    // revision. Full data is private; only the validated public row is encoded.
    block_entity_rows: BTreeMap<ChunkPos, Vec<BlockEntityData>>,
    block_entity_nbt: BTreeMap<BlockPos, NbtCompound>,
    dirty_block_entities: BTreeSet<BlockPos>,
    revision: u64,
    published_revision: u64,
}

impl MutableDimensionLayer {
    /// Creates a mutable overlay using `arrow-world`'s production [`ArrowCollisionKernel`].
    pub fn with_arrow_kernel(base: Arc<LoadedDimension>) -> Self {
        Self::new(base, Arc::new(ArrowCollisionKernel))
    }

    pub fn new(base: Arc<LoadedDimension>, kernel: Arc<dyn CollisionKernel>) -> Self {
        let section_activity = base
            .collision
            .chunks()
            .iter()
            .filter(|(pos, _)| base.chunks.contains_key(*pos))
            .map(|(&pos, column)| (pos, chunk_activity(column)))
            .collect();
        Self {
            base,
            dynamic_chunks: BTreeMap::new(),
            kernel,
            overrides: HashMap::new(),
            section_activity,
            pending: VecDeque::new(),
            dirty: BTreeMap::new(),
            block_entity_rows: BTreeMap::new(),
            block_entity_nbt: BTreeMap::new(),
            dirty_block_entities: BTreeSet::new(),
            revision: 0,
            published_revision: 0,
        }
    }

    pub fn base(&self) -> &Arc<LoadedDimension> {
        &self.base
    }

    /// Returns whether chunk `(cx, cz)` exists in either the immutable base or dynamically
    /// generated chunks installed into this authoritative layer.
    #[must_use]
    pub fn has_chunk(&self, cx: i32, cz: i32) -> bool {
        self.base.chunks.contains_key(&(cx, cz)) || self.dynamic_chunks.contains_key(&(cx, cz))
    }

    /// Returns the base encoded chunk packet for `(cx, cz)` from either the static base or
    /// dynamically generated chunks.
    #[must_use]
    pub fn chunk_packet(&self, cx: i32, cz: i32) -> Option<Arc<Bytes>> {
        if let Some((packet, _, _)) = self.dynamic_chunks.get(&(cx, cz)) {
            return Some(Arc::clone(packet));
        }
        self.base.get_chunk(cx, cz)
    }

    /// Inserts an on-demand generated chunk (wire frame + collision data + block entities) into
    /// this mutable layer if `(cx, cz)` is not already loaded. Returns `true` when inserted.
    pub fn insert_generated_chunk(
        &mut self,
        cx: i32,
        cz: i32,
        packet: Arc<Bytes>,
        collision: ChunkCollisionData,
        block_entities: Vec<BlockEntityData>,
    ) -> bool {
        if self.has_chunk(cx, cz) {
            return false;
        }
        self.section_activity
            .insert((cx, cz), chunk_activity(&collision));
        self.dynamic_chunks
            .insert((cx, cz), (packet, collision, block_entities));
        true
    }

    pub fn chunk_collision_ref(&self, cx: i32, cz: i32) -> Option<&ChunkCollisionData> {
        if let Some((_, col, _)) = self.dynamic_chunks.get(&(cx, cz)) {
            return Some(col);
        }
        self.base.collision.chunks().get(&(cx, cz))
    }

    /// One chunk lookup, then O(1) per section, without reading or copying
    /// sparse postimages. Counts reflect current private/committed owner state.
    pub fn nonempty_or_ticking_sections_for_chunk(
        &self,
        cx: i32,
        cz: i32,
    ) -> Option<&[SectionActivity; SECTION_COUNT]> {
        self.section_activity.get(&(cx, cz))
    }

    pub fn overrides_for_3x3(&self, cx: i32, cz: i32) -> Option<OverrideNeighborhood> {
        let mut map = BTreeMap::new();
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for dx in -1..=1 {
            for dz in -1..=1 {
                let c = (cx + dx, cz + dz);
                let Some(chunk_ov) = self.overrides.get(&c) else {
                    continue;
                };
                for (&local_key, &state_id) in chunk_ov {
                    if let Some((x, y, z)) = unpack_local_key(c, local_key) {
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                        map.insert((x, y, z), state_id);
                    }
                }
            }
        }
        if map.is_empty() {
            None
        } else {
            Some((min_y, max_y, map))
        }
    }

    #[inline]
    fn base_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        if !self.dynamic_chunks.is_empty()
            && let Some((_, col, _)) = self
                .dynamic_chunks
                .get(&(x.div_euclid(16), z.div_euclid(16)))
        {
            return col.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize);
        }
        self.base.collision.get_block_state(x, y, z)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn published_revision(&self) -> u64 {
        self.published_revision
    }

    pub fn override_chunk_count(&self) -> usize {
        self.overrides.len()
    }

    pub fn override_count(&self) -> usize {
        self.overrides.values().map(HashMap::len).sum()
    }

    pub fn queued_edits(&self) -> usize {
        self.pending.len()
    }

    /// Current block-entity wire rows with the same revision as block overrides.
    pub fn block_entities(&self, cx: i32, cz: i32) -> &[BlockEntityData] {
        self.block_entity_rows
            .get(&(cx, cz))
            .map(Vec::as_slice)
            .unwrap_or_else(|| self.initial_block_entities(cx, cz))
    }

    fn initial_block_entities(&self, cx: i32, cz: i32) -> &[BlockEntityData] {
        if let Some((_, _, rows)) = self.dynamic_chunks.get(&(cx, cz)) {
            return rows;
        }
        self.base.chunk_block_entities(cx, cz)
    }

    pub fn block_entity_at(&self, pos: BlockPos) -> Option<&BlockEntityData> {
        let (x, y, z) = pos;
        self.block_entities(x.div_euclid(16), z.div_euclid(16))
            .iter()
            .find(|row| {
                i32::from(row.local_x) == x.rem_euclid(16)
                    && i32::from(row.local_z) == z.rem_euclid(16)
                    && i32::from(row.y) == y
            })
    }

    /// Constructor/runtime-owned full NBT only; imported wire metadata is
    /// not incorrectly asserted to be a full saved entity.
    pub fn block_entity_full_nbt(&self, pos: BlockPos) -> Option<&NbtCompound> {
        self.block_entity_nbt.get(&pos)
    }

    pub fn total_block_entities(&self) -> usize {
        let initial = self.base.block_entity_count()
            + self
                .dynamic_chunks
                .values()
                .map(|(_, _, rows)| rows.len())
                .sum::<usize>();
        self.block_entity_rows
            .iter()
            .fold(initial, |total, (&(cx, cz), rows)| {
                total - self.initial_block_entities(cx, cz).len() + rows.len()
            })
    }

    #[inline]
    pub fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        if !self.overrides.is_empty()
            && let Some((chunk, key)) = chunk_and_local_key(x, y, z)
            && let Some(state) = self.overrides.get(&chunk).and_then(|c| c.get(&key))
        {
            return *state;
        }
        self.base_block_state(x, y, z)
    }

    fn validate(&self, edit: PendingBlockEdit) -> Result<(ChunkPos, u32), EditError> {
        let (chunk, key) =
            chunk_and_local_key(edit.x, edit.y, edit.z).ok_or(EditError::OutsideDimension)?;
        if !self.has_chunk(chunk.0, chunk.1) {
            return Err(EditError::MissingBaseChunk);
        }
        if !self.kernel.is_known_state(edit.state_id) {
            return Err(EditError::UnknownStateId);
        }
        Ok((chunk, key))
    }

    fn plan_block_entity_change(
        &self,
        edit: PendingBlockEdit,
        replacement: Option<BlockEntityReplacement>,
    ) -> Result<Option<Option<(BlockEntityData, NbtCompound)>>, EditError> {
        let existing = self.block_entity_at(edit.pos());
        let expected = block_entity_type_for_state(edit.state_id);
        let old_state = self.get_block_state(edit.x, edit.y, edit.z);
        let old_type = block_entity_type_for_state(old_state);
        let block_name = arrow_protocol::generated::blocks::block_name_for_state;
        let same_block = block_name(old_state as i32) == block_name(edit.state_id as i32);
        Ok(match replacement {
            Some(next) => {
                let wire = next.wire(edit.state_id, edit.pos())?;
                if existing == Some(&wire)
                    && self.block_entity_full_nbt(edit.pos()) == Some(&next.full)
                {
                    None
                } else {
                    Some(Some((wire, next.full)))
                }
            }
            // Property-only edits retain the same BE, but a replacement
            // block key must get a fresh constructor even if its type ID
            // happens to match (e.g. a different sign or chest family).
            None if same_block
                && old_type == expected
                && existing.is_some_and(|row| Some(row.block_entity_type) == expected) =>
            {
                None
            }
            // A pure no-op on imported terrain must not invent unknown
            // missing persistent payload. Explicit replacement is separate.
            None if old_state == edit.state_id && existing.is_none() => None,
            None => match BlockEntityReplacement::vanilla_default(edit.state_id, edit.pos())? {
                Some(next) => Some(Some((next.wire(edit.state_id, edit.pos())?, next.full))),
                None if existing.is_some() => Some(None),
                None => None,
            },
        })
    }

    pub fn set_block(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        state_id: u32,
    ) -> Result<BlockChangeRecord, EditError> {
        self.set_block_with_entity(PendingBlockEdit::new(x, y, z, state_id), None)
    }

    /// Complete native layer postimage. Validate the registered type, exact
    /// position and official public tag before any block/BE/revision change.
    pub fn set_block_with_entity(
        &mut self,
        edit: PendingBlockEdit,
        replacement: Option<BlockEntityReplacement>,
    ) -> Result<BlockChangeRecord, EditError> {
        let (chunk, key) = self.validate(edit)?;
        let (x, y, z) = edit.pos();
        let state_id = edit.state_id;
        let base_id = self.base_block_state(x, y, z);
        let old = self.get_block_state(x, y, z);
        let section = section_pos(x, y, z);
        let packed_section_pos = section_relative(x, y, z);
        let entity_change = self.plan_block_entity_change(edit, replacement)?;
        let state_changed = old != state_id;
        let block_entity_changed = entity_change.is_some();
        if !state_changed && !block_entity_changed {
            return Ok(BlockChangeRecord {
                pos: edit.pos(),
                old_state_id: old,
                new_state_id: state_id,
                section,
                packed_section_pos,
                revision: self.revision,
                block_entity_changed: false,
            });
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)?;
        if state_changed {
            let section_index = ((key >> 8) >> 4) as usize;
            self.section_activity.entry(chunk).or_default()[section_index]
                .change(state_activity(old), state_activity(state_id));
        }

        if state_changed && state_id == base_id {
            let empty = if let Some(c) = self.overrides.get_mut(&chunk) {
                c.remove(&key);
                c.is_empty()
            } else {
                false
            };
            if empty {
                self.overrides.remove(&chunk);
                if self.overrides.is_empty() {
                    self.overrides = HashMap::new();
                }
            }
        } else if state_changed {
            self.overrides
                .entry(chunk)
                .or_default()
                .insert(key, state_id);
        }

        if state_changed {
            self.dirty
                .entry(section)
                .or_default()
                .entry(packed_section_pos)
                .and_modify(|r| r.final_state_id = state_id)
                .or_insert(PendingFanout {
                    first_state_id: old,
                    final_state_id: state_id,
                });
        }
        if let Some(next) = entity_change {
            let mut rows = self.block_entities(chunk.0, chunk.1).to_vec();
            rows.retain(|row| {
                !(i32::from(row.local_x) == x.rem_euclid(16)
                    && i32::from(row.local_z) == z.rem_euclid(16)
                    && i32::from(row.y) == y)
            });
            let wire_changed = match &next {
                Some((wire, _)) => self.block_entity_at(edit.pos()) != Some(wire),
                None => self.block_entity_at(edit.pos()).is_some(),
            };
            if let Some((wire, full)) = next {
                rows.push(wire);
                self.block_entity_nbt.insert(edit.pos(), full);
            } else {
                self.block_entity_nbt.remove(&edit.pos());
            }
            if wire_changed {
                rows.sort_by_key(|row| (row.y, row.local_z, row.local_x));
                self.block_entity_rows.insert(chunk, rows);
                self.dirty_block_entities.insert(edit.pos());
            }
        }
        self.revision = revision;
        Ok(BlockChangeRecord {
            pos: edit.pos(),
            old_state_id: old,
            new_state_id: state_id,
            section,
            packed_section_pos,
            revision,
            block_entity_changed,
        })
    }

    /// Exact local payload-only sign transaction for the native owner.
    /// Callers must supply the real current revision and already-approved
    /// raw/filtered text; player/editor permission and packet admission
    /// belong to the runtime owner, not this storage layer.
    pub fn apply_atomic_sign_text(
        &mut self,
        pos: BlockPos,
        expected_revision: u64,
        front: bool,
        lines: [String; 4],
        filtered: Option<[String; 4]>,
    ) -> Result<MutableTickBatch, String> {
        if self.revision != expected_revision
            || self.published_revision != expected_revision
            || !self.pending.is_empty()
            || !self.dirty.is_empty()
            || !self.dirty_block_entities.is_empty()
        {
            return Err("sign update requires the current published idle layer".into());
        }
        let state = self.get_block_state(pos.0, pos.1, pos.2);
        let type_id = block_entity_type_for_state(state).ok_or("sign block missing")?;
        let key = block_entity_type::by_id(type_id).ok_or("unknown BE type")?;
        if !is_sign_type(key)
            || self
                .block_entity_at(pos)
                .is_none_or(|row| row.block_entity_type != type_id)
        {
            return Err("not a current sign owner".into());
        }
        let mut full = self
            .block_entity_full_nbt(pos)
            .cloned()
            .ok_or("full imported sign owner payload unavailable")?;
        if full.get_byte("is_waxed") != Some(0) {
            return Err("sign waxed or missing wax state".into());
        }
        // Protocol 777 SignUpdate uses four UTF-8 strings, each bounded by
        // 384 Java UTF-16 code units and 3*384 bytes.
        let valid = |text: &String| text.len() <= 384 * 3 && text.encode_utf16().count() <= 384;
        if !lines.iter().all(valid) || filtered.as_ref().is_some_and(|v| !v.iter().all(valid)) {
            return Err("invalid native sign line bounds".into());
        }
        let side = if front { "front_text" } else { "back_text" };
        let old = full.get_compound(side).ok_or("sign text side missing")?;
        let mut text = NbtCompound::new();
        for (field, value) in old.entries() {
            if !matches!(field.as_str(), "messages" | "filtered_messages") {
                text.insert(field.clone(), value.clone());
            }
        }
        text.insert(
            "messages",
            NbtTag::List(lines.into_iter().map(NbtTag::String).collect()),
        );
        if let Some(filtered) = filtered {
            text.insert(
                "filtered_messages",
                NbtTag::List(filtered.into_iter().map(NbtTag::String).collect()),
            );
        }
        full.insert(side, NbtTag::Compound(text));
        let change = self
            .set_block_with_entity(
                PendingBlockEdit::new(pos.0, pos.1, pos.2, state),
                Some(BlockEntityReplacement { type_id, full }),
            )
            .map_err(|e| format!("invalid native sign payload: {e:?}"))?;
        let mut batch = self.drain_tick_budget(0, &[]);
        batch.attempted = 1;
        batch.applied = usize::from(change.changed());
        batch.unchanged = usize::from(!change.changed());
        Ok(batch)
    }

    /// Preflight the entire final postimage under exclusive owner access. Unlike
    /// budgeted plugin edits this operation cannot commit only part of a piston
    /// or scheduled multi-cell operation when one destination is invalid.
    pub fn apply_atomic_checked_edits(
        &mut self,
        edits: &[PendingBlockEdit],
        player_aabbs: &[WorldAabb],
    ) -> Result<MutableTickBatch, String> {
        if !self.pending.is_empty()
            || !self.dirty.is_empty()
            || !self.dirty_block_entities.is_empty()
            || self.revision != self.published_revision
        {
            return Err("atomic edit requires a published idle layer".into());
        }
        let mut postimage = BTreeMap::new();
        let mut changed = Vec::new();
        for &edit in edits {
            self.validate(edit)
                .map_err(|err| format!("atomic edit invalid: {err:?}"))?;
            if postimage.insert(edit.pos(), edit.state_id).is_some() {
                return Err("duplicate atomic edit target".into());
            }
            if self.get_block_state(edit.x, edit.y, edit.z) != edit.state_id {
                self.plan_block_entity_change(edit, None)
                    .map_err(|err| format!("atomic block entity invalid: {err:?}"))?;
                changed.push(edit);
            }
        }
        let revisions = u64::try_from(changed.len()).map_err(|_| "atomic edit count overflow")?;
        self.revision
            .checked_add(revisions)
            .ok_or("atomic edit revision exhausted")?;
        if !player_aabbs.iter().all(valid_aabb) {
            return Err("invalid player bounds for atomic edit".into());
        }
        let preview = BatchCandidateView {
            layer: self,
            edits: &postimage,
        };
        for &edit in &changed {
            let solid = self.kernel.is_solid(&preview, edit.x, edit.y, edit.z);
            let min = DVec3::new(f64::from(edit.x), f64::from(edit.y), f64::from(edit.z));
            let cell = WorldAabb::new(min, min + DVec3::ONE);
            if (solid && player_aabbs.iter().any(|p| cell.intersects(p)))
                || self
                    .kernel
                    .placement_conflicts(&preview, edit, player_aabbs)
            {
                return Err("atomic edit overlaps a player".into());
            }
        }
        // No fallible input remains: every key/state and the exact revision
        // capacity were prevalidated, and no other owner can edit this layer.
        for edit in &changed {
            self.set_block(edit.x, edit.y, edit.z, edit.state_id)
                .expect("preflighted exclusive atomic edit");
        }
        let mut batch = self.drain_tick_budget(0, &[]);
        batch.attempted = edits.len();
        batch.applied = changed.len();
        batch.unchanged = edits.len() - changed.len();
        Ok(batch)
    }

    pub fn enqueue_bulk_edits(&mut self, edits: impl IntoIterator<Item = PendingBlockEdit>) {
        self.pending.extend(edits);
    }

    pub fn drain_tick_budget(
        &mut self,
        max_edits: usize,
        player_aabbs: &[WorldAabb],
    ) -> MutableTickBatch {
        let mut attempted = 0;
        let mut applied = 0;
        let mut unchanged = 0;
        let mut rejected = Vec::new();
        let take = self.pending.len().min(max_edits);
        let all_players_valid = player_aabbs.iter().all(valid_aabb);
        for _ in 0..take {
            let Some(edit) = self.pending.pop_front() else {
                break;
            };
            attempted += 1;
            if let Err(err) = self.validate(edit) {
                rejected.push(EditRejection {
                    edit,
                    reason: RejectedEdit::Invalid(err),
                });
                continue;
            }
            if self.get_block_state(edit.x, edit.y, edit.z) == edit.state_id {
                match self.plan_block_entity_change(edit, None) {
                    Ok(None) => {
                        unchanged += 1;
                        continue;
                    }
                    Ok(Some(_)) => {}
                    Err(err) => {
                        rejected.push(EditRejection {
                            edit,
                            reason: RejectedEdit::Invalid(err),
                        });
                        continue;
                    }
                }
            }
            if !player_aabbs.is_empty() {
                if !all_players_valid {
                    rejected.push(EditRejection {
                        edit,
                        reason: RejectedEdit::InvalidPlayerBounds,
                    });
                    continue;
                }
                let preview = CandidateView { layer: self, edit };
                let solid = self.kernel.is_solid(&preview, edit.x, edit.y, edit.z);
                let min = DVec3::new(f64::from(edit.x), f64::from(edit.y), f64::from(edit.z));
                let cell = WorldAabb::new(min, min + DVec3::ONE);
                let cell_overlap = solid && player_aabbs.iter().any(|p| cell.intersects(p));
                if cell_overlap
                    || self
                        .kernel
                        .placement_conflicts(&preview, edit, player_aabbs)
                {
                    rejected.push(EditRejection {
                        edit,
                        reason: RejectedEdit::PlayerOverlap,
                    });
                    continue;
                }
            }
            match self.set_block(edit.x, edit.y, edit.z, edit.state_id) {
                Ok(r) if r.changed() => applied += 1,
                Ok(_) => unchanged += 1,
                Err(err) => rejected.push(EditRejection {
                    edit,
                    reason: RejectedEdit::Invalid(err),
                }),
            }
        }

        let mut sections = Vec::new();
        let mut dirty_chunks = BTreeSet::new();
        for (section, changes) in std::mem::take(&mut self.dirty) {
            let entries: Vec<_> = changes
                .into_iter()
                .filter_map(|(packed_pos, c)| {
                    (c.first_state_id != c.final_state_id).then_some(SectionBlockDelta {
                        packed_pos,
                        state_id: c.final_state_id,
                    })
                })
                .collect();
            if !entries.is_empty() {
                dirty_chunks.insert((section.x, section.z));
                sections.push(SectionDelta { section, entries });
            }
        }
        // Also fence an ABA block/BE transition whose final state ID equals
        // its first state but whose encoded public entity row changed.
        let be_dirty = std::mem::take(&mut self.dirty_block_entities);
        dirty_chunks.extend(
            be_dirty
                .iter()
                .map(|&(x, _, z)| (x.div_euclid(16), z.div_euclid(16))),
        );
        let from_revision = self.published_revision;
        self.published_revision = self.revision;
        MutableTickBatch {
            from_revision,
            to_revision: self.published_revision,
            attempted,
            applied,
            unchanged,
            rejected,
            remaining: self.pending.len(),
            derived_data_invalidated: !dirty_chunks.is_empty(),
            sections,
            dirty_chunks,
        }
    }

    /// Apply an isolated native batch without admitting a partial postimage.
    /// The caller still owns publication to the world route and viewers.
    pub fn apply_atomic_edits(
        &mut self,
        edits: &[PendingBlockEdit],
        player_aabbs: &[WorldAabb],
    ) -> Result<MutableTickBatch, String> {
        if !self.pending.is_empty()
            || !self.dirty.is_empty()
            || !self.dirty_block_entities.is_empty()
            || self.revision != self.published_revision
        {
            return Err("atomic edits require a fully published idle layer".into());
        }
        let mut positions = BTreeSet::new();
        if edits.iter().any(|edit| !positions.insert(edit.pos())) {
            return Err("duplicate atomic edit coordinate".into());
        }
        let prior_overrides = self.overrides.clone();
        // Snapshot only the touched chunk summaries for a possible rollback.
        let prior_activity: BTreeMap<_, _> = positions
            .iter()
            .filter_map(|&(x, y, z)| {
                chunk_and_local_key(x, y, z)
                    .map(|(chunk, _)| (chunk, self.section_activity.get(&chunk).copied()))
            })
            .collect();
        let prior_be_rows: BTreeMap<_, _> = positions
            .iter()
            .filter_map(|&(x, y, z)| {
                chunk_and_local_key(x, y, z)
                    .map(|(chunk, _)| (chunk, self.block_entity_rows.get(&chunk).cloned()))
            })
            .collect();
        let prior_be_nbt: BTreeMap<_, _> = positions
            .iter()
            .map(|&pos| (pos, self.block_entity_nbt.get(&pos).cloned()))
            .collect();
        let prior_revision = self.revision;
        self.enqueue_bulk_edits(edits.iter().copied());
        let result = self.drain_tick_budget(edits.len(), player_aabbs);
        if !result.rejected.is_empty() || result.applied != edits.len() || result.remaining != 0 {
            // All changes above were private to this layer. Restore before the
            // owner can publish any route, chunk, collision, or wire postimage.
            self.overrides = prior_overrides;
            for (chunk, prior) in prior_activity {
                match prior {
                    Some(counts) => {
                        self.section_activity.insert(chunk, counts);
                    }
                    None => {
                        self.section_activity.remove(&chunk);
                    }
                }
            }
            for (chunk, prior) in prior_be_rows {
                match prior {
                    Some(rows) => {
                        self.block_entity_rows.insert(chunk, rows);
                    }
                    None => {
                        self.block_entity_rows.remove(&chunk);
                    }
                }
            }
            for (pos, prior) in prior_be_nbt {
                match prior {
                    Some(full) => {
                        self.block_entity_nbt.insert(pos, full);
                    }
                    None => {
                        self.block_entity_nbt.remove(&pos);
                    }
                }
            }
            self.pending.clear();
            self.dirty.clear();
            self.dirty_block_entities.clear();
            self.revision = prior_revision;
            self.published_revision = prior_revision;
            return Err(format!(
                "atomic edit rejected: {} applied, {} unchanged, {} rejected",
                result.applied,
                result.unchanged,
                result.rejected.len()
            ));
        }
        Ok(result)
    }

    pub fn collision_view(&self) -> MutableCollisionView<'_> {
        MutableCollisionView { layer: self }
    }

    pub fn build_chunk_packet_with_overrides(
        &self,
        cx: i32,
        cz: i32,
    ) -> Result<Option<ChunkPacketPlan>, SnapshotError> {
        if self.revision != self.published_revision {
            return Err(SnapshotError::UnpublishedEdits);
        }
        let Some(base_packet) = self.chunk_packet(cx, cz) else {
            return Ok(None);
        };
        let mut sections = Vec::new();
        if let Some(overrides) = self.overrides.get(&(cx, cz)) {
            let mut groups: BTreeMap<SectionPos, Vec<SectionBlockDelta>> = BTreeMap::new();
            for (&key, &state_id) in overrides {
                let (x, y, z) =
                    unpack_local_key((cx, cz), key).expect("validated sparse overlay key");
                groups
                    .entry(section_pos(x, y, z))
                    .or_default()
                    .push(SectionBlockDelta {
                        packed_pos: section_relative(x, y, z),
                        state_id,
                    });
            }
            sections = groups
                .into_iter()
                .map(|(section, mut entries)| {
                    entries.sort_unstable_by_key(|d| d.packed_pos);
                    SectionDelta { section, entries }
                })
                .collect();
        }
        let derived_data = if self.overrides.is_empty() && self.block_entity_rows.is_empty() {
            DerivedDataRequirement::BaseExact
        } else {
            DerivedDataRequirement::ValidateOrRebuild
        };
        Ok(Some(ChunkPacketPlan {
            base_packet,
            sections,
            revision: self.published_revision,
            derived_data,
        }))
    }
}

impl BlockStateRead for MutableDimensionLayer {
    #[inline]
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        MutableDimensionLayer::get_block_state(self, x, y, z)
    }
}

fn valid_aabb(a: &WorldAabb) -> bool {
    a.min.is_finite()
        && a.max.is_finite()
        && a.min.x < a.max.x
        && a.min.y < a.max.y
        && a.min.z < a.max.z
}

/// Borrowed collision view over a [`MutableDimensionLayer`] (zero allocation, shares
/// exact `arrow-world` physics with [`crate::collision::WorldCollisionGrid`]).
#[derive(Clone, Copy)]
pub struct MutableCollisionView<'a> {
    layer: &'a MutableDimensionLayer,
}

impl MutableCollisionView<'_> {
    #[inline]
    pub fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        self.layer.get_block_state(x, y, z)
    }

    pub fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        self.layer.kernel.is_solid(self, x, y, z)
    }

    pub fn move_aabb(&self, aabb: WorldAabb, delta: DVec3, step_height: f64) -> MoveOutcome {
        self.layer.kernel.move_aabb(self, aabb, delta, step_height)
    }

    pub fn check_fluid_contacts(&self, aabb: WorldAabb) -> FluidContacts {
        check_fluid_contacts_in(self, aabb)
    }

    pub fn raycast_los(&self, origin: DVec3, target: DVec3) -> Option<RaycastHit> {
        self.layer.kernel.raycast_los(self, origin, target)
    }
}

impl BlockStateRead for MutableCollisionView<'_> {
    #[inline]
    fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        MutableCollisionView::get_block_state(self, x, y, z)
    }
}

// ============================================================================
// Anvil Block Entity Extraction (`block_entities` / legacy `Level.TileEntities`)
// ============================================================================

/// Generic NBT adapter trait for checked block-entity extraction.
pub trait ChunkNbtAccess: Sized {
    fn int(&self, key: &str) -> Option<i32>;
    fn string(&self, key: &str) -> Option<&str>;
    fn compound(&self, key: &str) -> Result<Option<&Self>, String>;
    fn compound_list(&self, key: &str) -> Result<Option<Vec<&Self>>, String>;
    fn resolve_block_entity_type(&self, identifier: &str) -> Option<i32>;
    fn make_entry(
        &self,
        row: &Self,
        packed_xz: u8,
        y: i16,
        type_id: i32,
    ) -> Result<BlockEntityData, String>;
}

/// Real `arrow-protocol` `NbtCompound` adapter resolving 26.3 `minecraft:block_entity_type`
/// registry IDs and stripping server-only persistence fields (`x`, `y`, `z`, `keepPacked`, `Items`).
impl ChunkNbtAccess for NbtCompound {
    fn int(&self, key: &str) -> Option<i32> {
        self.get_int(key)
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.get_str(key)
    }

    fn compound(&self, key: &str) -> Result<Option<&Self>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(NbtTag::Compound(c)) => Ok(Some(c)),
            Some(_) => Err(format!("expected compound at key `{key}`")),
        }
    }

    fn compound_list(&self, key: &str) -> Result<Option<Vec<&Self>>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(NbtTag::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        NbtTag::Compound(c) => out.push(c),
                        NbtTag::Byte(_) => return Err(format!("byte in compound list `{key}`")),
                        NbtTag::Short(_) => return Err(format!("short in compound list `{key}`")),
                        NbtTag::Int(_) => return Err(format!("int in compound list `{key}`")),
                        NbtTag::Long(_) => return Err(format!("long in compound list `{key}`")),
                        NbtTag::Float(_) => return Err(format!("float in compound list `{key}`")),
                        NbtTag::Double(_) => {
                            return Err(format!("double in compound list `{key}`"));
                        }
                        NbtTag::ByteArray(_) => {
                            return Err(format!("byte array in compound list `{key}`"));
                        }
                        NbtTag::String(_) => {
                            return Err(format!("string in compound list `{key}`"));
                        }
                        NbtTag::List(_) => {
                            return Err(format!("nested list in compound list `{key}`"));
                        }
                        NbtTag::IntArray(_) => {
                            return Err(format!("int array in compound list `{key}`"));
                        }
                        NbtTag::LongArray(_) => {
                            return Err(format!("long array in compound list `{key}`"));
                        }
                    }
                }
                Ok(Some(out))
            }
            Some(_) => Err(format!("expected list at key `{key}`")),
        }
    }

    fn resolve_block_entity_type(&self, identifier: &str) -> Option<i32> {
        block_entity_type::by_name(identifier)
    }

    fn make_entry(
        &self,
        row: &Self,
        packed_xz: u8,
        y: i16,
        type_id: i32,
    ) -> Result<BlockEntityData, String> {
        let mut update = NbtCompound::new();
        let visible_items = matches!(
            block_entity_type::by_id(type_id),
            Some("minecraft:campfire" | "minecraft:shelf")
        );
        for (k, v) in row.entries() {
            // Official Campfire and Shelf getUpdateTag actually serialize
            // displayed Items. Other inventories remain private.
            if matches!(
                k.as_str(),
                "x" | "y" | "z" | "keepPacked" | "TransferCooldown" | "allow_op_features"
            ) || (matches!(k.as_str(), "Items" | "items") && !visible_items)
            {
                continue;
            }
            update.insert(k.clone(), v.clone());
        }
        let nbt = if update.is_empty() {
            None
        } else {
            Some(NbtTag::Compound(update))
        };
        Ok(BlockEntityData {
            local_x: (packed_xz >> 4) & 0x0F,
            y,
            local_z: packed_xz & 0x0F,
            block_entity_type: type_id,
            nbt,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntityIssue {
    pub row: Option<usize>,
    pub message: String,
}

pub struct BlockEntityExtraction {
    pub entries: Vec<BlockEntityData>,
    pub issues: Vec<BlockEntityIssue>,
    pub input_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockEntityCoords {
    packed_xz: u8,
    y: i16,
    type_id: i32,
}

fn block_entity_coords<N: ChunkNbtAccess>(
    root: &N,
    row: &N,
    chunk: ChunkPos,
    seen: &mut BTreeSet<BlockPos>,
) -> Result<BlockEntityCoords, String> {
    let x = row.int("x").ok_or("Missing/int-invalid block entity x")?;
    let y = row.int("y").ok_or("Missing/int-invalid block entity y")?;
    let z = row.int("z").ok_or("Missing/int-invalid block entity z")?;
    let id = row
        .string("id")
        .ok_or("Missing/string-invalid block entity id")?;
    if (x.div_euclid(16), z.div_euclid(16)) != chunk {
        return Err("Block entity coordinate outside source chunk".into());
    }
    if y < MIN_Y || i64::from(y) >= max_y_exclusive() {
        return Err("Block entity Y outside dimension".into());
    }
    let y_wire =
        i16::try_from(y).map_err(|_| "Block entity Y not representable by protocol short")?;
    let type_id = root
        .resolve_block_entity_type(id)
        .filter(|&n| n >= 0)
        .ok_or_else(|| format!("Unknown block entity registry identifier {id}"))?;
    if !seen.insert((x, y, z)) {
        return Err("Duplicate block entity block position".into());
    }
    Ok(BlockEntityCoords {
        packed_xz: ((x.rem_euclid(16) as u8) << 4) | (z.rem_euclid(16) as u8),
        y: y_wire,
        type_id,
    })
}

/// Checked extraction report for Anvil `block_entities` (26.3) or legacy `Level.TileEntities`.
pub fn extract_block_entities_checked<N: ChunkNbtAccess>(root: &N) -> BlockEntityExtraction {
    let mut result = BlockEntityExtraction {
        entries: Vec::new(),
        issues: Vec::new(),
        input_count: 0,
    };
    let mut selected = root;
    let rows = match root.compound_list("block_entities") {
        Ok(Some(rows)) => rows,
        Ok(None) => match root.compound("Level") {
            Ok(Some(level)) => {
                selected = level;
                match level.compound_list("TileEntities") {
                    Ok(Some(rows)) => rows,
                    Ok(None) => return result,
                    Err(message) => {
                        result.issues.push(BlockEntityIssue { row: None, message });
                        return result;
                    }
                }
            }
            Ok(None) => return result,
            Err(message) => {
                result.issues.push(BlockEntityIssue { row: None, message });
                return result;
            }
        },
        Err(message) => {
            result.issues.push(BlockEntityIssue { row: None, message });
            return result;
        }
    };
    result.input_count = rows.len();
    let (Some(cx), Some(cz)) = (selected.int("xPos"), selected.int("zPos")) else {
        result.issues.push(BlockEntityIssue {
            row: None,
            message: "Missing chunk xPos/zPos".into(),
        });
        return result;
    };
    let mut seen = BTreeSet::new();
    result.entries.reserve(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        match block_entity_coords(root, row, (cx, cz), &mut seen)
            .and_then(|coords| root.make_entry(row, coords.packed_xz, coords.y, coords.type_id))
        {
            Ok(entry) => result.entries.push(entry),
            Err(message) => result.issues.push(BlockEntityIssue {
                row: Some(i),
                message,
            }),
        }
    }
    result
}

pub fn extract_block_entities_from_chunk_nbt<N: ChunkNbtAccess>(root: &N) -> Vec<BlockEntityData> {
    extract_block_entities_checked(root).entries
}

/// Extracts all valid 26.3 [`BlockEntityData`] entries from an Anvil chunk's root [`NbtCompound`].
pub fn extract_block_entities_from_nbt(root: &NbtCompound) -> Vec<BlockEntityData> {
    extract_block_entities_checked(root).entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_props::resolve_block_state_id;
    use crate::collision::WorldCollisionGrid;
    use crate::map::{build_demo_courtyard, load_anvil_dimension};
    use glam::IVec3;

    struct ProbeKernel;
    impl CollisionKernel for ProbeKernel {
        fn is_known_state(&self, id: u32) -> bool {
            id <= 3
        }
        fn is_solid(&self, s: &dyn BlockStateRead, x: i32, y: i32, z: i32) -> bool {
            matches!(s.get_block_state(x, y, z), 1..=3)
        }
        fn move_aabb(&self, s: &dyn BlockStateRead, a: WorldAabb, d: DVec3, _: f64) -> MoveOutcome {
            let wall = self.is_solid(s, 1, MIN_Y, 1);
            let applied = if wall { DVec3::ZERO } else { d };
            MoveOutcome {
                position: a.foot_position() + applied,
                delta_applied: applied,
                on_ground: false,
                collided_x: wall,
                collided_y: false,
                collided_z: false,
                stepped_up: false,
            }
        }
        fn raycast_los(&self, s: &dyn BlockStateRead, o: DVec3, _: DVec3) -> Option<RaycastHit> {
            self.is_solid(s, 1, MIN_Y, 1).then_some(RaycastHit {
                distance: 1.0,
                pos: o + DVec3::X,
                block: (1, MIN_Y, 1),
                normal: IVec3::NEG_X,
            })
        }
        fn placement_conflicts(
            &self,
            s: &dyn BlockStateRead,
            e: PendingBlockEdit,
            p: &[WorldAabb],
        ) -> bool {
            if s.get_block_state(e.x, e.y, e.z) != 3 {
                return false;
            }
            let min = DVec3::new(e.x.into(), e.y.into(), e.z.into());
            let shape = WorldAabb::new(min, min + DVec3::new(1.0, 1.5, 1.0));
            p.iter().any(|a| shape.intersects(a))
        }
    }

    fn make_layer() -> MutableDimensionLayer {
        let chunks = HashMap::from([
            ((0, 0), Arc::new(Bytes::from_static(b"base0"))),
            ((-1, -1), Arc::new(Bytes::from_static(b"baseneg"))),
            ((1, 0), Arc::new(Bytes::from_static(b"base1"))),
        ]);
        let dimension = Arc::new(LoadedDimension {
            chunks,
            collision: Arc::new(WorldCollisionGrid::from_decoded_chunks(&HashMap::new())),
            displays: Vec::new(),
            block_entities: HashMap::new(),
            compression_threshold: None,
        });
        MutableDimensionLayer::new(dimension, Arc::new(ProbeKernel))
    }

    #[test]
    fn random_tick_section_counts_track_base_edits_dynamic_and_rollback() {
        use crate::anvil::{DecodedBlockSection, DecodedChunk};
        let state = |name| resolve_block_state_id(name, &[]).unwrap();
        let stone = state("minecraft:stone");
        let air = state("minecraft:air");
        let cave_air = state("minecraft:cave_air");
        let void_air = state("minecraft:void_air");
        let leaf = resolve_block_state_id(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        )
        .unwrap();
        let persistent = resolve_block_state_id(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "true"),
                ("waterlogged", "false"),
            ],
        )
        .unwrap();
        let immature = resolve_block_state_id("minecraft:wheat", &[("age", "0")]).unwrap();
        let mature = resolve_block_state_id("minecraft:wheat", &[("age", "7")]).unwrap();
        assert!(!is_randomly_ticking_state(stone));
        assert!(is_randomly_ticking_state(leaf));
        assert!(!is_randomly_ticking_state(persistent));
        assert!(is_randomly_ticking_state(immature));
        assert!(!is_randomly_ticking_state(mature));
        assert!(is_randomly_ticking_state(state("minecraft:farmland")));

        let mut decoded = DecodedChunk::empty(0, 0);
        let ground = (0 - crate::MIN_SECTION_Y) as usize;
        decoded.sections[ground].blocks = DecodedBlockSection::Uniform(stone);
        decoded.set_block(0, 16, 0, leaf);
        decoded.set_block(1, 16, 0, mature);
        decoded.set_block(2, 16, 0, cave_air);
        decoded.set_block(3, 16, 0, void_air);
        let mut collision = WorldCollisionGrid::new();
        collision.insert_chunk(0, 0, ChunkCollisionData::from_decoded_chunk(&decoded));
        // This count unit test uses real pinned collision states; the
        // opaque frame is not a wire receipt or part of the sampled state.
        let base = Arc::new(LoadedDimension {
            chunks: [((0, 0), Arc::new(Bytes::from_static(b"activity-base")))]
                .into_iter()
                .collect(),
            collision: Arc::new(collision),
            displays: Vec::new(),
            block_entities: Default::default(),
            compression_threshold: None,
        });
        let mut layer = MutableDimensionLayer::with_arrow_kernel(base);
        let get = |layer: &MutableDimensionLayer, cx, cz, y| {
            layer
                .nonempty_or_ticking_sections_for_chunk(cx, cz)
                .unwrap()[(y - crate::MIN_SECTION_Y) as usize]
        };
        let counts = |non_air, randomly_ticking| SectionActivity {
            non_air,
            randomly_ticking,
        };
        assert_eq!(get(&layer, 0, 0, 0), counts(4096, 0));
        assert_eq!(get(&layer, 0, 0, 1), counts(2, 1));
        assert_eq!(get(&layer, 0, 0, 2), counts(0, 0));
        assert!(layer.nonempty_or_ticking_sections_for_chunk(9, 9).is_none());
        layer.set_block(0, 16, 0, persistent).unwrap();
        assert_eq!(get(&layer, 0, 0, 1), counts(2, 0));
        layer.set_block(0, 16, 0, leaf).unwrap();
        assert_eq!(get(&layer, 0, 0, 1), counts(2, 1));
        layer.set_block(0, 16, 0, air).unwrap();
        assert_eq!(get(&layer, 0, 0, 1), counts(1, 0));
        layer.set_block(0, 16, 0, leaf).unwrap();
        layer.set_block(0, 0, 0, immature).unwrap();
        assert_eq!(get(&layer, 0, 0, 0), counts(4096, 1));
        layer.set_block(0, 0, 0, air).unwrap();
        assert_eq!(get(&layer, 0, 0, 0), counts(4095, 0));
        layer.set_block(0, 0, 0, stone).unwrap();
        assert_eq!(get(&layer, 0, 0, 0), counts(4096, 0));
        assert_eq!(layer.override_count(), 0);

        let mut dynamic = ChunkCollisionData::empty();
        dynamic.sections[ground] = CollisionSection::Uniform(immature);
        assert!(layer.insert_generated_chunk(
            1,
            0,
            Arc::new(Bytes::from_static(b"activity-dynamic")),
            dynamic,
            Vec::new()
        ));
        assert_eq!(get(&layer, 1, 0, 0), counts(4096, 4096));
        layer.set_block(16, 0, 0, mature).unwrap();
        assert_eq!(get(&layer, 1, 0, 0), counts(4096, 4095));
        layer.set_block(16, 0, 0, immature).unwrap();
        assert_eq!(get(&layer, 1, 0, 0), counts(4096, 4096));
        layer.drain_tick_budget(0, &[]);
        let revision = layer.revision();
        let before = *layer.nonempty_or_ticking_sections_for_chunk(0, 0).unwrap();
        let dynamic_before = *layer.nonempty_or_ticking_sections_for_chunk(1, 0).unwrap();
        // Both real edits precede an invalid chunk in the rollback path.
        let result = layer.apply_atomic_edits(
            &[
                PendingBlockEdit::new(0, 16, 0, air),
                PendingBlockEdit::new(16, 0, 0, stone),
                PendingBlockEdit::new(500, 0, 500, stone),
            ],
            &[],
        );
        assert!(result.is_err());
        assert_eq!(layer.revision(), revision);
        assert_eq!(layer.get_block_state(0, 16, 0), leaf);
        assert_eq!(layer.get_block_state(16, 0, 0), immature);
        assert_eq!(
            layer.nonempty_or_ticking_sections_for_chunk(0, 0),
            Some(&before)
        );
        assert_eq!(
            layer.nonempty_or_ticking_sections_for_chunk(1, 0),
            Some(&dynamic_before)
        );
        assert!(
            layer
                .nonempty_or_ticking_sections_for_chunk(31, 31)
                .is_none()
        );
        let committed = layer
            .apply_atomic_checked_edits(
                &[
                    PendingBlockEdit::new(0, 16, 0, air),
                    PendingBlockEdit::new(16, 0, 0, mature),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(committed.applied, 2);
        assert_eq!(get(&layer, 0, 0, 1), counts(1, 0));
        assert_eq!(get(&layer, 1, 0, 0), counts(4096, 4095));
        assert!(!layer.set_block(16, 0, 0, mature).unwrap().changed());
        assert_eq!(get(&layer, 1, 0, 0), counts(4096, 4095));
    }

    #[test]
    fn s11i_random_activity_covers_s11h_decay_and_beetroot() {
        let id = |name, props: &[(&str, &str)]| resolve_block_state_id(name, props).unwrap();
        let air = id("minecraft:air", &[]);
        let ice = id("minecraft:ice", &[]);
        let mature_wheat = id("minecraft:wheat", &[("age", "7")]);
        let persistent = id(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "true"),
                ("waterlogged", "false"),
            ],
        );
        let decaying = id(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        );
        let farmland = id("minecraft:farmland", &[]);

        let mut states = Vec::new();
        for age in 0..=3 {
            let raw = id("minecraft:beetroots", &[("age", &age.to_string())]);
            assert_eq!(
                is_randomly_ticking_state(raw),
                age < 3,
                "beetroot age {age}"
            );
            states.push((raw, age < 3));
        }
        assert!(is_randomly_ticking_state(ice));
        states.push((ice, true));
        for layers in 1..=8 {
            let raw = id("minecraft:snow", &[("layers", &layers.to_string())]);
            assert!(is_randomly_ticking_state(raw), "snow layers {layers}");
            states.push((raw, true));
        }
        assert!(!is_randomly_ticking_state(mature_wheat));
        assert!(!is_randomly_ticking_state(persistent));
        assert!(is_randomly_ticking_state(decaying));
        assert!(is_randomly_ticking_state(farmland));
        states.extend([
            (mature_wheat, false),
            (persistent, false),
            (decaying, true),
            (farmland, true),
        ]);

        // Use the actual encoded demo dimension and production mutable
        // collision kernel. The upper loaded section is naturally empty.
        let mut layer =
            MutableDimensionLayer::with_arrow_kernel(Arc::new(build_demo_courtyard(None)));
        let y = 192i32;
        let count = |l: &MutableDimensionLayer| {
            l.nonempty_or_ticking_sections_for_chunk(0, 0).unwrap()
                [(y.div_euclid(16) - crate::MIN_SECTION_Y) as usize]
        };
        assert_eq!(count(&layer), SectionActivity::default());
        let mut expected = SectionActivity::default();
        for (i, &(raw, ticking)) in states.iter().enumerate() {
            let x = (i % 16) as i32;
            let z = (i / 16) as i32;
            assert_eq!(layer.get_block_state(x, y, z), air);
            assert!(layer.set_block(x, y, z, raw).unwrap().changed());
            assert_eq!(layer.get_block_state(x, y, z), raw);
            expected.non_air += 1;
            expected.randomly_ticking += u16::from(ticking);
            assert_eq!(count(&layer), expected);
        }
        assert_eq!(
            expected,
            SectionActivity {
                non_air: 17,
                randomly_ticking: 14
            }
        );
        // Mature beetroot becoming ice must increment the SAME cached
        // count; restoring it and removing all edits must undo that count.
        assert!(layer.set_block(3, y, 0, ice).unwrap().changed());
        expected.randomly_ticking += 1;
        assert_eq!(count(&layer), expected);
        assert!(layer.set_block(3, y, 0, states[3].0).unwrap().changed());
        expected.randomly_ticking -= 1;
        assert_eq!(count(&layer), expected);
        for (i, &(_, ticking)) in states.iter().enumerate() {
            let x = (i % 16) as i32;
            let z = (i / 16) as i32;
            assert!(layer.set_block(x, y, z, air).unwrap().changed());
            expected.non_air -= 1;
            expected.randomly_ticking -= u16::from(ticking);
            assert_eq!(count(&layer), expected);
        }
        assert_eq!(count(&layer), SectionActivity::default());
        assert_eq!(layer.override_count(), 0);
    }

    #[test]
    fn negative_positions_and_section_position_wire_bits() {
        let ((cx, cz), key) = chunk_and_local_key(-1, MIN_Y, -17).unwrap();
        assert_eq!((cx, cz), (-1, -2));
        assert_eq!(key, 0xff);
        assert_eq!(unpack_local_key((cx, cz), key), Some((-1, MIN_Y, -17)));
        assert_eq!(section_relative(-1, -1, -2), 0xfef);
        assert!(chunk_and_local_key(0, MIN_Y - 1, 0).is_none());
        let top = i32::try_from(max_y_exclusive()).unwrap();
        assert!(chunk_and_local_key(0, top, 0).is_none());
        assert!(chunk_and_local_key(0, top - 1, 0).is_some());
    }

    #[test]
    fn sparse_overlay_revert_instance_isolation_zero_copy() {
        let mut a = make_layer();
        let b = MutableDimensionLayer::new(Arc::clone(a.base()), Arc::new(ProbeKernel));
        let base_id = a.get_block_state(-1, MIN_Y, -1);
        let state = if base_id == 1 { 2 } else { 1 };
        let original = a.base().get_chunk(-1, -1).unwrap();
        let plan = a
            .build_chunk_packet_with_overrides(-1, -1)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&plan.base_packet, &original));
        assert!(plan.sections.is_empty());
        assert_eq!(a.override_count(), 0);

        let change = a.set_block(-1, MIN_Y, -1, state).unwrap();
        assert_eq!(change.old_state_id, base_id);
        assert_eq!(a.get_block_state(-1, MIN_Y, -1), state);
        assert_eq!(b.get_block_state(-1, MIN_Y, -1), base_id);
        assert!(matches!(
            a.build_chunk_packet_with_overrides(-1, -1),
            Err(SnapshotError::UnpublishedEdits)
        ));
        let batch = a.drain_tick_budget(0, &[]);
        assert_eq!(batch.sections.len(), 1);
        assert_eq!(batch.sections[0].kind(), FanoutKind::BlockUpdate);
        let plan = a
            .build_chunk_packet_with_overrides(-1, -1)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&plan.base_packet, &original));
        assert_eq!(plan.sections[0].entries[0].state_id, state);
        assert_eq!(plan.derived_data, DerivedDataRequirement::ValidateOrRebuild);

        a.set_block(-1, MIN_Y, -1, base_id).unwrap();
        let batch = a.drain_tick_budget(0, &[]);
        assert_eq!(batch.sections[0].entries[0].state_id, base_id);
        assert_eq!(a.override_chunk_count(), 0);
        let plan = a
            .build_chunk_packet_with_overrides(-1, -1)
            .unwrap()
            .unwrap();
        assert!(plan.sections.is_empty());
        assert_eq!(plan.derived_data, DerivedDataRequirement::BaseExact);
    }

    #[test]
    fn real_chunk_solid_to_air_collision_parity_and_2048_budget() {
        let dim = Arc::new(build_demo_courtyard(None));
        let mut layer = MutableDimensionLayer::with_arrow_kernel(Arc::clone(&dim));
        let stone = resolve_block_state_id("minecraft:stone", &[]).unwrap();

        // 1. Exact collision parity between immutable WorldCollisionGrid and unmodified MutableCollisionView.
        let spawn_aabb = WorldAabb::from_player_pos(DVec3::new(0.5, 65.0, 0.5));
        let step_delta = DVec3::new(0.4, -0.08, 0.0);
        let base_move = dim.collision.move_aabb(spawn_aabb, step_delta, 0.6);
        let mut_move = layer
            .collision_view()
            .move_aabb(spawn_aabb, step_delta, 0.6);
        assert_eq!(base_move, mut_move);
        assert!(mut_move.on_ground);

        // 2. Place a solid wall at (2, 65, 0) & (2, 66, 0) -> blocks movement and LOS.
        assert_eq!(layer.get_block_state(2, 65, 0), 0);
        layer.set_block(2, 65, 0, stone).unwrap();
        layer.set_block(2, 66, 0, stone).unwrap();
        assert!(layer.collision_view().is_solid(2, 65, 0));
        let blocked = layer
            .collision_view()
            .move_aabb(spawn_aabb, DVec3::new(2.0, 0.0, 0.0), 0.6);
        assert!(blocked.collided_x);
        assert!(blocked.position.x < 1.8);
        let hit = layer
            .collision_view()
            .raycast_los(DVec3::new(0.5, 66.0, 0.5), DVec3::new(3.5, 66.0, 0.5));
        assert_eq!(hit.unwrap().block, (2, 66, 0));

        // 3. Solid-to-air override: carve through the courtyard's real solid floor at (0, 64, 0)
        //    and remove the temporary wall -> movement falls through & LOS clears!
        assert!(dim.collision.is_solid(0, 64, 0));
        layer.set_block(2, 65, 0, 0).unwrap();
        layer.set_block(2, 66, 0, 0).unwrap();
        layer.set_block(0, 64, 0, 0).unwrap();
        assert!(!layer.collision_view().is_solid(0, 64, 0));
        let fall = layer
            .collision_view()
            .move_aabb(spawn_aabb, DVec3::new(0.0, -0.5, 0.0), 0.6);
        assert!(!fall.collided_y);
        assert!(fall.delta_applied.y < -0.49);
        assert!(
            layer
                .collision_view()
                .raycast_los(DVec3::new(0.5, 66.0, 0.5), DVec3::new(3.5, 66.0, 0.5))
                .is_none()
        );
        // Base immutable grid remains completely untouched.
        assert!(dim.collision.is_solid(0, 64, 0));

        // 4. Exact 2048 edits/tick budget test over real loaded chunk (0, 0) at y = 100..108.
        let _ = layer.drain_tick_budget(0, &[]);
        let edits =
            (0..2049).map(|i| PendingBlockEdit::new(i % 16, 100 + i / 256, (i / 16) % 16, stone));
        layer.enqueue_bulk_edits(edits);
        let b1 = layer.drain_tick_budget(2048, &[]);
        assert_eq!((b1.attempted, b1.applied, b1.remaining), (2048, 2048, 1));
        assert_eq!(layer.get_block_state(0, 108, 0), 0);
        let b2 = layer.drain_tick_budget(2048, &[]);
        assert_eq!((b2.attempted, b2.applied, b2.remaining), (1, 1, 0));
        assert_eq!(layer.get_block_state(0, 108, 0), stone);
    }

    #[test]
    fn real_nbt_block_entity_extraction_strips_private_fields() {
        let mut sign = NbtCompound::new();
        sign.insert("id", NbtTag::String("minecraft:sign".into()));
        sign.insert("x", NbtTag::Int(-1));
        sign.insert("y", NbtTag::Int(65));
        sign.insert("z", NbtTag::Int(-2));
        sign.insert("keepPacked", NbtTag::Byte(0));
        sign.insert("is_waxed", NbtTag::Byte(1));

        let mut chest = NbtCompound::new();
        chest.insert("id", NbtTag::String("minecraft:chest".into()));
        chest.insert("x", NbtTag::Int(-3));
        chest.insert("y", NbtTag::Int(64));
        chest.insert("z", NbtTag::Int(-4));
        chest.insert("Items", NbtTag::List(vec![]));

        let mut root = NbtCompound::new();
        root.insert("xPos", NbtTag::Int(-1));
        root.insert("zPos", NbtTag::Int(-1));
        root.insert(
            "block_entities",
            NbtTag::List(vec![NbtTag::Compound(sign), NbtTag::Compound(chest)]),
        );

        let report = extract_block_entities_checked(&root);
        assert_eq!(report.input_count, 2);
        assert!(report.issues.is_empty());
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.entries[0].local_x, 15);
        assert_eq!(report.entries[0].local_z, 14);
        assert_eq!(report.entries[0].y, 65);
        assert_eq!(report.entries[0].block_entity_type, block_entity_type::SIGN);
        let Some(NbtTag::Compound(tag)) = report.entries[0].nbt.as_ref() else {
            panic!("expected compound");
        };
        assert!(tag.get("x").is_none());
        assert!(tag.get("keepPacked").is_none());
        assert_eq!(tag.get("is_waxed"), Some(&NbtTag::Byte(1)));

        let Some(NbtTag::Compound(chest_tag)) = report.entries[1].nbt.as_ref() else {
            panic!("expected compound");
        };
        assert!(chest_tag.get("Items").is_none());
    }

    #[test]
    fn guarded_external_anvil_block_entities_integration() {
        let Some(dir) = std::env::var_os("ARROW_TEST_ANVIL_DIR").map(std::path::PathBuf::from)
        else {
            return; // Optional integration fixture configured via ARROW_TEST_ANVIL_DIR.
        };
        if !dir.is_dir() {
            return;
        }
        let dim = Arc::new(load_anvil_dimension(&dir, &HashMap::new(), None).unwrap());
        let layer = MutableDimensionLayer::with_arrow_kernel(Arc::clone(&dim));
        assert!(dim.chunk_count() > 0);
        assert!(
            layer.total_block_entities() > 0,
            "expected extracted block entities from configured Anvil fixture"
        );
    }
}
