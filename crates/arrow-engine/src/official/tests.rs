use super::{NameResolution, OfficialData, OfficialError, jar_reader::Jar};
use arrow_game::types::{BlockStateId, ItemId, ItemRead, ToolKind, ToolTier};
use std::path::Path;

#[test]
fn loads_actual_official_26_3_and_resolves_block_and_item_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = OfficialData::load_from_env_or_root(root).expect("official assets must be available; set ARROW_OFFICIAL_GENERATED");
    assert_eq!(data.block_count(), 1_286);
    assert_eq!(data.state_count(), 35_723);
    assert_eq!(data.item_count(), 1_658);
    assert_eq!(data.effect_count(), 40);
    assert_eq!(data.entity_count(), 161);
    assert_eq!(data.block_tag_count(), 300);
    assert_eq!(data.block_loot_count(), 1_201);
    assert_eq!(data.block_state_by_name("air"), Some(BlockStateId::AIR));
    let stone = data.block_state_by_name("minecraft:stone").unwrap();
    let log = data.block_state_by_name("oak_log").unwrap();
    let horizontal_log = data.block_state_by_name("minecraft:oak_log[axis=x]").unwrap();
    let iron = data.block_state_by_name("minecraft:iron_ore").unwrap();
    assert_ne!(log, horizontal_log);
    assert_eq!(data.block_state_properties(horizontal_log).unwrap().get("axis").map(String::as_str), Some("x"));
    assert_eq!(data.block_name(data.block_id(stone).unwrap()), Some("minecraft:stone"));
    assert_eq!(data.block_hardness(stone), Some(1.5));
    assert_eq!(data.block_hardness(log), Some(2.0));
    assert_eq!(data.block_hardness(iron), Some(3.0));
    assert!(data.tag_contains("#minecraft:mineable/pickaxe", data.block_id(stone).unwrap()));
    assert!(data.tag_contains("needs_stone_tool", data.block_id(iron).unwrap()));
    assert_eq!(data.block_preferred_tool(log), Some(ToolKind::Axe));
    assert_eq!(data.block_required_tier(iron), Some(ToolTier::Stone));
    assert_eq!(data.block_requires_correct_tool(stone), Some(true));
    assert!(data.block_loot(data.block_id(stone).unwrap()).unwrap()["pools"].is_array());

    let pickaxe = data.item_by_name("minecraft:diamond_pickaxe").unwrap();
    let info = data.tool_info(pickaxe).unwrap();
    assert_eq!(info.kind, ToolKind::Pickaxe);
    assert_eq!(info.speed, 8.0);
    assert_eq!(info.tier, Some(ToolTier::Diamond));
    assert_eq!(data.max_damage(pickaxe), Some(1561));
    assert_eq!(data.max_stack_size(pickaxe), Some(1));
    assert_eq!(data.tool_speed_for(pickaxe, iron), Some(8.0));
    assert_eq!(data.tool_speed_for(pickaxe, log), Some(1.0));
    assert_eq!(data.tool_correct_for_drops(pickaxe, iron), Some(true));
    let wood = data.item_by_name("wooden_pickaxe").unwrap();
    assert_eq!(data.tool_correct_for_drops(wood, iron), Some(false));
    let shears = data.item_by_name("shears").unwrap();
    assert_eq!(data.tool_info(shears).unwrap().tier, None);
    assert_eq!(data.max_damage(shears), Some(238));
    assert_eq!(data.tool_speed_for(shears, data.block_state_by_name("cobweb").unwrap()), Some(15.0));
    let copper = data.item_by_name("copper_pickaxe").unwrap();
    assert_eq!(data.tool_info(copper).unwrap().tier, Some(ToolTier::Copper));
    assert_eq!(data.max_damage(copper), Some(190));
    assert_eq!(data.tool_speed_for(copper, stone), Some(5.0));
    let haste = data.effect_by_name("haste").unwrap();
    assert_eq!(data.effect_name(haste), Some("minecraft:haste"));
    assert_eq!(data.packet_id("configuration", "clientbound", "registry_data"), Some(7));
    assert_eq!(data.resolve_item("future:Unrecognized_Raw"), NameResolution::Unknown("future:Unrecognized_Raw".into()));
    assert_eq!(data.max_stack_size(ItemId(u32::MAX)), None);
    assert_eq!(data.block_state_by_name("oak_log[axis=u]"), None);
    assert_eq!(data.block_state_by_name("oak_log[axis=x,axis=z]"), None);

    let stripped = data.block_transform(ToolKind::Axe, horizontal_log).unwrap();
    assert_eq!(Some(stripped.replacement), data.block_state_by_name("stripped_oak_log[axis=x]"));
    assert!(!stripped.requires_air_above);
    let till = data.block_transform(ToolKind::Hoe, data.block_state_by_name("dirt").unwrap()).unwrap();
    assert_eq!(Some(till.replacement), data.block_state_by_name("farmland[moisture=0]"));
    assert!(till.requires_air_above && till.disallow_down);
    let path = data.block_transform(ToolKind::Shovel, data.block_state_by_name("grass_block").unwrap()).unwrap();
    assert_eq!(Some(path.replacement), data.block_state_by_name("dirt_path"));
    assert!(path.requires_air_above && path.disallow_down);
    let rooted = data.block_transform(ToolKind::Hoe, data.block_state_by_name("rooted_dirt").unwrap()).unwrap();
    assert_eq!(rooted.loot_id.as_deref(), Some("minecraft:till/rooted_dirt"));
    assert!(!rooted.requires_air_above && !rooted.disallow_down);
}

#[test]
fn startup_rejects_missing_directory_and_malformed_jar() {
    let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/non_directory");
    assert!(matches!(OfficialData::load(missing), Err(OfficialError::Read { .. })));
    assert!(Jar::parse(b"not a valid ZIP").is_err());
}
