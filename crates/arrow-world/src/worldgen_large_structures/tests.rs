use super::*;
use crate::block_props::{BlockMirror, BlockRotation};
use crate::worldgen::{WorldgenAssets, WorldgenRandom};
use crate::worldgen_p1::{P1Box, TemplateTransform};
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use std::collections::{BTreeMap, BTreeSet};

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn resolve_generated_dir() -> PathBuf {
    if let Ok(raw_reports) = std::env::var("ARROW_REPORTS_DIR") {
        let reports_path = PathBuf::from(raw_reports);
        if let Some(parent) = reports_path.parent()
            && parent.join("server.jar").is_file()
            && parent.join("reports/blocks.json").is_file()
        {
            return parent.to_path_buf();
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("arrow-world crate must live two levels below workspace root")
        .to_path_buf();
    let direct = root.join("generated");
    if direct.join("server.jar").is_file() && direct.join("reports/blocks.json").is_file() {
        return direct;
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
        if let Some(main_root) = gitdir
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
        {
            let cand = main_root.join("generated");
            if cand.join("server.jar").is_file() && cand.join("reports/blocks.json").is_file() {
                return cand;
            }
        }
        if let Ok(common_raw) = std::fs::read_to_string(gitdir.join("commondir")) {
            let common_path = gitdir.join(common_raw.trim());
            if let Some(main_root) = common_path.parent() {
                let cand = main_root.join("generated");
                if cand.join("server.jar").is_file() && cand.join("reports/blocks.json").is_file() {
                    return cand;
                }
            }
        }
    }
    panic!(
        "pinned MC 26.3 generated/server.jar and generated/reports/blocks.json not found from {}",
        root.display()
    );
}

fn pinned_assets() -> &'static WorldgenAssets {
    const {
        assert!(
            arrow_protocol::generated::REPORTS_REGISTRIES_LOADED,
            "pinned MC 26.3 reports registries must be compiled into arrow-protocol"
        );
    };
    static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let gen_dir = resolve_generated_dir();
        WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
    })
}

fn state_id_of(assets: &WorldgenAssets, name: &str) -> u32 {
    default_state(&assets.transforms, name).expect("official MC 26.3 block must exist")
}

fn block_name_of(assets: &WorldgenAssets, state_id: u32) -> &str {
    assets
        .transforms
        .describe(state_id)
        .expect("written block state must resolve in MC 26.3 transforms")
        .name
        .as_str()
}

fn solid_terrain(
    state_id: u32,
    liquid: bool,
    biome: Option<&str>,
    ocean_floor_wg: Option<i32>,
) -> LargeTerrainBlock {
    LargeTerrainBlock {
        state_id,
        liquid,
        biome: biome.map(str::to_owned),
        ocean_floor_wg,
    }
}

fn chunk_range_for_box(b: P1Box) -> (i32, i32, i32, i32) {
    let lo = P1Box::min(&b);
    let hi = b.max_inclusive();
    (
        lo[0].div_euclid(16),
        hi[0].div_euclid(16),
        lo[2].div_euclid(16),
        hi[2].div_euclid(16),
    )
}

#[test]
fn legacy_worldgen_random_determinism_and_seed_salts() {
    let mut r1 = WorldgenRandom::legacy(0);
    let mut r2 = WorldgenRandom::legacy(0);
    r1.set_large_feature_seed(123456789, -7, 13);
    r2.set_large_feature_seed(123456789, -7, 13);
    for _ in 0..32 {
        assert_eq!(r1.next_int(), r2.next_int());
        assert_eq!(r1.next_long(), r2.next_long());
        assert_eq!(r1.next_boolean(), r2.next_boolean());
        assert_eq!(r1.next_float().to_bits(), r2.next_float().to_bits());
        assert_eq!(r1.next_double().to_bits(), r2.next_double().to_bits());
        assert_eq!(
            r1.next_bounded(13).expect("bound 13"),
            r2.next_bounded(13).expect("bound 13")
        );
        assert_eq!(
            r1.next_bounded(16).expect("bound 16"),
            r2.next_bounded(16).expect("bound 16")
        );
        assert_eq!(r1.next_bounded(1).expect("bound 1"), 0);
        assert_eq!(r2.next_bounded(1).expect("bound 1"), 0);
    }

    // Verify exact Mojang setLargeFeatureWithSalt formula
    let mut salted = WorldgenRandom::legacy(0);
    salted.set_large_feature_with_salt(987654321, 5, -9, 10387313);
    let expected_seed = 5i64
        .wrapping_mul(341_873_128_712)
        .wrapping_add((-9i64).wrapping_mul(132_897_987_541))
        .wrapping_add(987654321)
        .wrapping_add(10387313);
    let mut manual = WorldgenRandom::legacy(expected_seed);
    for _ in 0..16 {
        assert_eq!(salted.next_int(), manual.next_int());
    }

    // Fail-closed bound validation
    assert!(r1.next_bounded(0).is_err());
    assert!(matches!(
        draw_legacy_random(&mut r1, LargeRandomRequest::DecorationBoolean).expect("boolean draw"),
        LargeRandomDraw::Boolean(_)
    ));
    assert!(matches!(
        draw_legacy_random(&mut r1, LargeRandomRequest::DecorationBounded(7))
            .expect("bounded draw"),
        LargeRandomDraw::Bounded(v) if v < 7
    ));
}

#[test]
fn nether_fortress_full_start_and_rasterization() {
    let assets = pinned_assets();
    let air = state_id_of(assets, "minecraft:air");
    let netherrack = state_id_of(assets, "minecraft:netherrack");

    let plan_a = generate_nether_fortress(assets, 202603, 4, -3)
        .expect("nether fortress must generate cleanly");
    let plan_b = generate_nether_fortress(assets, 202603, 4, -3)
        .expect("nether fortress must be deterministic");
    assert_eq!(plan_a.structure_id, "minecraft:fortress");
    assert_eq!(plan_a.pieces.len(), plan_b.pieces.len());
    assert!(plan_a.pieces.len() >= 10);
    assert_eq!(plan_a.pieces[0].name, "StartPiece");
    assert!(P1Box::min(&plan_a.bounding_box)[1] >= 48);

    let mut seen_blocks: BTreeSet<String> = BTreeSet::new();
    let mut seen_blaze_spawner = false;
    let mut seen_nether_chest = false;
    let mut seen_fluid_tick = false;
    for seed_off in 0..6i64 {
        let plan =
            generate_nether_fortress(assets, 202603 + seed_off, 4, -3).expect("fortress plan");
        let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
        let mut rng = WorldgenRandom::legacy(77 + seed_off);
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                let writes = plan
                    .rasterize_chunk(
                        assets,
                        LargeRasterChunk {
                            chunk_x: cx,
                            chunk_z: cz,
                            min_y: 0,
                            height: 128,
                        },
                        |p| {
                            Ok(solid_terrain(
                                if p[1] < 32 { netherrack } else { air },
                                false,
                                None,
                                None,
                            ))
                        },
                        |req| draw_legacy_random(&mut rng, req),
                        |_, _| Ok(()),
                    )
                    .expect("fortress chunk rasterization must succeed");
                for w in &writes.block_writes {
                    seen_blocks.insert(block_name_of(assets, w.state_id).to_owned());
                }
                if writes
                    .spawner_intents
                    .iter()
                    .any(|s| s.entity_id == "minecraft:blaze")
                {
                    seen_blaze_spawner = true;
                }
                if writes
                    .chest_intents
                    .iter()
                    .any(|c| c.loot_table == "minecraft:chests/nether_bridge")
                {
                    seen_nether_chest = true;
                }
                if writes
                    .events
                    .iter()
                    .any(|e| matches!(e, LargePlacementEvent::FluidTick(_)))
                {
                    seen_fluid_tick = true;
                }
            }
        }
        if seen_blaze_spawner && seen_nether_chest && seen_fluid_tick {
            break;
        }
    }
    assert!(seen_blocks.contains("minecraft:nether_bricks"));
    assert!(seen_blocks.contains("minecraft:nether_brick_fence"));
    assert!(
        seen_blaze_spawner,
        "fortress must emit blaze spawner intent"
    );
    assert!(
        seen_nether_chest,
        "fortress must emit nether_bridge chest intent"
    );
    assert!(seen_fluid_tick, "fortress entrance must schedule lava tick");
}

#[test]
fn stronghold_all_13_pieces_portal_room_and_libraries() {
    let assets = pinned_assets();
    let stone = state_id_of(assets, "minecraft:stone");

    let mut found_library_seed = None;
    for s in 0..32i64 {
        let topo = generate_stronghold_topology(9001 + s, 12, -8, 63, -64)
            .expect("stronghold must converge with a portal room");
        assert_eq!(
            topo.pieces[topo.portal_index].kind,
            StrongholdPieceKind::PortalRoom
        );
        let plan = topo
            .into_placement_plan(assets)
            .expect("all 13 stronghold piece kinds must plan cleanly");
        assert_eq!(plan.structure_id, "minecraft:stronghold");
        assert_eq!(plan.pieces.len(), topo.pieces.len());
        if topo
            .pieces
            .iter()
            .any(|p| p.kind == StrongholdPieceKind::Library)
        {
            found_library_seed = Some((topo, plan));
            break;
        }
    }
    let (topo, plan) =
        found_library_seed.expect("stronghold topology must include a Library within 32 seeds");

    // Rasterize PortalRoom with forced >0.9 floats so all 12 eyes activate the 9 end_portal blocks
    let portal_piece = topo.portal_placement().expect("portal placement");
    let portal_plan = LargeStructurePlacementPlan::from_selected_pieces(
        assets,
        "minecraft:stronghold",
        vec![portal_piece],
    )
    .expect("portal single plan");
    let (pcx0, pcx1, pcz0, pcz1) = chunk_range_for_box(portal_plan.bounding_box);
    let mut frame_count = 0usize;
    let mut end_portal_count = 0usize;
    let mut silverfish_spawners = 0usize;
    for cx in pcx0..=pcx1 {
        for cz in pcz0..=pcz1 {
            let w = portal_plan
                .rasterize_chunk(
                    assets,
                    LargeRasterChunk {
                        chunk_x: cx,
                        chunk_z: cz,
                        min_y: -64,
                        height: 384,
                    },
                    |_| Ok(solid_terrain(stone, false, None, None)),
                    |req| match req {
                        LargeRandomRequest::DecorationFloat => Ok(LargeRandomDraw::Float(0.95)),
                        other => {
                            let mut r = WorldgenRandom::legacy(1);
                            draw_legacy_random(&mut r, other)
                        }
                    },
                    |_, _| Ok(()),
                )
                .expect("portal room rasterization");
            for b in &w.block_writes {
                match block_name_of(assets, b.state_id) {
                    "minecraft:end_portal_frame" => frame_count += 1,
                    "minecraft:end_portal" => end_portal_count += 1,
                    _ => {}
                }
            }
            silverfish_spawners += w
                .spawner_intents
                .iter()
                .filter(|s| s.entity_id == "minecraft:silverfish")
                .count();
        }
    }
    assert_eq!(
        frame_count, 12,
        "PortalRoom must write 12 end_portal_frame blocks"
    );
    assert_eq!(
        end_portal_count, 9,
        "all-12-eyes PortalRoom must write 9 end_portal blocks"
    );
    assert_eq!(
        silverfish_spawners, 1,
        "PortalRoom must emit 1 silverfish spawner"
    );

    // Rasterize BOTH a tall (2-story) and short (1-story) Library explicitly
    for (tall, expected_chests) in [(true, 2usize), (false, 1usize)] {
        let h = if tall { 11 } else { 6 };
        let lib_box = P1Box::half_open([0, 20, 0], [14, 20 + h, 15]).expect("lib box");
        let lib_topo = StrongholdTopology {
            pieces: vec![StrongholdTopologyPiece {
                kind: StrongholdPieceKind::Library,
                bounds: lib_box,
                depth: 6,
                orientation: LargeDirection::South,
                door: StrongholdDoor::Wood,
                fields: StrongholdPieceFields::Library { tall },
            }],
            portal_index: 0,
            attempts: 1,
        };
        let lib_piece = lib_topo.selected_piece(0).expect("library piece");
        let lib_plan = LargeStructurePlacementPlan::from_selected_pieces(
            assets,
            "minecraft:stronghold",
            vec![lib_piece],
        )
        .expect("library plan");
        let mut rng = WorldgenRandom::legacy(4242);
        let w = lib_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk {
                    chunk_x: 0,
                    chunk_z: 0,
                    min_y: -64,
                    height: 384,
                },
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
                |_, _| Ok(()),
            )
            .expect("library rasterization");
        let names: BTreeSet<&str> = w
            .block_writes
            .iter()
            .map(|b| block_name_of(assets, b.state_id))
            .collect();
        assert!(names.contains("minecraft:bookshelf"));
        assert!(names.contains("minecraft:oak_planks"));
        assert!(names.contains("minecraft:wall_torch"));
        assert!(names.contains("minecraft:cobweb"));
        if tall {
            assert!(names.contains("minecraft:oak_fence"));
            assert!(names.contains("minecraft:ladder"));
            assert!(names.contains("minecraft:torch"));
        }
        let lib_chests: Vec<&LargeChestIntent> = w
            .chest_intents
            .iter()
            .filter(|c| c.loot_table == "minecraft:chests/stronghold_library")
            .collect();
        assert_eq!(lib_chests.len(), expected_chests);
    }

    // Rasterize a sample chunk intersecting the start piece of the full 13-piece Stronghold plan
    let (cx0, _, cz0, _) = chunk_range_for_box(plan.pieces[0].bounds);
    let mut rng = WorldgenRandom::legacy(555);
    let full_w = plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: cx0,
                chunk_z: cz0,
                min_y: -64,
                height: 384,
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
            |_, _| Ok(()),
        )
        .expect("full stronghold chunk rasterize");
    assert!(!full_w.block_writes.is_empty());
}

#[test]
fn mineshaft_normal_and_mesa_rasterizers_and_guards() {
    let assets = pinned_assets();
    let stone = state_id_of(assets, "minecraft:stone");
    let air = state_id_of(assets, "minecraft:air");
    let water = state_id_of(assets, "minecraft:water");

    // Normal & Mesa full topologies -> complete placement plans
    let normal_topo =
        generate_mineshaft_topology(112233, 3, 5, MineshaftType::Normal, 63, -64, |_, _| Ok(64))
            .expect("normal mineshaft topology");
    let mesa_topo =
        generate_mineshaft_topology(112233, 3, 5, MineshaftType::Mesa, 63, -64, |_, _| Ok(90))
            .expect("mesa mineshaft topology");
    let normal_plan = normal_topo
        .into_placement_plan(assets)
        .expect("normal mineshaft plan");
    let mesa_plan = mesa_topo
        .into_placement_plan(assets)
        .expect("mesa mineshaft plan");
    assert_eq!(normal_plan.structure_id, "minecraft:mineshaft");
    assert_eq!(mesa_plan.structure_id, "minecraft:mineshaft_mesa");
    assert!(normal_plan.pieces.len() >= 2);
    assert!(mesa_plan.pieces.len() >= 2);

    // Rasterize normal Room + Mesa Corridor + 2-floor Crossing + Stairs
    let room_chunk = P1Box::min(&normal_plan.pieces[0].bounds);
    let mut rng = WorldgenRandom::legacy(101);
    let normal_w = normal_plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: room_chunk[0].div_euclid(16),
                chunk_z: room_chunk[2].div_euclid(16),
                min_y: -64,
                height: 384,
            },
            |p| {
                Ok(solid_terrain(
                    if p[1] < 70 { stone } else { air },
                    false,
                    Some("minecraft:plains"),
                    Some(70),
                ))
            },
            |req| draw_legacy_random(&mut rng, req),
            |_, _| Ok(()),
        )
        .expect("normal mineshaft chunk");
    assert!(
        normal_w
            .block_writes
            .iter()
            .any(|w| block_name_of(assets, w.state_id) == "minecraft:cave_air")
    );

    // Controlled MineshaftCorridor: rails + spider spawner + chest_minecart + dark_oak Mesa + pillar/chain
    let corr_bounds = P1Box::half_open([2, 20, 2], [5, 23, 12]).expect("corridor bounds");
    let corr_piece = PlannedLargePiece::mineshaft_corridor(
        corr_bounds,
        1,
        LargeDirection::South,
        MineshaftType::Mesa,
        MineshaftCorridorSpec {
            has_rails: true,
            spider_corridor: true,
            spawner_placed: false,
            sections: 2,
        },
    )
    .expect("mesa corridor piece");
    let cross_bounds = P1Box::half_open([8, 20, 4], [13, 27, 9]).expect("crossing bounds");
    let cross_piece =
        PlannedLargePiece::mineshaft_crossing(cross_bounds, 1, MineshaftType::Mesa, true)
            .expect("mesa 2-floor crossing piece");
    let mesa_combo = LargeStructurePlacementPlan::from_selected_pieces(
        assets,
        "minecraft:mineshaft_mesa",
        vec![corr_piece, cross_piece],
    )
    .expect("mesa combo plan");

    // Solid stone surrounding the corridor & crossing so supports, cobwebs, rails,
    // torches, cave_spider spawner, chest_minecart (needs air here + solid below),
    // and 2-floor crossing pillars all trigger deterministically.
    let mut draw_step = 0u32;
    let combo_w = mesa_combo
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: 0,
                chunk_z: 0,
                min_y: -64,
                height: 384,
            },
            |_| {
                Ok(solid_terrain(
                    stone,
                    false,
                    Some("minecraft:badlands"),
                    Some(80),
                ))
            },
            |req| {
                draw_step += 1;
                match req {
                    LargeRandomRequest::DecorationFloat => {
                        let f = if draw_step.is_multiple_of(3) {
                            0.75
                        } else {
                            0.03
                        };
                        Ok(LargeRandomDraw::Float(f))
                    }
                    LargeRandomRequest::DecorationBounded(100) => Ok(LargeRandomDraw::Bounded(0)),
                    LargeRandomRequest::DecorationBounded(4) => Ok(LargeRandomDraw::Bounded(1)),
                    LargeRandomRequest::DecorationBounded(_) => Ok(LargeRandomDraw::Bounded(0)),
                    LargeRandomRequest::DecorationBoolean => Ok(LargeRandomDraw::Boolean(true)),
                    LargeRandomRequest::BridgeFillerBound { .. } => Ok(LargeRandomDraw::Bounded(0)),
                }
            },
            |_, _| Ok(()),
        )
        .expect("mesa combo rasterize");
    assert!(draw_step > 0);
    let names: BTreeSet<&str> = combo_w
        .block_writes
        .iter()
        .map(|w| block_name_of(assets, w.state_id))
        .collect();
    assert!(names.contains("minecraft:dark_oak_planks"));
    assert!(names.contains("minecraft:dark_oak_fence"));
    assert!(names.contains("minecraft:rail"));
    assert!(names.contains("minecraft:wall_torch"));
    assert!(names.contains("minecraft:cobweb"));
    assert!(names.contains("minecraft:spawner"));
    assert!(
        combo_w
            .chest_intents
            .iter()
            .any(|c| c.loot_table == "minecraft:chests/abandoned_mineshaft"),
        "corridor must emit abandoned_mineshaft loot intent"
    );
    assert!(
        combo_w
            .entity_intents
            .iter()
            .any(|e| e.entity_id == "minecraft:chest_minecart"),
        "corridor must emit chest_minecart entity intent"
    );
    assert!(
        combo_w
            .spawner_intents
            .iter()
            .any(|s| s.entity_id == "minecraft:cave_spider"),
        "spider corridor must emit cave_spider spawner intent"
    );

    // Verify Mesa ravine-bridge corridor fills dark_oak_log pillars down to solid stone below
    // when no ceiling sits directly above y=23 (so placeSupport does not place fences above).
    let pillar_piece = PlannedLargePiece::mineshaft_corridor(
        corr_bounds,
        1,
        LargeDirection::South,
        MineshaftType::Mesa,
        MineshaftCorridorSpec {
            has_rails: false,
            spider_corridor: false,
            spawner_placed: false,
            sections: 2,
        },
    )
    .expect("mesa corridor for downward pillar");
    let pillar_plan = LargeStructurePlacementPlan::from_selected_pieces(
        assets,
        "minecraft:mineshaft_mesa",
        vec![pillar_piece],
    )
    .expect("mesa pillar plan");
    let mut rng_p = WorldgenRandom::legacy(19);
    let pillar_w = pillar_plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: 0,
                chunk_z: 0,
                min_y: -64,
                height: 384,
            },
            |p| {
                let st = if p[1] <= 15 { stone } else { air };
                Ok(solid_terrain(
                    st,
                    false,
                    Some("minecraft:badlands"),
                    Some(80),
                ))
            },
            |req| draw_legacy_random(&mut rng_p, req),
            |_, _| Ok(()),
        )
        .expect("mesa pillar corridor");
    let pillar_names: BTreeSet<&str> = pillar_w
        .block_writes
        .iter()
        .map(|w| block_name_of(assets, w.state_id))
        .collect();
    assert!(pillar_names.contains("minecraft:dark_oak_planks"));
    assert!(
        pillar_names.contains("minecraft:dark_oak_log"),
        "ravine-bridging mesa corridor must fill dark_oak_log pillars down to cave floor"
    );

    // Verify iron_chain hangs up when floor is over deep air (>20 blocks) and solid stone is above
    let chain_piece = PlannedLargePiece::mineshaft_corridor(
        corr_bounds,
        1,
        LargeDirection::South,
        MineshaftType::Normal,
        MineshaftCorridorSpec {
            has_rails: false,
            spider_corridor: false,
            spawner_placed: false,
            sections: 2,
        },
    )
    .expect("normal corridor for chain");
    let chain_plan = LargeStructurePlacementPlan::from_selected_pieces(
        assets,
        "minecraft:mineshaft",
        vec![chain_piece],
    )
    .expect("chain plan");
    let mut rng_c = WorldgenRandom::legacy(7);
    let chain_w = chain_plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: 0,
                chunk_z: 0,
                min_y: -64,
                height: 384,
            },
            |p| {
                // Air below y=20 (all the way down), solid stone at y>=26
                let st = if p[1] >= 26 { stone } else { air };
                Ok(solid_terrain(st, false, Some("minecraft:plains"), Some(80)))
            },
            |req| draw_legacy_random(&mut rng_c, req),
            |_, _| Ok(()),
        )
        .expect("chain corridor");
    let chain_names: BTreeSet<&str> = chain_w
        .block_writes
        .iter()
        .map(|w| block_name_of(assets, w.state_id))
        .collect();
    assert!(chain_names.contains("minecraft:oak_planks"));
    assert!(chain_names.contains("minecraft:oak_fence"));
    assert!(
        chain_names.contains("minecraft:iron_chain"),
        "hanging corridor must use MC 26.3 minecraft:iron_chain"
    );

    // Blocking biome (deep_dark) and liquid shell must cancel placement cleanly (0 writes)
    let blocked_biome = chain_plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: 0,
                chunk_z: 0,
                min_y: -64,
                height: 384,
            },
            |_| {
                Ok(solid_terrain(
                    stone,
                    false,
                    Some("minecraft:deep_dark"),
                    Some(80),
                ))
            },
            |req| draw_legacy_random(&mut rng_c, req),
            |_, _| Ok(()),
        )
        .expect("deep_dark skip");
    assert!(blocked_biome.block_writes.is_empty());

    let blocked_liquid = chain_plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: 0,
                chunk_z: 0,
                min_y: -64,
                height: 384,
            },
            |_| {
                Ok(solid_terrain(
                    water,
                    true,
                    Some("minecraft:plains"),
                    Some(80),
                ))
            },
            |req| draw_legacy_random(&mut rng_c, req),
            |_, _| Ok(()),
        )
        .expect("liquid skip");
    assert!(blocked_liquid.block_writes.is_empty());
}

#[test]
fn ocean_monument_full_building_gold_core_elder_guardians_and_sponge_room() {
    let assets = pinned_assets();
    let water = state_id_of(assets, "minecraft:water");
    let gravel = state_id_of(assets, "minecraft:gravel");

    // Find a deterministic seed whose room graph contains a SimpleTop sponge room
    let mut chosen = None;
    for s in 0..64i64 {
        let topo = generate_ocean_monument_topology(424242 + s, 2, -4)
            .expect("monument topology must build cleanly");
        let has_sponge = topo
            .pieces
            .iter()
            .any(|p| matches!(p.kind, MonumentFittedRoom::SimpleTop));
        let plan = topo
            .into_placement_plan(assets)
            .expect("all 11 monument room types + building must plan cleanly");
        assert_eq!(plan.structure_id, "minecraft:monument");
        assert_eq!(plan.pieces[0].name, "OceanMonumentBuilding");
        assert_eq!(plan.pieces.len(), topo.pieces.len() + 1);
        if has_sponge {
            chosen = Some(plan);
            break;
        }
    }
    let plan = chosen.expect("monument must produce a SimpleTop sponge room within 64 seeds");

    let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
    let mut final_blocks: BTreeMap<[i32; 3], u32> = BTreeMap::new();
    let mut elder_guardians = 0usize;
    let mut rng = WorldgenRandom::legacy(8888);
    for cx in cx0..=cx1 {
        for cz in cz0..=cz1 {
            let w = plan
                .rasterize_chunk(
                    assets,
                    LargeRasterChunk {
                        chunk_x: cx,
                        chunk_z: cz,
                        min_y: -64,
                        height: 384,
                    },
                    |p| {
                        let (st, liq) = if p[1] <= 34 {
                            (gravel, false)
                        } else {
                            (water, true)
                        };
                        Ok(solid_terrain(st, liq, None, None))
                    },
                    |req| draw_legacy_random(&mut rng, req),
                    |_, _| Ok(()),
                )
                .expect("monument chunk rasterization");
            for b in &w.block_writes {
                let wp = [
                    cx * 16 + i32::from(b.local_x),
                    b.y,
                    cz * 16 + i32::from(b.local_z),
                ];
                final_blocks.insert(wp, b.state_id);
            }
            for e in &w.entity_intents {
                if e.entity_id == "minecraft:elder_guardian" {
                    assert!(e.heal_to_max);
                    elder_guardians += 1;
                }
            }
        }
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &sid in final_blocks.values() {
        let name = block_name_of(assets, sid);
        *counts.entry(name).or_insert(0) += 1;
    }
    assert_eq!(
        counts.get("minecraft:gold_block").copied().unwrap_or(0),
        8,
        "OceanMonument core must place exactly 8 gold blocks"
    );
    assert_eq!(
        elder_guardians, 3,
        "OceanMonument must emit exactly 3 Elder Guardian intents (2 wings + penthouse)"
    );
    assert!(
        counts.get("minecraft:wet_sponge").copied().unwrap_or(0) > 0,
        "OceanMonument SimpleTop room must place wet_sponge blocks"
    );
    assert!(counts.get("minecraft:prismarine").copied().unwrap_or(0) > 100);
    assert!(
        counts
            .get("minecraft:prismarine_bricks")
            .copied()
            .unwrap_or(0)
            > 100
    );
    assert!(
        counts
            .get("minecraft:dark_prismarine")
            .copied()
            .unwrap_or(0)
            > 10
    );
    assert!(counts.get("minecraft:sea_lantern").copied().unwrap_or(0) > 10);
    // Verify perimeter support columns descended below y=39 down to gravel floor (y=35)
    assert!(
        final_blocks
            .iter()
            .any(|(p, &sid)| p[1] == 35
                && block_name_of(assets, sid) == "minecraft:prismarine_bricks"),
        "MonumentBuilding perimeter pillars must fill down to ocean floor"
    );
}

#[test]
fn woodland_mansion_3_floor_placer_templates_and_data_markers() {
    let assets = pinned_assets();
    let air = state_id_of(assets, "minecraft:air");

    // Find a deterministic seed whose 3-floor MansionGrid has an active 3rd floor
    let mut chosen_plan = None;
    for seed_off in 0..16i64 {
        let world_seed = 263001 + seed_off;
        let mut probe = WorldgenRandom::legacy(0);
        probe.set_large_feature_seed(world_seed, -2, 3);
        let rot = [
            BlockRotation::None,
            BlockRotation::Clockwise90,
            BlockRotation::Clockwise180,
            BlockRotation::Counterclockwise90,
        ][probe.next_bounded(4).expect("rot draw") as usize];
        let topo =
            generate_woodland_mansion_topology(world_seed, -2, 3, rot).expect("mansion topology");
        let mut third_floor_house_cells = 0usize;
        for z in 0..11 {
            for x in 0..11 {
                if (1..=4).contains(&topo.third_floor_grid.get(x, z)) {
                    third_floor_house_cells += 1;
                }
            }
        }
        let plan = generate_woodland_mansion(assets, world_seed, -2, 3, 64)
            .expect("woodland mansion must generate and place cleanly");
        if third_floor_house_cells > 0 {
            chosen_plan = Some(plan);
            break;
        }
    }
    let plan = chosen_plan.expect("woodland mansion must produce an active 3rd floor");
    assert_eq!(plan.structure_id, "minecraft:mansion");
    assert!(
        plan.pieces.len() > 80,
        "full 3-floor mansion must emit >80 templates"
    );
    assert!(
        plan.pieces
            .iter()
            .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/entrance"))
    );
    assert!(
        plan.pieces
            .iter()
            .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/roof"))
    );
    assert!(
        plan.pieces.iter().any(
            |p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/corridor_floor")
        )
    );
    assert!(
        plan.pieces
            .iter()
            .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/small_wall")),
        "active 3rd floor mansion must emit small_wall pieces"
    );
    // Every emitted template must exist in pinned server.jar assets
    for piece in &plan.pieces {
        let tpl = piece
            .template_name
            .as_deref()
            .expect("mansion piece must carry template_name");
        assert!(
            assets.templates.contains_key(tpl),
            "emitted template {tpl} must exist in server.jar"
        );
    }

    // Rasterize all intersecting chunks and verify blocks, template intents, chests, and mob markers
    let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
    let mut total_blocks = 0usize;
    let mut total_templates = 0usize;
    let mut mansion_chests = 0usize;
    let mut seen_entities: BTreeSet<&'static str> = BTreeSet::new();
    let mut rng = WorldgenRandom::legacy(31415);
    for cx in cx0..=cx1 {
        for cz in cz0..=cz1 {
            let w = plan
                .rasterize_chunk(
                    assets,
                    LargeRasterChunk {
                        chunk_x: cx,
                        chunk_z: cz,
                        min_y: -64,
                        height: 384,
                    },
                    |_| Ok(solid_terrain(air, false, None, None)),
                    |req| draw_legacy_random(&mut rng, req),
                    |_, _| Ok(()),
                )
                .expect("mansion chunk rasterization");
            total_blocks += w.block_writes.len();
            total_templates += w.template_intents.len();
            for c in &w.chest_intents {
                assert_eq!(c.loot_table, "minecraft:chests/woodland_mansion");
                assert!(c.chest_state.is_some());
                mansion_chests += 1;
            }
            for e in &w.entity_intents {
                seen_entities.insert(e.entity_id);
            }
        }
    }
    assert!(
        total_blocks > 5_000,
        "mansion must write thousands of blocks"
    );
    assert!(total_templates > 80);
    assert!(
        seen_entities.contains("minecraft:vindicator"),
        "mansion must emit vindicator entity intents"
    );
    assert!(
        seen_entities.contains("minecraft:evoker"),
        "mansion must emit evoker entity intents"
    );
    // Verify direct allay + chest marker resolution on pinned official templates
    let find_marker_tpl = |pred: &dyn Fn(&str) -> bool| -> String {
        assets
            .templates
            .iter()
            .find(|(k, raw)| {
                k.starts_with("minecraft:woodland_mansion/")
                    && raw.blocks.iter().any(|b| {
                        b.block_entity
                            .as_ref()
                            .and_then(|n| n.get_str("metadata"))
                            .is_some_and(pred)
                    })
            })
            .map(|(k, _)| k.clone())
            .expect("pinned server.jar must contain matching woodland_mansion marker template")
    };
    let allay_tpl = find_marker_tpl(&|m| m == "Group of Allays");
    let chest_tpl = find_marker_tpl(&|m| m.starts_with("Chest"));
    let mut found_allay = false;
    let mut found_chest_marker = mansion_chests > 0;
    for tpl in [allay_tpl, chest_tpl] {
        let piece = PlannedLargePiece::mansion_template(
            assets,
            &tpl,
            TemplateTransform {
                origin: [0, 64, 0],
                pivot: [0; 3],
                mirror: BlockMirror::None,
                rotation: BlockRotation::Clockwise90,
            },
        )
        .expect("marker template piece");
        let single_plan = LargeStructurePlacementPlan::from_selected_pieces(
            assets,
            "minecraft:mansion",
            vec![piece],
        )
        .expect("marker single plan");
        let (acx0, acx1, acz0, acz1) = chunk_range_for_box(single_plan.bounding_box);
        for cx in acx0..=acx1 {
            for cz in acz0..=acz1 {
                let w = single_plan
                    .rasterize_chunk(
                        assets,
                        LargeRasterChunk {
                            chunk_x: cx,
                            chunk_z: cz,
                            min_y: -64,
                            height: 384,
                        },
                        |_| Ok(solid_terrain(air, false, None, None)),
                        |req| draw_legacy_random(&mut rng, req),
                        |_, _| Ok(()),
                    )
                    .expect("marker chunk");
                for e in &w.entity_intents {
                    if e.entity_id == "minecraft:allay" {
                        let count = e
                            .count
                            .resolve(|b| rng.next_bounded(b))
                            .expect("allay count");
                        assert!((1..=3).contains(&count));
                        found_allay = true;
                    }
                }
                for c in &w.chest_intents {
                    assert_eq!(c.loot_table, "minecraft:chests/woodland_mansion");
                    assert!(c.chest_state.is_some());
                    found_chest_marker = true;
                }
            }
        }
    }
    assert!(
        found_allay,
        "allay template must emit Group of Allays entity intent"
    );
    assert!(
        found_chest_marker,
        "mansion chest marker must emit minecraft:chests/woodland_mansion intent"
    );
}

#[test]
fn chunk_clipping_and_negative_oob_guards() {
    let assets = pinned_assets();
    let stone = state_id_of(assets, "minecraft:stone");

    // Negative chunk coordinates (-5, -7) with negative min_y = -64
    let plan =
        generate_nether_fortress(assets, 99999, -5, -7).expect("negative-coord fortress plan");
    let (_, cx1, _, cz1) = chunk_range_for_box(plan.bounding_box);
    let (target_cx, _, target_cz, _) = chunk_range_for_box(plan.pieces[0].bounds);
    assert!(target_cx < 0 && target_cz < 0);
    let mut rng = WorldgenRandom::legacy(123);
    let writes = plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: target_cx,
                chunk_z: target_cz,
                min_y: -64,
                height: 384,
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
            |_, _| Ok(()),
        )
        .expect("negative chunk rasterize");
    assert!(!writes.block_writes.is_empty());
    for b in &writes.block_writes {
        assert!(b.local_x < 16 && b.local_z < 16);
        assert!((-64..320).contains(&b.y));
    }
    let clip_x0 = target_cx * 16;
    let clip_z0 = target_cz * 16;
    for c in &writes.chest_intents {
        assert!((clip_x0..clip_x0 + 16).contains(&c.pos[0]));
        assert!((clip_z0..clip_z0 + 16).contains(&c.pos[2]));
    }
    for s in &writes.spawner_intents {
        assert!((clip_x0..clip_x0 + 16).contains(&s.pos[0]));
        assert!((clip_z0..clip_z0 + 16).contains(&s.pos[2]));
    }

    // Far disjoint chunk produces zero writes and zero intents
    let empty = plan
        .rasterize_chunk(
            assets,
            LargeRasterChunk {
                chunk_x: cx1 + 50,
                chunk_z: cz1 + 50,
                min_y: -64,
                height: 384,
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
            |_, _| Ok(()),
        )
        .expect("disjoint chunk");
    assert!(empty.block_writes.is_empty());
    assert!(empty.chest_intents.is_empty());
    assert!(empty.spawner_intents.is_empty());
    assert!(empty.entity_intents.is_empty());

    // Fail-closed invalid bounds/height/overflow/index guards
    assert!(
        plan.rasterize_piece_chunk(
            assets,
            plan.pieces.len(),
            LargeRasterChunk {
                chunk_x: target_cx,
                chunk_z: target_cz,
                min_y: -64,
                height: 384
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
        )
        .is_err()
    );
    assert!(
        plan.rasterize_piece_chunk(
            assets,
            0,
            LargeRasterChunk {
                chunk_x: target_cx,
                chunk_z: target_cz,
                min_y: -64,
                height: 0
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
        )
        .is_err()
    );
    assert!(
        plan.rasterize_piece_chunk(
            assets,
            0,
            LargeRasterChunk {
                chunk_x: i32::MAX,
                chunk_z: 0,
                min_y: -64,
                height: 384
            },
            |_| Ok(solid_terrain(stone, false, None, None)),
            |req| draw_legacy_random(&mut rng, req),
        )
        .is_err()
    );

    // LargeChestIntent::stamp_created_chest identity & non-empty guards
    let mut intent = LargeChestIntent {
        pos: [-12, 50, -34],
        loot_table: "minecraft:chests/stronghold_library",
        loot_seed: None,
        chest_state: None,
        clears_needed_flag: false,
    };
    let mut bad_nbt = NbtCompound::new();
    bad_nbt.insert("id", NbtTag::String("minecraft:barrel".to_owned()));
    assert!(intent.stamp_created_chest(&mut bad_nbt, || Ok(42)).is_err());
    let mut good_nbt = NbtCompound::new();
    good_nbt.insert("id", NbtTag::String("minecraft:chest".to_owned()));
    good_nbt.insert("x", NbtTag::Int(-12));
    good_nbt.insert("y", NbtTag::Int(50));
    good_nbt.insert("z", NbtTag::Int(-34));
    intent
        .stamp_created_chest(&mut good_nbt, || Ok(987654))
        .expect("valid chest stamp");
    assert_eq!(intent.loot_seed, Some(987654));
    assert_eq!(
        good_nbt.get_str("LootTable"),
        Some("minecraft:chests/stronghold_library")
    );
    assert_eq!(good_nbt.get_long("LootTableSeed"), Some(987654));
    // Second stamp on already-seeded chest fails closed
    assert!(
        intent
            .stamp_created_chest(&mut good_nbt, || Ok(111))
            .is_err()
    );
}
