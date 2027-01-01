use super::{NameResolution, OfficialData, OfficialError, jar_reader::Jar};
use arrow_game::types::{BlockStateId, ItemId, ItemRead, ToolKind, ToolTier};
use std::path::Path;

#[test]
fn loads_actual_official_26_3_and_resolves_block_and_item_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = OfficialData::load_from_env_or_root(root)
        .expect("official assets must be available; set ARROW_OFFICIAL_GENERATED");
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
    let horizontal_log = data
        .block_state_by_name("minecraft:oak_log[axis=x]")
        .unwrap();
    let iron = data.block_state_by_name("minecraft:iron_ore").unwrap();
    assert_ne!(log, horizontal_log);
    assert_eq!(
        data.block_state_properties(horizontal_log)
            .unwrap()
            .get("axis")
            .map(String::as_str),
        Some("x")
    );
    assert_eq!(
        data.block_name(data.block_id(stone).unwrap()),
        Some("minecraft:stone")
    );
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
    assert_eq!(
        data.tool_speed_for(shears, data.block_state_by_name("cobweb").unwrap()),
        Some(15.0)
    );
    let copper = data.item_by_name("copper_pickaxe").unwrap();
    assert_eq!(data.tool_info(copper).unwrap().tier, Some(ToolTier::Copper));
    assert_eq!(data.max_damage(copper), Some(190));
    assert_eq!(data.tool_speed_for(copper, stone), Some(5.0));
    let haste = data.effect_by_name("haste").unwrap();
    assert_eq!(data.effect_name(haste), Some("minecraft:haste"));
    assert_eq!(
        data.packet_id("configuration", "clientbound", "registry_data"),
        Some(7)
    );
    assert_eq!(
        data.resolve_item("future:Unrecognized_Raw"),
        NameResolution::Unknown("future:Unrecognized_Raw".into())
    );
    assert_eq!(data.max_stack_size(ItemId(u32::MAX)), None);
    assert_eq!(data.block_state_by_name("oak_log[axis=u]"), None);
    assert_eq!(data.block_state_by_name("oak_log[axis=x,axis=z]"), None);

    let stripped = data.block_transform(ToolKind::Axe, horizontal_log).unwrap();
    assert_eq!(
        Some(stripped.replacement),
        data.block_state_by_name("stripped_oak_log[axis=x]")
    );
    assert!(!stripped.requires_air_above);
    let till = data
        .block_transform(ToolKind::Hoe, data.block_state_by_name("dirt").unwrap())
        .unwrap();
    assert_eq!(
        Some(till.replacement),
        data.block_state_by_name("farmland[moisture=0]")
    );
    assert!(till.requires_air_above && till.disallow_down);
    let path = data
        .block_transform(
            ToolKind::Shovel,
            data.block_state_by_name("grass_block").unwrap(),
        )
        .unwrap();
    assert_eq!(
        Some(path.replacement),
        data.block_state_by_name("dirt_path")
    );
    assert!(path.requires_air_above && path.disallow_down);
    let rooted = data
        .block_transform(
            ToolKind::Hoe,
            data.block_state_by_name("rooted_dirt").unwrap(),
        )
        .unwrap();
    assert_eq!(
        rooted.loot_id.as_deref(),
        Some("minecraft:till/rooted_dirt")
    );
    assert!(!rooted.requires_air_above && !rooted.disallow_down);
}

#[test]
fn startup_rejects_missing_directory_and_malformed_jar() {
    let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/non_directory");
    assert!(matches!(
        OfficialData::load(missing),
        Err(OfficialError::Read { .. })
    ));
    assert!(Jar::parse(b"not a valid ZIP").is_err());
}

#[test]
fn official_v3_item_tag_enchantable_armor_29_items() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data =
        OfficialData::load_from_env_or_root(root).expect("official assets must be available");
    // Exact names from the resolved MC 26.3 unbreaking match_tool tag (board #478).
    let expected = std::collections::BTreeSet::from([
        "minecraft:chainmail_boots",
        "minecraft:chainmail_chestplate",
        "minecraft:chainmail_helmet",
        "minecraft:chainmail_leggings",
        "minecraft:copper_boots",
        "minecraft:copper_chestplate",
        "minecraft:copper_helmet",
        "minecraft:copper_leggings",
        "minecraft:diamond_boots",
        "minecraft:diamond_chestplate",
        "minecraft:diamond_helmet",
        "minecraft:diamond_leggings",
        "minecraft:golden_boots",
        "minecraft:golden_chestplate",
        "minecraft:golden_helmet",
        "minecraft:golden_leggings",
        "minecraft:iron_boots",
        "minecraft:iron_chestplate",
        "minecraft:iron_helmet",
        "minecraft:iron_leggings",
        "minecraft:leather_boots",
        "minecraft:leather_chestplate",
        "minecraft:leather_helmet",
        "minecraft:leather_leggings",
        "minecraft:netherite_boots",
        "minecraft:netherite_chestplate",
        "minecraft:netherite_helmet",
        "minecraft:netherite_leggings",
        "minecraft:turtle_helmet",
    ]);
    let mut actual = std::collections::BTreeSet::new();
    for raw in 0..u32::try_from(data.item_count()).unwrap() {
        let item = ItemId(raw);
        if data
            .item_tag_contains("#minecraft:enchantable/armor", item)
            .unwrap()
        {
            actual.insert(data.item_name(item).unwrap());
        }
    }
    assert_eq!(actual.len(), 29);
    assert_eq!(actual, expected);
    for name in ["elytra", "wolf_armor", "diamond_pickaxe"] {
        let item = data.item_by_name(name).unwrap();
        assert_eq!(
            data.item_tag_contains("enchantable/armor", item),
            Some(false)
        );
    }
    let helmet = data.item_by_name("turtle_helmet").unwrap();
    assert_eq!(
        data.item_tag_contains("enchantable/armor", helmet),
        Some(true)
    );
    assert_eq!(data.item_tag_contains("minecraft:armor", helmet), None);
    assert_eq!(
        data.item_tag_contains("minecraft:enchantable/armor", ItemId(u32::MAX)),
        None
    );
}

#[test]
fn official_v3_config_registries_and_enabled_features() {
    use arrow_protocol::{
        ClientboundPacket,
        packets::config::{KnownPack, SYNCHRONIZED_REGISTRIES_26_3},
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = OfficialData::load_from_env_or_root(&root)
        .expect("official capture and assets must be available");
    let registries = data.config_registries();
    assert_eq!(registries.len(), 32);
    assert!(
        registries
            .iter()
            .map(|r| r.registry_id.as_str())
            .eq(SYNCHRONIZED_REGISTRIES_26_3.iter().copied())
    );
    // Exact observed count and ordered registry payloads, not generated placeholders.
    assert_eq!(
        registries
            .iter()
            .map(|r| r.entries.len())
            .collect::<Vec<_>>(),
        [
            67, 7, 18, 11, 9, 7, 3, 3, 3, 11, 2, 2, 3, 2, 3, 2, 51, 12, 4, 51, 43, 43, 22, 8, 1, 1,
            3, 2, 4, 23, 3, 8
        ]
    );
    assert_eq!(
        registries.iter().map(|r| r.entries.len()).sum::<usize>(),
        432
    );
    assert_eq!(data.config_registry_wire_payloads().len(), 32);
    assert_eq!(
        data.config_registry_wire_payloads()
            .iter()
            .map(Vec::len)
            .sum::<usize>(),
        157_807
    );
    for (registry, original) in registries.iter().zip(data.config_registry_wire_payloads()) {
        assert!(registry.entries.iter().all(|entry| entry.data.is_some()));
        let mut encoded = bytes::BytesMut::new();
        registry.encode(&mut encoded).unwrap();
        assert_eq!(&encoded[..], original);
    }
    assert_eq!(
        data.known_packs_offered(),
        &[KnownPack::minecraft_core_26_3()]
    );
    assert_eq!(
        data.enabled_features()
            .features
            .iter()
            .map(|f| f.as_str())
            .collect::<Vec<_>>(),
        ["minecraft:vanilla"]
    );
    let mut feature_wire = bytes::BytesMut::new();
    data.enabled_features().encode(&mut feature_wire).unwrap();
    assert_eq!(&feature_wire[..], data.enabled_features_wire_payload());
    assert_eq!(data.config_tags().registries.len(), 15);
    assert_eq!(data.config_tags_wire_payloads().len(), 1);
    let mut tag_wire = bytes::BytesMut::new();
    data.config_tags().encode(&mut tag_wire).unwrap();
    assert_eq!(&tag_wire[..], data.config_tags_wire_payloads()[0]);
    assert_eq!(tag_wire.len(), 58_754);

    assert_eq!(data.biome_registry_size(), 67);
    assert_eq!(data.biome_id("minecraft:plains"), Some(41));
    assert_eq!(data.biome_by_name("plains"), Some(41));
    assert_eq!(data.biome_id("missing:biome"), None);
    assert_eq!(data.dimension_type_by_name("overworld"), Some(0));
    assert_eq!(data.dimension_type_by_name("minecraft:the_nether"), Some(3));
    assert_eq!(data.dimension_type_by_name("missing:dimension"), None);

    for invalid_b64 in ["AA", "AA==AAAA", "A=AA", "AB==", "AAB=", "AAAA\n", "____"] {
        assert!(
            super::config::decode_base64(invalid_b64).is_err(),
            "{invalid_b64}"
        );
    }
    assert_eq!(super::config::decode_base64("AA==").unwrap(), [0]);
    assert_eq!(super::config::decode_base64("AAA=").unwrap(), [0, 0]);
    assert_eq!(super::config::decode_base64("AAAA").unwrap(), [0, 0, 0]);
    let mut gzip = std::fs::read(root.join("abi/official_26_3_config_capture.json.gz")).unwrap();
    assert_eq!(super::config::capture_json(&gzip).unwrap().len(), 305_938);
    gzip[0] ^= 1;
    assert!(super::config::capture_json(&gzip).is_err());
    assert!(super::config::capture_json(&gzip[1..]).is_err());
}

#[test]
fn official_v3_enchantment_lookup_and_xp_blocks_exact_18() {
    use arrow_game::types::{BlockId, EnchantId};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = OfficialData::load_from_env_or_root(root)
        .expect("official capture and assets must be available");
    let enchantments = data
        .config_registries()
        .iter()
        .find(|r| r.registry_id.as_str() == "minecraft:enchantment")
        .unwrap();
    assert_eq!(enchantments.entries.len(), 43);
    for (id, entry) in enchantments.entries.iter().enumerate() {
        assert_eq!(
            data.enchantment_by_name(entry.id.as_str()),
            Some(EnchantId(u16::try_from(id).unwrap()))
        );
    }
    // Network order from the real captured official server, checked above for all entries.
    assert_eq!(data.enchantment_by_name("efficiency"), Some(EnchantId(8)));
    assert_eq!(
        data.enchantment_by_name("minecraft:fortune"),
        Some(EnchantId(13))
    );
    assert_eq!(data.enchantment_by_name("silk_touch"), Some(EnchantId(34)));
    assert_eq!(data.enchantment_by_name("unbreaking"), Some(EnchantId(40)));
    assert_eq!(data.enchantment_by_name("missing:enchantment"), None);

    let expected = std::collections::BTreeSet::from([
        "minecraft:coal_ore",
        "minecraft:deepslate_coal_ore",
        "minecraft:diamond_ore",
        "minecraft:deepslate_diamond_ore",
        "minecraft:emerald_ore",
        "minecraft:deepslate_emerald_ore",
        "minecraft:lapis_ore",
        "minecraft:deepslate_lapis_ore",
        "minecraft:nether_gold_ore",
        "minecraft:nether_quartz_ore",
        "minecraft:redstone_ore",
        "minecraft:deepslate_redstone_ore",
        "minecraft:spawner",
        "minecraft:sculk",
        "minecraft:sculk_catalyst",
        "minecraft:sculk_sensor",
        "minecraft:calibrated_sculk_sensor",
        "minecraft:sculk_shrieker",
    ]);
    let actual = (0..u32::try_from(data.block_count()).unwrap())
        .map(BlockId)
        .filter(|&block| data.block_drops_experience(block))
        .map(|block| data.block_name(block).unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(actual.len(), 18);
    assert_eq!(actual, expected);
    for name in [
        "iron_ore",
        "deepslate_iron_ore",
        "copper_ore",
        "deepslate_copper_ore",
        "gold_ore",
        "deepslate_gold_ore",
        "stone",
    ] {
        assert!(
            !data.block_drops_experience(data.block_by_name(name).unwrap()),
            "{name}"
        );
    }
    assert!(!data.block_drops_experience(BlockId(u32::MAX)));
    assert!(data.block_name(BlockId(u32::MAX)).is_none());
}
