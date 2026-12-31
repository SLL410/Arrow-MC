#![allow(clippy::module_inception)]
use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn resolve_generated_dir() -> Option<PathBuf> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .parent()?
            .to_path_buf();
        let direct = root.join("generated");
        if direct.join("server.jar").is_file() && direct.join("reports/blocks.json").is_file() {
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
            if let Some(main_root) = gitdir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                let cand = main_root.join("generated");
                if cand.join("server.jar").is_file() && cand.join("reports/blocks.json").is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }

    #[test]
    fn official_mc263_worldgen_assets_load_all_1511_nbt_1144_json_7594_biomes_44_densities() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!("official generated/ assets absent; skipping live JAR test");
            return;
        };
        let jar = gen_dir.join("server.jar");
        let reports = gen_dir.join("reports");
        let assets = WorldgenAssets::load(&jar, &reports)
            .expect("official MC 26.3 worldgen assets must load cleanly");
        assert_eq!(assets.counts.structures, 1511);
        assert_eq!(assets.counts.placed_blocks, 1_170_664);
        assert_eq!(assets.counts.multi_palette_templates, 20);
        assert_eq!(assets.counts.templates_with_entities, 172);
        assert_eq!(assets.counts.entities, 288);
        assert_eq!(assets.counts.block_entities, 5597);
        assert_eq!(assets.counts.worldgen_json, 1144);
        assert_eq!(assets.counts.biome_parameters, 7594);
        assert_eq!(assets.counts.block_states, 35_723);
        assert_eq!(assets.density_types_registered.len(), 44);
        assert_eq!(assets.biomes.len(), 67);
        assert_eq!(assets.structures.len(), 52);
        assert_eq!(assets.structure_sets.len(), 21);
        assert_eq!(assets.noise_settings.len(), 7);
        assert_eq!(assets.densities.len(), 55);
        assert_eq!(assets.pools.len(), 245);
        assert_eq!(assets.processors.len(), 40);
        assert_eq!(
            assets.unresolved_pool_templates,
            BTreeSet::from([(
                "minecraft:ancient_city/walls/no_corners".to_owned(),
                "minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5".to_owned(),
            )])
        );
        // Fail-closed negative check: missing JAR path must return Err.
        assert!(WorldgenAssets::load(&gen_dir.join("missing.jar"), &reports).is_err());
    }

    const MC263_NOISE_ORACLE_TSV: &str =
        include_str!("../../tests/fixtures/mc263_noise_oracle.tsv");

    #[test]
    fn wg2a_xoroshiro_rng_and_positional_hash_match_mc263_java_oracle_bit_exact() {
        let mut rng_checked = 0usize;
        let mut pos_checked = 0usize;
        let mut cur_seed: Option<i64> = None;
        let mut cur_rng: Option<WorldgenRandom> = None;
        let mut cur_step: usize = 0;

        for line in MC263_NOISE_ORACLE_TSV
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            match cols[0] {
                "rng" => {
                    assert_eq!(cols.len(), 4);
                    let seed: i64 = cols[1].parse().unwrap();
                    let step: usize = cols[2].parse().unwrap();
                    let expected = u64::from_str_radix(cols[3], 16).unwrap();
                    if cur_seed != Some(seed) || step == 0 {
                        cur_seed = Some(seed);
                        cur_rng = Some(WorldgenRandom::from_seed(seed));
                        cur_step = 0;
                    }
                    assert_eq!(step, cur_step, "non-sequential rng oracle step");
                    let actual = cur_rng.as_mut().unwrap().next_long();
                    assert_eq!(actual, expected, "rng mismatch seed={seed} step={step}");
                    cur_step += 1;
                    rng_checked += 1;
                }
                "pos" => {
                    assert_eq!(cols.len(), 6);
                    let seed: i64 = cols[1].parse().unwrap();
                    let x: i32 = cols[2].parse().unwrap();
                    let y: i32 = cols[3].parse().unwrap();
                    let z: i32 = cols[4].parse().unwrap();
                    let expected = u64::from_str_radix(cols[5], 16).unwrap();
                    let actual = WorldgenRandomFactory::from_world_seed(seed)
                        .at(x, y, z)
                        .next_long();
                    assert_eq!(
                        actual, expected,
                        "pos mismatch seed={seed} xyz=({x},{y},{z})"
                    );
                    pos_checked += 1;
                }
                _ => {}
            }
        }
        assert_eq!(rng_checked, 24);
        assert_eq!(pos_checked, 21);
    }

    #[test]
    fn wg2a_all_1452_noise_and_blended_records_and_7594_climate_tree_match_mc263_oracle() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!(
                "official generated/ assets absent; skipping full JAR noise+climate oracle test"
            );
            return;
        };
        let assets = WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("official MC 26.3 worldgen assets must load");

        let mut total_records = 0usize;
        let mut rng_count = 0usize;
        let mut pos_count = 0usize;
        let mut normal_count = 0usize;
        let mut blended_count = 0usize;
        let mut normal_cache: BTreeMap<(i64, String), NamedWorldgenNoise> = BTreeMap::new();
        let mut blended_cache: BTreeMap<(i64, String), BlendedTerrainNoise> = BTreeMap::new();
        let mut rng_streams: BTreeMap<i64, WorldgenRandom> = BTreeMap::new();

        let df_registry = assets
            .registries
            .get("density_function")
            .expect("density_function registry must exist");

        for line in MC263_NOISE_ORACLE_TSV
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            total_records += 1;
            match cols[0] {
                "rng" => {
                    let seed: i64 = cols[1].parse().unwrap();
                    let expected = u64::from_str_radix(cols[3], 16).unwrap();
                    let rng = rng_streams
                        .entry(seed)
                        .or_insert_with(|| WorldgenRandom::from_seed(seed));
                    assert_eq!(rng.next_long(), expected, "rng mismatch on line: {line}");
                    rng_count += 1;
                }
                "pos" => {
                    let seed: i64 = cols[1].parse().unwrap();
                    let x: i32 = cols[2].parse().unwrap();
                    let y: i32 = cols[3].parse().unwrap();
                    let z: i32 = cols[4].parse().unwrap();
                    let expected = u64::from_str_radix(cols[5], 16).unwrap();
                    let actual = WorldgenRandomFactory::from_world_seed(seed)
                        .at(x, y, z)
                        .next_long();
                    assert_eq!(actual, expected, "pos mismatch on line: {line}");
                    pos_count += 1;
                }
                "normal" => {
                    assert_eq!(cols.len(), 7);
                    let seed: i64 = cols[1].parse().unwrap();
                    let id = cols[2];
                    let x: i32 = cols[3].parse().unwrap();
                    let y: i32 = cols[4].parse().unwrap();
                    let z: i32 = cols[5].parse().unwrap();
                    let expected_bits = u32::from_str_radix(cols[6], 16).unwrap();
                    let key = (seed, id.to_owned());
                    let sampler = normal_cache.entry(key).or_insert_with(|| {
                        let factory = WorldgenRandomFactory::from_world_seed(seed);
                        NamedWorldgenNoise::from_assets(&assets, &factory, id)
                            .expect("official noise definition must construct")
                    });
                    let actual_bits = sampler
                        .sample(f64::from(x), f64::from(y), f64::from(z))
                        .to_bits();
                    assert_eq!(
                        actual_bits, expected_bits,
                        "NormalNoise bit mismatch seed={seed} id={id} xyz=({x},{y},{z}): got {actual_bits:08x}, expected {expected_bits:08x}"
                    );
                    normal_count += 1;
                }
                "blended" => {
                    assert_eq!(cols.len(), 7);
                    let seed: i64 = cols[1].parse().unwrap();
                    let id = cols[2];
                    let x: i32 = cols[3].parse().unwrap();
                    let y: i32 = cols[4].parse().unwrap();
                    let z: i32 = cols[5].parse().unwrap();
                    let expected_bits = u32::from_str_radix(cols[6], 16).unwrap();
                    let key = (seed, id.to_owned());
                    let sampler = blended_cache.entry(key).or_insert_with(|| {
                        let raw = df_registry
                            .get(id)
                            .and_then(Value::as_object)
                            .expect("old_blended_noise density function object must exist");
                        let factory = WorldgenRandomFactory::from_world_seed(seed);
                        BlendedTerrainNoise::from_world_seed(
                            &factory,
                            raw["xz_scale"].as_f64().unwrap(),
                            raw["y_scale"].as_f64().unwrap(),
                            raw["xz_factor"].as_f64().unwrap(),
                            raw["y_factor"].as_f64().unwrap(),
                            raw["smear_scale_multiplier"].as_f64().unwrap(),
                        )
                        .expect("BlendedTerrainNoise must construct from official JSON")
                    });
                    let actual_bits = sampler.sample(x, y, z).to_bits();
                    assert_eq!(
                        actual_bits, expected_bits,
                        "BlendedTerrainNoise bit mismatch seed={seed} id={id} xyz=({x},{y},{z}): got {actual_bits:08x}, expected {expected_bits:08x}"
                    );
                    blended_count += 1;
                }
                other => panic!("unexpected oracle record kind: {other}"),
            }
        }
        assert_eq!(total_records, 1452);
        assert_eq!(rng_count, 24);
        assert_eq!(pos_count, 21);
        assert_eq!(normal_count, 1344);
        assert_eq!(blended_count, 63);

        // Unknown noise ID must fail closed.
        let f0 = WorldgenRandomFactory::from_world_seed(0);
        assert!(
            NamedWorldgenNoise::from_assets(&assets, &f0, "minecraft:nonexistent_noise").is_err()
        );

        // Verify BiomeClimateTree over all 7,594 official Overworld rows against brute-force squared distance.
        let tree =
            BiomeClimateTree::from_assets(&assets).expect("7594 BiomeClimateTree must build");
        assert_eq!(tree.entry_count(), 7594);

        let brute_min_dist = |coords: [f32; 6]| -> (i64, Vec<&str>) {
            let target = [
                quantize_climate_coordinate(coords[0]),
                quantize_climate_coordinate(coords[1]),
                quantize_climate_coordinate(coords[2]),
                quantize_climate_coordinate(coords[3]),
                quantize_climate_coordinate(coords[4]),
                quantize_climate_coordinate(coords[5]),
                0i64,
            ];
            let mut min_d = i64::MAX;
            let mut winners = Vec::new();
            for row in &assets.biome_parameters {
                let bounds = [
                    (
                        quantize_climate_coordinate(row.temperature.min as f32),
                        quantize_climate_coordinate(row.temperature.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.humidity.min as f32),
                        quantize_climate_coordinate(row.humidity.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.continentalness.min as f32),
                        quantize_climate_coordinate(row.continentalness.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.erosion.min as f32),
                        quantize_climate_coordinate(row.erosion.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.depth.min as f32),
                        quantize_climate_coordinate(row.depth.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.weirdness.min as f32),
                        quantize_climate_coordinate(row.weirdness.max as f32),
                    ),
                    (
                        quantize_climate_coordinate(row.offset as f32),
                        quantize_climate_coordinate(row.offset as f32),
                    ),
                ];
                let mut dist = 0i64;
                for ((lo, hi), p) in bounds.into_iter().zip(target) {
                    let d = (p - hi).max(lo - p).max(0);
                    dist += d * d;
                }
                if dist < min_d {
                    min_d = dist;
                    winners.clear();
                    winners.push(row.biome.as_str());
                } else if dist == min_d {
                    winners.push(row.biome.as_str());
                }
            }
            (min_d, winners)
        };

        let mut cursor = tree.cursor();
        let mut checked_queries = 0usize;
        for t in [-1.1_f32, -0.5, 0.0, 0.45, 1.05] {
            for h in [-0.9_f32, 0.0, 0.85] {
                for c in [-1.05_f32, -0.2, 0.15, 0.7] {
                    for e in [-0.8_f32, 0.1, 0.75] {
                        for d in [0.0_f32, 0.5, 1.1] {
                            let coords = [t, h, c, e, d, (t * 0.37 - h * 0.29).clamp(-1.0, 1.0)];
                            let got = cursor
                                .find(coords)
                                .expect("finite climate query must succeed");
                            let (_min_d, winners) = brute_min_dist(coords);
                            assert!(
                                winners.contains(&got),
                                "BiomeClimateTree suboptimal biome {got} for {coords:?}; optimal set={winners:?}"
                            );
                            checked_queries += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(checked_queries, 540);

        // Negative guards on climate cursor: NaN and +/-Infinity must fail closed.
        assert!(cursor.find([f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0]).is_err());
        assert!(
            cursor
                .find([0.0, f32::INFINITY, 0.0, 0.0, 0.0, 0.0])
                .is_err()
        );
        assert!(
            cursor
                .find([0.0, 0.0, f32::NEG_INFINITY, 0.0, 0.0, 0.0])
                .is_err()
        );
    }

    #[test]
    fn wg2a_negative_guards_fail_closed() {
        let mut rng = WorldgenRandom::from_seed(42);
        assert!(rng.next_bounded(0).is_err());
        assert!(rng.next_bounded((i32::MAX as u32) + 1).is_err());
        assert!(rng.next_bounded(1).unwrap() == 0);
        assert!(rng.next_bounded(100).unwrap() < 100);

        let factory = WorldgenRandomFactory::from_world_seed(42);
        assert!(
            BlendedTerrainNoise::from_world_seed(&factory, 0.0, 1.0, 80.0, 160.0, 8.0).is_err()
        );
        assert!(
            BlendedTerrainNoise::from_world_seed(&factory, 1001.0, 1.0, 80.0, 160.0, 8.0).is_err()
        );
        assert!(
            BlendedTerrainNoise::from_world_seed(&factory, f64::NAN, 1.0, 80.0, 160.0, 8.0)
                .is_err()
        );
        assert!(
            BlendedTerrainNoise::from_world_seed(&factory, 0.25, 0.125, 80.0, 160.0, 0.5).is_err()
        );
        assert!(
            BlendedTerrainNoise::from_world_seed(&factory, 0.25, 0.125, 80.0, 160.0, 9.0).is_err()
        );

        let bad_params = NoiseParameters {
            base_octave: 0,
            base_amplitude: -1.0,
            octave_count: Some(1),
            amplitude_modifiers: None,
        };
        assert!(
            NamedWorldgenNoise::from_parameters(&factory, "minecraft:bad", &bad_params).is_err()
        );
        let bad_octaves = NoiseParameters {
            base_octave: 0,
            base_amplitude: 1.0,
            octave_count: Some(0),
            amplitude_modifiers: None,
        };
        assert!(
            NamedWorldgenNoise::from_parameters(&factory, "minecraft:bad", &bad_octaves).is_err()
        );
    }

    #[test]
    fn wg2b_overworld_seed_12345_matches_mc263_golden_biomes_sha256_bedrock_and_plains_locate() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!("official generated/ assets absent; skipping WG-2B golden oracle test");
            return;
        };
        let assets = WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("official MC 26.3 worldgen assets must load");
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../verify/mc263-oracle/golden/server_oracle_golden.json"
        ))
        .expect("server_oracle_golden.json must parse");
        let golden_chunks = golden["chunks_r_0_0_mca"]
            .as_object()
            .expect("chunks_r_0_0_mca object");

        let generator = OverworldGenerator::new(&assets, 12345).expect("OverworldGenerator(12345)");
        assert_eq!(
            generator
                .sample_biome(-72, 16, 80)
                .expect("plains locate quart"),
            "minecraft:plains"
        );

        let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;
        let water_id = arrow_protocol::generated::blocks::WATER as u32;
        for (cx, cz, key, expected_total_bedrock) in [
            (0, 0, "0,0", 778usize),
            (1, 0, "1,0", 794usize),
            (0, 1, "0,1", 760usize),
        ] {
            let chunk = generator.generate_chunk(cx, cz).expect("generate_chunk");
            let g = &golden_chunks[key];

            // 1. Canonical 3D biomes SHA-256 across all 24 sections x 4x4x4 = 1,536 quarts.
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
            let actual_biomes_sha = format!("{:x}", hasher.finalize());
            let expected_biomes_sha = g["canonical_biomes_sha256"].as_str().unwrap();
            assert_eq!(
                actual_biomes_sha, expected_biomes_sha,
                "chunk ({cx},{cz}) canonical_biomes_sha256 mismatch"
            );

            // 2. Exact bedrock_by_y distribution for y = -64..-60 (section 0, local y 0..5).
            let mut total_bedrock = 0usize;
            for ly in 0..5usize {
                let wy = -64 + ly as i32;
                let mut count = 0usize;
                for lz in 0..16usize {
                    for lx in 0..16usize {
                        if chunk.sections[0].get_block_by_index((ly << 8) | (lz << 4) | lx)
                            == bedrock_id
                        {
                            count += 1;
                        }
                    }
                }
                let expected = g["bedrock_by_y"][wy.to_string()].as_u64().unwrap() as usize;
                assert_eq!(
                    count, expected,
                    "chunk ({cx},{cz}) y={wy} bedrock count mismatch"
                );
                total_bedrock += count;
            }
            assert_eq!(total_bedrock, expected_total_bedrock);

            // 3. Ocean surface at (0, 62, 0) in chunk (0, 0) is minecraft:water (sec 7, ly 14).
            if cx == 0 && cz == 0 {
                let state_y62 = chunk.sections[7].get_block_by_index(14 << 8);
                assert_eq!(
                    state_y62, water_id,
                    "chunk (0,0) column (0,0) y=62 must be water"
                );
            }
        }
    }
}
