use super::*;
use crate::block_props::{BlockMirror, BlockRotation, block_meta};
use crate::worldgen::WorldgenAssets;
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use std::collections::{BTreeMap, BTreeSet};

use crate::worldgen::{
    CompiledDensityGraph, DimensionMaterialPoint, DimensionMaterialProgram, OverworldGenerator,
    PoolElement, PoolProjection, ProcessorBinding, ProcessorList, ProcessorNode,
    StructurePlacement,
};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn resolve_generated_dir() -> PathBuf {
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
    }
    panic!(
        "pinned MC 26.3 generated/server.jar and generated/reports/blocks.json not found from {}",
        root.display()
    );
}

fn pinned_assets() -> &'static WorldgenAssets {
    static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let gen_dir = resolve_generated_dir();
        WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
    })
}

fn overworld_seed_12345() -> &'static OverworldGenerator<'static> {
    static OVERWORLD: OnceLock<OverworldGenerator<'static>> = OnceLock::new();
    OVERWORLD.get_or_init(|| {
        OverworldGenerator::new(pinned_assets(), 12345)
            .expect("OverworldGenerator(12345) must initialize")
    })
}

fn canonical_biomes_sha256(chunk: &crate::anvil::DecodedChunk) -> String {
    let mut hasher = Sha256::new();
    for sec in &chunk.sections {
        for by in 0..4 {
            for bz in 0..4 {
                for bx in 0..4 {
                    hasher.update(sec.biomes.get_biome(bx, by, bz).as_bytes());
                    hasher.update(b"\n");
                }
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

fn count_non_air_blocks(chunk: &crate::anvil::DecodedChunk) -> usize {
    let mut count = 0usize;
    for lx in 0..16 {
        for lz in 0..16 {
            for y in crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE {
                if !block_meta(chunk.get_block(lx, y, lz)).is_air() {
                    count += 1;
                }
            }
        }
    }
    count
}

fn block_name_at<'a>(
    assets: &'a WorldgenAssets,
    chunk: &crate::anvil::DecodedChunk,
    lx: usize,
    y: i32,
    lz: usize,
) -> &'a str {
    let state = chunk.get_block(lx, y, lz);
    assets
        .transforms
        .describe(state)
        .expect("chunk block state must exist in official registry")
        .name
        .as_str()
}

fn golden_has_strata_run(
    golden_chunk: &serde_json::Value,
    col_key: &str,
    block: &str,
    y_from: i32,
    y_to: i32,
) -> bool {
    golden_chunk["sample_columns"][col_key]["rle_strata"]
        .as_array()
        .expect("golden sample column must contain rle_strata array")
        .iter()
        .any(|entry| {
            entry["block"].as_str() == Some(block)
                && entry["y_from"].as_i64() == Some(i64::from(y_from))
                && entry["y_to"].as_i64() == Some(i64::from(y_to))
        })
}

/// Independent vanilla Java `RandomSpreadStructurePlacement.getPotentialStructureChunk`
/// using 48-bit Java `Random` (`LegacyRandomSource`) and `setLargeFeatureWithSalt`.
fn vanilla_random_spread_chunk(
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: &str,
    world_seed: i64,
    region_x: i32,
    region_z: i32,
) -> [i32; 2] {
    let salted = i64::from(region_x)
        .wrapping_mul(341_873_128_712)
        .wrapping_add(i64::from(region_z).wrapping_mul(132_897_987_541))
        .wrapping_add(world_seed)
        .wrapping_add(i64::from(salt));
    let mut lcg = ((salted as u64) ^ 0x5DEECE66D) & ((1u64 << 48) - 1);
    let mut next_int = |bound: i32| -> i32 {
        assert!(bound > 0);
        if bound & (bound - 1) == 0 {
            lcg = lcg.wrapping_mul(0x5DEECE66D).wrapping_add(11) & ((1u64 << 48) - 1);
            let bits = (lcg >> 17) as i64;
            return ((i64::from(bound) * bits) >> 31) as i32;
        }
        loop {
            lcg = lcg.wrapping_mul(0x5DEECE66D).wrapping_add(11) & ((1u64 << 48) - 1);
            let bits = (lcg >> 17) as i32;
            let val = bits % bound;
            if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                return val;
            }
        }
    };
    let bound = spacing - separation;
    let (dx, dz) = match spread_type {
        "linear" => (next_int(bound), next_int(bound)),
        "triangular" => (
            (next_int(bound) + next_int(bound)) / 2,
            (next_int(bound) + next_int(bound)) / 2,
        ),
        other => panic!("unexpected spread type {other}"),
    };
    [
        region_x.wrapping_mul(spacing).wrapping_add(dx),
        region_z.wrapping_mul(spacing).wrapping_add(dz),
    ]
}

#[test]
fn p1_carvers_seed_12345_matches_mc263_golden_oracle_and_column_ranges() {
    let assets = pinned_assets();
    let generator = overworld_seed_12345();
    let golden: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../verify/mc263-oracle/golden/server_oracle_golden.json"
    ))
    .expect("server_oracle_golden.json must parse");
    assert_eq!(golden["level_seed"].as_i64(), Some(12345));
    let golden_chunks = golden["chunks_r_0_0_mca"]
        .as_object()
        .expect("chunks_r_0_0_mca must be an object");

    let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;
    let mut carved_chunks = BTreeMap::new();

    for (cx, cz, key) in [(0, 0, "0,0"), (1, 0, "1,0"), (0, 1, "0,1")] {
        let g = &golden_chunks[key];
        let uncarved = generator
            .generate_chunk(cx, cz)
            .expect("uncarved generate_chunk must succeed");
        let carved = generator
            .generate_chunk_carved(cx, cz, None)
            .expect("generate_chunk_carved must succeed");
        let mask = generate_overworld_carving_mask(generator, cx, cz)
            .expect("overworld carving mask must succeed");
        assert!(
            mask.count() > 0,
            "chunk ({cx},{cz}) must have carved mask cells"
        );

        // 1. Exact canonical 3D biomes SHA-256 against MC 26.3 golden oracle.
        let expected_biomes_sha = g["canonical_biomes_sha256"]
            .as_str()
            .expect("golden canonical_biomes_sha256 string");
        assert_eq!(
            canonical_biomes_sha256(&carved.chunk),
            expected_biomes_sha,
            "carved chunk ({cx},{cz}) canonical_biomes_sha256 mismatch"
        );

        // 2. Exact bedrock_by_y distribution for y = -64..=-60 (uncarvable floor).
        for wy in -64..=-60 {
            let mut count = 0usize;
            for lx in 0..16 {
                for lz in 0..16 {
                    if carved.chunk.get_block(lx, wy, lz) == bedrock_id {
                        count += 1;
                    }
                }
            }
            let expected = g["bedrock_by_y"][wy.to_string()]
                .as_u64()
                .expect("golden bedrock_by_y entry") as usize;
            assert_eq!(
                count, expected,
                "carved chunk ({cx},{cz}) y={wy} bedrock count mismatch"
            );
        }

        // 3. Carved non-air count must be strictly closer to golden than uncarved.
        let golden_non_air = g["non_air_blocks"].as_u64().expect("golden non_air_blocks") as usize;
        let uncarved_non_air = count_non_air_blocks(&uncarved);
        let carved_non_air = count_non_air_blocks(&carved.chunk);
        assert!(
            carved_non_air < uncarved_non_air,
            "chunk ({cx},{cz}) carved non-air ({carved_non_air}) must be less than uncarved ({uncarved_non_air})"
        );
        assert!(
            carved_non_air.abs_diff(golden_non_air) < uncarved_non_air.abs_diff(golden_non_air),
            "chunk ({cx},{cz}) carved non-air ({carved_non_air}) must be strictly closer to golden ({golden_non_air}) than uncarved ({uncarved_non_air})"
        );

        carved_chunks.insert((cx, cz), carved.chunk);
    }

    // 4. Bit-exact carved cavity & flooded aquifer column ranges vs MC 26.3 golden oracle:
    // Chunk (0,0) col(8,8): carved air y=-29..=-27 and y=-15..=-14.
    let c00 = &carved_chunks[&(0, 0)];
    let g00 = &golden_chunks["0,0"];
    assert!(golden_has_strata_run(g00, "8,8", "minecraft:air", -29, -27));
    assert!(golden_has_strata_run(g00, "8,8", "minecraft:air", -15, -14));
    for y in -29..=-27 {
        assert_eq!(
            block_name_at(assets, c00, 8, y, 8),
            "minecraft:air",
            "(0,0) col(8,8) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c00, 8, -30, 8), "minecraft:air");
    assert_ne!(block_name_at(assets, c00, 8, -26, 8), "minecraft:air");
    for y in -15..=-14 {
        assert_eq!(
            block_name_at(assets, c00, 8, y, 8),
            "minecraft:air",
            "(0,0) col(8,8) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c00, 8, -16, 8), "minecraft:air");
    assert_ne!(block_name_at(assets, c00, 8, -13, 8), "minecraft:air");
    // Chunk (0,0) col(0,0): carved cave y=-10..=-6 (y=-10 receives P2 lush grass) and aquifer -2..=7.
    assert!(golden_has_strata_run(g00, "0,0", "minecraft:air", -9, -6));
    assert!(golden_has_strata_run(g00, "0,0", "minecraft:water", -2, 7));
    for y in -10..=-6 {
        assert_eq!(
            block_name_at(assets, c00, 0, y, 0),
            "minecraft:air",
            "(0,0) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c00, 0, -11, 0), "minecraft:air");
    assert_ne!(block_name_at(assets, c00, 0, -5, 0), "minecraft:air");
    for y in -2..=7 {
        assert_eq!(
            block_name_at(assets, c00, 0, y, 0),
            "minecraft:water",
            "(0,0) col(0,0) y={y}"
        );
    }

    // Chunk (1,0) col(0,0): cave y=-28..=-26 and flooded aquifer y=-2..=23.
    let c10 = &carved_chunks[&(1, 0)];
    let g10 = &golden_chunks["1,0"];
    assert!(golden_has_strata_run(g10, "0,0", "minecraft:air", -28, -26));
    assert!(golden_has_strata_run(g10, "0,0", "minecraft:water", -2, 7));
    assert!(golden_has_strata_run(g10, "0,0", "minecraft:water", 13, 23));
    for y in -28..=-26 {
        assert_eq!(
            block_name_at(assets, c10, 0, y, 0),
            "minecraft:air",
            "(1,0) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c10, 0, -29, 0), "minecraft:air");
    assert_ne!(block_name_at(assets, c10, 0, -25, 0), "minecraft:air");
    for y in -2..=23 {
        assert_eq!(
            block_name_at(assets, c10, 0, y, 0),
            "minecraft:water",
            "(1,0) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c10, 0, -3, 0), "minecraft:water");
    assert_ne!(block_name_at(assets, c10, 0, 24, 0), "minecraft:water");

    // Chunk (0,1) col(0,0): caves y=-46..=-45 and y=-18..=-16, flooded aquifer y=15..=29.
    let c01 = &carved_chunks[&(0, 1)];
    let g01 = &golden_chunks["0,1"];
    assert!(golden_has_strata_run(g01, "0,0", "minecraft:air", -46, -45));
    assert!(golden_has_strata_run(g01, "0,0", "minecraft:air", -18, -16));
    assert!(golden_has_strata_run(g01, "0,0", "minecraft:water", 15, 29));
    for y in -46..=-45 {
        assert_eq!(
            block_name_at(assets, c01, 0, y, 0),
            "minecraft:air",
            "(0,1) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c01, 0, -47, 0), "minecraft:air");
    assert_ne!(block_name_at(assets, c01, 0, -44, 0), "minecraft:air");
    for y in -18..=-16 {
        assert_eq!(
            block_name_at(assets, c01, 0, y, 0),
            "minecraft:air",
            "(0,1) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c01, 0, -19, 0), "minecraft:air");
    assert_ne!(block_name_at(assets, c01, 0, -15, 0), "minecraft:air");
    for y in 15..=29 {
        assert_eq!(
            block_name_at(assets, c01, 0, y, 0),
            "minecraft:water",
            "(0,1) col(0,0) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c01, 0, 14, 0), "minecraft:water");
    assert_ne!(block_name_at(assets, c01, 0, 30, 0), "minecraft:water");

    // Chunk (0,1) col(8,8): cave y=-51..=-48 (y=-51 receives P2 lush grass) and aquifer y=3..=6.
    assert!(golden_has_strata_run(g01, "8,8", "minecraft:air", -50, -48));
    assert!(golden_has_strata_run(g01, "8,8", "minecraft:water", 3, 6));
    for y in -51..=-48 {
        assert_eq!(
            block_name_at(assets, c01, 8, y, 8),
            "minecraft:air",
            "(0,1) col(8,8) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c01, 8, -52, 8), "minecraft:air");
    assert_ne!(block_name_at(assets, c01, 8, -47, 8), "minecraft:air");
    for y in 3..=6 {
        assert_eq!(
            block_name_at(assets, c01, 8, y, 8),
            "minecraft:water",
            "(0,1) col(8,8) y={y}"
        );
    }
    assert_ne!(block_name_at(assets, c01, 8, 2, 8), "minecraft:water");
    assert_ne!(block_name_at(assets, c01, 8, 7, 8), "minecraft:water");
}

#[test]
fn p1_tags_carvers_structure_sets_and_128_stronghold_rings() {
    let assets = pinned_assets();
    let generator = overworld_seed_12345();

    assert_eq!(assets.block_tags.len(), 300);
    let uncarvable = assets
        .block_tags
        .get("minecraft:uncarvable")
        .expect("minecraft:uncarvable block tag must be resolved");
    assert_eq!(
        uncarvable,
        &BTreeSet::from(["minecraft:bedrock".to_owned()])
    );

    assert_eq!(assets.biome_tags.len(), 86);
    assert!(
        assets
            .biome_tags
            .contains_key("minecraft:stronghold_biased_to")
    );

    assert_eq!(assets.carvers.len(), 4);
    let carver_ids: BTreeSet<&str> = assets.carvers.keys().map(String::as_str).collect();
    assert_eq!(
        carver_ids,
        BTreeSet::from([
            "minecraft:canyon",
            "minecraft:cave",
            "minecraft:cave_extra_underground",
            "minecraft:nether_cave",
        ])
    );

    assert_eq!(assets.structure_sets.len(), 21);
    assert_eq!(assets.pools.len(), 245);
    assert_eq!(assets.processors.len(), 40);

    let rings = concentric_ring_placements(generator, "minecraft:strongholds")
        .expect("stronghold concentric rings must resolve");
    assert_eq!(rings.len(), 128);
    assert_eq!(rings[0].chosen_chunk, [-105, 124]);
    assert_eq!(rings[1].chosen_chunk, [-35, -103]);
    assert_eq!(rings[2].chosen_chunk, [110, 23]);

    // Fail closed on non-ring structure set and unknown structure set.
    assert!(concentric_ring_placements(generator, "minecraft:villages").is_err());
    assert!(concentric_ring_placements(generator, "minecraft:nonexistent_set").is_err());
}

#[test]
fn worldgen_place_template_palette_and_integrity_pinned() {
    let assets = pinned_assets();
    let id = "minecraft:shipwreck/sideways_backhalf";
    let source = assets.templates.get(id).expect("pinned shipwreck");
    assert_eq!(source.palettes.len(), 8);
    assert_eq!(source.blocks.len(), 381);
    let transform = TemplateTransform {
        origin: [0, 0, 0],
        pivot: [0; 3],
        rotation: BlockRotation::None,
        mirror: BlockMirror::None,
    };
    // Independent offline NBT decode of the pinned shipwreck, official
    // blocks.json + physics bits, and 48-bit Java stream / nextInt(8)
    // then nextFloat per native Y,X,Z category order (seed 12345).
    let expected = [
        (64, 18, [5, 2, 10]),
        (91, 18, [5, 3, 11]),
        (112, 18, [1, 4, 12]),
        (125, 18, [5, 4, 9]),
        (165, 18, [4, 5, 5]),
        (174, 18, [5, 5, 12]),
        (175, 18, [5, 5, 13]),
        (201, 18, [4, 6, 6]),
        (224, 18, [3, 7, 8]),
        (243, 21, [2, 8, 9]),
        (257, 13948, [4, 0, 1]),
        (271, 11669, [3, 1, 7]),
        (372, 13958, [3, 8, 11]),
        (375, 13958, [4, 8, 8]),
    ];
    let (palette, blocks) = prepare_command_template_blocks(assets, id, transform, 0.03, 12345)
        .expect("selected NBT-free subset");
    assert_eq!(palette, 2);
    assert_eq!(
        blocks
            .iter()
            .map(|b| (b.original_index, b.state, b.position))
            .collect::<Vec<_>>(),
        expected
    );
    let again = prepare_command_template_blocks(assets, id, transform, 0.03, 12345).unwrap();
    assert_eq!(again, (palette, blocks));
    // The independent stream for seed 2 at the same integrity retains
    // one NBT block. Do not silently drop that block's native payload.
    assert!(
        prepare_command_template_blocks(assets, id, transform, 0.03, 2)
            .unwrap_err()
            .to_string()
            .contains("NBT publication")
    );
    assert!(prepare_command_template_blocks(assets, id, transform, 1.0, 12345).is_err());
    assert!(prepare_command_template_blocks(assets, id, transform, f32::NAN, 12345).is_err());
}

#[test]
fn worldgen_specialized_locate_ring_order_first_hit() {
    let generator = overworld_seed_12345();
    let mut observed = Vec::new();
    let no_hit = search_structure_ring::<[i32; 2]>(1, |x, z| {
        observed.push([x, z]);
        Ok(None)
    })
    .unwrap();
    assert_eq!(no_hit, None);
    assert_eq!(
        observed,
        vec![
            [-1, -1],
            [-1, 0],
            [-1, 1],
            [0, -1],
            [0, 1],
            [1, -1],
            [1, 0],
            [1, 1]
        ]
    );
    // Actual pinned Java 26.3 RCON golden for seed 12345, not an
    // arbitrary fabricated structure start or an estimated biome result.
    let oracle: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../verify/mc263-oracle/golden/server_oracle_golden.json"
    ))
    .unwrap();
    assert!(
        oracle["rcon_probes"]["locate_structure_village_plains_from_origin"]
            .as_str()
            .unwrap()
            .contains("[160, ~, 880]")
    );
    let hit_start = std::time::Instant::now();
    let hit =
        locate_overworld_structure_position(generator, "minecraft:village_plains", [0, 0], 128)
            .unwrap();
    let hit_ms = hit_start.elapsed().as_millis();
    assert_eq!(hit, Some([160, 0, 880]));
    let miss_start = std::time::Instant::now();
    let miss =
        locate_overworld_structure_position(generator, "minecraft:village_plains", [0, 0], 0)
            .unwrap();
    let miss_ms = miss_start.elapsed().as_millis();
    assert_eq!(miss, None);
    let absent_start = std::time::Instant::now();
    let absent =
        locate_overworld_structure_position(generator, "minecraft:end_city", [0, 0], 1024).unwrap();
    let absent_ms = absent_start.elapsed().as_millis();
    assert_eq!(absent, None);
    eprintln!(
        "W8_LOCATE_HIT_MS={hit_ms} HIT={hit:?} LOCAL_MISS_MS={miss_ms} DIMENSION_MISS_MS={absent_ms}"
    );
}

#[test]
fn worldgen_place_jigsaw_command_real_pool_bounds() {
    let generator = overworld_seed_12345();
    // Actual pool trial_chambers/entrance: three rigid single/no-op
    // displays, seed12345 chunk(0,0) selects display_2 under Java
    // nextInt(4) rotation=clockwise90 then nextInt(3)=1.
    let pool = "minecraft:trial_chambers/entrance";
    let target = "minecraft:display";
    let origin = [0, 64, 0];
    let plan = plan_overworld_command_jigsaw(generator, pool, target, origin, 1, 2048)
        .expect("pinned static display piece");
    assert_eq!(P1Box::min(&plan.bounds), [-5, 63, 0]);
    assert_eq!(plan.bounds.max_inclusive(), [0, 70, 5]);
    assert_eq!(plan.blocks.len(), 288);
    assert!(
        plan.blocks
            .iter()
            .all(|b| b.nbt.is_none() && plan.bounds.contains(b.position))
    );
    assert!(
        plan.blocks
            .iter()
            .any(|b| b.position == [0, 63, 0] && b.state == 31146)
    );
    assert!(plan.keep_liquids);
    assert!(
        plan_overworld_command_jigsaw(generator, pool, target, origin, 1, 287)
            .unwrap_err()
            .to_string()
            .contains("budget")
    );
    assert!(plan_overworld_command_jigsaw(generator, pool, target, origin, 0, 2048).is_err());
    assert!(
        plan_overworld_command_jigsaw(
            generator,
            pool,
            "minecraft:not_a_real_connector",
            origin,
            1,
            2048
        )
        .is_err()
    );
    assert!(
        plan_overworld_command_structure(generator, "minecraft:buried_treasure", [0, 0], 2048)
            .unwrap_err()
            .to_string()
            .contains("native sidecar/processor owner")
    );
}

#[test]
fn s12k_command_jigsaw_enforces_official_128_max_distance() {
    let generator = overworld_seed_12345();
    let pool = "minecraft:trial_chambers/entrance";
    let target = "minecraft:display";
    // Same real official display start as the prior command regression,
    // but away from both world-height limits so both vertical faces exist.
    let start = [0, 128, 0];
    let mut config = overworld_command_jigsaw_config(generator, pool, target, start, 20, 2048)
        .expect("real pinned command context");
    assert_eq!(
        (config.distance_x, config.distance_y),
        (128, 128),
        "MC 26.3 generateJigsaw uses MaxDistance(128), not 229"
    );
    let root = select_jigsaw_root(generator, &mut config)
        .unwrap()
        .expect("real pinned root");
    let center = root.generation_point;
    let outer = config.outer_bounds(center).unwrap();
    assert_eq!(P1Box::min(&outer), center.map(|coord| coord - 128));
    assert_eq!(outer.max_inclusive(), center.map(|coord| coord + 128));

    // Observe the public production command plan for the actual pool.
    let plan = plan_overworld_command_jigsaw(generator, pool, target, start, 20, 2048)
        .expect("real command plan");
    assert_eq!(plan.bounds, root.piece.bounds);
    assert_eq!(plan.blocks.len(), 288);
    assert!(
        plan.blocks
            .iter()
            .all(|block| outer.contains(block.position))
    );

    // Translate the actual selected piece's geometry to each of the six
    // outer faces. These are explicit collision boundary probes, not
    // claimed naturally generated child pieces. The same collision owner
    // used by plan_jigsaw_pieces admits the face-aligned bounding box
    // and rejects moving it one block beyond either horizontal/vertical face.
    for axis in 0..3 {
        for side in [-1, 1] {
            let mut shift = [0; 3];
            shift[axis] = if side < 0 {
                center[axis] - 128 - P1Box::min(&root.piece.bounds)[axis]
            } else {
                center[axis] + 128 - root.piece.bounds.max_inclusive()[axis]
            };
            let boundary = move_box(root.piece.bounds, shift).unwrap();
            shift[axis] += side;
            let beyond = move_box(root.piece.bounds, shift).unwrap();
            let mut forest = JigsawCollisionForest::new(outer, root.piece.bounds).unwrap();
            assert_eq!(
                forest
                    .reserve_child(0, P1Box::min(&beyond), beyond)
                    .unwrap(),
                None,
                "axis {axis}, side {side}: candidate beyond 128 must be rejected"
            );
            assert_eq!(forest.piece_count(), 1);
            assert_eq!(
                forest
                    .reserve_child(0, P1Box::min(&boundary), boundary)
                    .unwrap(),
                Some(1),
                "axis {axis}, side {side}: candidate exactly within 128 must fit"
            );
        }
    }

    // The same production bounds clip vertical limits near actual world edges.
    let near_bottom = config
        .outer_bounds([center[0], crate::types::MIN_Y, center[2]])
        .unwrap();
    assert_eq!(P1Box::min(&near_bottom)[1], crate::types::MIN_Y);
    let near_top = config
        .outer_bounds([center[0], crate::types::MAX_Y_EXCLUSIVE - 1, center[2]])
        .unwrap();
    assert_eq!(near_top.max_exclusive()[1], crate::types::MAX_Y_EXCLUSIVE);
}

#[test]
fn worldgen_specialized_locate_official_generation_point_and_offset() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    // The pinned origin region is ocean. Verify the actual selected
    // specialized shipwreck against its official set, generation point,
    // ocean-floor biome and native selected template authority.
    let start = std::time::Instant::now();
    let [x, y, z] =
        locate_overworld_structure_position(generator, "minecraft:shipwreck", [0, 0], 64)
            .unwrap()
            .expect("pinned ocean shipwreck locate hit");
    let elapsed = start.elapsed().as_millis();
    assert_eq!(y, 0);
    assert_eq!((x.rem_euclid(16), z.rem_euclid(16)), (0, 0));
    let (cx, cz) = (x.div_euclid(16), z.div_euclid(16));
    assert!(
        is_random_spread_structure_chunk(assets, "minecraft:shipwrecks", generator.seed(), cx, cz)
            .unwrap()
    );
    let occupied = generator.base_ocean_floor_y(x + 8, z + 8).unwrap() - 1;
    let def = &assets.structures["minecraft:shipwreck"];
    let valid = resolved_biome_ids(assets, &def.biomes).unwrap();
    assert!(
        valid.contains(
            generator
                .sample_biome(
                    (x + 8).div_euclid(4),
                    occupied.div_euclid(4),
                    (z + 8).div_euclid(4)
                )
                .unwrap()
        )
    );
    crate::worldgen_dims_structures::ShipwreckStart::selected_start(
        assets,
        generator.seed(),
        cx,
        cz,
        false,
    )
    .unwrap();
    assert_eq!(
        placement_locate_offset(&assets.structure_sets["minecraft:buried_treasures"].placement)
            .unwrap(),
        [9, 0, 9]
    );
    assert_eq!(
        placement_locate_offset(&assets.structure_sets["minecraft:shipwrecks"].placement).unwrap(),
        [0, 0, 0]
    );
    assert!(
        locate_overworld_structure_position(
            generator,
            "minecraft:not_an_official_structure",
            [0, 0],
            1
        )
        .is_err()
    );
    eprintln!(
        "W8_SPECIALIZED_SHIPWRECK_HIT_MS={elapsed} LOCATE=[{x},{y},{z}] OCEAN_FLOOR={occupied}"
    );
}

#[test]
fn p1_jigsaw_planner_determinism_chunk_clips_and_vanilla_placement_math() {
    let assets = pinned_assets();
    let generator = overworld_seed_12345();

    // Cross-check official minecraft:villages placement math against MC 26.3 golden
    // `/locate structure minecraft:village_plains` => `[160, ~, 880]` => chunk `[10, 55]`.
    let golden: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../verify/mc263-oracle/golden/server_oracle_golden.json"
    ))
    .expect("server_oracle_golden.json must parse");
    let locate_str = golden["rcon_probes"]["locate_structure_village_plains_from_origin"]
        .as_str()
        .expect("golden village_plains locate probe");
    assert!(
        locate_str.contains("[160, ~, 880]"),
        "unexpected golden village locate string: {locate_str}"
    );

    let villages_set = assets
        .structure_sets
        .get("minecraft:villages")
        .expect("minecraft:villages structure_set must exist");
    let StructurePlacement::RandomSpread {
        spacing,
        separation,
        salt,
        extras,
    } = &villages_set.placement
    else {
        panic!("minecraft:villages must use RandomSpread placement");
    };
    let spread_type = extras
        .get("spread_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("linear");

    // Derive the exact region (0, 1) village candidate via independent vanilla LCG math.
    let target_cx = 160i32.div_euclid(16);
    let target_cz = 880i32.div_euclid(16);
    let region_x = target_cx.div_euclid(*spacing);
    let region_z = target_cz.div_euclid(*spacing);
    let expected_chunk = vanilla_random_spread_chunk(
        *spacing,
        *separation,
        *salt,
        spread_type,
        12345,
        region_x,
        region_z,
    );
    assert_eq!(expected_chunk, [target_cx, target_cz]);
    assert_eq!(
        random_spread_candidate(&villages_set.placement, 12345, target_cx, target_cz)
            .expect("random_spread_candidate must succeed"),
        expected_chunk
    );
    assert!(
            is_random_spread_structure_chunk(
                assets,
                "minecraft:villages",
                12345,
                target_cx,
                target_cz,
            )
            .expect("is_random_spread_structure_chunk must succeed")
        );

    // Run StructurePlanner::plan_chunk_structures twice from fresh planners (and a cached repeat)
    // to prove full determinism without relying on cache hits.
    let mut planner_a = StructurePlanner::new(generator);
    let plan_a = planner_a
        .plan_chunk_structures(12345, target_cx, target_cz)
        .expect("first plan_chunk_structures must succeed");
    let plan_a_cached = planner_a
        .plan_chunk_structures(12345, target_cx, target_cz)
        .expect("cached plan_chunk_structures must succeed");

    let mut planner_b = StructurePlanner::new(generator);
    let plan_b = planner_b
        .plan_chunk_structures(12345, target_cx, target_cz)
        .expect("second fresh plan_chunk_structures must succeed");

    // Snapshot comparable deterministic signatures across all runs.
    let plan_signature = |plan: &JigsawChunkPlan| {
        let starts: Vec<_> = plan
            .starts
            .iter()
            .map(|s| {
                let pieces: Vec<_> = s
                    .pieces
                    .iter()
                    .map(|p| {
                        (
                            p.bounds,
                            p.transform.origin,
                            p.transform.rotation,
                            p.ground_level_delta,
                            p.depth,
                            p.junctions.len(),
                        )
                    })
                    .collect();
                (
                    s.structure.clone(),
                    s.source_chunk,
                    s.generation_point,
                    s.actual_bounds,
                    s.reference_bounds,
                    s.adaptation,
                    s.keep_liquids,
                    pieces,
                )
            })
            .collect();
        (
            plan.seed,
            plan.target,
            starts,
            plan.references.clone(),
            plan.clips.clone(),
            plan.unresolved_non_jigsaw.clone(),
        )
    };
    assert_eq!(plan_signature(&plan_a), plan_signature(&plan_b));
    assert_eq!(plan_signature(&plan_a), plan_signature(&plan_a_cached));

    // Verify the real minecraft:village_plains start was planned at the exact vanilla chunk.
    let village_start = plan_a
        .starts
        .iter()
        .find(|s| s.source_chunk == expected_chunk && s.structure == "minecraft:village_plains")
        .expect("planned chunk must contain real minecraft:village_plains start at [10, 55]");
    assert!(
        village_start.pieces.len() > 1,
        "village_plains Jigsaw BFS must expand beyond root piece (got {})",
        village_start.pieces.len()
    );
    for piece in &village_start.pieces {
        assert!(
            village_start
                .actual_bounds
                .contains(P1Box::min(&piece.bounds))
        );
        assert!(
            village_start
                .actual_bounds
                .contains(piece.bounds.max_inclusive())
        );
    }
    assert!(
        village_start
            .reference_bounds
            .contains(P1Box::min(&village_start.actual_bounds))
    );
    assert!(
        village_start
            .reference_bounds
            .contains(village_start.actual_bounds.max_inclusive())
    );
    let beard = plan_a
        .resolved_jigsaw_beardifier()
        .expect("resolved_jigsaw_beardifier must succeed for planned village");
    assert!(
        beard
            .sample(
                village_start.generation_point[0],
                village_start.generation_point[1],
                village_start.generation_point[2],
            )
            .is_finite()
    );
    assert!(
        plan_a
            .references
            .get("minecraft:village_plains")
            .is_some_and(|srcs| srcs.contains(&expected_chunk)),
        "chunk references must include minecraft:village_plains start"
    );

    // Verify every planned piece clip lies strictly within the chunk's writable box.
    assert!(
        !plan_a.clips.is_empty(),
        "village start chunk must have clipped pieces inside the chunk"
    );
    let bx = target_cx * 16;
    let bz = target_cz * 16;
    let chunk_writable = P1Box::half_open(
        [bx, crate::types::MIN_Y + 1, bz],
        [bx + 16, crate::types::MAX_Y_EXCLUSIVE, bz + 16],
    )
    .expect("writable chunk box must be valid");
    for clip in &plan_a.clips {
        assert!(clip.start_index < plan_a.starts.len());
        let start = &plan_a.starts[clip.start_index];
        assert!(clip.piece_index < start.pieces.len());
        let piece = &start.pieces[clip.piece_index];

        assert!(chunk_writable.contains(P1Box::min(&clip.clip)));
        assert!(chunk_writable.contains(clip.clip.max_inclusive()));
        assert_eq!(
            piece.bounds.intersection(chunk_writable),
            Some(clip.clip),
            "planned clip must equal exact piece bbox intersection with writable chunk"
        );
    }

    // Seed mismatch must fail closed.
    assert!(
        planner_a
            .plan_chunk_structures(99999, target_cx, target_cz)
            .is_err()
    );
}

#[test]
fn p1_compile_dimension_overworld_nether_end_and_nether_floor_bedrock() {
    let assets = pinned_assets();

    let overworld_settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .expect("overworld noise_settings must exist");
    assert!(!overworld_settings.legacy_random_source);
    assert_eq!(overworld_settings.min_y, -64);
    assert_eq!(overworld_settings.height, 384);

    let nether_settings = assets
        .noise_settings
        .get("minecraft:nether")
        .expect("nether noise_settings must exist");
    assert!(
        nether_settings.legacy_random_source,
        "minecraft:nether must use legacy random source"
    );
    assert_eq!(
        nether_settings.min_y, 0,
        "minecraft:nether noise min_y must be 0"
    );
    assert_eq!(
        nether_settings.height, 128,
        "minecraft:nether noise height must be 128"
    );

    let end_settings = assets
        .noise_settings
        .get("minecraft:end")
        .expect("end noise_settings must exist");
    assert_eq!(end_settings.min_y, 0);
    assert_eq!(end_settings.height, 128);

    let overworld_graph =
        CompiledDensityGraph::compile_dimension(assets, "minecraft:overworld", 12345)
            .expect("compile_dimension(minecraft:overworld) must succeed");
    assert!(overworld_graph.has_aquifers());
    assert!(overworld_graph.node_count() > 0);
    assert!(
        overworld_graph
            .cursor()
            .router("final_density", 0, 64, 0)
            .expect("overworld final_density")
            .is_finite()
    );

    let nether_graph = CompiledDensityGraph::compile_dimension(assets, "minecraft:nether", 12345)
        .expect("compile_dimension(minecraft:nether) must succeed");
    assert!(!nether_graph.has_aquifers());
    assert!(nether_graph.node_count() > 0);
    let mut nether_cursor = nether_graph.cursor();
    assert!(
        nether_cursor
            .router("final_density", 0, 64, 0)
            .expect("nether final_density")
            .is_finite()
    );

    let end_graph = CompiledDensityGraph::compile_dimension(assets, "minecraft:end", 12345)
        .expect("compile_dimension(minecraft:end) must succeed");
    assert!(!end_graph.has_aquifers());
    assert!(end_graph.node_count() > 0);
    assert!(
        end_graph
            .cursor()
            .router("final_density", 0, 64, 0)
            .expect("end final_density")
            .is_finite()
    );

    // Unknown dimension ids must fail closed.
    assert!(
        CompiledDensityGraph::compile_dimension(assets, "minecraft:nonexistent_dim", 12345)
            .is_err()
    );
    assert!(
        DimensionMaterialProgram::for_dimension(assets, "minecraft:nonexistent_dim", 12345)
            .is_err()
    );

    // DimensionMaterialProgram::for_dimension for Nether must give bedrock at y=0 column floor
    // (and y=127 ceiling from noise height=128), while mid-column y=64 is not bedrock.
    let nether_materials =
        DimensionMaterialProgram::for_dimension(assets, "minecraft:nether", 12345)
            .expect("DimensionMaterialProgram::for_dimension(minecraft:nether) must succeed");
    let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;

    for (x, z) in [(0, 0), (7, 13), (-19, 42), (128, -64)] {
        let surface_depth = nether_materials
            .surface_depth(x, z)
            .expect("nether surface_depth");
        let secondary = nether_materials
            .surface_secondary(x, z)
            .expect("nether surface_secondary");
        let floor_point = DimensionMaterialPoint {
            pos: [x, 0, z],
            above: 1,
            below: 1,
            water_height: i32::MIN,
            surface_depth,
            secondary,
            min_surface: 0,
            gradient_x: 0,
            gradient_z: 0,
            biome: "minecraft:nether_wastes",
        };
        assert_eq!(
            nether_materials
                .sample_column_point(assets, &mut nether_cursor, &floor_point)
                .expect("nether y=0 material evaluation"),
            Some(bedrock_id),
            "Nether column ({x},{z}) floor y=0 must be minecraft:bedrock"
        );

        let roof_point = DimensionMaterialPoint {
            pos: [x, 127, z],
            above: 1,
            below: 1,
            water_height: i32::MIN,
            surface_depth,
            secondary,
            min_surface: 0,
            gradient_x: 0,
            gradient_z: 0,
            biome: "minecraft:nether_wastes",
        };
        assert_eq!(
            nether_materials
                .sample_column_point(assets, &mut nether_cursor, &roof_point)
                .expect("nether y=127 material evaluation"),
            Some(bedrock_id),
            "Nether column ({x},{z}) ceiling y=127 (noise height 128) must be minecraft:bedrock"
        );

        let mid_point = DimensionMaterialPoint {
            pos: [x, 64, z],
            above: 10,
            below: 10,
            water_height: i32::MIN,
            surface_depth,
            secondary,
            min_surface: 0,
            gradient_x: 0,
            gradient_z: 0,
            biome: "minecraft:nether_wastes",
        };
        assert_ne!(
            nether_materials
                .sample_column_point(assets, &mut nether_cursor, &mid_point)
                .expect("nether y=64 material evaluation"),
            Some(bedrock_id),
            "Nether column ({x},{z}) interior y=64 must not be bedrock"
        );
    }
}

#[test]
fn p1_negative_guards_fail_closed() {
    let assets = pinned_assets();

    // 1. read_f32_list2: valid controls + malformed Rotation tags/lengths/types/nonfinite values.
    let empty = NbtCompound::new();
    assert_eq!(
        read_f32_list2(&empty).expect("absent Rotation defaults"),
        [0.0, 0.0]
    );

    let mut valid = NbtCompound::new();
    valid.insert(
        "Rotation",
        NbtTag::List(vec![NbtTag::Float(90.0), NbtTag::Float(-15.5)]),
    );
    assert_eq!(
        read_f32_list2(&valid).expect("valid Rotation"),
        [90.0, -15.5]
    );

    let malformed_cases = [
        NbtTag::Int(7),
        NbtTag::String("bad".to_owned()),
        NbtTag::List(vec![]),
        NbtTag::List(vec![NbtTag::Float(1.0)]),
        NbtTag::List(vec![
            NbtTag::Float(1.0),
            NbtTag::Float(2.0),
            NbtTag::Float(3.0),
        ]),
        NbtTag::List(vec![NbtTag::Double(1.0), NbtTag::Float(2.0)]),
        NbtTag::List(vec![NbtTag::Int(1), NbtTag::Float(2.0)]),
        NbtTag::List(vec![NbtTag::Float(1.0), NbtTag::Double(2.0)]),
        NbtTag::List(vec![NbtTag::Float(1.0), NbtTag::String("bad".to_owned())]),
        NbtTag::List(vec![NbtTag::Float(f32::NAN), NbtTag::Float(0.0)]),
        NbtTag::List(vec![NbtTag::Float(0.0), NbtTag::Float(f32::INFINITY)]),
        NbtTag::List(vec![NbtTag::Float(f32::NEG_INFINITY), NbtTag::Float(0.0)]),
    ];
    for bad_tag in malformed_cases {
        let mut nbt = NbtCompound::new();
        nbt.insert("Rotation", bad_tag.clone());
        assert!(
            read_f32_list2(&nbt).is_err(),
            "malformed Rotation {bad_tag:?} must fail closed"
        );
    }

    // 2. Missing template and out-of-bounds palette fail closed.
    let origin_transform = TemplateTransform {
        origin: [0, 64, 0],
        pivot: [0, 0, 0],
        rotation: BlockRotation::None,
        mirror: BlockMirror::None,
    };
    assert!(
        prepare_template_geometry(
            assets,
            "minecraft:nonexistent/template_guard",
            0,
            origin_transform,
            TemplateGeometryMode::Single,
            false,
        )
        .is_err()
    );

    let (real_template_id, real_template) = assets
        .templates
        .iter()
        .find(|(_, t)| !t.blocks.is_empty() && t.size[0] <= 16 && t.size[2] <= 16)
        .expect("pinned assets must have at least one non-empty small template");
    assert!(
        prepare_template_geometry(
            assets,
            real_template_id,
            real_template.palettes.len(),
            origin_transform,
            TemplateGeometryMode::Single,
            false,
        )
        .is_err()
    );

    let mut region = GeneratedStructureRegion::default();
    region
        .chunks
        .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
    let mut rng = TemplatePlacementRandom::legacy(12345);
    let missing_element = PoolElement::Single {
        legacy: false,
        location: "minecraft:nonexistent/template_guard".to_owned(),
        processors: ProcessorBinding::Reference("minecraft:empty".to_owned()),
        projection: PoolProjection::Rigid,
    };
    assert!(
        place_pool_element_in_generated_region(
            region,
            assets,
            &missing_element,
            PoolElementPlacement {
                transform: origin_transform,
                reference: [0, 64, 0],
                cx: 0,
                cz: 0,
                seed: 12345,
                keep_jigsaws: false,
                keep_liquids: true,
            },
            &mut rng,
        )
        .is_err()
    );

    // 3. Unknown processor kind (both direct per-block and via place_pool_element)
    //    and missing processor list reference all fail closed.
    let mut region_for_proc = GeneratedStructureRegion::default();
    region_for_proc
        .chunks
        .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
    let unknown_proc = ProcessorNode {
        kind: "minecraft:unknown_processor_kind".to_owned(),
        parameters: BTreeMap::new(),
    };
    let sample_block = PreparedTemplateBlock {
        position: [0, 64, 0],
        state: arrow_protocol::generated::blocks::STONE as u32,
        nbt: None,
        original_index: 0,
    };
    assert!(
        process_each_block(
            assets,
            &region_for_proc,
            &unknown_proc,
            [0, 64, 0],
            sample_block,
        )
        .is_err()
    );

    let unknown_inline_proc_element = PoolElement::Single {
        legacy: false,
        location: real_template_id.clone(),
        processors: ProcessorBinding::Inline(ProcessorList {
            processors: vec![unknown_proc],
        }),
        projection: PoolProjection::Rigid,
    };
    let mut region_for_inline = GeneratedStructureRegion::default();
    region_for_inline
        .chunks
        .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
    assert!(
        place_pool_element_in_generated_region(
            region_for_inline,
            assets,
            &unknown_inline_proc_element,
            PoolElementPlacement {
                transform: origin_transform,
                reference: [0, 64, 0],
                cx: 0,
                cz: 0,
                seed: 12345,
                keep_jigsaws: false,
                keep_liquids: true,
            },
            &mut rng,
        )
        .is_err()
    );

    let missing_proc_ref_element = PoolElement::Single {
        legacy: false,
        location: real_template_id.clone(),
        processors: ProcessorBinding::Reference("minecraft:nonexistent_processor_list".to_owned()),
        projection: PoolProjection::Rigid,
    };
    let mut region_for_ref = GeneratedStructureRegion::default();
    region_for_ref
        .chunks
        .insert([0, 0], crate::anvil::DecodedChunk::empty(0, 0));
    assert!(
        place_pool_element_in_generated_region(
            region_for_ref,
            assets,
            &missing_proc_ref_element,
            PoolElementPlacement {
                transform: origin_transform,
                reference: [0, 64, 0],
                cx: 0,
                cz: 0,
                seed: 12345,
                keep_jigsaws: false,
                keep_liquids: true,
            },
            &mut rng,
        )
        .is_err()
    );

    // 4. Additional P1 geometry/codec fail-closed guards.
    assert!(TerrainAdaptation::from_id("beard_thick").is_err());
    assert!(resolve_jigsaw_final_state(&assets.transforms, "").is_err());
    assert!(resolve_jigsaw_final_state(&assets.transforms, "minecraft:no_such_block").is_err());
    assert!(resolve_jigsaw_final_state(&assets.transforms, "minecraft:stone[no_prop=1]").is_err());
    assert!(P1Box::half_open([5, 0, 0], [5, 1, 1]).is_err());
    let mut mask = P1CarvingMask::new(0, 0, -63, 312).expect("valid carving mask");
    assert!(
        carve_configured_source(
            assets,
            "minecraft:nonexistent_carver",
            CarverSourceInput {
                world_seed: 12345,
                ordinal: 0,
                source: [0, 0],
                generation_min_y: -64,
                generation_height: 384,
            },
            &mut mask,
        )
        .is_err()
    );
}

#[test]
fn s8j_all_official_263_structure_sets_and_salts_match_jar() {
    let assets = pinned_assets();
    // Lossless registry rows are read from the SHA-pinned nested JAR by
    // WorldgenAssets::load, not from a separately authored table.
    let raw_sets = &assets.registries["structure_set"];
    let raw_defs = &assets.registries["structure"];
    assert_eq!((raw_sets.len(), raw_defs.len()), (21, 52));
    assert_eq!(
        raw_sets.keys().collect::<Vec<_>>(),
        assets.structure_sets.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        raw_defs.keys().collect::<Vec<_>>(),
        assets.structures.keys().collect::<Vec<_>>()
    );
    let mut included = BTreeSet::new();
    for (id, row) in raw_sets {
        let typed = &assets.structure_sets[id];
        let members: Vec<_> = row["structures"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["structure"].as_str().unwrap().to_owned(),
                    m["weight"].as_i64().unwrap() as i32,
                )
            })
            .collect();
        assert_eq!(typed.structures, members, "{id}");
        included.extend(members.into_iter().map(|(name, _)| name));
        let p = &row["placement"];
        match &typed.placement {
            StructurePlacement::RandomSpread {
                spacing,
                separation,
                salt,
                extras,
            } => {
                assert_eq!(p["type"], "minecraft:random_spread");
                assert_eq!(p["spacing"], *spacing, "{id}");
                assert_eq!(p["separation"], *separation, "{id}");
                assert_eq!(p["salt"], *salt, "{id}");
                let raw_extras: BTreeMap<_, _> = p
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| {
                        !["type", "spacing", "separation", "salt"].contains(&key.as_str())
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                assert_eq!(*extras, raw_extras, "{id}");
            }
            StructurePlacement::ConcentricRings {
                distance,
                spread,
                count,
                salt,
                preferred_biomes,
            } => {
                assert_eq!(p["type"], "minecraft:concentric_rings");
                assert_eq!(p["distance"], *distance);
                assert_eq!(p["spread"], *spread);
                assert_eq!(p["count"], *count);
                assert_eq!(p["salt"], *salt);
                let tag = p["preferred_biomes"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches('#');
                assert_eq!(
                    resolved_biome_ids(assets, preferred_biomes).unwrap(),
                    assets.biome_tags[tag]
                );
            }
        }
    }
    assert_eq!(included, raw_defs.keys().cloned().collect());
    for (id, row) in raw_defs {
        let def = &assets.structures[id];
        assert_eq!(row["type"], def.kind);
        assert_eq!(row["step"], def.step);
        assert_eq!(row["spawn_overrides"], def.spawn_overrides);
        let raw_biomes = &row["biomes"];
        let expected: BTreeSet<String> = if let Some(key) = raw_biomes.as_str() {
            if let Some(tag) = key.strip_prefix('#') {
                assets.biome_tags[tag].clone()
            } else {
                [key.to_owned()].into_iter().collect()
            }
        } else {
            raw_biomes
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            resolved_biome_ids(assets, &def.biomes).unwrap(),
            expected,
            "{id}"
        );
        let raw_params: BTreeMap<_, _> = row
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| {
                !["type", "biomes", "step", "spawn_overrides"].contains(&key.as_str())
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(def.parameters, raw_params, "{id}");
        assert_eq!(
            TerrainAdaptation::for_structure(assets, id).unwrap(),
            TerrainAdaptation::from_id(
                row.get("terrain_adaptation")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("none")
            )
            .unwrap()
        );
    }
    eprintln!(
        "S8J_JAR_STRUCTURE_SETS={} DEFINITIONS={} POOLS={}",
        raw_sets.len(),
        raw_defs.len(),
        assets.pools.len()
    );
}

#[test]
fn s8j_overworld_nether_end_structure_placement_determinism_263() {
    let assets = pinned_assets();
    let mut spread_samples = 0;
    for (id, set) in &assets.structure_sets {
        let StructurePlacement::RandomSpread {
            spacing,
            separation,
            salt,
            extras,
        } = &set.placement
        else {
            continue;
        };
        let spread = extras
            .get("spread_type")
            .and_then(JsonValue::as_str)
            .unwrap_or("linear");
        for seed in [12345, -987654321, i64::MAX] {
            for [cx, cz] in [[0i32, 0], [-1, -1], [-81, 37], [82, -69], [1024, -1024]] {
                let expected = vanilla_random_spread_chunk(
                    *spacing,
                    *separation,
                    *salt,
                    spread,
                    seed,
                    cx.div_euclid(*spacing),
                    cz.div_euclid(*spacing),
                );
                assert_eq!(
                    random_spread_candidate(&set.placement, seed, cx, cz).unwrap(),
                    expected,
                    "{id}"
                );
                let order =
                    weighted_structure_attempt_order(assets, id, seed, expected[0], expected[1])
                        .unwrap();
                assert_eq!(
                    order,
                    weighted_structure_attempt_order(assets, id, seed, expected[0], expected[1])
                        .unwrap()
                );
                assert_eq!(
                    order.iter().collect::<BTreeSet<_>>(),
                    set.structures.iter().map(|(k, _)| k).collect()
                );
                spread_samples += 1;
            }
        }
    }
    assert_eq!(spread_samples, 300);
    // Compare the optimized actual outpost exclusion route to Java's
    // exhaustive inclusive square traversal using the actual JAR assets.
    let id = "minecraft:pillager_outposts";
    let p = &assets.structure_sets[id].placement;
    let (spacing, _, salt, extras) = random_spread_parameters(p).unwrap();
    let n = extras["exclusion_zone"]["chunk_count"].as_i64().unwrap() as i32;
    let other = extras["exclusion_zone"]["other_set"].as_str().unwrap();
    let mut admitted = 0;
    let mut excluded = 0;
    for rx in -12..=12 {
        for rz in -12..=12 {
            let [x, z] = random_spread_candidate(p, 12345, rx * spacing, rz * spacing).unwrap();
            if !passes_frequency(12345, x, z, salt, extras).unwrap() {
                continue;
            }
            let mut forbidden = false;
            for nx in x - n..=x + n {
                for nz in z - n..=z + n {
                    if is_random_spread_structure_chunk(assets, other, 12345, nx, nz).unwrap() {
                        forbidden = true;
                    }
                }
            }
            assert_eq!(
                is_random_spread_structure_chunk(assets, id, 12345, x, z).unwrap(),
                !forbidden,
                "candidate {x},{z}"
            );
            if forbidden {
                excluded += 1;
            } else {
                admitted += 1;
            }
        }
    }
    assert!(admitted > 0 && excluded > 0);
    for id in [
        "minecraft:fortress",
        "minecraft:bastion_remnant",
        "minecraft:nether_fossil",
        "minecraft:ruined_portal_nether",
    ] {
        assert!(
            is_structure_locate_eligible_in_dimension(assets, id, "minecraft:the_nether").unwrap()
        );
        assert!(
            !is_structure_locate_eligible_in_dimension(assets, id, "minecraft:overworld").unwrap()
        );
    }
    assert!(
        is_structure_locate_eligible_in_dimension(
            assets,
            "minecraft:end_city",
            "minecraft:the_end"
        )
        .unwrap()
    );
    assert!(
        !is_structure_locate_eligible_in_dimension(
            assets,
            "minecraft:end_city",
            "minecraft:the_nether"
        )
        .unwrap()
    );
    let nether =
        crate::worldgen_large_structures::generate_nether_fortress(assets, 12345, -5, 7).unwrap();
    let repeat =
        crate::worldgen_large_structures::generate_nether_fortress(assets, 12345, -5, 7).unwrap();
    assert_eq!(nether.bounding_box, repeat.bounding_box);
    assert_eq!(
        nether
            .pieces
            .iter()
            .map(|p| (&p.name, p.bounds))
            .collect::<Vec<_>>(),
        repeat
            .pieces
            .iter()
            .map(|p| (&p.name, p.bounds))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "S8J_SPREAD_SAMPLES={spread_samples} OUTPOST_ADMITTED={admitted} EXCLUDED={excluded} FORTRESS_PIECES={}",
        nether.pieces.len()
    );
}

#[test]
fn s8j_stronghold_concentric_rings_and_mansion_monument_parity() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    let (rings, preferred) =
        concentric_ring_candidates(generator, "minecraft:strongholds").unwrap();
    assert_eq!(rings.len(), 128);
    for (i, expected) in [[-105, 124], [-35, -103], [110, 23]]
        .into_iter()
        .enumerate()
    {
        let (initial, seed) = rings[i];
        let r = resolve_concentric_ring_candidate(generator, initial, seed, &preferred).unwrap();
        assert_eq!(r.chosen_chunk, expected);
        assert!(
            r.initial_chunk
                .iter()
                .zip(r.chosen_chunk)
                .all(|(&a, b)| a.abs_diff(b) <= 7)
        );
    }
    let stronghold =
        crate::worldgen_large_structures::generate_stronghold_topology(12345, -105, 124, 63, -64)
            .unwrap();
    assert_eq!(
        stronghold.pieces[stronghold.portal_index].kind,
        crate::worldgen_large_structures::StrongholdPieceKind::PortalRoom
    );
    let [mx, mz] = random_spread_candidate(
        &assets.structure_sets["minecraft:woodland_mansions"].placement,
        12345,
        0,
        0,
    )
    .unwrap();
    let [ox, oz] = random_spread_candidate(
        &assets.structure_sets["minecraft:ocean_monuments"].placement,
        12345,
        0,
        0,
    )
    .unwrap();
    let monument =
        crate::worldgen_large_structures::generate_ocean_monument_topology(12345, ox, oz).unwrap();
    let lo = P1Box::min(&monument.building_bounds);
    let hi = monument.building_bounds.max_exclusive();
    assert_eq!(lo, [ox * 16 - 29, 39, oz * 16 - 29]);
    assert_eq!([hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]], [58, 23, 58]);
    assert!(!monument.pieces.is_empty());
    // Actual generated base height and source-seeded template geometry;
    // this is a selected-piece probe, not a claim that this candidate's
    // biome/terrain gate allows a natural mansion.
    let y = generator
        .base_world_surface_y(mx * 16 + 7, mz * 16 + 7)
        .unwrap()
        - 1;
    let mansion =
        crate::worldgen_large_structures::generate_woodland_mansion(assets, 12345, mx, mz, y)
            .unwrap();
    assert_eq!(mansion.structure_id, "minecraft:mansion");
    assert!(
        mansion
            .pieces
            .iter()
            .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/entrance"))
    );
    assert!(mansion.pieces.iter().all(|p| {
        p.template_name
            .as_ref()
            .is_some_and(|name| assets.templates.get(name).is_ok())
    }));
    eprintln!(
        "S8J_RING_COUNT={} STRONGHOLD_PIECES={} MONUMENT_PIECES={} MANSION_PIECES={}",
        rings.len(),
        stronghold.pieces.len(),
        monument.pieces.len(),
        mansion.pieces.len()
    );
}

#[test]
fn s8j_jigsaw_trial_chambers_ancient_city_and_villages_bounds() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    for (id, set_id) in [
        ("minecraft:trial_chambers", "minecraft:trial_chambers"),
        ("minecraft:ancient_city", "minecraft:ancient_cities"),
        ("minecraft:village_plains", "minecraft:villages"),
        ("minecraft:trail_ruins", "minecraft:trail_ruins"),
    ] {
        let source = if id == "minecraft:village_plains" {
            [10, 55]
        } else {
            random_spread_candidate(&assets.structure_sets[set_id].placement, 12345, 0, 0).unwrap()
        };
        // Use the command's true bypass-biome configuration to observe
        // the official selected root geometry independent of occurrence.
        let (mut config, _) = overworld_jigsaw_config(generator, id, source, false, None)
            .unwrap()
            .unwrap();
        let (distance_x, distance_y) =
            distance_bounds(&assets.structures[id].parameters["max_distance_from_center"]).unwrap();
        assert_eq!(
            (config.distance_x, config.distance_y),
            (distance_x, distance_y)
        );
        let root = select_jigsaw_root(generator, &mut config)
            .unwrap()
            .expect("actual selected official root");
        let outer = config.outer_bounds(root.generation_point).unwrap();
        let lo = P1Box::min(&outer);
        let hi = outer.max_exclusive();
        assert_eq!(lo[0], root.generation_point[0] - distance_x);
        assert_eq!(hi[2], root.generation_point[2] + distance_x + 1);
        assert!(
            lo[1] >= crate::types::MIN_Y + config.padding_bottom
                && hi[1] <= crate::types::MAX_Y_EXCLUSIVE - config.padding_top
        );
        assert!(outer.intersection(root.piece.bounds).is_some());
        assert_eq!(root.piece.depth, 0);
        if id == "minecraft:trail_ruins" {
            assert!(config.project_surface);
            assert_eq!(config.start[1], -15);
            assert_eq!(
                root.generation_point[1],
                generator
                    .base_world_surface_y(root.generation_point[0], root.generation_point[2])
                    .unwrap()
                    - 15
            );
            let valid = resolved_biome_ids(assets, &assets.structures[id].biomes).unwrap();
            let p = root.generation_point;
            let mut column_can_match = false;
            for qy in crate::types::MIN_Y.div_euclid(4)
                ..=(crate::types::MAX_Y_EXCLUSIVE - 1).div_euclid(4)
            {
                if valid.contains(
                    generator
                        .sample_biome(p[0].div_euclid(4), qy, p[2].div_euclid(4))
                        .unwrap(),
                ) {
                    column_can_match = true;
                    break;
                }
            }
            let actual_point_valid = valid.contains(
                generator
                    .sample_biome(p[0].div_euclid(4), p[1].div_euclid(4), p[2].div_euclid(4))
                    .unwrap(),
            );
            let (mut gated, _) = overworld_jigsaw_config(generator, id, source, true, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                select_jigsaw_root(generator, &mut gated).unwrap().is_some(),
                column_can_match && actual_point_valid
            );
        }
        if id == "minecraft:village_plains" {
            let (mut gated, _) = overworld_jigsaw_config(generator, id, source, true, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                select_jigsaw_root(generator, &mut gated)
                    .unwrap()
                    .unwrap()
                    .generation_point,
                root.generation_point
            );
        }
        eprintln!(
            "S8J_JIGSAW_ROOT {id} candidate={source:?} generation={:?} piece={:?} outer={outer:?}",
            root.generation_point, root.piece.bounds
        );
    }
}

#[test]
fn s8j_no_dead_locate_wrappers_and_invalid_structure_id_rejected() {
    // The separate git grep audit verifies declaration-only wrapper
    // removal; exercise the surviving real command and SDK owners here.
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    let invalid = "minecraft:not_an_official_structure";
    for result in [
        locate_overworld_structure_position(generator, invalid, [0, 0], 0),
        locate_overworld_command_structure_position(generator, invalid, [0, 0]),
    ] {
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("There is no structure with type")
        );
    }
    assert!(is_overworld_structure_locate_eligible(assets, invalid).is_err());
    assert!(
        locate_overworld_structure_position(generator, "minecraft:village_plains", [0, 0], 1025)
            .is_err()
    );
    assert!(
        locate_overworld_command_structure_position(
            generator,
            "minecraft:village_plains",
            [30_000_001, 0]
        )
        .is_err()
    );
    assert_eq!(
        locate_overworld_command_structure_position(generator, "minecraft:end_city", [0, 0])
            .unwrap(),
        None
    );
    let started = std::time::Instant::now();
    let hit =
        locate_overworld_command_structure_position(generator, "minecraft:village_plains", [0, 0])
            .unwrap();
    assert_eq!(hit, Some([160, 0, 880]));
    eprintln!(
        "S8J_NATIVE_LOCATE_VILLAGE_MS={:.3} HIT={hit:?}",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

#[test]
fn s8k_jigsaw_processor_list_and_terrain_matching_projection_263() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    let mut region = GeneratedStructureRegion::default();
    region
        .chunks
        .insert([0, 0], generator.generate_chunk(0, 0).unwrap());
    // Use the actual pinned village street element, not an authored
    // replacement template or a permissive synthetic terrain sample.
    let element = assets.pools["minecraft:village/plains/streets"]
        .elements
        .iter()
        .find_map(|(_, element)| match element {
            PoolElement::Single { location, .. }
                if location == "minecraft:village/plains/streets/corner_01" =>
            {
                Some(element.clone())
            }
            _ => None,
        })
        .unwrap();
    let PoolElement::Single {
        legacy,
        location,
        processors,
        projection,
    } = &element
    else {
        panic!("expected pinned street element");
    };
    assert!(*legacy);
    assert_eq!(location, "minecraft:village/plains/streets/corner_01");
    assert_eq!(*projection, PoolProjection::TerrainMatching);
    assert!(matches!(processors,ProcessorBinding::Reference(id) if id=="minecraft:street_plains"));
    let transform = TemplateTransform {
        origin: [0, 60, 0],
        pivot: [0; 3],
        mirror: BlockMirror::None,
        rotation: BlockRotation::None,
    };
    let mut leaves = Vec::new();
    append_native_jigsaw_leaves(&mut leaves, &element, transform, None);
    let plan = NativeJigsawChunkPlan {
        target: [0, 0],
        reference: [0, 60, 0],
        seed: 12345,
        keep_liquids: true,
        leaves,
    };
    let rng = TemplatePlacementRandom::legacy(12345);
    let Some(NativeJigsawChunkStep::Template { overlay, next_step }) =
        plan.prepare_step(assets, &region, 0, &rng, None).unwrap()
    else {
        panic!("expected actual processed street");
    };
    assert_eq!(next_step, 1);
    assert_eq!(plan.step_count(), 1);
    assert!(
        plan.prepare_step(assets, &region, next_step, &rng, None)
            .unwrap()
            .is_none()
    );
    assert!(!overlay.block_writes.is_empty());
    assert!(overlay.new_entities.is_empty());
    let t = assets
        .templates
        .get("minecraft:village/plains/streets/corner_01")
        .unwrap();
    let palette = LegacyStructureRandom::seeded(block_position_seed(transform.origin))
        .int(t.palettes.len() as i32)
        .unwrap() as usize;
    let path = resolve_jigsaw_final_state(&assets.transforms, "minecraft:dirt_path").unwrap();
    let water = resolve_jigsaw_final_state(&assets.transforms, "minecraft:water").unwrap();
    let planks = resolve_jigsaw_final_state(&assets.transforms, "minecraft:oak_planks").unwrap();
    let mut water_path_matches = 0;
    for b in &t.blocks {
        let p = transform.block(b.position).unwrap();
        if p[0].div_euclid(16) != 0
            || p[2].div_euclid(16) != 0
            || t.palettes[palette][b.palette_index] != path
            || region.state_at(p).unwrap() != water
        {
            continue;
        }
        let q = [
            p[0],
            region.heightmap("WORLD_SURFACE_WG", p[0], p[2]).unwrap() - 1 + b.position[1],
            p[2],
        ];
        assert_eq!(
            overlay.block_writes.get(&q),
            Some(&planks),
            "actual terrain-matching rule/height {q:?}"
        );
        water_path_matches += 1;
    }
    assert!(
        water_path_matches > 0,
        "pinned ocean preimage must exercise water-path rule"
    );
    for (p, state) in &overlay.block_writes {
        assert_eq!(
            overlay.chunk.get_block(
                p[0].rem_euclid(16) as usize,
                p[1],
                p[2].rem_euclid(16) as usize
            ),
            *state
        );
    }
    // Trial chamber's actual registered Rule + ProtectedBlock processors.
    let trial = assets.pools["minecraft:trial_chambers/chamber/end"].elements[0]
        .1
        .clone();
    let mut leaves = Vec::new();
    append_native_jigsaw_leaves(
        &mut leaves,
        &trial,
        TemplateTransform {
            origin: [0, -64, 0],
            ..transform
        },
        None,
    );
    let trial = NativeJigsawChunkPlan {
        target: [0, 0],
        reference: [0, -64, 0],
        seed: 12345,
        keep_liquids: false,
        leaves,
    };
    let Some(NativeJigsawChunkStep::Template {
        overlay: trial_overlay,
        ..
    }) = trial.prepare_step(assets, &region, 0, &rng, None).unwrap()
    else {
        panic!("actual copper-bulb/protected template");
    };
    assert!(!trial_overlay.block_writes.is_empty());
    let protected = &assets.block_tags["minecraft:features_cannot_replace"];
    for p in trial_overlay.block_writes.keys() {
        let old = region.state_at(*p).unwrap();
        assert!(!protected.contains(&assets.transforms.describe(old).unwrap().name));
    }
    // The actual trail-ruins tower uses globally capped archaeology;
    // all source blocks in this template fit within the supplied chunk.
    let trail = assets.pools["minecraft:trail_ruins/tower"].elements[0]
        .1
        .clone();
    let mut leaves = Vec::new();
    append_native_jigsaw_leaves(&mut leaves, &trail, transform, None);
    let trail = NativeJigsawChunkPlan {
        target: [0, 0],
        reference: [0, 60, 0],
        seed: 12345,
        keep_liquids: true,
        leaves,
    };
    let first = trail.prepare_step(assets, &region, 0, &rng, None).unwrap();
    let repeat = trail.prepare_step(assets, &region, 0, &rng, None).unwrap();
    let (
        Some(NativeJigsawChunkStep::Template { overlay: first, .. }),
        Some(NativeJigsawChunkStep::Template {
            overlay: repeat, ..
        }),
    ) = (first, repeat)
    else {
        panic!("actual capped trail ruins template");
    };
    assert_eq!(first.block_writes, repeat.block_writes);
    assert_eq!(first.new_block_entities, repeat.new_block_entities);
    assert!(!first.block_writes.is_empty());
    let archaeology = first
        .new_block_entities
        .values()
        .filter(|nbt| {
            nbt.get_str("LootTable")
                .is_some_and(|s| s.starts_with("minecraft:archaeology/trail_ruins_"))
        })
        .count();
    assert!(
        archaeology > 0 && archaeology <= 9,
        "actual capped common/rare loot metadata"
    );
    eprintln!(
        "S8K_STREET_WRITES={} WATER_PATH_RULE={water_path_matches} TRIAL_WRITES={} CAPPED_TRAIL_WRITES={} ARCHAEOLOGY={archaeology}",
        overlay.block_writes.len(),
        trial_overlay.block_writes.len(),
        first.block_writes.len()
    );
}

#[test]
fn s8k_jigsaw_selected_payload_emits_real_be_entity_marker_sidecars() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    let mut region = GeneratedStructureRegion::default();
    region
        .chunks
        .insert([0, 0], generator.generate_chunk(0, 0).unwrap());
    let tent = assets.pools["minecraft:abandoned_camp/tent/forest"]
        .elements
        .iter()
        .find_map(|(_, e)| match e {
            PoolElement::Single { location, .. }
                if location == "minecraft:abandoned_camp/tent/forest/tent_forest_1" =>
            {
                Some(e.clone())
            }
            _ => None,
        })
        .unwrap();
    let cage = assets.pools["minecraft:pillager_outpost/features"]
        .elements
        .iter()
        .find_map(|(_, e)| match e {
            PoolElement::Single { location, .. }
                if location == "minecraft:pillager_outpost/feature_cage1" =>
            {
                Some(e.clone())
            }
            _ => None,
        })
        .unwrap();
    let transform = TemplateTransform {
        origin: [0, 64, 0],
        pivot: [0; 3],
        mirror: BlockMirror::None,
        rotation: BlockRotation::None,
    };
    let mut leaves = Vec::new();
    append_native_jigsaw_leaves(&mut leaves, &tent, transform, None);
    append_native_jigsaw_leaves(
        &mut leaves,
        &cage,
        TemplateTransform {
            origin: [8, 64, 0],
            ..transform
        },
        None,
    );
    let plan = NativeJigsawChunkPlan {
        target: [0, 0],
        reference: [0, 64, 0],
        seed: 12345,
        keep_liquids: true,
        leaves,
    };
    let rng = TemplatePlacementRandom::legacy(999);
    let mut witness_rng = rng.clone();
    let expected_next = witness_rng.next_long();
    let Some(NativeJigsawChunkStep::Template { overlay, next_step }) =
        plan.prepare_step(assets, &region, 0, &rng, None).unwrap()
    else {
        panic!("actual abandoned tent");
    };
    assert_eq!(next_step, 1);
    assert_eq!(overlay.new_block_entities.len(), 1);
    assert!(!overlay.block_writes.is_empty());
    let raw = assets
        .templates
        .get("minecraft:abandoned_camp/tent/forest/tent_forest_1")
        .unwrap();
    let barrel = raw
        .blocks
        .iter()
        .find(|b| b.block_entity.as_ref().and_then(|n| n.get_str("id")) == Some("minecraft:barrel"))
        .unwrap();
    let actual = overlay
        .new_block_entities
        .get(&transform.block(barrel.position).unwrap())
        .unwrap();
    assert_eq!(
        actual,
        barrel.block_entity.as_ref().unwrap(),
        "raw pinned native payload, no fake stamped loot seed"
    );
    assert!(
        overlay.data_markers.is_empty(),
        "actual Jigsaw pool template has no DATA marker"
    );
    region.chunks.insert([0, 0], overlay.chunk);
    let Some(NativeJigsawChunkStep::Template { overlay, next_step }) = plan
        .prepare_step(assets, &region, next_step, &rng, None)
        .unwrap()
    else {
        panic!("actual outpost cage");
    };
    assert_eq!(next_step, 2);
    assert_eq!(overlay.new_entities.len(), 1);
    assert_eq!(overlay.new_entities[0].source_id, "minecraft:iron_golem");
    assert!(overlay.new_entities[0].nbt.get("UUID").is_none());
    assert_eq!(overlay.new_entities[0].block_position[0].div_euclid(16), 0);
    assert!(overlay.data_markers.is_empty());
    assert!(
        plan.prepare_step(assets, &region, next_step, &rng, None)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        rng.clone().next_long(),
        expected_next,
        "preparation did not consume native loot/entity RNG"
    );
    // Exercise actual start→ordered leaf selection (not a hand-authored
    // structure): pinned camp placement RNG plus official pool geometry.
    let source = random_spread_candidate(
        &assets.structure_sets["minecraft:abandoned_camp"].placement,
        12345,
        0,
        0,
    )
    .unwrap();
    let start =
        select_native_overworld_start(generator, "minecraft:abandoned_camp_forest", source, 1024)
            .unwrap();
    let NativeOverworldStart::Jigsaw {
        start: actual_start,
        ..
    } = &start
    else {
        panic!("official Jigsaw branch");
    };
    assert!(!actual_start.pieces.is_empty());
    let root = P1Box::min(&actual_start.pieces[0].bounds);
    let target = [root[0].div_euclid(16), root[2].div_euclid(16)];
    let selected = start.jigsaw_chunk_plan(target).unwrap();
    assert!(selected.step_count() > 0);
    eprintln!(
        "S8K_REAL_TENT_BE=1 CAGE_NATIVE_ENTITY=1 JIGSAW_DATA_MARKERS=0 SELECTED_CAMP_PIECES={} CHUNK_STEPS={}",
        actual_start.pieces.len(),
        selected.step_count()
    );
}

#[test]
fn s8k_specialized_structure_placement_processor_owners_263() {
    let generator = overworld_seed_12345();
    let assets = generator.assets();
    let set = &assets.structure_sets["minecraft:igloos"].placement;
    // Choose an actual official seed/spacing candidate whose native
    // start RNG selected a basement. No synthetic IglooStart fields.
    let (source,start)=(-2..=2).flat_map(|x|(-2..=2).map(move |z|[x,z])).find_map(|[x,z]|{
            let source=random_spread_candidate(set,12345,x*32,z*32).unwrap();
            let start=select_native_overworld_start(generator,"minecraft:igloo",source,1024).unwrap();
            if let NativeOverworldStart::Template(start)=start {
                if matches!(&start,NativeSpecializedTemplateStart::Igloo(i) if i.basement_units().is_some()){Some((source,start))}else{None}
            } else {None}
        }).expect("pinned seeded igloo with basement");
    let mut region = GeneratedStructureRegion::default();
    for x in source[0] - 1..=source[0] + 1 {
        for z in source[1] - 1..=source[1] + 1 {
            region
                .chunks
                .insert([x, z], generator.generate_chunk(x, z).unwrap());
        }
    }
    let mut rng = TemplatePlacementRandom::legacy(12345);
    let mut blocks = 0;
    let mut be = 0;
    let mut entities = 0;
    let mut loot = 0;
    let mut marker_writes = 0;
    for x in source[0] - 1..=source[0] + 1 {
        for z in source[1] - 1..=source[1] + 1 {
            for piece in start
                .specialized_template_chunk(assets, &region, [x, z], &mut rng)
                .unwrap()
            {
                blocks += piece.blocks.len();
                be += piece.blocks.iter().filter(|b| b.nbt.is_some()).count();
                entities += piece.entities.len();
                for intent in piece.loot {
                    assert_eq!(intent.loot_table, "minecraft:chests/igloo_chest");
                    loot += 1;
                }
                marker_writes += piece.marker_writes.len();
            }
        }
    }
    assert!(blocks > 0 && be >= 3);
    assert_eq!(entities, 2);
    assert_eq!(loot, 1);
    assert_eq!(marker_writes, 1);
    // Stronghold real selected topology is the actual specialized
    // projector's plan; project one selected portal piece on live-like
    // pinned generated terrain, keeping sidecars as intents.
    let NativeOverworldStart::Large(plan) =
        select_native_overworld_start(generator, "minecraft:stronghold", [-105, 124], 1024)
            .unwrap()
    else {
        panic!("real stronghold topology");
    };
    let portal = plan
        .pieces
        .iter()
        .position(|p| p.name == "PortalRoom")
        .unwrap();
    let bounds = plan.pieces[portal].bounds;
    let min = P1Box::min(&bounds);
    let max = bounds.max_inclusive();
    let center = [(min[0] + max[0]) / 2, (min[2] + max[2]) / 2];
    let target = [center[0].div_euclid(16), center[1].div_euclid(16)];
    let mut region = GeneratedStructureRegion::default();
    for x in target[0] - 1..=target[0] + 1 {
        for z in target[1] - 1..=target[1] + 1 {
            region
                .chunks
                .insert([x, z], generator.generate_chunk(x, z).unwrap());
        }
    }
    let mut r = crate::worldgen::WorldgenRandom::legacy(12345);
    let writes = plan
        .rasterize_piece_chunk(
            assets,
            portal,
            crate::worldgen_large_structures::LargeRasterChunk {
                chunk_x: target[0],
                chunk_z: target[1],
                min_y: crate::types::MIN_Y,
                height: crate::types::WORLD_HEIGHT as i32,
            },
            |p| {
                let state = region.state_at(p)?;
                let facts = crate::block_props::official_block_physics_26_3(state)
                    .ok_or_else(|| fail("missing pinned terrain state"))?;
                Ok(crate::worldgen_large_structures::LargeTerrainBlock {
                    state_id: state,
                    liquid: facts.is_liquid(),
                    biome: None,
                    ocean_floor_wg: None,
                })
            },
            |req| crate::worldgen_large_structures::draw_legacy_random(&mut r, req),
        )
        .unwrap();
    assert!(!writes.block_writes.is_empty());
    assert!(
        writes
            .block_writes
            .iter()
            .all(|b| assets.transforms.describe(b.state_id).is_some())
    );
    eprintln!(
        "S8K_IGLOO_BLOCKS={blocks} NBT={be} ENTITIES={entities} LOOT_INTENTS={loot} MARKER_WRITES={marker_writes} STRONGHOLD_PIECES={} PORTAL_CHUNK_WRITES={}",
        plan.pieces.len(),
        writes.block_writes.len()
    );
    // Existing block-only path remains fail-closed until the actual
    // runtime consumes sidecars; no success from dropped native data.
    assert!(
        plan_overworld_command_structure(generator, "minecraft:buried_treasure", [0, 0], 2048)
            .is_err()
    );
}
