use super::*;
use crate::{
    anvil::DecodedChunk,
    block_props::resolve_block_state_id,
    types::{MAX_Y_EXCLUSIVE, MIN_Y},
    worldgen::WorldgenRandom,
};
use std::collections::{BTreeMap, BTreeSet};

use crate::worldgen_features::tests::official_fixture;

fn block_id(name: &str) -> u32 {
    resolve_block_state_id(name, &[]).expect("valid official MC 26.3 block id")
}

fn make_base_column(
    height: usize,
    floor_y: usize,
    floor_state: u32,
    under_state: u32,
    air_state: u32,
) -> BaseNoiseColumn {
    let mut states = vec![air_state; height];
    for state in states.iter_mut().take(floor_y) {
        *state = under_state;
    }
    states[floor_y] = floor_state;
    BaseNoiseColumn { min_y: 0, states }
}

#[test]
fn wg3b3_plan_nether_fossil_real_templates_soul_sand_sturdiness_and_biome() {
    let (assets, _) = official_fixture();

    // 1. All 14 official MC 26.3 nether_fossils/fossil_1..=14 templates must be loaded with positive bounds.
    for idx in 1..=14 {
        let id = format!("minecraft:nether_fossils/fossil_{idx}");
        let template = assets
            .templates
            .get(&id)
            .expect("official nether fossil template must exist in server.jar");
        assert!(
            template.size[0] > 0 && template.size[1] > 0 && template.size[2] > 0,
            "template {id} must have non-zero 3D size, got {:?}",
            template.size
        );
    }

    let air = block_id("minecraft:air");
    let netherrack = block_id("minecraft:netherrack");
    let soul_sand = block_id("minecraft:soul_sand");
    let basalt = block_id("minecraft:basalt");

    let chunk_00 = DecodedChunk::empty(0, 0);
    let stamp = ExtStamp {
        world_epoch: 1,
        region_revision: 1,
        attempt_id: 1,
    };
    let region = ExtRegion {
        stamp,
        min_y: 0,
        max_y_exclusive: 128,
        chunks: BTreeMap::from([((0, 0), &chunk_00)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };

    // 2. Soul sand landing path: sturdy_up ONLY records air=false (NO soul_sand entry!),
    //    proving soul_sand short-circuits without consulting sturdy_up.
    let mut soul_columns = BTreeMap::new();
    let mut air_not_sturdy = BTreeMap::new();
    for x in 0..16 {
        for z in 0..16 {
            soul_columns.insert(
                (x, z),
                make_base_column(128, 41, soul_sand, netherrack, air),
            );
            for y in 0..128 {
                air_not_sturdy.insert(([x, y, z], air), false);
            }
        }
    }
    let mut soul_biomes = BTreeMap::new();
    for qx in 0..4 {
        for qy in 0..32 {
            for qz in 0..4 {
                soul_biomes.insert([qx, qy, qz], "minecraft:soul_sand_valley".to_owned());
            }
        }
    }
    let soul_ctx = NetherFossilContext {
        stamp,
        base_columns: soul_columns,
        sturdy_up: air_not_sturdy.clone(),
        noise_biomes: soul_biomes.clone(),
    };

    let mut seen_templates = BTreeSet::new();
    let mut seen_rotations = BTreeSet::new();
    let mut landed_seed = None;
    let mut landed_count = 0usize;
    for seed in 1..=80i64 {
        let attempt = plan_nether_fossil(
            assets,
            &region,
            &soul_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(seed * 613),
        )
        .expect("plan_nether_fossil on soul_sand_valley soul_sand floor must succeed");
        let plan = attempt.clip(0, 0).expect("clip(0, 0) must succeed");
        if attempt.outcome == AttemptOutcome::Completed(true) {
            landed_count += 1;
            landed_seed.get_or_insert(seed * 613);
            assert_eq!(plan.templates.len(), 1);
            let intent = &plan.templates[0];
            assert!(intent.ignore_structure_and_air);
            assert_eq!(intent.transform.origin[1], 41);
            assert!((0..16).contains(&intent.transform.origin[0]));
            assert!((0..16).contains(&intent.transform.origin[2]));
            let tmpl = assets
                .templates
                .get(&intent.template_id)
                .expect("selected template must exist");
            let expected_bounds = intent
                .transform
                .bounds(tmpl.size)
                .expect("valid template bounds");
            assert_eq!(intent.bounds, expected_bounds);
            seen_templates.insert(intent.template_id.clone());
            seen_rotations.insert(format!("{:?}", intent.transform.rotation));
        } else {
            assert_eq!(attempt.outcome, AttemptOutcome::Completed(false));
            assert!(plan.templates.is_empty());
        }
    }
    let landed_seed =
        landed_seed.expect("at least one seed must start above y=41 and land on soul_sand");
    assert!(
        landed_count >= 40,
        "expected >=40 fossil landings above y=41, got {landed_count}"
    );
    assert!(
        seen_templates.len() >= 6,
        "plan_nether_fossil must sample across fossil_1..=14, got {seen_templates:?}"
    );
    assert!(
        seen_rotations.len() >= 3,
        "plan_nether_fossil must sample multiple rotations, got {seen_rotations:?}"
    );

    // 3. UP sturdiness path (non-soul_sand basalt floor at y=45):
    //    3a. sturdy_up=true -> lands at y=45 with Completed(true)
    let mut basalt_columns = BTreeMap::new();
    let mut sturdy_true = air_not_sturdy.clone();
    let mut sturdy_false = air_not_sturdy.clone();
    for x in 0..16 {
        for z in 0..16 {
            basalt_columns.insert((x, z), make_base_column(128, 45, basalt, netherrack, air));
            sturdy_true.insert(([x, 45, z], basalt), true);
            sturdy_false.insert(([x, 45, z], basalt), false);
            for y in 0..128 {
                sturdy_false.entry(([x, y, z], netherrack)).or_insert(false);
            }
        }
    }
    let basalt_ok_ctx = NetherFossilContext {
        stamp,
        base_columns: basalt_columns.clone(),
        sturdy_up: sturdy_true,
        noise_biomes: soul_biomes.clone(),
    };
    let mut basalt_landed_seed = None;
    for seed in 1..=32i64 {
        let attempt = plan_nether_fossil(
            assets,
            &region,
            &basalt_ok_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(seed * 271),
        )
        .expect("basalt with sturdy_up=true must succeed");
        if attempt.outcome == AttemptOutcome::Completed(true) {
            let plan = attempt.clip(0, 0).expect("clip");
            assert_eq!(plan.templates.len(), 1);
            assert_eq!(plan.templates[0].transform.origin[1], 45);
            basalt_landed_seed = Some(seed * 271);
            break;
        }
    }
    let basalt_landed_seed =
        basalt_landed_seed.expect("sturdy_up=true on basalt at y=45 must land a fossil");

    //    3b. sturdy_up=false all the way to sea_level -> Completed(false), 0 templates
    let basalt_unsteady_ctx = NetherFossilContext {
        stamp,
        base_columns: basalt_columns.clone(),
        sturdy_up: sturdy_false,
        noise_biomes: soul_biomes.clone(),
    };
    let unsteady = plan_nether_fossil(
        assets,
        &region,
        &basalt_unsteady_ctx,
        (0, 0),
        ExtFeatureRandom::legacy(basalt_landed_seed),
    )
    .expect("unsteady basalt scans to sea level and returns Completed(false)");
    assert_eq!(unsteady.outcome, AttemptOutcome::Completed(false));
    assert!(unsteady.clip(0, 0).expect("clip").templates.is_empty());

    //    3c. Missing sturdy_up entry for non-soul_sand basalt (air entries present) -> fail closed MissingContext
    let basalt_missing_ctx = NetherFossilContext {
        stamp,
        base_columns: basalt_columns,
        sturdy_up: air_not_sturdy.clone(),
        noise_biomes: soul_biomes,
    };
    let missing_sturdy_err = plan_nether_fossil(
        assets,
        &region,
        &basalt_missing_ctx,
        (0, 0),
        ExtFeatureRandom::legacy(basalt_landed_seed),
    )
    .expect_err("missing sturdy_up for non-soul_sand basalt must fail closed");
    assert!(matches!(
        missing_sturdy_err,
        ExtFeatureError::MissingContext(msg) if msg.contains("sturdy UP")
    ));

    // 4. Quart biome check (using landed_seed guaranteed to reach biome predicate):
    //    disallowed biome -> Completed(false); missing quart -> MissingContext.
    let mut wrong_biomes = BTreeMap::new();
    for qx in 0..4 {
        for qy in 0..32 {
            for qz in 0..4 {
                wrong_biomes.insert([qx, qy, qz], "minecraft:nether_wastes".to_owned());
            }
        }
    }
    let wrong_biome_ctx = NetherFossilContext {
        stamp,
        base_columns: soul_ctx.base_columns.clone(),
        sturdy_up: air_not_sturdy.clone(),
        noise_biomes: wrong_biomes,
    };
    let wrong_biome = plan_nether_fossil(
        assets,
        &region,
        &wrong_biome_ctx,
        (0, 0),
        ExtFeatureRandom::legacy(landed_seed),
    )
    .expect("non-soul_sand_valley biome returns Completed(false)");
    assert_eq!(wrong_biome.outcome, AttemptOutcome::Completed(false));
    assert!(wrong_biome.clip(0, 0).expect("clip").templates.is_empty());

    let missing_biome_ctx = NetherFossilContext {
        stamp,
        base_columns: soul_ctx.base_columns.clone(),
        sturdy_up: air_not_sturdy,
        noise_biomes: BTreeMap::new(),
    };
    let missing_biome_err = plan_nether_fossil(
        assets,
        &region,
        &missing_biome_ctx,
        (0, 0),
        ExtFeatureRandom::legacy(landed_seed),
    )
    .expect_err("missing noise biome quart must fail closed");
    assert!(matches!(
        missing_biome_err,
        ExtFeatureError::MissingContext(msg) if msg.contains("noise biome")
    ));

    // 5. Stale stamp & missing base column fail closed.
    let stale_ctx = NetherFossilContext {
        stamp: ExtStamp {
            world_epoch: 1,
            region_revision: 2,
            attempt_id: 1,
        },
        base_columns: soul_ctx.base_columns.clone(),
        sturdy_up: BTreeMap::new(),
        noise_biomes: soul_ctx.noise_biomes.clone(),
    };
    assert_eq!(
        plan_nether_fossil(
            assets,
            &region,
            &stale_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(1)
        )
        .expect_err("mismatched stamp must fail with Stale"),
        ExtFeatureError::Stale
    );

    let empty_col_ctx = NetherFossilContext {
        stamp,
        base_columns: BTreeMap::new(),
        sturdy_up: BTreeMap::new(),
        noise_biomes: soul_ctx.noise_biomes.clone(),
    };
    assert!(matches!(
        plan_nether_fossil(
            assets,
            &region,
            &empty_col_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::MissingContext(_))
    ));
}

#[test]
fn wg3b3_plan_feature_attempt_ore_gateway_monster_room_and_negative_guards() {
    let (assets, _) = official_fixture();

    let air = block_id("minecraft:air");
    let cave_air = block_id("minecraft:cave_air");
    let stone = block_id("minecraft:stone");
    let cobble = block_id("minecraft:cobblestone");
    let mossy = block_id("minecraft:mossy_cobblestone");
    let spawner = block_id("minecraft:spawner");
    let chest = block_id("minecraft:chest");
    let solid_fact = StateFacts {
        solid: true,
        solid_render: true,
        replaceable: false,
        fluid: None,
    };
    let air_fact = StateFacts {
        solid: false,
        solid_render: false,
        replaceable: true,
        fluid: None,
    };

    let stamp = ExtStamp {
        world_epoch: 7,
        region_revision: 3,
        attempt_id: 11,
    };

    // 1. Witnessed plan_feature_attempt on minecraft:ore_iron -> bulk-section flag 0 writes & chunk clip
    let mut stone_chunks = BTreeMap::new();
    let mut writable = BTreeSet::new();
    for cx in -1..=1 {
        for cz in -1..=1 {
            let mut chunk = DecodedChunk::empty(cx, cz);
            for y in 0..=60 {
                for lz in 0..16 {
                    for lx in 0..16 {
                        chunk.set_block(lx, y, lz, stone);
                    }
                }
            }
            stone_chunks.insert((cx, cz), chunk);
            writable.insert((cx, cz));
        }
    }
    let mut ocean_floor_wg = BTreeMap::new();
    for x in -16..=31 {
        for z in -16..=31 {
            ocean_floor_wg.insert((x, z), 61);
        }
    }
    let stone_refs: BTreeMap<(i32, i32), &DecodedChunk> =
        stone_chunks.iter().map(|(&k, v)| (k, v)).collect();
    let ore_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: stone_refs,
        writable_chunks: writable.clone(),
        ocean_floor_wg,
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    let ore_attempt = plan_feature_attempt(
        assets,
        &ore_region,
        "minecraft:ore_iron",
        [8, 20, 8],
        ExtFeatureRandom::legacy(4242),
    )
    .expect("witnessed ore_iron plan must succeed");
    assert_eq!(ore_attempt.outcome, AttemptOutcome::Completed(true));
    let ore_plan = ore_attempt.clip(0, 0).expect("clip(0, 0)");
    assert!(
        !ore_plan.writes.is_empty(),
        "ore_iron must emit block writes in chunk (0, 0)"
    );
    let iron_ore = block_id("minecraft:iron_ore");
    assert!(
        ore_plan
            .writes
            .iter()
            .all(|w| w.flags == 0 && w.state_id == iron_ore && w.before == stone)
    );

    // 2. Witnessed plan_feature_attempt on minecraft:end_gateway_return -> 45 blocks + exact GatewayIntent
    let empty_00 = DecodedChunk::empty(0, 0);
    let gw_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &empty_00)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    let gw_attempt = plan_feature_attempt(
        assets,
        &gw_region,
        "minecraft:end_gateway_return",
        [8, 64, 8],
        ExtFeatureRandom::legacy(100),
    )
    .expect("witnessed end_gateway_return plan must succeed");
    assert_eq!(gw_attempt.outcome, AttemptOutcome::Completed(true));
    let gw_plan = gw_attempt.clip(0, 0).expect("clip");
    assert_eq!(
        gw_plan.writes.len(),
        45,
        "end_gateway writes a 3x5x3 box (45 blocks)"
    );
    let gateway_id = block_id("minecraft:end_gateway");
    assert!(
        gw_plan
            .writes
            .iter()
            .any(|w| w.pos == [8, 64, 8] && w.state_id == gateway_id)
    );
    assert_eq!(
        gw_plan.gateways,
        vec![GatewayIntent {
            pos: [8, 64, 8],
            exit: [100, 50, 0],
            exact: true,
        }]
    );

    // 3. Witnessed plan_feature_attempt on minecraft:monster_room -> spawner + cobble/mossy + existing-spawner guard
    let mut dungeon_chunk = DecodedChunk::empty(0, 0);
    for y in 62..=68 {
        for z in 0..16 {
            for x in 0..16 {
                dungeon_chunk.set_block(x, y, z, stone);
            }
        }
    }
    // Carve center interior + exactly 1 wall opening on +X regardless of hx in {2, 3}.
    for y in 64..=67 {
        for z in 6..=10 {
            for x in 6..=10 {
                dungeon_chunk.set_block(x, y, z, air);
            }
        }
    }
    for y in 64..=65 {
        dungeon_chunk.set_block(11, y, 8, air);
        dungeon_chunk.set_block(12, y, 8, air);
    }
    let mut dungeon_facts = BTreeMap::from([
        (air, air_fact.clone()),
        (cave_air, air_fact.clone()),
        (stone, solid_fact.clone()),
        (cobble, solid_fact.clone()),
        (mossy, solid_fact.clone()),
        (spawner, solid_fact.clone()),
        (chest, solid_fact.clone()),
    ]);
    for facing in ["north", "south", "east", "west"] {
        if let Some(id) = resolve_block_state_id("minecraft:chest", &[("facing", facing)]) {
            dungeon_facts.insert(id, solid_fact.clone());
        }
    }
    let dungeon_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &dungeon_chunk)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: dungeon_facts.clone(),
        survival: BTreeMap::new(),
    };
    let dungeon_attempt = plan_feature_attempt(
        assets,
        &dungeon_region,
        "minecraft:monster_room",
        [8, 64, 8],
        ExtFeatureRandom::legacy(555),
    )
    .expect("witnessed monster_room with 1 opening must succeed");
    assert_eq!(dungeon_attempt.outcome, AttemptOutcome::Completed(true));
    let dungeon_plan = dungeon_attempt.clip(0, 0).expect("clip");
    assert_eq!(dungeon_plan.spawners.len(), 1);
    assert_eq!(dungeon_plan.spawners[0].pos, [8, 64, 8]);
    assert!(matches!(
        dungeon_plan.spawners[0].entity_id.as_str(),
        "minecraft:skeleton" | "minecraft:zombie" | "minecraft:spider"
    ));
    assert!(
        dungeon_plan
            .writes
            .iter()
            .any(|w| w.pos == [8, 64, 8] && w.state_id == spawner)
    );
    assert!(
        dungeon_plan
            .writes
            .iter()
            .any(|w| w.state_id == cobble || w.state_id == mossy)
    );

    // Pre-existing spawner at center must fail closed (cannot assume fresh BaseSpawner NBT).
    let mut existing_spawner_chunk = dungeon_chunk.clone();
    existing_spawner_chunk.set_block(8, 64, 8, spawner);
    let existing_spawner_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &existing_spawner_chunk)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: dungeon_facts,
        survival: BTreeMap::new(),
    };
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &existing_spawner_region,
            "minecraft:monster_room",
            [8, 64, 8],
            ExtFeatureRandom::legacy(555),
        ),
        Err(ExtFeatureError::MissingContext(msg)) if msg.contains("existing center spawner")
    ));

    // 4. Direct stage_feature & stage_aquatic fail-closed BE/tick/unverified guards
    let mut stage_chunks = BTreeMap::from([((0, 0), DecodedChunk::empty(0, 0))]);
    let staged = BTreeMap::new();
    let mut rng = WorldgenRandom::from_seed(123);
    let gw_delayed_cfg = &assets.registries["feature"]["minecraft:end_gateway_delayed"];
    assert!(matches!(
        stage_feature(assets, &stage_chunks, &staged, &mut rng, gw_delayed_cfg, [8, 64, 8]),
        Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
    ));
    let gw_return_cfg = &assets.registries["feature"]["minecraft:end_gateway_return"];
    assert!(matches!(
        stage_feature(assets, &stage_chunks, &staged, &mut rng, gw_return_cfg, [8, 64, 8]),
        Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
    ));
    let monster_cfg = &assets.registries["feature"]["minecraft:monster_room"];
    assert!(matches!(
        stage_feature(
            assets,
            &stage_chunks,
            &staged,
            &mut rng,
            monster_cfg,
            [8, 64, 8]
        ),
        Err(ExtFeatureError::MissingContext(_))
    ));

    // stage_aquatic with schedule_tick=true -> TickIntent rejected by finish_staged_plan!
    let sand = block_id("minecraft:sand");
    let water = block_id("minecraft:water");
    let seagrass = block_id("minecraft:seagrass");
    let dandelion = block_id("minecraft:dandelion");
    if let Some(chunk) = stage_chunks.get_mut(&(0, 0)) {
        chunk.set_block(8, 50, 8, sand);
        chunk.set_block(8, 51, 8, water);
    }
    let tick_aquatic_cfg = serde_json::json!({
        "type": "minecraft:simple_block",
        "to_place": {"id": "minecraft:seagrass"},
        "schedule_tick": true
    });
    assert!(matches!(
        stage_aquatic(assets, &stage_chunks, &staged, &mut rng, &tick_aquatic_cfg, [8, 51, 8], seagrass),
        Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
    ));
    // stage_aquatic on non-aquatic block -> UnverifiedFeature!
    assert!(matches!(
        stage_aquatic(
            assets,
            &stage_chunks,
            &staged,
            &mut rng,
            &tick_aquatic_cfg,
            [8, 51, 8],
            dandelion
        ),
        Err(ExtFeatureError::UnverifiedFeature(_))
    ));

    // 5. Stale / OOB / Unwritable / Unverified-branch negative guards
    let zero_epoch_region = ExtRegion {
        stamp: ExtStamp {
            world_epoch: 0,
            region_revision: 1,
            attempt_id: 1,
        },
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &empty_00)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    assert_eq!(
        plan_feature_attempt(
            assets,
            &zero_epoch_region,
            "minecraft:end_island",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        )
        .expect_err("world_epoch=0 must fail with Stale"),
        ExtFeatureError::Stale
    );

    let zero_attempt_region = ExtRegion {
        stamp: ExtStamp {
            world_epoch: 1,
            region_revision: 1,
            attempt_id: 0,
        },
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &empty_00)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    assert_eq!(
        plan_feature_attempt(
            assets,
            &zero_attempt_region,
            "minecraft:end_island",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        )
        .expect_err("attempt_id=0 must fail with Stale"),
        ExtFeatureError::Stale
    );

    let wrong_coord_chunk = DecodedChunk::empty(1, 0);
    let mismatched_chunk_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &wrong_coord_chunk)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    assert_eq!(
        plan_feature_attempt(
            assets,
            &mismatched_chunk_region,
            "minecraft:end_island",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        )
        .expect_err("mismatched chunk key/coord must fail with Stale"),
        ExtFeatureError::Stale
    );

    let inverted_y_region = ExtRegion {
        stamp,
        min_y: 64,
        max_y_exclusive: 64,
        chunks: BTreeMap::from([((0, 0), &empty_00)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    assert_eq!(
        plan_feature_attempt(
            assets,
            &inverted_y_region,
            "minecraft:end_island",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        )
        .expect_err("min_y >= max_y_exclusive must fail with Stale"),
        ExtFeatureError::Stale
    );

    let readonly_region = ExtRegion {
        stamp,
        min_y: MIN_Y,
        max_y_exclusive: MAX_Y_EXCLUSIVE,
        chunks: BTreeMap::from([((0, 0), &empty_00)]),
        writable_chunks: BTreeSet::new(),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    assert!(matches!(
        plan_feature_attempt(assets, &readonly_region, "minecraft:end_gateway_delayed", [8, 64, 8], ExtFeatureRandom::legacy(1)),
        Err(ExtFeatureError::MissingContext(msg)) if msg.contains("write permission")
    ));

    // OOB height in plan_feature_attempt and stage_feature -> MissingContext
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &gw_region,
            "minecraft:end_gateway_delayed",
            [8, 400, 8],
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::MissingContext(_))
    ));
    assert!(matches!(
        stage_feature(
            assets,
            &stage_chunks,
            &staged,
            &mut rng,
            gw_delayed_cfg,
            [8, -100, 8]
        ),
        Err(ExtFeatureError::MissingContext(_))
    ));

    // Unverified feature branch -> UnverifiedFeature
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &gw_region,
            "minecraft:amethyst_geode",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::UnverifiedFeature(_))
    ));
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &gw_region,
            "minecraft:lake_lava",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::UnverifiedFeature(_))
    ));
    let unverified_cfg = serde_json::json!({"type": "minecraft:geode"});
    assert!(matches!(
        stage_feature(
            assets,
            &stage_chunks,
            &staged,
            &mut rng,
            &unverified_cfg,
            [8, 64, 8]
        ),
        Err(ExtFeatureError::UnverifiedFeature(_))
    ));

    // Unknown configured feature ID -> Invalid
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &gw_region,
            "minecraft:nonexistent_feature",
            [8, 64, 8],
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::Invalid(_))
    ));
}

#[test]
fn s11n_worldgen_features_ext_nether_end_placement_bounds_263() {
    let (assets, _) = official_fixture();
    let stamp = ExtStamp {
        world_epoch: 1,
        region_revision: 2,
        attempt_id: 3,
    };
    let mut nether = DecodedChunk::empty(0, 0);
    let netherrack = block_id("minecraft:netherrack");
    for y in 0..=12 {
        for x in 0..16 {
            for z in 0..16 {
                nether.set_block(x, y, z, netherrack);
            }
        }
    }
    let ocean_floor_wg = (0..16)
        .flat_map(|x| (0..16).map(move |z| ((x, z), 13)))
        .collect();
    let region = ExtRegion {
        stamp,
        min_y: 0,
        max_y_exclusive: 256,
        chunks: BTreeMap::from([((0, 0), &nether)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg,
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    let ore = plan_feature_attempt(
        assets,
        &region,
        "minecraft:ore_quartz",
        [8, 2, 8],
        ExtFeatureRandom::legacy(4242),
    )
    .unwrap();
    let ore_again = plan_feature_attempt(
        assets,
        &region,
        "minecraft:ore_quartz",
        [8, 2, 8],
        ExtFeatureRandom::legacy(4242),
    )
    .unwrap();
    let q = block_id("minecraft:nether_quartz_ore");
    let writes = ore.clip(0, 0).unwrap().writes;
    assert!(!writes.is_empty());
    assert_eq!(writes, ore_again.clip(0, 0).unwrap().writes);
    assert!(
        writes
            .iter()
            .all(|w| w.before == netherrack && w.state_id == q && (0..256).contains(&w.pos[1]))
    );
    let edge = plan_feature_attempt(
        assets,
        &region,
        "minecraft:ore_ancient_debris_large",
        [8, 0, 8],
        ExtFeatureRandom::legacy(4242),
    )
    .unwrap();
    assert!(
        edge.clip(0, 0)
            .unwrap()
            .writes
            .iter()
            .all(|w| (0..256).contains(&w.pos[1]))
    );
    let spring = plan_feature_attempt(
        assets,
        &region,
        "minecraft:spring_lava_nether",
        [8, 255, 8],
        ExtFeatureRandom::legacy(1),
    )
    .unwrap();
    assert_eq!(spring.outcome, AttemptOutcome::Completed(false));
    assert!(spring.clip(0, 0).unwrap().writes.is_empty());

    let air = DecodedChunk::empty(0, 0);
    let end = ExtRegion {
        stamp,
        min_y: 0,
        max_y_exclusive: 256,
        chunks: BTreeMap::from([((0, 0), &air)]),
        writable_chunks: BTreeSet::from([(0, 0)]),
        ocean_floor_wg: BTreeMap::new(),
        state_facts: BTreeMap::new(),
        survival: BTreeMap::new(),
    };
    let island = plan_feature_attempt(
        assets,
        &end,
        "minecraft:end_island",
        [8, 0, 8],
        ExtFeatureRandom::legacy(100),
    )
    .unwrap();
    let island_again = plan_feature_attempt(
        assets,
        &end,
        "minecraft:end_island",
        [8, 0, 8],
        ExtFeatureRandom::legacy(100),
    )
    .unwrap();
    let plan = island.clip(0, 0).unwrap();
    assert!(!plan.writes.is_empty());
    assert_eq!(plan.writes, island_again.clip(0, 0).unwrap().writes);
    assert!(
        plan.writes
            .iter()
            .all(|w| w.pos[1] == 0 && w.state_id == block_id("minecraft:end_stone"))
    );
    let gateway = plan_feature_attempt(
        assets,
        &end,
        "minecraft:end_gateway_return",
        [8, 255, 8],
        ExtFeatureRandom::legacy(1),
    )
    .unwrap();
    let gw = gateway.clip(0, 0).unwrap();
    assert!(gw.writes.iter().all(|w| (253..256).contains(&w.pos[1])));
    assert!(
        gw.writes
            .iter()
            .any(|w| w.pos == [8, 255, 8] && w.state_id == block_id("minecraft:end_gateway"))
    );
    assert_eq!(gw.gateways.len(), 1);
    assert!(matches!(
        plan_feature_attempt(
            assets,
            &end,
            "minecraft:end_island",
            [8, 256, 8],
            ExtFeatureRandom::legacy(1)
        ),
        Err(ExtFeatureError::MissingContext(_))
    ));
    println!(
        "S11N bounded local plans quartz={} bottom island={} top gateway={} actual writes",
        writes.len(),
        plan.writes.len(),
        gw.writes.len()
    );
}
