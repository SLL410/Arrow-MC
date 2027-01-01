//! T2: real official startup data and immutable runtime reads (R4, D-009).
//! The negative cases alter only freshly copied assets in private temp
//! directories, never the project's pinned JAR, reports or ABI capture.

use arrow_engine::official::{NameResolution, OfficialData, OfficialError};
use arrow_game::types::{BlockId, EnchantId, ItemId, ItemRead, ToolKind, ToolTier};
use arrow_protocol::{ClientboundPacket, packets::config::KnownPack};
use bytes::BytesMut;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

const CAPTURE_RELATIVE: &str = "abi/official_26_3_config_capture.json.gz";
const CAPTURE_SHA: &str = "fc3ef04d8be26c25efd276a2eaba583b2c3e9d4a35a5c6130247a2f8b515caff";
const REGISTRY_WIRE_SHA: &str = "970fc6e88eff048fb85ad125e20e9682a59a8695817500bb53d15bffd4dac9be";
const TAG_WIRE_SHA: &str = "4ec31b85644a3b5c1c895c536fd6bb817754b5d07ffc5bf5e0faf1819c186ab5";
const FEATURES_WIRE_SHA: &str = "77dae5f6d821757486b2af93050102274d4d008de84228ccc8dad83bcb7b82bc";
const CHILD_CASE: &str = "ARROW_V5_T2_OFFICIAL_CHILD_CASE";
const PRIVATE_ROOT: &str = "ARROW_V5_T2_OFFICIAL_PRIVATE_ROOT";
const TEMP_PREFIX: &str = "arrow-v5-t2-official-";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("verify directory")
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn load_real() -> OfficialData {
    OfficialData::load_from_env_or_root(repo_root())
        .expect("pinned official assets must be available; set ARROW_OFFICIAL_GENERATED and ARROW_REPORTS_DIR")
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Independent expected digest calculated from the pinned R283 capture, in
/// actual transmitted registry order, with an unambiguous length per payload.
fn registry_wire_digest(data: &OfficialData) -> String {
    let mut digest = Sha256::new();
    for frame in data.config_registry_wire_payloads() {
        digest.update(
            u32::try_from(frame.len())
                .expect("registry payload length")
                .to_be_bytes(),
        );
        digest.update(frame);
    }
    hex::encode(digest.finalize())
}

/// An actual byte copy of every startup input needed by the public loader.
/// The parent process exclusively creates and cleans this unique directory.
struct PrivateAssets(PathBuf);

impl PrivateAssets {
    fn new() -> Self {
        let root = env::temp_dir()
            .canonicalize()
            .expect("temporary directory")
            .join(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir(&root).expect("create exclusive private asset directory");
        let assets = Self(root);
        let repository = repo_root();
        let generated = env::var_os("ARROW_OFFICIAL_GENERATED")
            .map_or_else(|| repository.join("generated"), PathBuf::from);
        let reports = env::var_os("ARROW_REPORTS_DIR")
            .map_or_else(|| generated.join("reports"), PathBuf::from);
        let source_capture = env::var_os("ARROW_OFFICIAL_CONFIG_CAPTURE")
            .map_or_else(|| repository.join(CAPTURE_RELATIVE), PathBuf::from);

        let private_generated = assets.0.join("generated");
        let private_reports = private_generated.join("reports");
        let private_items = private_reports.join("minecraft/components/item");
        fs::create_dir_all(&private_items).expect("private item component directory");
        fs::create_dir(assets.0.join("abi")).expect("private capture directory");

        // fs::copy creates independent files, never hardlinks to pinned assets.
        fs::copy(
            generated.join("server.jar"),
            private_generated.join("server.jar"),
        )
        .expect("copy real pinned server JAR");
        for name in ["blocks.json", "registries.json", "packets.json"] {
            fs::copy(reports.join(name), private_reports.join(name))
                .expect("copy actual official registry reports");
        }
        let source_items = reports.join("minecraft/components/item");
        let mut copied = 0;
        for entry in fs::read_dir(source_items).expect("real item component reports") {
            let entry = entry.expect("read real component entry");
            if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            assert!(entry.file_type().expect("component file type").is_file());
            fs::copy(entry.path(), private_items.join(entry.file_name()))
                .expect("copy actual item component report");
            copied += 1;
        }
        assert_eq!(copied, 1_658);
        fs::copy(source_capture, assets.0.join(CAPTURE_RELATIVE))
            .expect("copy actual official capture");
        assert_eq!(
            sha(&fs::read(assets.0.join(CAPTURE_RELATIVE)).unwrap()),
            CAPTURE_SHA
        );
        assets
    }
}

impl Drop for PrivateAssets {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("private T2 official asset cleanup failed: {error}");
        }
    }
}

/// Run the negative/in-memory case in a child copy of the actual test binary.
/// Configure the capture override for that process only. No global environment
/// mutation and no chance of another concurrently running test using the copy.
fn with_private_assets(test_name: &str, run: impl FnOnce(&Path)) {
    if env::var(CHILD_CASE).is_ok_and(|case| case == test_name) {
        let root = PathBuf::from(env::var_os(PRIVATE_ROOT).expect("private child asset root"));
        let canonical = root.canonicalize().expect("actual private root");
        assert_eq!(root, canonical, "reject an aliased private root");
        let temp_parent = env::temp_dir().canonicalize().expect("temp root");
        assert_eq!(root.parent(), Some(temp_parent.as_path()));
        let suffix = root
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(TEMP_PREFIX))
            .expect("private root prefix");
        assert!(
            Uuid::parse_str(suffix).is_ok(),
            "unique private root identifier"
        );
        assert_eq!(
            env::var_os("ARROW_OFFICIAL_CONFIG_CAPTURE").map(PathBuf::from),
            Some(root.join(CAPTURE_RELATIVE)),
        );
        for directory in ["generated", "generated/reports", "abi"] {
            assert!(
                fs::symlink_metadata(root.join(directory)).unwrap().is_dir(),
                "not a private real directory"
            );
        }
        for file in [
            "generated/server.jar",
            "generated/reports/registries.json",
            CAPTURE_RELATIVE,
        ] {
            assert!(
                fs::symlink_metadata(root.join(file)).unwrap().is_file(),
                "not a private real file"
            );
        }
        run(&root);
        return;
    }

    let assets = PrivateAssets::new();
    let output = Command::new(env::current_exe().expect("contract test executable"))
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(CHILD_CASE, test_name)
        .env(PRIVATE_ROOT, &assets.0)
        .env(
            "ARROW_OFFICIAL_CONFIG_CAPTURE",
            assets.0.join(CAPTURE_RELATIVE),
        )
        .env_remove("ARROW_OFFICIAL_GENERATED")
        .env_remove("ARROW_REPORTS_DIR")
        .output()
        .expect("run exact contract case with only private asset paths");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && stdout.contains("running 1 test")
            && stdout.contains("1 passed; 0 failed"),
        "private case {test_name} did not execute and pass exactly once: {:?}\nstdout: {stdout}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn assert_missing(result: Result<OfficialData, OfficialError>, expected_path: &Path) {
    match result {
        Err(OfficialError::Read { path, source }) => {
            assert_eq!(path, expected_path);
            assert_eq!(source.kind(), ErrorKind::NotFound);
        }
        Err(error) => panic!("wrong missing asset failure: {error}"),
        Ok(_) => panic!("missing asset was accepted: {expected_path:?}"),
    }
}

#[test]
fn t2_official_v3_loads_all_32_registries_67_biomes_4_dims_43_enchants_and_tags() {
    assert_eq!(
        sha(&fs::read(repo_root().join(CAPTURE_RELATIVE)).unwrap()),
        CAPTURE_SHA
    );
    let data = load_real();
    let registries = data.config_registries();
    // Exact ordered names/counts observed in the R283 full official capture.
    let expected = [
        ("minecraft:worldgen/biome", 67),
        ("minecraft:chat_type", 7),
        ("minecraft:trim_pattern", 18),
        ("minecraft:trim_material", 11),
        ("minecraft:wolf_variant", 9),
        ("minecraft:wolf_sound_variant", 7),
        ("minecraft:pig_variant", 3),
        ("minecraft:pig_sound_variant", 3),
        ("minecraft:frog_variant", 3),
        ("minecraft:cat_variant", 11),
        ("minecraft:cat_sound_variant", 2),
        ("minecraft:cow_sound_variant", 2),
        ("minecraft:cow_variant", 3),
        ("minecraft:chicken_sound_variant", 2),
        ("minecraft:chicken_variant", 3),
        ("minecraft:zombie_nautilus_variant", 2),
        ("minecraft:painting_variant", 51),
        ("minecraft:sulfur_cube_archetype", 12),
        ("minecraft:dimension_type", 4),
        ("minecraft:damage_type", 51),
        ("minecraft:banner_pattern", 43),
        ("minecraft:enchantment", 43),
        ("minecraft:jukebox_song", 22),
        ("minecraft:instrument", 8),
        ("minecraft:test_environment", 1),
        ("minecraft:test_instance", 1),
        ("minecraft:dialog", 3),
        ("minecraft:world_clock", 2),
        ("minecraft:timeline", 4),
        ("minecraft:decorated_pot_pattern", 23),
        ("minecraft:block_transformer", 3),
        ("minecraft:worldgen/block_state_provider", 8),
    ];
    assert_eq!(registries.len(), 32);
    assert_eq!(
        registries
            .iter()
            .map(|r| (r.registry_id.as_str(), r.entries.len()))
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        registries.iter().map(|r| r.entries.len()).sum::<usize>(),
        432
    );
    assert_eq!(data.config_registry_wire_payloads().len(), 32);
    assert_eq!(registry_wire_digest(&data), REGISTRY_WIRE_SHA);
    for (registry, payload) in registries.iter().zip(data.config_registry_wire_payloads()) {
        assert!(registry.entries.iter().all(|entry| entry.data.is_some()));
        let mut bytes = BytesMut::new();
        registry.encode(&mut bytes).unwrap();
        assert_eq!(&bytes[..], payload.as_slice());
    }

    let biome = &registries[0];
    assert_eq!(data.biome_registry_size(), 67);
    for (index, entry) in biome.entries.iter().enumerate() {
        assert_eq!(
            data.biome_id(entry.id.as_str()),
            Some(u32::try_from(index).unwrap())
        );
    }
    assert_eq!(data.biome_id("plains"), Some(41));
    assert_eq!(data.biome_by_name("minecraft:plains"), Some(41));
    assert_eq!(data.biome_id("missing:biome"), None);
    let dimensions = &registries[18];
    assert_eq!(
        dimensions
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        [
            "minecraft:overworld",
            "minecraft:overworld_caves",
            "minecraft:the_end",
            "minecraft:the_nether"
        ]
    );
    for (index, entry) in dimensions.entries.iter().enumerate() {
        assert_eq!(
            data.dimension_type_by_name(entry.id.as_str()),
            Some(i32::try_from(index).unwrap())
        );
    }
    assert_eq!(data.dimension_type_by_name("missing:dimension"), None);
    for (index, entry) in registries[21].entries.iter().enumerate() {
        assert_eq!(
            data.enchantment_by_name(entry.id.as_str()),
            Some(EnchantId(u16::try_from(index).unwrap()))
        );
    }
    assert_eq!(data.enchantment_by_name("efficiency"), Some(EnchantId(8)));
    assert_eq!(data.enchantment_by_name("fortune"), Some(EnchantId(13)));
    assert_eq!(data.enchantment_by_name("silk_touch"), Some(EnchantId(34)));
    assert_eq!(data.enchantment_by_name("unbreaking"), Some(EnchantId(40)));
    assert_eq!(data.enchantment_by_name("missing:enchantment"), None);

    assert_eq!(
        data.known_packs_offered(),
        &[KnownPack::minecraft_core_26_3()]
    );
    assert_eq!(
        data.enabled_features()
            .features
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["minecraft:vanilla"]
    );
    let mut feature_bytes = BytesMut::new();
    data.enabled_features().encode(&mut feature_bytes).unwrap();
    assert_eq!(&feature_bytes[..], data.enabled_features_wire_payload());
    assert_eq!(sha(data.enabled_features_wire_payload()), FEATURES_WIRE_SHA);
    assert_eq!(data.config_tags().registries.len(), 15);
    assert_eq!(data.config_tags_wire_payloads().len(), 1);
    assert_eq!(sha(&data.config_tags_wire_payloads()[0]), TAG_WIRE_SHA);
    let mut tag_bytes = BytesMut::new();
    data.config_tags().encode(&mut tag_bytes).unwrap();
    assert_eq!(
        &tag_bytes[..],
        data.config_tags_wire_payloads()[0].as_slice()
    );
    for (registry, count) in [("minecraft:item", 236), ("minecraft:block", 300)] {
        let tags = data
            .config_tags()
            .registries
            .iter()
            .find(|r| r.registry_id.as_str() == registry)
            .unwrap();
        assert_eq!(tags.tags.len(), count);
    }
}

#[test]
fn t2_official_v3_xp_blocks_exact_18_and_armor_tag_29_items() {
    let data = load_real();
    assert_eq!(data.block_count(), 1_286);
    assert_eq!(data.item_count(), 1_658);
    // R209 official Blocks.class registrations: enumerate the whole registry,
    // not only positives that could conceal a suffix-based classifier.
    let xp_expected = BTreeSet::from([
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
    let xp_actual = (0..u32::try_from(data.block_count()).unwrap())
        .map(BlockId)
        .filter(|&block| data.block_drops_experience(block))
        .map(|block| data.block_name(block).unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(xp_actual.len(), 18);
    assert_eq!(xp_actual, xp_expected);
    for name in [
        "stone",
        "iron_ore",
        "deepslate_iron_ore",
        "copper_ore",
        "deepslate_copper_ore",
        "gold_ore",
        "deepslate_gold_ore",
    ] {
        assert!(
            !data.block_drops_experience(data.block_by_name(name).unwrap()),
            "{name}"
        );
    }
    assert!(data.block_name(BlockId(u32::MAX)).is_none());
    assert!(!data.block_drops_experience(BlockId(u32::MAX)));

    // R260 actual unbreaking.json predicate #minecraft:enchantable/armor,
    // resolved through the JAR tag graph: all 29 names, no suffix heuristic.
    let armor_expected = BTreeSet::from([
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
    let mut armor_actual = BTreeSet::new();
    let mut armor_ids = BTreeSet::new();
    for raw in 0..u32::try_from(data.item_count()).unwrap() {
        let item = ItemId(raw);
        if data
            .item_tag_contains("#minecraft:enchantable/armor", item)
            .expect("known item and tag")
        {
            armor_actual.insert(data.item_name(item).unwrap());
            armor_ids.insert(i32::try_from(raw).unwrap());
        }
    }
    assert_eq!(armor_actual.len(), 29);
    assert_eq!(armor_actual, armor_expected);
    // Compare to the actual wire tag membership, not only the in-memory lookup.
    let item_tags = data
        .config_tags()
        .registries
        .iter()
        .find(|r| r.registry_id.as_str() == "minecraft:item")
        .unwrap();
    let wire_armor = item_tags
        .tags
        .iter()
        .find(|t| t.name.as_str() == "minecraft:enchantable/armor")
        .unwrap();
    assert_eq!(wire_armor.entries.len(), 29);
    assert_eq!(
        wire_armor.entries.iter().copied().collect::<BTreeSet<_>>(),
        armor_ids
    );
    for name in ["elytra", "wolf_armor", "diamond_pickaxe"] {
        assert_eq!(
            data.item_tag_contains("enchantable/armor", data.item_by_name(name).unwrap()),
            Some(false)
        );
    }
    let turtle = data.item_by_name("turtle_helmet").unwrap();
    assert_eq!(
        data.item_tag_contains("minecraft:enchantable/armor", turtle),
        Some(true)
    );
    assert_eq!(data.item_tag_contains("minecraft:armor", turtle), None);
    assert_eq!(
        data.item_tag_contains("minecraft:enchantable/armor", ItemId(u32::MAX)),
        None
    );
}

#[test]
fn t2_official_v3_rejects_tampered_capture_or_missing_assets_fail_closed() {
    with_private_assets(
        "t2_official_v3_rejects_tampered_capture_or_missing_assets_fail_closed",
        |root| {
            let generated = root.join("generated");
            let capture = root.join(CAPTURE_RELATIVE);
            let baseline = OfficialData::load(&generated)
                .expect("untampered private actual assets must load first");
            assert_eq!(registry_wire_digest(&baseline), REGISTRY_WIRE_SHA);
            drop(baseline);

            let original = fs::read(&capture).unwrap();
            assert_eq!(sha(&original), CAPTURE_SHA);
            let mut corrupt = original.clone();
            corrupt[0] ^= 1; // same length, SHA mismatch
            let intact_copy = capture.with_extension("intact-copy");
            fs::rename(&capture, &intact_copy).expect("park the private intact copy");
            // Create a new inode for the corrupted input rather than writing any
            // pre-existing file (even an accidental hardlink would stay intact).
            let mut tampered = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&capture)
                .expect("create private tampered capture");
            std::io::Write::write_all(&mut tampered, &corrupt).unwrap();
            drop(tampered);
            match OfficialData::load(&generated) {
                Err(OfficialError::Invalid(reason)) => assert!(
                    reason.contains("official configuration capture gzip SHA-256 mismatch"),
                    "{reason}"
                ),
                Err(error) => panic!("wrong tamper rejection: {error}"),
                Ok(_) => panic!("tampered capture accepted"),
            }
            assert_eq!(fs::read(&capture).unwrap(), corrupt);
            fs::remove_file(&capture).expect("remove only the newly created private tampered file");
            fs::rename(&intact_copy, &capture).expect("restore private intact copy");
            assert_eq!(fs::read(&capture).unwrap(), original);
            assert!(OfficialData::load(&generated).is_ok());

            // An explicitly configured missing capture must fail even though the
            // protected repository capture remains available.
            let moved_capture = capture.with_extension("unavailable");
            fs::rename(&capture, &moved_capture).unwrap();
            assert_missing(OfficialData::load(&generated), &capture);
            fs::rename(&moved_capture, &capture).unwrap();
            for relative in [
                "server.jar",
                "reports/registries.json",
                "reports/blocks.json",
                "reports/packets.json",
            ] {
                let source = generated.join(relative);
                let moved = source.with_extension("unavailable");
                fs::rename(&source, &moved).expect("withhold only private copied asset");
                assert_missing(OfficialData::load(&generated), &source);
                fs::rename(&moved, &source).expect("restore private copied asset");
            }
            assert_eq!(
                registry_wire_digest(&OfficialData::load(&generated).unwrap()),
                REGISTRY_WIRE_SHA
            );
        },
    );
}

#[test]
fn t2_official_v3_item_read_and_lookups_perform_zero_runtime_disk_io() {
    with_private_assets(
        "t2_official_v3_item_read_and_lookups_perform_zero_runtime_disk_io",
        |root| {
            let generated = root.join("generated");
            let data = OfficialData::load(&generated).expect("load real private assets once");
            assert_eq!(registry_wire_digest(&data), REGISTRY_WIRE_SHA);

            // Make every original startup path unavailable after constructing the
            // immutable owner. Rename only the privately copied directories.
            fs::rename(&generated, root.join("generated-unavailable")).unwrap();
            fs::rename(root.join("abi"), root.join("abi-unavailable")).unwrap();
            assert!(!generated.exists());
            assert!(!root.join(CAPTURE_RELATIVE).exists());
            assert_missing(
                OfficialData::load(&generated),
                &generated.join("server.jar"),
            );

            // The already loaded data continues to resolve actual values without
            // any access to the original paths. This is an asset-unavailability
            // contract, not a synthetic syscall counter or a timing proxy.
            let read: &dyn ItemRead = &data;
            for _ in 0..16 {
                let pickaxe = data.item_by_name("minecraft:diamond_pickaxe").unwrap();
                assert_eq!(data.item_name(pickaxe), Some("minecraft:diamond_pickaxe"));
                assert_eq!(read.max_stack_size(pickaxe), Some(1));
                assert_eq!(read.max_damage(pickaxe), Some(1561));
                let tool = read.tool_info(pickaxe).unwrap();
                assert_eq!(tool.kind, ToolKind::Pickaxe);
                assert_eq!(tool.tier, Some(ToolTier::Diamond));
                assert_eq!(tool.speed, 8.0);
                assert_eq!(
                    data.item_components(pickaxe)
                        .unwrap()
                        .get("minecraft:max_damage")
                        .and_then(serde_json::Value::as_u64),
                    Some(1561)
                );

                let iron = data.block_state_by_name("minecraft:iron_ore").unwrap();
                let iron_block = read.block_id(iron).unwrap();
                assert_eq!(data.block_name(iron_block), Some("minecraft:iron_ore"));
                assert_eq!(read.block_hardness(iron), Some(3.0));
                assert_eq!(read.block_preferred_tool(iron), Some(ToolKind::Pickaxe));
                assert_eq!(read.block_required_tier(iron), Some(ToolTier::Stone));
                assert_eq!(data.tool_speed_for(pickaxe, iron), Some(8.0));
                assert_eq!(data.tool_correct_for_drops(pickaxe, iron), Some(true));
                assert!(data.tag_contains("minecraft:mineable/pickaxe", iron_block));
                assert!(!data.block_drops_experience(iron_block));
                assert!(data.block_drops_experience(data.block_by_name("diamond_ore").unwrap()));

                let log = data.block_state_by_name("oak_log[axis=x]").unwrap();
                let transform = data.block_transform(ToolKind::Axe, log).unwrap();
                assert_eq!(
                    Some(transform.replacement),
                    data.block_state_by_name("stripped_oak_log[axis=x]")
                );
                assert!(
                    data.block_loot(data.block_by_name("stone").unwrap())
                        .unwrap()["pools"]
                        .is_array()
                );
                assert_eq!(
                    data.effect_name(data.effect_by_name("haste").unwrap()),
                    Some("minecraft:haste")
                );
                assert_eq!(data.enchantment_by_name("efficiency"), Some(EnchantId(8)));
                assert_eq!(data.biome_id("plains"), Some(41));
                assert_eq!(data.dimension_type_by_name("the_nether"), Some(3));
                assert_eq!(
                    data.item_tag_contains(
                        "enchantable/armor",
                        data.item_by_name("turtle_helmet").unwrap()
                    ),
                    Some(true)
                );
                assert_eq!(
                    data.item_tag_contains("enchantable/armor", ItemId(u32::MAX)),
                    None
                );
                assert_eq!(
                    data.resolve_item("unknown:RawValue"),
                    NameResolution::Unknown("unknown:RawValue".into())
                );
                assert_eq!(
                    data.packet_id("configuration", "clientbound", "registry_data"),
                    Some(7)
                );
            }
            assert_eq!(registry_wire_digest(&data), REGISTRY_WIRE_SHA);
            assert_eq!(sha(&data.config_tags_wire_payloads()[0]), TAG_WIRE_SHA);
            assert_eq!(sha(data.enabled_features_wire_payload()), FEATURES_WIRE_SHA);
        },
    );
}
