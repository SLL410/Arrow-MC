use super::*;
use crate::anvil::DecodedChunk;
use crate::block_props::ExactBlockState;
use crate::worldgen::WorldgenAssets;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::anvil::DecodedBiomeSection;
use std::path::PathBuf;
use std::sync::OnceLock;

fn resolve_generated_dir() -> Option<PathBuf> {
    let has_assets =
        |dir: &Path| dir.join("server.jar").is_file() && dir.join("reports/blocks.json").is_file();
    if let Ok(reports_env) = std::env::var("ARROW_REPORTS_DIR") {
        let p = PathBuf::from(reports_env);
        if let Some(parent) = p.parent()
            && has_assets(parent)
        {
            return Some(parent.to_path_buf());
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()?
        .parent()?
        .to_path_buf();
    let direct = root.join("generated");
    if has_assets(&direct) {
        return Some(direct);
    }
    let dot_git = root.join(".git");
    if dot_git.is_file()
        && let Ok(text) = std::fs::read_to_string(&dot_git)
        && let Some(raw) = text.trim().strip_prefix("gitdir:")
    {
        let raw_path = PathBuf::from(raw.trim());
        let gitdir = if raw_path.is_absolute() {
            raw_path
        } else {
            root.join(raw_path)
        };
        let commondir_file = gitdir.join("commondir");
        if commondir_file.is_file()
            && let Ok(common_rel) = std::fs::read_to_string(&commondir_file)
        {
            let common_raw = PathBuf::from(common_rel.trim());
            let common = if common_raw.is_absolute() {
                common_raw
            } else {
                gitdir.join(common_raw)
            };
            if let Ok(canon) = common.canonicalize()
                && let Some(main_root) = canon.parent()
            {
                let cand = main_root.join("generated");
                if has_assets(&cand) {
                    return Some(cand);
                }
            }
        }
        if let Some(main_root) = gitdir
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
        {
            let cand = main_root.join("generated");
            if has_assets(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

static SHARED_ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
static SHARED_FEATURES: OnceLock<OfficialFeatureData<'static>> = OnceLock::new();

pub(crate) fn official_fixture() -> (
    &'static WorldgenAssets,
    &'static OfficialFeatureData<'static>,
) {
    let gen_dir = resolve_generated_dir().expect(
        "official MC 26.3 generated/ assets (server.jar + reports/blocks.json) must be present",
    );
    let assets = SHARED_ASSETS.get_or_init(|| {
        WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("official MC 26.3 worldgen assets must load")
    });
    let data = SHARED_FEATURES.get_or_init(|| {
        OfficialFeatureData::load(
            assets,
            &gen_dir.join("server.jar"),
            &gen_dir.join("reports"),
        )
        .expect("official MC 26.3 feature data must load")
    });
    (assets, data)
}

fn make_3x3_region(
    data: &OfficialFeatureData<'_>,
    biome: &str,
    layers: &[(std::ops::RangeInclusive<i32>, &str)],
) -> DecorationRegion {
    let mut chunks = BTreeMap::new();
    for cx in -1..=1 {
        for cz in -1..=1 {
            let mut chunk = DecodedChunk::empty(cx, cz);
            for sec in &mut chunk.sections {
                sec.biomes = DecodedBiomeSection::Uniform(biome.to_owned());
            }
            for (range, block_name) in layers {
                let state_id = data.default(block_name).expect("valid block name");
                for y in range.clone() {
                    for lz in 0..16 {
                        for lx in 0..16 {
                            chunk.set_block(lx, y, lz, state_id);
                        }
                    }
                }
            }
            chunks.insert((cx, cz), chunk);
        }
    }
    DecorationRegion::new(chunks, 63).expect("valid 3x3 DecorationRegion")
}

fn scan_box(
    data: &OfficialFeatureData<'_>,
    region: &DecorationRegion,
    x_range: std::ops::RangeInclusive<i32>,
    y_range: std::ops::RangeInclusive<i32>,
    z_range: std::ops::RangeInclusive<i32>,
) -> Vec<(Pos, ExactBlockState)> {
    let mut out = Vec::new();
    for x in x_range {
        for y in y_range.clone() {
            for z in z_range.clone() {
                let p = Pos::new(x, y, z);
                let id = region.state_at(p).expect("in-bounds state");
                let st = data.state(id).expect("valid state");
                if st.name != "minecraft:air" {
                    out.push((p, st.clone()));
                }
            }
        }
    }
    out
}

#[test]
fn wg3b2_official_feature_data_load_counts_and_fail_closed() {
    let gen_dir =
        resolve_generated_dir().expect("official MC 26.3 generated/ assets must be present");
    let (assets, _) = official_fixture();
    let fresh = OfficialFeatureData::load(
        assets,
        &gen_dir.join("server.jar"),
        &gen_dir.join("reports"),
    )
    .expect("OfficialFeatureData::load must succeed on pinned MC 26.3 assets");

    assert_eq!(fresh.counts.configured, 240);
    assert_eq!(fresh.counts.placed, 273);
    assert_eq!(fresh.counts.trunk_types, 10);
    assert_eq!(fresh.counts.foliage_types, 12);
    assert_eq!(fresh.counts.provider_types, 10);
    assert_eq!(fresh.counts.modifier_types, 18);
    assert!(fresh.counts.block_tags > 0);

    let trunks = fresh
        .registered_types("trunk_placer_type")
        .expect("trunk_placer_type registry");
    assert!(trunks.contains("minecraft:poplar_trunk_placer"));
    assert!(trunks.contains("minecraft:cherry_trunk_placer"));

    let tags = fresh.block_tags();
    assert!(tags["minecraft:leaves"].contains("minecraft:oak_leaves"));
    assert!(tags["minecraft:jungle_logs"].contains("minecraft:jungle_log"));
    assert!(tags["minecraft:supports_vegetation"].contains("minecraft:grass_block"));
    assert!(tags["minecraft:prevents_nearby_leaf_decay"].contains("minecraft:oak_log"));

    // Fail-closed negative check: missing JAR path must return Err.
    assert!(
        OfficialFeatureData::load(
            assets,
            &gen_dir.join("nonexistent_server.jar"),
            &gen_dir.join("reports"),
        )
        .is_err()
    );
}

#[test]
fn wg3b2_feature_sorter_overworld_and_all_67_biomes_zero_cycles() {
    let (assets, data) = official_fixture();

    // 1. Official Overworld MultiNoiseBiomeSource encounter order -> 0 cycles.
    let ow_sorter = FeatureSorter::overworld(data)
        .expect("FeatureSorter::overworld must succeed with 0 cycles");
    assert!(!ow_sorter.steps().is_empty());
    let ow_total: usize = ow_sorter.steps().iter().map(Vec::len).sum();
    assert!(
        ow_total > 100,
        "Overworld sorter must index >100 placed features, got {ow_total}"
    );

    // 2. All 67 official MC 26.3 biomes -> 0 cycles.
    let all_biomes: Vec<String> = assets.registries["biome"].keys().cloned().collect();
    assert_eq!(all_biomes.len(), 67);
    let all_sorter = FeatureSorter::build(data, &all_biomes)
        .expect("FeatureSorter::build across all 67 MC 26.3 biomes must have 0 cycles");
    let all_total: usize = all_sorter.steps().iter().map(Vec::len).sum();
    assert!(all_total >= ow_total);

    // 3. select_for_chunk on 3x3 chunk neighborhood produces strictly ordered invocations.
    let region = make_3x3_region(
        data,
        "minecraft:plains",
        &[
            (60..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );
    let selected = ow_sorter
        .select_for_chunk(data, &region, (0, 0))
        .expect("select_for_chunk on complete 3x3 neighborhood");
    assert!(!selected.is_empty());
    for pair in selected.windows(2) {
        assert!(
            (pair[0].step_index, pair[0].feature_index)
                < (pair[1].step_index, pair[1].feature_index),
            "invocations must be strictly ordered"
        );
    }

    // 4. Missing neighbor chunk must fail closed with MissingChunk.
    let mut single = BTreeMap::new();
    single.insert((0, 0), DecodedChunk::empty(0, 0));
    let incomplete = DecorationRegion::new(single, 63).expect("single chunk region");
    assert!(matches!(
        ow_sorter.select_for_chunk(data, &incomplete, (0, 0)),
        Err(FeatureError::MissingChunk(_))
    ));
}

#[test]
fn wg3b2_official_oak_cherry_orange_poplar_and_flower_meadow() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:oak
    let mut oak_region = make_3x3_region(
        data,
        "minecraft:forest",
        &[
            (60..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );
    let (oak_changed, _) = execute_configured_feature(
        data,
        &mut oak_region,
        "minecraft:oak",
        Pos::new(8, 64, 8),
        101,
    )
    .expect("minecraft:oak must execute cleanly");
    assert!(
        oak_changed > 20,
        "oak tree must place logs, leaves, and soil; got {oak_changed}"
    );
    let below_oak = data
        .state(oak_region.state_at(Pos::new(8, 63, 8)).unwrap())
        .unwrap();
    assert_eq!(
        below_oak.name, "minecraft:dirt",
        "soil_beneath_tree must place dirt under oak trunk"
    );
    let oak_blocks = scan_box(data, &oak_region, 3..=13, 64..=80, 3..=13);
    let oak_logs = oak_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:oak_log")
        .count();
    let oak_leaves: Vec<_> = oak_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:oak_leaves")
        .collect();
    assert!(
        oak_logs >= 4,
        "oak must have trunk >=4 logs, got {oak_logs}"
    );
    assert!(
        oak_leaves.len() >= 20,
        "oak must have >=20 leaves, got {}",
        oak_leaves.len()
    );
    for (_, leaf) in &oak_leaves {
        assert_eq!(
            leaf.properties.get("persistent").map(String::as_str),
            Some("false")
        );
        let dist: u8 = leaf.properties["distance"]
            .parse()
            .expect("numeric leaf distance");
        assert!(
            (1..=6).contains(&dist),
            "oak leaf distance must be 1..=6, got {dist}"
        );
    }

    // 2. Official minecraft:cherry
    let mut cherry_region = make_3x3_region(
        data,
        "minecraft:cherry_grove",
        &[
            (60..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );
    let (cherry_changed, _) = execute_configured_feature(
        data,
        &mut cherry_region,
        "minecraft:cherry",
        Pos::new(8, 64, 8),
        202,
    )
    .expect("minecraft:cherry must execute cleanly");
    assert!(
        cherry_changed > 40,
        "cherry tree must place trunk, branches, and leaves"
    );
    let cherry_blocks = scan_box(data, &cherry_region, -2..=18, 64..=90, -2..=18);
    let cherry_logs: Vec<_> = cherry_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:cherry_log")
        .collect();
    let cherry_leaves: Vec<_> = cherry_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:cherry_leaves")
        .collect();
    assert!(cherry_logs.len() >= 6);
    assert!(
        cherry_logs.iter().any(|(_, s)| matches!(
            s.properties.get("axis").map(String::as_str),
            Some("x" | "z")
        )),
        "cherry_trunk_placer must emit horizontal branch logs"
    );
    assert!(cherry_leaves.len() >= 30);
    for (_, leaf) in &cherry_leaves {
        assert_eq!(
            leaf.properties.get("persistent").map(String::as_str),
            Some("false")
        );
        let dist: u8 = leaf.properties["distance"]
            .parse()
            .expect("numeric cherry leaf distance");
        assert!((1..=7).contains(&dist));
    }

    // 3. Official minecraft:orange_poplar
    // 3a. Unmodified official JSON includes minecraft:shelf_mushroom -> fail closed with DeferredFeatureRule & zero writes.
    let mut poplar_fail_region = make_3x3_region(
        data,
        "minecraft:plains",
        &[
            (60..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );
    let err = execute_configured_feature(
        data,
        &mut poplar_fail_region,
        "minecraft:orange_poplar",
        Pos::new(8, 64, 8),
        303,
    )
    .expect_err("unmodified orange_poplar must report deferred shelf_mushroom decorator");
    match err {
        FeatureError::DeferredFeatureRule(msg) => {
            assert!(
                msg.contains("minecraft:shelf_mushroom"),
                "expected shelf_mushroom in DeferredFeatureRule, got: {msg}"
            );
        }
        other => panic!("expected DeferredFeatureRule, got {other:?}"),
    }
    assert_eq!(
        data.state(poplar_fail_region.state_at(Pos::new(8, 64, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:air",
        "failed orange_poplar attempt must not commit partial blocks"
    );

    // 3b. Official orange_poplar trunk & foliage config (with decorators cleared) runs poplar_trunk_placer + poplar_foliage_placer end-to-end.
    let mut poplar_cfg = data
        .configured("minecraft:orange_poplar")
        .expect("orange_poplar JSON")
        .clone();
    poplar_cfg
        .as_object_mut()
        .expect("orange_poplar object")
        .insert("decorators".to_owned(), serde_json::json!([]));
    let mut poplar_region = make_3x3_region(
        data,
        "minecraft:plains",
        &[
            (60..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );
    let mut r = FeatureRandom::from_seed(303);
    let mut tx = FeatureTxn::new(&mut poplar_region, data);
    let mut budget = AttemptBudget { remaining: 65_536 };
    let placed = configured_attempt(
        &mut tx,
        &mut r,
        &poplar_cfg,
        Pos::new(8, 64, 8),
        &mut budget,
        0,
    )
    .expect("poplar trunk+foliage must execute");
    assert!(placed);
    let (poplar_changed, _) = tx.commit().expect("poplar commit");
    assert!(
        poplar_changed > 80,
        "orange_poplar must place trunk, branches, and canopy; got {poplar_changed}"
    );
    let poplar_blocks = scan_box(data, &poplar_region, -2..=18, 64..=92, -2..=18);
    let poplar_logs: Vec<_> = poplar_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:poplar_log")
        .collect();
    let poplar_leaves: Vec<_> = poplar_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:orange_poplar_leaves")
        .collect();
    assert!(poplar_logs.len() >= 8);
    assert!(
        poplar_logs.iter().any(|(_, s)| matches!(
            s.properties.get("axis").map(String::as_str),
            Some("x" | "z")
        )),
        "poplar_trunk_placer must emit sideways branch logs"
    );
    assert!(poplar_leaves.len() >= 60);
    for (_, leaf) in &poplar_leaves {
        assert_eq!(
            leaf.properties.get("persistent").map(String::as_str),
            Some("false")
        );
        let dist: u8 = leaf.properties["distance"]
            .parse()
            .expect("numeric poplar leaf distance");
        assert!((1..=7).contains(&dist));
    }

    // 4. Official minecraft:flower_meadow (DualNoiseProvider with slow_noise base_octave=-10 + simple_block + tall_grass double plant)
    // Place sparse chunks across a 1,536-block span so slow_noise (wavelength ~1024 blocks) traverses multiple meadow flower patches.
    let grass_id = data.default("minecraft:grass_block").unwrap();
    let mut meadow_chunks = BTreeMap::new();
    let sample_chunks = [
        (0, 0),
        (16, 0),
        (32, 0),
        (48, 0),
        (64, 0),
        (80, 0),
        (0, 16),
        (32, 16),
        (64, 16),
        (0, 32),
        (32, 32),
        (64, 32),
        (16, 48),
        (48, 48),
        (80, 48),
        (0, 64),
        (32, 64),
        (64, 64),
    ];
    for (cx, cz) in sample_chunks {
        let mut chunk = DecodedChunk::empty(cx, cz);
        for sec in &mut chunk.sections {
            sec.biomes = DecodedBiomeSection::Uniform("minecraft:meadow".to_owned());
        }
        for lz in 0..16 {
            for lx in 0..16 {
                chunk.set_block(lx, 63, lz, grass_id);
            }
        }
        meadow_chunks.insert((cx, cz), chunk);
    }
    let mut meadow_region = DecorationRegion::new(meadow_chunks, 63).expect("meadow region");
    let allowed_meadow: BTreeSet<&str> = [
        "minecraft:tall_grass",
        "minecraft:allium",
        "minecraft:poppy",
        "minecraft:azure_bluet",
        "minecraft:dandelion",
        "minecraft:cornflower",
        "minecraft:oxeye_daisy",
        "minecraft:short_grass",
    ]
    .into_iter()
    .collect();
    let mut seen_plants = BTreeSet::new();
    for (cx, cz) in sample_chunks {
        for lx in (0..16).step_by(4) {
            for lz in (0..16).step_by(4) {
                let x = cx * 16 + lx;
                let z = cz * 16 + lz;
                let p = Pos::new(x, 64, z);
                let (changed, _) = execute_configured_feature(
                    data,
                    &mut meadow_region,
                    "minecraft:flower_meadow",
                    p,
                    404 + i64::from(x * 31 + z),
                )
                .expect("flower_meadow must execute cleanly over grass_block");
                assert!(changed == 1 || changed == 2);
                let st = data.state(meadow_region.state_at(p).unwrap()).unwrap();
                assert!(
                    allowed_meadow.contains(st.name.as_str()),
                    "unexpected flower_meadow state {}",
                    st.name
                );
                if st.name == "minecraft:tall_grass" {
                    assert_eq!(st.properties.get("half").map(String::as_str), Some("lower"));
                    let upper = data
                        .state(meadow_region.state_at(Pos::new(x, 65, z)).unwrap())
                        .unwrap();
                    assert_eq!(upper.name, "minecraft:tall_grass");
                    assert_eq!(
                        upper.properties.get("half").map(String::as_str),
                        Some("upper")
                    );
                }
                seen_plants.insert(st.name.clone());
            }
        }
    }
    assert!(
        seen_plants.len() >= 4,
        "DualNoiseProvider flower_meadow must sample multiple official meadow states across 1024+ blocks, got {seen_plants:?}"
    );
}

#[test]
fn wg3b2_leaf_bfs_distances_1_to_7_and_persistent_preservation() {
    let (_, data) = official_fixture();

    let mut region = make_3x3_region(
        data,
        "minecraft:forest",
        &[(63..=63, "minecraft:grass_block")],
    );
    let oak_log = data.default("minecraft:oak_log").unwrap();
    let leaf_dist7_persist = data
        .with_properties(
            data.default("minecraft:oak_leaves").unwrap(),
            [
                ("distance".to_owned(), "7".to_owned()),
                ("persistent".to_owned(), "true".to_owned()),
                ("waterlogged".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();
    let existing_leaf_dist5_persist = data
        .with_properties(
            data.default("minecraft:oak_leaves").unwrap(),
            [
                ("distance".to_owned(), "5".to_owned()),
                ("persistent".to_owned(), "true".to_owned()),
                ("waterlogged".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();
    let existing_leaf_dist1_persist = data
        .with_properties(
            data.default("minecraft:oak_leaves").unwrap(),
            [
                ("distance".to_owned(), "1".to_owned()),
                ("persistent".to_owned(), "true".to_owned()),
                ("waterlogged".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();

    let log_pos = Pos::new(0, 64, 0);
    // Existing leaf adjacent to new leaf (1,64,0): shortest path from log is length 2 -> drops 5 -> 2, stays persistent=true.
    let existing_closer_pos = Pos::new(1, 64, 1);
    // Existing leaf adjacent to new leaf (2,64,0) with prior distance=1: path length is 3 -> stays min(3, 1) = 1, persistent=true.
    let existing_kept_pos = Pos::new(2, 64, 1);
    let mut logs = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    logs.insert(log_pos);

    {
        let mut tx = FeatureTxn::new(&mut region, data);
        tx.write(existing_closer_pos, existing_leaf_dist5_persist)
            .unwrap();
        tx.write(existing_kept_pos, existing_leaf_dist1_persist)
            .unwrap();
        tx.commit().unwrap();
    }

    {
        let mut tx = FeatureTxn::new(&mut region, data);
        tx.write(log_pos, oak_log).unwrap();
        // Place 8 new leaves along +X at offsets 1..=8.
        for dx in 1..=8 {
            let p = Pos::new(dx, 64, 0);
            tx.write(p, leaf_dist7_persist).unwrap();
            leaves.insert(p);
        }
        update_leaf_distance(&mut tx, &logs, &leaves).expect("leaf BFS must succeed");
        tx.commit().unwrap();
    }

    // Exact BFS distances along +X: 1, 2, 3, 4, 5, 6, 7, 7; all new leaves become persistent=false.
    let expected_dists = [1u8, 2, 3, 4, 5, 6, 7, 7];
    for (idx, &expected) in expected_dists.iter().enumerate() {
        let p = Pos::new((idx + 1) as i32, 64, 0);
        let st = data.state(region.state_at(p).unwrap()).unwrap();
        assert_eq!(st.name, "minecraft:oak_leaves");
        assert_eq!(
            st.properties["distance"],
            expected.to_string(),
            "distance mismatch at dx={}",
            idx + 1
        );
        assert_eq!(
            st.properties["persistent"], "false",
            "new leaf must be non-persistent"
        );
    }

    // Pre-existing adjacent leaf brought closer (5 -> 2) while preserving persistent=true.
    let existing_after = data
        .state(region.state_at(existing_closer_pos).unwrap())
        .unwrap();
    assert_eq!(existing_after.properties["distance"], "2");
    assert_eq!(existing_after.properties["persistent"], "true");

    // Pre-existing leaf with smaller prior distance (1 < 3) keeps prior distance and persistent=true.
    let kept_after = data
        .state(region.state_at(existing_kept_pos).unwrap())
        .unwrap();
    assert_eq!(kept_after.properties["distance"], "1");
    assert_eq!(kept_after.properties["persistent"], "true");
}

#[test]
fn wg3b2_directional_vine_and_cocoa_decorators() {
    let (_, data) = official_fixture();

    // Run official minecraft:jungle_tree across deterministic seeds until we observe vines AND cocoa.
    let mut total_vines = 0usize;
    let mut total_cocoa = 0usize;
    let mut observed_hanging_vine = false;

    for seed in 1..=40i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:jungle",
            &[
                (60..=62, "minecraft:dirt"),
                (63..=63, "minecraft:grass_block"),
            ],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:jungle_tree",
            Pos::new(8, 64, 8),
            seed * 997,
        )
        .expect("minecraft:jungle_tree must execute cleanly");
        assert!(changed > 20);

        let blocks = scan_box(data, &region, 2..=14, 64..=85, 2..=14);
        for (pos, st) in &blocks {
            if st.name == "minecraft:vine" {
                total_vines += 1;
                // Exactly one horizontal direction must be "true", pointing toward adjacent support OR matching vine above.
                let active_dirs: Vec<Face> = TREE_VINES
                    .into_iter()
                    .filter(|f| st.properties.get(f.key()).map(String::as_str) == Some("true"))
                    .collect();
                assert_eq!(
                    active_dirs.len(),
                    1,
                    "tree vine at {pos:?} must face exactly one direction, got {active_dirs:?}"
                );
                let dir_to_support = active_dirs[0];
                let support_pos = dir_to_support.offset(*pos).unwrap();
                let support_name = &data
                    .state(region.state_at(support_pos).unwrap())
                    .unwrap()
                    .name;
                let attached_directly = support_name == "minecraft:jungle_log"
                    || support_name == "minecraft:jungle_leaves";
                let above_pos = Face::Up.offset(*pos).unwrap();
                let above_st = data.state(region.state_at(above_pos).unwrap()).unwrap();
                let hanging_from_vine = above_st.name == "minecraft:vine"
                    && above_st
                        .properties
                        .get(dir_to_support.key())
                        .map(String::as_str)
                        == Some("true");
                if hanging_from_vine && !attached_directly {
                    observed_hanging_vine = true;
                }
                assert!(
                    attached_directly || hanging_from_vine,
                    "vine at {pos:?} dir={dir_to_support:?} neither attached to log/leaf ({support_name}) nor hanging from matching vine ({:?})",
                    above_st.name
                );
            } else if st.name == "minecraft:cocoa" {
                total_cocoa += 1;
                let facing = Face::parse(&st.properties["facing"]).expect("valid cocoa facing");
                assert!(HORIZONTAL.contains(&facing));
                let age = st.properties["age"].as_str();
                assert!(matches!(age, "0" | "1" | "2"), "invalid cocoa age {age}");
                // Cocoa facing points TOWARD the supporting jungle_log.
                let log_pos = facing.offset(*pos).unwrap();
                let log_id = region.state_at(log_pos).unwrap();
                assert!(
                    data.in_tag(log_id, "minecraft:jungle_logs").unwrap(),
                    "cocoa at {pos:?} facing={facing:?} must attach to jungle_log, got {}",
                    data.state(log_id).unwrap().name
                );
            }
        }
        if total_vines > 0 && total_cocoa > 0 && observed_hanging_vine {
            break;
        }
    }
    assert!(total_vines > 0, "jungle_tree must place directional vines");
    assert!(total_cocoa > 0, "jungle_tree must place directional cocoa");
    assert!(
        observed_hanging_vine,
        "leave_vine must place hanging downward vine extensions"
    );

    // Negative guard: cocoa decorator on oak_log (not in minecraft:jungle_logs) must fail closed.
    let mut bad_region = make_3x3_region(
        data,
        "minecraft:forest",
        &[(63..=63, "minecraft:grass_block")],
    );
    let oak_log = data.default("minecraft:oak_log").unwrap();
    let mut tx = FeatureTxn::new(&mut bad_region, data);
    tx.write(Pos::new(8, 64, 8), oak_log).unwrap();
    let logs = BTreeSet::from([Pos::new(8, 64, 8)]);
    let leaves = BTreeSet::new();
    let mut r = FeatureRandom::from_seed(1);
    let cocoa_dec = vec![serde_json::json!({"type": "minecraft:cocoa", "probability": 1.0})];
    assert!(matches!(
        tree_decorators(&mut tx, &mut r, &cocoa_dec, &logs, &leaves),
        Err(FeatureError::Invalid(_))
    ));
}

#[test]
fn wg3b2_atomic_double_plant_placement_and_rollback() {
    let (_, data) = official_fixture();

    let mut region = make_3x3_region(
        data,
        "minecraft:sunflower_plains",
        &[
            (62..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
        ],
    );

    // 1. Valid placement of official minecraft:sunflower places lower + upper halves atomically.
    let p_ok = Pos::new(4, 64, 4);
    let (changed, _) =
        execute_configured_feature(data, &mut region, "minecraft:sunflower", p_ok, 55)
            .expect("sunflower on grass_block with open sky must succeed");
    assert_eq!(changed, 2);
    let lower = data.state(region.state_at(p_ok).unwrap()).unwrap();
    let upper = data
        .state(region.state_at(Pos::new(4, 65, 4)).unwrap())
        .unwrap();
    assert_eq!(lower.name, "minecraft:sunflower");
    assert_eq!(lower.properties["half"], "lower");
    assert_eq!(upper.name, "minecraft:sunflower");
    assert_eq!(upper.properties["half"], "upper");

    // 2. Blocked upper cell: fails closed and leaves lower cell untouched (atomic!).
    let p_blocked = Pos::new(8, 64, 8);
    let p_above = Pos::new(8, 65, 8);
    let stone = data.default("minecraft:stone").unwrap();
    {
        let mut tx = FeatureTxn::new(&mut region, data);
        tx.write(p_above, stone).unwrap();
        tx.commit().unwrap();
    }
    assert!(matches!(
        execute_configured_feature(data, &mut region, "minecraft:tall_grass", p_blocked, 56),
        Err(FeatureError::DeferredFeatureRule(_))
    ));
    assert_eq!(
        data.state(region.state_at(p_blocked).unwrap())
            .unwrap()
            .name,
        "minecraft:air",
        "blocked double plant must not leave an orphan lower half"
    );
    assert_eq!(
        region.state_at(p_above).unwrap(),
        stone,
        "blocked upper stone must remain untouched"
    );

    // 3. Unsupported ground (stone below): skips cleanly with 0 changes.
    let p_stone = Pos::new(10, 64, 10);
    {
        let mut tx = FeatureTxn::new(&mut region, data);
        tx.write(Pos::new(10, 63, 10), stone).unwrap();
        tx.commit().unwrap();
    }
    let (skipped_changes, _) =
        execute_configured_feature(data, &mut region, "minecraft:sunflower", p_stone, 57)
            .expect("unsupported ground returns Ok((0, 0))");
    assert_eq!(skipped_changes, 0);
    assert_eq!(
        data.state(region.state_at(p_stone).unwrap()).unwrap().name,
        "minecraft:air"
    );
}

#[test]
fn wg3b2_official_disk_clay_and_disk_sand_with_postprocess() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:disk_clay over dirt (y=60..=64) with gravel cap at y=65..=66
    let mut clay_region = make_3x3_region(
        data,
        "minecraft:river",
        &[(60..=64, "minecraft:dirt"), (65..=66, "minecraft:gravel")],
    );
    let center = Pos::new(8, 63, 8);
    let (changed, post_count) =
        execute_configured_feature(data, &mut clay_region, "minecraft:disk_clay", center, 777)
            .expect("minecraft:disk_clay must execute cleanly");
    assert!(
        changed >= 15,
        "disk_clay must replace dirt inside disk, got {changed}"
    );
    assert!(
        post_count > 0,
        "disk_clay must mark non-air blocks above disk for postprocessing"
    );
    assert_eq!(clay_region.postprocessing().len(), post_count);

    // Verify center column replaced with clay in y=62..=64 (half_height=1), untouched at y=61 and outside max radius=3.
    for y in 62..=64 {
        assert_eq!(
            data.state(clay_region.state_at(Pos::new(8, y, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:clay"
        );
    }
    assert_eq!(
        data.state(clay_region.state_at(Pos::new(8, 61, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:dirt"
    );
    assert_eq!(
        data.state(clay_region.state_at(Pos::new(13, 63, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:dirt"
    );
    assert!(clay_region.postprocessing().contains(&Pos::new(8, 65, 8)));

    // 2. Official minecraft:disk_sand exercises rule_based provider (sandstone over air, sand over solid).
    let mut sand_region = make_3x3_region(data, "minecraft:river", &[(61..=65, "minecraft:dirt")]);
    // Carve air directly beneath (8, 61, 8) at y=60 (already air from make_3x3_region!).
    let (sand_changed, _) = execute_configured_feature(
        data,
        &mut sand_region,
        "minecraft:disk_sand",
        Pos::new(8, 63, 8),
        778,
    )
    .expect("minecraft:disk_sand must execute cleanly");
    assert!(sand_changed >= 20);
    // At y=61, below is air (y=60), so rule_based provider places minecraft:sandstone!
    assert_eq!(
        data.state(sand_region.state_at(Pos::new(8, 61, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:sandstone"
    );
    // At y=63, below is solid, so fallback places minecraft:sand!
    assert_eq!(
        data.state(sand_region.state_at(Pos::new(8, 63, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:sand"
    );
}

#[test]
fn wg3b2_official_scattered_ore_buried_and_air_exposure_discard() {
    let (_, data) = official_fixture();

    // 1. Buried inside solid netherrack volume -> official minecraft:ore_ancient_debris_large places ancient_debris.
    let mut buried_region = make_3x3_region(
        data,
        "minecraft:nether_wastes",
        &[(10..=40, "minecraft:netherrack")],
    );
    let mut total_placed = 0usize;
    for seed in 1..=16i64 {
        let (changed, _) = execute_configured_feature(
            data,
            &mut buried_region,
            "minecraft:ore_ancient_debris_large",
            Pos::new(8, 24, 8),
            seed * 131,
        )
        .expect("ore_ancient_debris_large buried must execute cleanly");
        total_placed += changed;
    }
    assert!(
        total_placed > 0,
        "buried ore_ancient_debris_large must replace base_stone_nether with ancient_debris"
    );
    let debris_count = scan_box(data, &buried_region, 0..=15, 16..=32, 0..=15)
        .into_iter()
        .filter(|(_, s)| s.name == "minecraft:ancient_debris")
        .count();
    assert_eq!(debris_count, total_placed);

    // 2. Single 1-block-thick netherrack sheet with air above & below -> discard_chance_on_air_exposure=1.0 discards ALL placements!
    let mut exposed_region = make_3x3_region(
        data,
        "minecraft:nether_wastes",
        &[(24..=24, "minecraft:netherrack")],
    );
    for seed in 1..=32i64 {
        let (changed, _) = execute_configured_feature(
            data,
            &mut exposed_region,
            "minecraft:ore_ancient_debris_large",
            Pos::new(8, 24, 8),
            seed * 131,
        )
        .expect("exposed ore_ancient_debris_large must execute cleanly");
        assert_eq!(
            changed, 0,
            "discard_chance_on_air_exposure=1.0 must discard air-exposed replacements"
        );
    }
}

#[test]
fn wg3b4_official_fancy_oak_trunk_branches_and_clipping() {
    let (_, data) = official_fixture();

    let mut observed_sideways_branch = false;
    let mut observed_tall_canopy = false;
    for seed in 1..=24i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:forest",
            &[
                (60..=62, "minecraft:dirt"),
                (63..=63, "minecraft:grass_block"),
            ],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:fancy_oak",
            Pos::new(8, 64, 8),
            seed * 313,
        )
        .expect("minecraft:fancy_oak must execute cleanly");
        assert!(
            changed > 25,
            "fancy_oak must place trunk, limbs, and canopy; got {changed}"
        );
        let below = data
            .state(region.state_at(Pos::new(8, 63, 8)).unwrap())
            .unwrap();
        assert_eq!(
            below.name, "minecraft:dirt",
            "fancy_oak must apply soil_beneath_tree under trunk origin"
        );

        let blocks = scan_box(data, &region, -4..=20, 64..=96, -4..=20);
        let logs: Vec<_> = blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:oak_log")
            .collect();
        let leaves: Vec<_> = blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:oak_leaves")
            .collect();
        assert!(logs.len() >= 4, "fancy_oak must place trunk logs");
        assert!(
            leaves.len() >= 20,
            "fancy_oak must place fancy foliage leaves"
        );
        for (_, leaf) in &leaves {
            assert_eq!(
                leaf.properties.get("persistent").map(String::as_str),
                Some("false")
            );
            let dist: u8 = leaf.properties["distance"]
                .parse()
                .expect("numeric fancy_oak leaf distance");
            assert!((1..=7).contains(&dist));
        }
        if logs.iter().any(|(_, s)| {
            matches!(
                s.properties.get("axis").map(String::as_str),
                Some("x" | "z")
            )
        }) {
            observed_sideways_branch = true;
        }
        if logs.iter().any(|(p, _)| p.y >= 70) {
            observed_tall_canopy = true;
        }
        if observed_sideways_branch && observed_tall_canopy {
            break;
        }
    }
    assert!(
        observed_sideways_branch,
        "fancy_trunk_placer must emit sideways limb logs with x/z axis"
    );
    assert!(
        observed_tall_canopy,
        "fancy_oak with height_rand_a=11 must reach tall canopy heights"
    );

    // Fail-closed clearance clipping: stone ceiling at y=66 violates min_clipped_height=4 -> 0 changes.
    let mut blocked = make_3x3_region(
        data,
        "minecraft:forest",
        &[
            (62..=62, "minecraft:dirt"),
            (63..=63, "minecraft:grass_block"),
            (66..=66, "minecraft:stone"),
        ],
    );
    let (blocked_changes, _) = execute_configured_feature(
        data,
        &mut blocked,
        "minecraft:fancy_oak",
        Pos::new(8, 64, 8),
        999,
    )
    .expect("clipped fancy_oak returns Ok((0, 0))");
    assert_eq!(blocked_changes, 0);
    assert_eq!(
        data.state(blocked.state_at(Pos::new(8, 64, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:air"
    );
}

#[test]
fn wg3b4_official_mangrove_upwards_trunk_can_grow_through_and_root_guard() {
    let (_, data) = official_fixture();

    // 1. Unmodified official minecraft:mangrove has mangrove_root_placer -> must fail closed with 0 writes.
    let mut raw_region = make_3x3_region(
        data,
        "minecraft:mangrove_swamp",
        &[(62..=64, "minecraft:mud")],
    );
    let raw_err = execute_configured_feature(
        data,
        &mut raw_region,
        "minecraft:mangrove",
        Pos::new(8, 64, 8),
        501,
    )
    .expect_err("unmodified minecraft:mangrove must defer root_placer");
    match raw_err {
        FeatureError::DeferredFeatureRule(msg) => {
            assert!(
                msg.contains("root placer"),
                "expected root placer error, got: {msg}"
            );
        }
        other => panic!("expected DeferredFeatureRule for mangrove root_placer, got {other:?}"),
    }
    assert_eq!(
        data.state(raw_region.state_at(Pos::new(8, 64, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:mud",
        "deferred mangrove must not mutate mud at origin"
    );

    // 2. Official mangrove upwards_branching_trunk_placer + random_spread_foliage_placer (root_placer & decorators stripped).
    let mut mangrove_cfg = data
        .configured("minecraft:mangrove")
        .expect("minecraft:mangrove JSON")
        .clone();
    let cfg_obj = mangrove_cfg
        .as_object_mut()
        .expect("mangrove config object");
    let removed_root = cfg_obj.remove("root_placer");
    assert!(
        removed_root.is_some(),
        "official mangrove must have root_placer"
    );
    cfg_obj.insert("decorators".to_owned(), serde_json::json!([]));

    let mut observed_branch = false;
    for seed in 1..=24i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:mangrove_swamp",
            &[(62..=64, "minecraft:mud")],
        );
        let mut r = FeatureRandom::from_seed(seed * 709);
        let mut tx = FeatureTxn::new(&mut region, data);
        let mut budget = AttemptBudget { remaining: 65_536 };
        let placed = configured_attempt(
            &mut tx,
            &mut r,
            &mangrove_cfg,
            Pos::new(8, 64, 8),
            &mut budget,
            0,
        )
        .expect("mangrove upwards_branching_trunk_placer must execute cleanly");
        assert!(placed);
        let (changed, _) = tx.commit().expect("mangrove commit");
        assert!(
            changed > 20,
            "mangrove must place trunk, branches, and leaves"
        );

        // can_grow_through (#minecraft:mangrove_logs_can_grow_through) allows growing through mud at y=64,
        // while upwards_branching_trunk_placer does NOT call place_soil at y=63.
        assert_eq!(
            data.state(region.state_at(Pos::new(8, 64, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:mangrove_log",
            "upwards_branching_trunk_placer must grow through minecraft:mud"
        );
        assert_eq!(
            data.state(region.state_at(Pos::new(8, 63, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:mud",
            "upwards_branching_trunk_placer must not overwrite below-trunk block"
        );

        let blocks = scan_box(data, &region, 0..=16, 65..=85, 0..=16);
        let logs: Vec<_> = blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:mangrove_log")
            .collect();
        let leaves: Vec<_> = blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:mangrove_leaves")
            .collect();
        assert!(!logs.is_empty(), "mangrove must extend logs above origin");
        assert!(
            leaves.len() >= 15,
            "mangrove must place random_spread foliage"
        );
        for (_, leaf) in &leaves {
            assert_eq!(
                leaf.properties.get("persistent").map(String::as_str),
                Some("false")
            );
            let dist: u8 = leaf.properties["distance"]
                .parse()
                .expect("numeric mangrove leaf distance");
            assert!((1..=7).contains(&dist));
        }
        if logs.iter().any(|(p, _)| p.x != 8 || p.z != 8) {
            observed_branch = true;
            break;
        }
    }
    assert!(
        observed_branch,
        "upwards_branching_trunk_placer must emit laterally offset upwards branch logs"
    );

    // 3. Negative clearance: stone (NOT in #minecraft:mangrove_logs_can_grow_through) blocks growth -> 0 writes.
    let mut stone_blocked = make_3x3_region(
        data,
        "minecraft:mangrove_swamp",
        &[(62..=64, "minecraft:mud"), (65..=65, "minecraft:stone")],
    );
    let mut r = FeatureRandom::from_seed(709);
    let mut tx = FeatureTxn::new(&mut stone_blocked, data);
    let mut budget = AttemptBudget { remaining: 65_536 };
    let placed = configured_attempt(
        &mut tx,
        &mut r,
        &mangrove_cfg,
        Pos::new(8, 64, 8),
        &mut budget,
        0,
    )
    .expect("blocked mangrove returns Ok(false)");
    assert!(!placed);
    let (changed, _) = tx.commit().expect("empty commit");
    assert_eq!(changed, 0);
    assert_eq!(
        data.state(stone_blocked.state_at(Pos::new(8, 64, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:mud"
    );
}

#[test]
fn wg3b4_official_huge_red_and_brown_mushrooms() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:huge_red_mushroom on mycelium
    let mut red_region = make_3x3_region(
        data,
        "minecraft:mushroom_fields",
        &[(62..=62, "minecraft:dirt"), (63..=63, "minecraft:mycelium")],
    );
    let (red_changed, _) = execute_configured_feature(
        data,
        &mut red_region,
        "minecraft:huge_red_mushroom",
        Pos::new(8, 64, 8),
        1201,
    )
    .expect("huge_red_mushroom must execute cleanly on mycelium");
    assert!(
        red_changed >= 40,
        "huge_red_mushroom must place stem and dome cap; got {red_changed}"
    );

    let red_blocks = scan_box(data, &red_region, 4..=12, 64..=80, 4..=12);
    let red_stems: Vec<_> = red_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:mushroom_stem")
        .collect();
    let red_caps: Vec<_> = red_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:red_mushroom_block")
        .collect();
    let red_h = red_stems.len() as i32;
    assert!(
        matches!(red_h, 4 | 5 | 6 | 8 | 10 | 12),
        "unexpected huge_red_mushroom stem height {red_h}"
    );
    assert_eq!(
        red_caps.len(),
        3 * 12 + 9,
        "radius=2 red mushroom dome has 3*12 side + 9 top cap blocks"
    );
    let top_center = data
        .state(red_region.state_at(Pos::new(8, 64 + red_h, 8)).unwrap())
        .unwrap();
    assert_eq!(top_center.name, "minecraft:red_mushroom_block");
    assert_eq!(top_center.properties["up"], "true");
    assert_eq!(top_center.properties["down"], "false");
    assert_eq!(top_center.properties["north"], "false");
    assert_eq!(top_center.properties["south"], "false");
    assert_eq!(top_center.properties["east"], "false");
    assert_eq!(top_center.properties["west"], "false");
    let side_east = data
        .state(
            red_region
                .state_at(Pos::new(10, 64 + red_h - 2, 8))
                .unwrap(),
        )
        .unwrap();
    assert_eq!(side_east.name, "minecraft:red_mushroom_block");
    assert_eq!(side_east.properties["east"], "true");
    assert_eq!(side_east.properties["west"], "false");
    assert_eq!(side_east.properties["up"], "false");

    // Negative can_place_on: huge_red_mushroom on stone -> 0 writes.
    let mut red_stone = make_3x3_region(
        data,
        "minecraft:mushroom_fields",
        &[(63..=63, "minecraft:stone")],
    );
    let (stone_changed, _) = execute_configured_feature(
        data,
        &mut red_stone,
        "minecraft:huge_red_mushroom",
        Pos::new(8, 64, 8),
        1201,
    )
    .expect("huge_red_mushroom on stone returns Ok((0, 0))");
    assert_eq!(stone_changed, 0);

    // 2. Official minecraft:huge_brown_mushroom on mycelium (foliage_radius = 3 -> 45-block flat cap)
    let mut brown_region = make_3x3_region(
        data,
        "minecraft:mushroom_fields",
        &[(62..=62, "minecraft:dirt"), (63..=63, "minecraft:mycelium")],
    );
    let (brown_changed, _) = execute_configured_feature(
        data,
        &mut brown_region,
        "minecraft:huge_brown_mushroom",
        Pos::new(8, 64, 8),
        1202,
    )
    .expect("huge_brown_mushroom must execute cleanly on mycelium");
    assert!(brown_changed >= 49);

    let brown_blocks = scan_box(data, &brown_region, 4..=12, 64..=80, 4..=12);
    let brown_stems: Vec<_> = brown_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:mushroom_stem")
        .collect();
    let brown_caps: Vec<_> = brown_blocks
        .iter()
        .filter(|(_, s)| s.name == "minecraft:brown_mushroom_block")
        .collect();
    let brown_h = brown_stems.len() as i32;
    assert!(
        matches!(brown_h, 4 | 5 | 6 | 8 | 10 | 12),
        "unexpected huge_brown_mushroom stem height {brown_h}"
    );
    assert_eq!(
        brown_caps.len(),
        45,
        "radius=3 brown mushroom flat cap must have 45 blocks"
    );
    assert!(brown_caps.iter().all(|(p, _)| p.y == 64 + brown_h));
    for (dx, dz) in [(-3, -3), (-3, 3), (3, -3), (3, 3)] {
        assert_eq!(
            data.state(
                brown_region
                    .state_at(Pos::new(8 + dx, 64 + brown_h, 8 + dz))
                    .unwrap()
            )
            .unwrap()
            .name,
            "minecraft:air",
            "brown mushroom cap corners must stay air"
        );
    }
    let brown_center = data
        .state(brown_region.state_at(Pos::new(8, 64 + brown_h, 8)).unwrap())
        .unwrap();
    assert_eq!(brown_center.properties["up"], "true");
    assert_eq!(brown_center.properties["down"], "false");
    assert_eq!(brown_center.properties["west"], "false");
    assert_eq!(brown_center.properties["east"], "false");
    assert_eq!(brown_center.properties["north"], "false");
    assert_eq!(brown_center.properties["south"], "false");
    let brown_west = data
        .state(brown_region.state_at(Pos::new(5, 64 + brown_h, 8)).unwrap())
        .unwrap();
    assert_eq!(brown_west.properties["west"], "true");
    assert_eq!(brown_west.properties["east"], "false");

    // Negative brown clearance: stone obstruction in y > 3 cap radius fails placement with 0 writes.
    let mut brown_blocked = make_3x3_region(
        data,
        "minecraft:mushroom_fields",
        &[(63..=63, "minecraft:mycelium")],
    );
    let stone = data.default("minecraft:stone").unwrap();
    {
        let mut tx = FeatureTxn::new(&mut brown_blocked, data);
        tx.write(Pos::new(11, 68, 8), stone).unwrap();
        tx.commit().unwrap();
    }
    let (blocked_changed, _) = execute_configured_feature(
        data,
        &mut brown_blocked,
        "minecraft:huge_brown_mushroom",
        Pos::new(8, 64, 8),
        1202,
    )
    .expect("blocked huge_brown_mushroom returns Ok((0, 0))");
    assert_eq!(blocked_changed, 0);
}

#[test]
fn wg3b4_official_bamboo_stalk_podzol_and_guards() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:bamboo_some_podzol (probability=0.2) -> stalk + podzol patch
    let mut observed_podzol = false;
    for seed in 1..=40i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:bamboo_jungle",
            &[
                (61..=62, "minecraft:dirt"),
                (63..=63, "minecraft:grass_block"),
            ],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:bamboo_some_podzol",
            Pos::new(8, 64, 8),
            seed * 521,
        )
        .expect("bamboo_some_podzol must execute cleanly");
        assert!(changed >= 6, "bamboo must place stalk + tip; got {changed}");

        let mut top_y = 63;
        for y in 64..=85 {
            let st = data
                .state(region.state_at(Pos::new(8, y, 8)).unwrap())
                .unwrap();
            if st.name == "minecraft:bamboo" {
                top_y = y;
            } else {
                break;
            }
        }
        let stalk_len = top_y - 63;
        assert!(
            (6..=17).contains(&stalk_len),
            "bamboo stalk height+top must be in 6..=17, got {stalk_len}"
        );

        let tip = data
            .state(region.state_at(Pos::new(8, top_y, 8)).unwrap())
            .unwrap();
        let upper = data
            .state(region.state_at(Pos::new(8, top_y - 1, 8)).unwrap())
            .unwrap();
        let mid = data
            .state(region.state_at(Pos::new(8, top_y - 2, 8)).unwrap())
            .unwrap();
        let base = data
            .state(region.state_at(Pos::new(8, 64, 8)).unwrap())
            .unwrap();
        assert_eq!(tip.properties["leaves"], "large");
        assert_eq!(tip.properties["stage"], "1");
        assert_eq!(tip.properties["age"], "1");
        assert_eq!(upper.properties["leaves"], "large");
        assert_eq!(upper.properties["stage"], "0");
        assert_eq!(mid.properties["leaves"], "small");
        assert_eq!(mid.properties["stage"], "0");
        assert_eq!(base.properties["leaves"], "none");
        assert_eq!(base.properties["stage"], "0");

        let podzol_count = scan_box(data, &region, 4..=12, 63..=63, 4..=12)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:podzol")
            .count();
        if podzol_count > 0 {
            observed_podzol = true;
            break;
        }
    }
    assert!(
        observed_podzol,
        "bamboo_some_podzol must convert nearby replaceable ground to podzol"
    );

    // 2. Official minecraft:bamboo_no_podzol (probability=0.0) -> stalk placed, zero podzol.
    let mut no_podzol = make_3x3_region(
        data,
        "minecraft:jungle",
        &[(63..=63, "minecraft:grass_block")],
    );
    let (no_podzol_changed, _) = execute_configured_feature(
        data,
        &mut no_podzol,
        "minecraft:bamboo_no_podzol",
        Pos::new(8, 64, 8),
        777,
    )
    .expect("bamboo_no_podzol must execute cleanly");
    assert!(no_podzol_changed >= 6);
    let podzol_blocks = scan_box(data, &no_podzol, 3..=13, 63..=63, 3..=13)
        .into_iter()
        .filter(|(_, s)| s.name == "minecraft:podzol")
        .count();
    assert_eq!(podzol_blocks, 0, "bamboo_no_podzol must never place podzol");

    // 3. Negative guards: unsupported stone ground AND non-air origin -> 0 changes.
    let mut stone_ground =
        make_3x3_region(data, "minecraft:jungle", &[(63..=63, "minecraft:stone")]);
    let (stone_changed, _) = execute_configured_feature(
        data,
        &mut stone_ground,
        "minecraft:bamboo_some_podzol",
        Pos::new(8, 64, 8),
        777,
    )
    .expect("bamboo over stone returns Ok((0, 0))");
    assert_eq!(stone_changed, 0);

    let mut blocked_origin = make_3x3_region(
        data,
        "minecraft:jungle",
        &[
            (63..=63, "minecraft:grass_block"),
            (64..=64, "minecraft:stone"),
        ],
    );
    let (blocked_changed, _) = execute_configured_feature(
        data,
        &mut blocked_origin,
        "minecraft:bamboo_some_podzol",
        Pos::new(8, 64, 8),
        777,
    )
    .expect("bamboo at non-air origin returns Ok((0, 0))");
    assert_eq!(blocked_changed, 0);
}

#[test]
fn wg3b4_official_delta_feature_rim_contents_and_guards() {
    let (_, data) = official_fixture();

    // 1. Flat basalt floor (y=60..=63, air y>=64) -> delta places both lava contents and magma_block rim at y=63.
    let mut observed_rim_and_lava = false;
    for seed in 1..=20i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:basalt_deltas",
            &[(60..=63, "minecraft:basalt")],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:delta",
            Pos::new(8, 63, 8),
            seed * 419,
        )
        .expect("minecraft:delta must execute cleanly on basalt floor");
        assert!(changed > 0, "delta on clear basalt floor must write blocks");

        let surface = scan_box(data, &region, -4..=20, 63..=63, -4..=20);
        let lava = surface
            .iter()
            .filter(|(_, s)| s.name == "minecraft:lava")
            .count();
        let magma = surface
            .iter()
            .filter(|(_, s)| s.name == "minecraft:magma_block")
            .count();
        // Delta writes strictly in the origin Y plane.
        let below_non_basalt = scan_box(data, &region, -4..=20, 62..=62, -4..=20)
            .into_iter()
            .filter(|(_, s)| s.name != "minecraft:basalt")
            .count();
        assert_eq!(below_non_basalt, 0, "delta must not modify y=62");
        let above_non_air = scan_box(data, &region, -4..=20, 64..=64, -4..=20).len();
        assert_eq!(above_non_air, 0, "delta must not write above y=63");

        if lava > 0 && magma > 0 {
            observed_rim_and_lava = true;
            break;
        }
    }
    assert!(
        observed_rim_and_lava,
        "minecraft:delta must emit both lava contents and magma_block rim"
    );

    // 2. Protected blocks (bedrock, nether_bricks) must never be overwritten by delta.
    let mut protected = make_3x3_region(
        data,
        "minecraft:basalt_deltas",
        &[(60..=63, "minecraft:basalt")],
    );
    let bedrock = data.default("minecraft:bedrock").unwrap();
    let nether_bricks = data.default("minecraft:nether_bricks").unwrap();
    {
        let mut tx = FeatureTxn::new(&mut protected, data);
        tx.write(Pos::new(8, 63, 8), bedrock).unwrap();
        tx.write(Pos::new(9, 63, 8), nether_bricks).unwrap();
        tx.commit().unwrap();
    }
    for seed in 1..=8i64 {
        let (changed, _) = execute_configured_feature(
            data,
            &mut protected,
            "minecraft:delta",
            Pos::new(8, 63, 8),
            seed * 97,
        )
        .expect("delta around protected blocks must succeed");
        assert!(changed > 0 || seed > 1);
        assert_eq!(protected.state_at(Pos::new(8, 63, 8)).unwrap(), bedrock);
        assert_eq!(
            protected.state_at(Pos::new(9, 63, 8)).unwrap(),
            nether_bricks
        );
    }

    // 3. Buried negative guard: y=62 has basalt above (not air) -> clear_delta false everywhere -> 0 changes.
    let mut buried = make_3x3_region(
        data,
        "minecraft:basalt_deltas",
        &[(60..=63, "minecraft:basalt")],
    );
    let (buried_changed, _) = execute_configured_feature(
        data,
        &mut buried,
        "minecraft:delta",
        Pos::new(8, 62, 8),
        419,
    )
    .expect("buried delta returns Ok((0, 0))");
    assert_eq!(buried_changed, 0);
}

#[test]
fn wg3b4_official_ore_sin_bitset_deepslate_ocean_floor_and_exposure() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:ore_iron in stone (y=20) + determinism check
    let mut stone_a = make_3x3_region(
        data,
        "minecraft:plains",
        &[
            (-16..=0, "minecraft:deepslate"),
            (1..=60, "minecraft:stone"),
        ],
    );
    let mut stone_b = make_3x3_region(
        data,
        "minecraft:plains",
        &[
            (-16..=0, "minecraft:deepslate"),
            (1..=60, "minecraft:stone"),
        ],
    );
    let (changed_a, _) = execute_configured_feature(
        data,
        &mut stone_a,
        "minecraft:ore_iron",
        Pos::new(8, 20, 8),
        8080,
    )
    .expect("ore_iron in stone must succeed");
    let (changed_b, _) = execute_configured_feature(
        data,
        &mut stone_b,
        "minecraft:ore_iron",
        Pos::new(8, 20, 8),
        8080,
    )
    .expect("deterministic repeat of ore_iron must succeed");
    assert!(changed_a > 0, "ore_iron must replace stone with iron_ore");
    assert_eq!(changed_a, changed_b);

    let iron_a: Vec<Pos> = scan_box(data, &stone_a, 0..=15, 10..=30, 0..=15)
        .into_iter()
        .filter(|(_, s)| s.name == "minecraft:iron_ore")
        .map(|(p, _)| p)
        .collect();
    let iron_b: Vec<Pos> = scan_box(data, &stone_b, 0..=15, 10..=30, 0..=15)
        .into_iter()
        .filter(|(_, s)| s.name == "minecraft:iron_ore")
        .map(|(p, _)| p)
        .collect();
    assert_eq!(iron_a.len(), changed_a);
    assert_eq!(
        iron_a, iron_b,
        "OreFeature 65536-sin / BitSet placement must be deterministic"
    );

    // 2. Official minecraft:ore_iron in deepslate (y=-8) -> places minecraft:deepslate_iron_ore
    let (deep_changed, _) = execute_configured_feature(
        data,
        &mut stone_a,
        "minecraft:ore_iron",
        Pos::new(8, -8, 8),
        8081,
    )
    .expect("ore_iron in deepslate must succeed");
    assert!(
        deep_changed > 0,
        "ore_iron in deepslate must place deepslate_iron_ore"
    );
    let deep_iron = scan_box(data, &stone_a, 0..=15, -16..=0, 0..=15)
        .into_iter()
        .filter(|(_, s)| s.name == "minecraft:deepslate_iron_ore")
        .count();
    assert_eq!(deep_iron, deep_changed);

    // 3. Above OCEAN_FLOOR guard: terrain ends at y=60, origin at y=90 -> 0 writes.
    let (sky_changed, _) = execute_configured_feature(
        data,
        &mut stone_a,
        "minecraft:ore_iron",
        Pos::new(8, 90, 8),
        8082,
    )
    .expect("ore_iron above ocean_floor returns Ok((0, 0))");
    assert_eq!(sky_changed, 0);

    // 4. Official minecraft:ore_diamond_buried (discard_chance_on_air_exposure=1.0)
    let mut buried_diamond =
        make_3x3_region(data, "minecraft:plains", &[(0..=40, "minecraft:stone")]);
    let mut total_diamonds = 0usize;
    for seed in 1..=12i64 {
        let (placed, _) = execute_configured_feature(
            data,
            &mut buried_diamond,
            "minecraft:ore_diamond_buried",
            Pos::new(8, 20, 8),
            seed * 211,
        )
        .expect("buried ore_diamond_buried must succeed");
        total_diamonds += placed;
    }
    assert!(
        total_diamonds > 0,
        "buried ore_diamond_buried must place diamond_ore"
    );

    let mut exposed_diamond =
        make_3x3_region(data, "minecraft:plains", &[(20..=20, "minecraft:stone")]);
    for seed in 1..=24i64 {
        let (placed, _) = execute_configured_feature(
            data,
            &mut exposed_diamond,
            "minecraft:ore_diamond_buried",
            Pos::new(8, 20, 8),
            seed * 211,
        )
        .expect("exposed ore_diamond_buried returns Ok((0, 0))");
        assert_eq!(
            placed, 0,
            "ore_diamond_buried discard_chance_on_air_exposure=1.0 must discard air-exposed blocks"
        );
    }
}

#[test]
fn wg3b4_official_aquatic_seagrass_tall_seagrass_and_sea_pickle() {
    let (_, data) = official_fixture();

    // 1. Official minecraft:seagrass_mid underwater -> observes both seagrass (1 block) & tall_seagrass (lower+upper).
    let mut observed_short = false;
    let mut observed_tall = false;
    for seed in 1..=30i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:warm_ocean",
            &[(50..=50, "minecraft:sand"), (51..=62, "minecraft:water")],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:seagrass_mid",
            Pos::new(8, 51, 8),
            seed * 173,
        )
        .expect("seagrass_mid underwater on sand must succeed");
        let lower = data
            .state(region.state_at(Pos::new(8, 51, 8)).unwrap())
            .unwrap();
        if lower.name == "minecraft:seagrass" {
            assert_eq!(changed, 1);
            observed_short = true;
        } else if lower.name == "minecraft:tall_seagrass" {
            assert_eq!(changed, 2);
            assert_eq!(lower.properties["half"], "lower");
            let upper = data
                .state(region.state_at(Pos::new(8, 52, 8)).unwrap())
                .unwrap();
            assert_eq!(upper.name, "minecraft:tall_seagrass");
            assert_eq!(upper.properties["half"], "upper");
            observed_tall = true;
        } else {
            panic!("unexpected seagrass_mid block {}", lower.name);
        }
        if observed_short && observed_tall {
            break;
        }
    }
    assert!(
        observed_short,
        "seagrass_mid must select short minecraft:seagrass"
    );
    assert!(
        observed_tall,
        "seagrass_mid must select 2-block minecraft:tall_seagrass"
    );

    // 2. Negative support guard: magma_block is in #minecraft:cannot_support_seagrass -> 0 writes.
    let mut magma_floor = make_3x3_region(
        data,
        "minecraft:warm_ocean",
        &[
            (50..=50, "minecraft:magma_block"),
            (51..=62, "minecraft:water"),
        ],
    );
    for seed in 1..=12i64 {
        let (changed, _) = execute_configured_feature(
            data,
            &mut magma_floor,
            "minecraft:seagrass_tall",
            Pos::new(8, 51, 8),
            seed * 173,
        )
        .expect("seagrass over magma_block returns Ok((0, 0))");
        assert_eq!(changed, 0, "seagrass must not survive on magma_block");
    }

    // 3. Direct tall_seagrass with non-replaceable stone ceiling at y=52 -> 0 writes (no orphan lower half).
    let mut capped_water = make_3x3_region(
        data,
        "minecraft:warm_ocean",
        &[
            (50..=50, "minecraft:sand"),
            (51..=51, "minecraft:water"),
            (52..=52, "minecraft:stone"),
        ],
    );
    let tall_only = serde_json::json!({
        "type": "minecraft:simple_block",
        "to_place": {
            "id": "minecraft:tall_seagrass",
            "properties": {"half": "lower"}
        }
    });
    let mut r = FeatureRandom::from_seed(71);
    let mut tx = FeatureTxn::new(&mut capped_water, data);
    let mut budget = AttemptBudget { remaining: 65_536 };
    let placed = configured_attempt(
        &mut tx,
        &mut r,
        &tall_only,
        Pos::new(8, 51, 8),
        &mut budget,
        0,
    )
    .expect("capped tall_seagrass returns Ok(false)");
    assert!(!placed);
    let (capped_changed, _) = tx.commit().expect("empty commit");
    assert_eq!(capped_changed, 0);
    assert_eq!(
        data.state(capped_water.state_at(Pos::new(8, 51, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:water"
    );

    // 4. Official minecraft:sea_pickle on sturdy underwater sand -> waterlogged=true, pickles in 1..=4.
    let mut pickle_counts = BTreeSet::new();
    for seed in 1..=24i64 {
        let mut region = make_3x3_region(
            data,
            "minecraft:warm_ocean",
            &[(50..=50, "minecraft:sand"), (51..=62, "minecraft:water")],
        );
        let (changed, _) = execute_configured_feature(
            data,
            &mut region,
            "minecraft:sea_pickle",
            Pos::new(8, 51, 8),
            seed * 331,
        )
        .expect("sea_pickle on sturdy underwater sand must succeed");
        assert_eq!(changed, 1);
        let st = data
            .state(region.state_at(Pos::new(8, 51, 8)).unwrap())
            .unwrap();
        assert_eq!(st.name, "minecraft:sea_pickle");
        assert_eq!(st.properties["waterlogged"], "true");
        let count: u8 = st.properties["pickles"]
            .parse()
            .expect("numeric pickles property");
        assert!((1..=4).contains(&count));
        pickle_counts.insert(count);
    }
    assert!(
        pickle_counts.len() >= 2,
        "sea_pickle randomized_int must produce multiple pickle counts, got {pickle_counts:?}"
    );

    // 5. Fail-closed negative check: sea_pickle over non-sturdy water (missing UP collision face data) fails closed with 0 writes.
    let mut floating_pickle = make_3x3_region(
        data,
        "minecraft:warm_ocean",
        &[(50..=62, "minecraft:water")],
    );
    let err = execute_configured_feature(
        data,
        &mut floating_pickle,
        "minecraft:sea_pickle",
        Pos::new(8, 55, 8),
        331,
    )
    .expect_err("sea_pickle over water must fail closed");
    assert!(matches!(err, FeatureError::DeferredFeatureRule(_)));
    assert_eq!(
        data.state(floating_pickle.state_at(Pos::new(8, 55, 8)).unwrap())
            .unwrap()
            .name,
        "minecraft:water"
    );
}

#[test]
fn wg3b4_stage_feature_be_tick_and_apply_extended_preimage_guards() {
    let (_, data) = official_fixture();

    // 1. Official end_gateway_return (with exit) AND end_gateway_delayed (no exit) must fail closed in stage_feature with 0 writes.
    for gateway_id in [
        "minecraft:end_gateway_return",
        "minecraft:end_gateway_delayed",
    ] {
        let mut region = make_3x3_region(
            data,
            "minecraft:the_end",
            &[(60..=60, "minecraft:end_stone")],
        );
        let err =
            execute_configured_feature(data, &mut region, gateway_id, Pos::new(8, 64, 8), 9001)
                .expect_err("end_gateway must fail closed without native BE ownership");
        match err {
            FeatureError::DeferredFeatureRule(msg) => {
                assert!(
                    msg.contains("native BE/tick/template ownership"),
                    "expected BE ownership guard for {gateway_id}, got: {msg}"
                );
            }
            other => panic!("expected DeferredFeatureRule for {gateway_id}, got {other:?}"),
        }
        assert_eq!(
            data.state(region.state_at(Pos::new(8, 64, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:air",
            "{gateway_id} must not commit any blocks when BE guard rejects"
        );
    }

    // 2. Official monster_room must fail closed in stage_feature with 0 writes.
    let mut dungeon_region =
        make_3x3_region(data, "minecraft:plains", &[(60..=70, "minecraft:stone")]);
    let stone = data.default("minecraft:stone").unwrap();
    let air = data.default("minecraft:air").unwrap();
    let dungeon_err = execute_configured_feature(
        data,
        &mut dungeon_region,
        "minecraft:monster_room",
        Pos::new(8, 64, 8),
        9002,
    )
    .expect_err("monster_room must fail closed in Decoration mode");
    assert!(matches!(dungeon_err, FeatureError::DeferredFeatureRule(_)));
    assert_eq!(dungeon_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);

    // 3. Official spring_water in a valid 4-rock / 1-hole stone enclosure emits TickIntent -> fail closed with 0 writes.
    let mut spring_region =
        make_3x3_region(data, "minecraft:plains", &[(48..=52, "minecraft:stone")]);
    {
        let mut tx = FeatureTxn::new(&mut spring_region, data);
        tx.write(Pos::new(9, 50, 8), air).unwrap();
        tx.commit().unwrap();
    }
    let spring_err = execute_configured_feature(
        data,
        &mut spring_region,
        "minecraft:spring_water",
        Pos::new(8, 50, 8),
        9003,
    )
    .expect_err("spring_water with TickIntent must fail closed in stage_feature");
    match spring_err {
        FeatureError::DeferredFeatureRule(msg) => {
            assert!(
                msg.contains("native BE/tick/template ownership"),
                "expected tick ownership guard for spring_water, got: {msg}"
            );
        }
        other => panic!("expected DeferredFeatureRule for spring_water, got {other:?}"),
    }
    assert_eq!(
        spring_region.state_at(Pos::new(8, 50, 8)).unwrap(),
        stone,
        "rejected spring_water must leave stone untouched"
    );

    // 4. apply_extended stale preimage guard -> rejects with FeatureError::Invalid and stages 0 writes.
    let mut stale_region =
        make_3x3_region(data, "minecraft:plains", &[(64..=64, "minecraft:stone")]);
    let dirt = data.default("minecraft:dirt").unwrap();
    let stale_plan = crate::worldgen_features_ext::StagedFeaturePlan {
        completed: true,
        writes: vec![crate::worldgen_features_ext::ExtBlockWrite {
            pos: [8, 64, 8],
            before: air, // actual state is stone -> stale preimage!
            state_id: dirt,
            flags: 2,
        }],
        postprocess: BTreeSet::new(),
    };
    {
        let mut tx = FeatureTxn::new(&mut stale_region, data);
        let err =
            apply_extended(&mut tx, stale_plan).expect_err("mismatched preimage must be rejected");
        assert!(matches!(err, FeatureError::Invalid(msg) if msg.contains("stale preimage")));
        assert!(tx.writes.is_empty());
    }
    assert_eq!(stale_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);

    // 5. apply_extended existing BlockEntity guard -> rejects with FeatureError::BlockEntity and leaves chunk untouched.
    let mut chunks = BTreeMap::new();
    for cx in -1..=1 {
        for cz in -1..=1 {
            let mut chunk = DecodedChunk::empty(cx, cz);
            chunk.set_block(8, 64, 8, stone);
            if (cx, cz) == (0, 0) {
                chunk
                    .block_entities
                    .push(arrow_protocol::packets::chunk::BlockEntityData {
                        local_x: 8,
                        y: 64,
                        local_z: 8,
                        block_entity_type: 0,
                        nbt: None,
                    });
            }
            chunks.insert((cx, cz), chunk);
        }
    }
    let mut be_region = DecorationRegion::new(chunks, 63).expect("valid region with BE");
    let be_plan = crate::worldgen_features_ext::StagedFeaturePlan {
        completed: true,
        writes: vec![crate::worldgen_features_ext::ExtBlockWrite {
            pos: [8, 64, 8],
            before: stone,
            state_id: dirt,
            flags: 2,
        }],
        postprocess: BTreeSet::new(),
    };
    {
        let mut tx = FeatureTxn::new(&mut be_region, data);
        let err = apply_extended(&mut tx, be_plan)
            .expect_err("writing onto existing block entity must be rejected");
        assert!(matches!(err, FeatureError::BlockEntity(p) if p == Pos::new(8, 64, 8)));
        assert!(tx.writes.is_empty());
    }
    assert_eq!(be_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);
}

#[test]
fn s11n_worldgen_features_deterministic_bounds_and_replaceable_263() {
    let (_, data) = official_fixture();
    let make = || {
        make_3x3_region(
            data,
            "minecraft:forest",
            &[
                (60..=62, "minecraft:dirt"),
                (63..=63, "minecraft:grass_block"),
            ],
        )
    };
    let mut a = make();
    let mut b = make();
    // An oak at the chunk seam uses actual adjacent decoded chunks.
    let seed = 101;
    let origin = Pos::new(15, 64, 8);
    let out_a = execute_configured_feature(data, &mut a, "minecraft:oak", origin, seed).unwrap();
    let out_b = execute_configured_feature(data, &mut b, "minecraft:oak", origin, seed).unwrap();
    assert!(out_a.0 > 20);
    assert_eq!(out_a, out_b);
    for x in 9..=22 {
        for y in 63..=85 {
            for z in 2..=14 {
                let p = Pos::new(x, y, z);
                assert_eq!(a.state_at(p).unwrap(), b.state_at(p).unwrap());
            }
        }
    }
    let mut blocked = make();
    let stone = data.default("minecraft:stone").unwrap();
    blocked
        .chunks
        .get_mut(&(0, 0))
        .unwrap()
        .set_block(15, 64, 8, stone);
    assert_eq!(
        execute_configured_feature(data, &mut blocked, "minecraft:oak", origin, seed).unwrap(),
        (0, 0)
    );
    assert_eq!(blocked.state_at(origin).unwrap(), stone);
    assert_eq!(
        execute_configured_feature(
            data,
            &mut blocked,
            "minecraft:oak",
            Pos::new(15, 319, 8),
            seed
        )
        .unwrap(),
        (0, 0)
    );

    // Official Nether/End build height 0..256, noise generator 0..128.
    let mut bounded = DecorationRegion::with_height_context(
        BTreeMap::from([((0, 0), DecodedChunk::empty(0, 0))]),
        32,
        0..256,
        0..128,
    )
    .unwrap();
    let mut r = FeatureRandom::from_seed(99);
    let above = serde_json::json!({"above_bottom":0});
    let below = serde_json::json!({"below_top":0});
    assert_eq!(sample_height(&mut r, &above, &bounded, 0).unwrap(), 0);
    assert_eq!(sample_height(&mut r, &below, &bounded, 0).unwrap(), 127);
    assert!(bounded.state_at(Pos::new(0, -1, 0)).is_err());
    assert!(bounded.state_at(Pos::new(0, 256, 0)).is_err());
    assert_eq!(bounded.state_at(Pos::new(0, 255, 0)).unwrap(), 0);
    assert_eq!(
        execute_configured_feature(
            data,
            &mut bounded,
            "minecraft:end_island",
            Pos::new(8, 256, 8),
            99
        )
        .unwrap(),
        (0, 0)
    );
    let missing_region =
        DecorationRegion::new(BTreeMap::from([((0, 0), DecodedChunk::empty(0, 0))]), 63).unwrap();
    assert!(matches!(
        missing_region.state_at(Pos::new(16, 64, 8)),
        Err(FeatureError::MissingChunk((1, 0)))
    ));
    println!(
        "S11N local deterministic oak writes={} seam=(15,8) blocked and top-bound writes=0, gen anchors 0..127 physical 0..255",
        out_a.0
    );
}
