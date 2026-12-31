use super::*;
use crate::worldgen::{CompiledDensityGraph, WorldgenAssets};
use arrow_protocol::nbt::NbtCompound;
use std::collections::{BTreeMap, BTreeSet};

use crate::worldgen_p1::BeardifierDensity;
use arrow_protocol::nbt::NbtTag;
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
    static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let gen_dir = resolve_generated_dir();
        WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
    })
}

fn nether_seed_12345() -> &'static NetherGenerator<'static> {
    static NETHER: OnceLock<NetherGenerator<'static>> = OnceLock::new();
    NETHER.get_or_init(|| {
        NetherGenerator::new(pinned_assets(), 12345)
            .expect("NetherGenerator(12345) must initialize")
    })
}

fn end_seed_12345() -> &'static EndGenerator<'static> {
    static END: OnceLock<EndGenerator<'static>> = OnceLock::new();
    END.get_or_init(|| {
        EndGenerator::new(pinned_assets(), 12345).expect("EndGenerator(12345) must initialize")
    })
}

fn block_name(assets: &WorldgenAssets, state: u32) -> &str {
    assets
        .transforms
        .describe(state)
        .expect("block state must exist in official MC 26.3 registry")
        .name
        .as_str()
}

fn block_prop<'a>(assets: &'a WorldgenAssets, state: u32, key: &str) -> &'a str {
    assets
        .transforms
        .describe(state)
        .expect("block state must exist in official MC 26.3 registry")
        .properties
        .get(key)
        .map(String::as_str)
        .expect("expected block property")
}

fn new_be_nbt(id: &str, pos: [i32; 3]) -> NbtCompound {
    let mut nbt = NbtCompound::new();
    nbt.insert("id", NbtTag::String(id.to_owned()));
    nbt.insert("x", NbtTag::Int(pos[0]));
    nbt.insert("y", NbtTag::Int(pos[1]));
    nbt.insert("z", NbtTag::Int(pos[2]));
    nbt
}

fn chunks_for_bounds(min_x: i32, max_x: i32, min_z: i32, max_z: i32) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    for cx in min_x.div_euclid(16)..=max_x.div_euclid(16) {
        for cz in min_z.div_euclid(16)..=max_z.div_euclid(16) {
            out.push((cx, cz));
        }
    }
    out
}

fn piece_covering_chunks(assets: &WorldgenAssets, piece: &TemplatePiecePlan) -> Vec<(i32, i32)> {
    let template = assets
        .templates
        .get(&piece.template)
        .expect("template must exist in pinned server.jar");
    let a = piece
        .transform
        .block([0, 0, 0])
        .expect("template origin corner");
    let b = piece
        .transform
        .block([
            template.size[0] - 1,
            template.size[1] - 1,
            template.size[2] - 1,
        ])
        .expect("template far corner");
    chunks_for_bounds(
        a[0].min(b[0]),
        a[0].max(b[0]),
        a[2].min(b[2]),
        a[2].max(b[2]),
    )
}

#[test]
fn wg43_nether_generator_bedrock_terrain_biomes_and_determinism() {
    let assets = pinned_assets();
    let settings = nether_settings(assets).expect("official MC 26.3 nether settings");
    assert_eq!(settings.min_y, 0);
    assert_eq!(settings.height, 128);
    assert_eq!(settings.sea_level, 32);
    assert!(settings.legacy_random_source);
    assert!(!settings.disable_mob_generation);

    // Exact 5 Nether biome preset centers + nonfinite fail-closed.
    let mut sampler = NetherBiomeSampler::default();
    assert_eq!(sampler.find(0.0, 0.0).unwrap(), "minecraft:nether_wastes");
    assert_eq!(
        sampler.find(0.0, -0.5).unwrap(),
        "minecraft:soul_sand_valley"
    );
    assert_eq!(sampler.find(0.4, 0.0).unwrap(), "minecraft:crimson_forest");
    assert_eq!(sampler.find(0.0, 0.5).unwrap(), "minecraft:warped_forest");
    assert_eq!(sampler.find(-0.5, 0.0).unwrap(), "minecraft:basalt_deltas");
    assert!(sampler.find(f32::NAN, 0.0).is_err());
    assert!(sampler.find(0.0, f32::INFINITY).is_err());

    let nether = nether_seed_12345();
    assert!(nether.compiled_density_graph().node_count() > 0);
    assert!(!nether.compiled_density_graph().has_aquifers());

    let chunk_a = nether.generate_chunk(0, 0).expect("nether chunk (0,0)");
    let chunk_b = nether
        .generate_chunk(0, 0)
        .expect("nether chunk (0,0) repeat");
    let fresh_nether = NetherGenerator::new(assets, 12345).expect("fresh nether(12345)");
    let chunk_fresh = fresh_nether
        .generate_chunk(0, 0)
        .expect("fresh nether chunk (0,0)");
    let empty_beard = BeardifierDensity::from_actual_pieces(Vec::new(), Vec::new());
    let chunk_beard = nether
        .generate_chunk_with_structures(0, 0, &empty_beard)
        .expect("nether chunk with empty beardifier");

    assert_eq!(chunk_a.kind(), DimensionKind::Nether);
    assert_eq!(chunk_a.chunk(), (0, 0));
    assert_eq!(chunk_a.min_y(), 0);
    assert_eq!(chunk_a.height(), 256);
    assert!(chunk_a.end_crystal_intents().is_empty());

    // Determinism across repeated calls, fresh generator, and empty beardifier.
    for s in 0..16usize {
        let sec_a = chunk_a.block_section(s).expect("nether block section");
        assert_eq!(sec_a.len(), 4096);
        assert_eq!(sec_a, chunk_b.block_section(s).unwrap());
        assert_eq!(sec_a, chunk_fresh.block_section(s).unwrap());
        assert_eq!(sec_a, chunk_beard.block_section(s).unwrap());

        let bio_a = chunk_a.biome_section(s).expect("nether biome section");
        assert_eq!(bio_a.len(), 64);
        assert_eq!(bio_a, chunk_b.biome_section(s).unwrap());
        assert_eq!(bio_a, chunk_fresh.biome_section(s).unwrap());
        for biome in bio_a {
            assert!(
                DimensionKind::Nether.biome_ids().contains(&biome.as_str()),
                "unexpected nether biome {biome}"
            );
        }
    }
    assert!(chunk_a.block_section(16).is_none());
    assert!(chunk_a.biome_section(16).is_none());

    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
    let netherrack = default_state(&assets.transforms, "minecraft:netherrack").unwrap();
    let lava = default_state(&assets.transforms, "minecraft:lava").unwrap();

    // Physical bounds 0..256: sections 8..16 (y=128..256) are strictly air.
    for s in 8..16usize {
        assert!(
            chunk_a
                .block_section(s)
                .unwrap()
                .iter()
                .all(|&state| state == air),
            "nether y>=128 section {s} must be pure air"
        );
    }
    assert!(chunk_a.block([0, -1, 0]).is_err());
    assert!(chunk_a.block([0, 256, 0]).is_err());
    assert!(chunk_a.block([16, 64, 0]).is_err());

    // Bedrock floor y=0 (256/256) and bedrock ceiling y=127 (256/256).
    let mut floor_bedrock = 0usize;
    let mut ceil_bedrock = 0usize;
    let mut floor_band_bedrock = 0usize;
    let mut ceil_band_bedrock = 0usize;
    let mut netherrack_count = 0usize;
    let mut lava_below_sea = 0usize;
    for lx in 0..16 {
        for lz in 0..16 {
            if chunk_a.block([lx, 0, lz]).unwrap() == bedrock {
                floor_bedrock += 1;
            }
            if chunk_a.block([lx, 127, lz]).unwrap() == bedrock {
                ceil_bedrock += 1;
            }
            for y in 1..=4 {
                if chunk_a.block([lx, y, lz]).unwrap() == bedrock {
                    floor_band_bedrock += 1;
                }
            }
            for y in 123..=126 {
                if chunk_a.block([lx, y, lz]).unwrap() == bedrock {
                    ceil_band_bedrock += 1;
                }
            }
            for y in 1..127 {
                let st = chunk_a.block([lx, y, lz]).unwrap();
                if st == netherrack {
                    netherrack_count += 1;
                } else if st == lava && y < 32 {
                    lava_below_sea += 1;
                }
            }
        }
    }
    assert_eq!(floor_bedrock, 256, "nether y=0 must be solid bedrock");
    assert_eq!(ceil_bedrock, 256, "nether y=127 must be solid bedrock");
    assert!(
        floor_band_bedrock > 0 && floor_band_bedrock < 1024,
        "nether y=1..=4 bedrock gradient expected, got {floor_band_bedrock}"
    );
    assert!(
        ceil_band_bedrock > 0 && ceil_band_bedrock < 1024,
        "nether y=123..=126 bedrock gradient expected, got {ceil_band_bedrock}"
    );
    assert!(
        netherrack_count > 1000,
        "expected substantial netherrack in nether chunk, got {netherrack_count}"
    );

    // Ensure lava ocean (< y=32) appears in chunk (0,0) or via fast column scan -> full chunk generation.
    if lava_below_sea == 0 {
        let mut lava_chunk_coord = None;
        'lava_scan: for cx in (-24..=24).step_by(2) {
            for cz in (-24..=24).step_by(2) {
                let probe = nether
                    .base_column(cx * 16 + 8, cz * 16 + 8)
                    .expect("nether lava probe base_column");
                if probe[1..32].contains(&lava) {
                    lava_chunk_coord = Some((cx, cz));
                    break 'lava_scan;
                }
            }
        }
        let (lcx, lcz) = lava_chunk_coord.expect("must locate a Nether lava sea chunk");
        let c = nether
            .generate_chunk(lcx, lcz)
            .expect("nether lava sea chunk");
        let bx = lcx * 16;
        let bz = lcz * 16;
        for lx in 0..16 {
            for lz in 0..16 {
                for y in 1..32 {
                    if c.block([bx + lx, y, bz + lz]).unwrap() == lava {
                        lava_below_sea += 1;
                    }
                }
            }
        }
    }
    assert!(
        lava_below_sea > 0,
        "expected nether lava sea below y=32 across sampled chunks"
    );

    // base_column spans physical 0..256 with air above noise height 128.
    let col = nether.base_column(0, 0).expect("nether base_column");
    assert_eq!(col.len(), 256);
    assert!(col[128..256].iter().all(|&s| s == air));

    // Different seed produces genuinely distinct terrain.
    let other_nether = NetherGenerator::new(assets, 99999).expect("nether(99999)");
    let chunk_other = other_nether
        .generate_chunk(0, 0)
        .expect("nether(99999) (0,0)");
    let any_diff = (0..8usize)
        .any(|s| chunk_a.block_section(s).unwrap() != chunk_other.block_section(s).unwrap());
    assert!(
        any_diff,
        "different Nether seeds must produce different terrain"
    );

    // Wide biome distribution across Nether world produces all 5 Nether biomes.
    let mut seen_biomes = BTreeSet::new();
    for qx in (-320..=320).step_by(32) {
        for qz in (-320..=320).step_by(32) {
            let biome = nether
                .sample_biome(qx, 16, qz)
                .expect("nether sample_biome");
            seen_biomes.insert(biome);
        }
    }
    for expected in DimensionKind::Nether.biome_ids() {
        assert!(
            seen_biomes.contains(expected),
            "expected Nether biome {expected} in world distribution, got {seen_biomes:?}"
        );
    }

    // Fail-closed guards: horizontal world bound & DimensionChunk::from_postimage validation.
    assert!(nether.generate_chunk(2_000_000, 0).is_err());
    let bad_sections = vec![vec![air; 4096]; 15];
    let good_biomes = vec![vec!["minecraft:nether_wastes".to_owned(); 64]; 16];
    assert!(
        DimensionChunk::from_postimage(
            assets,
            DimensionKind::Nether,
            0,
            0,
            bad_sections,
            good_biomes
        )
        .is_err()
    );
    let good_sections = vec![vec![air; 4096]; 16];
    let cross_dim_biomes = vec![vec!["minecraft:the_end".to_owned(); 64]; 16];
    assert!(
        DimensionChunk::from_postimage(
            assets,
            DimensionKind::Nether,
            0,
            0,
            good_sections,
            cross_dim_biomes
        )
        .is_err()
    );
}

#[test]
fn wg43_end_generator_islands_erosion_routing_and_determinism() {
    let assets = pinned_assets();
    let settings = end_settings(assets).expect("official MC 26.3 end settings");
    assert_eq!(settings.min_y, 0);
    assert_eq!(settings.height, 128);
    assert_eq!(settings.sea_level, 0);
    assert!(settings.legacy_random_source);
    assert!(settings.disable_mob_generation);

    let end = end_seed_12345();
    assert!(end.compiled_density_graph().node_count() > 0);
    assert!(!end.compiled_density_graph().has_aquifers());

    // Main island chunk (0,0): central radius^2 <= 4096 -> strictly minecraft:the_end, no spikes.
    let chunk_a = end.generate_chunk(0, 0).expect("end chunk (0,0)");
    let chunk_b = end.generate_chunk(0, 0).expect("end chunk (0,0) repeat");
    let fresh_end = EndGenerator::new(assets, 12345).expect("fresh end(12345)");
    let chunk_fresh = fresh_end.generate_chunk(0, 0).expect("fresh end (0,0)");
    let terrain_only = end
        .generate_terrain_chunk(0, 0, None)
        .expect("end terrain (0,0)");

    assert_eq!(chunk_a.kind(), DimensionKind::End);
    assert_eq!(chunk_a.min_y(), 0);
    assert_eq!(chunk_a.height(), 256);
    assert!(chunk_a.end_crystal_intents().is_empty());

    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let end_stone = default_state(&assets.transforms, "minecraft:end_stone").unwrap();

    let mut end_stone_count = 0usize;
    for s in 0..16usize {
        let sec = chunk_a.block_section(s).expect("end block section");
        assert_eq!(sec, chunk_b.block_section(s).unwrap());
        assert_eq!(sec, chunk_fresh.block_section(s).unwrap());
        assert_eq!(sec, terrain_only.block_section(s).unwrap());
        if s >= 8 {
            assert!(
                sec.iter().all(|&st| st == air),
                "end (0,0) y>=128 must be air"
            );
        } else {
            end_stone_count += sec.iter().filter(|&&st| st == end_stone).count();
        }
        let bio = chunk_a.biome_section(s).expect("end biome section");
        assert!(bio.iter().all(|b| b == "minecraft:the_end"));
    }
    assert!(
        end_stone_count > 1000,
        "central End island chunk (0,0) must have substantial end_stone, got {end_stone_count}"
    );

    let col = end.base_column(0, 0).expect("end base_column");
    assert_eq!(col.len(), 256);
    assert!(col[128..256].iter().all(|&s| s == air));

    // Outer-island erosion routing: verify EndIslandSampler agrees with EndGenerator::sample_biome
    // and exercises all 4 outer biome thresholds (>0.25, >=-0.0625, >=-0.21875, <-0.21875).
    let island_sampler = EndIslandSampler::new(12345).expect("EndIslandSampler(12345)");
    assert_eq!(island_sampler.biome(0, 0).unwrap(), "minecraft:the_end");
    assert_eq!(island_sampler.biome(256, 0).unwrap(), "minecraft:the_end");

    let mut outer_biomes = BTreeMap::<&'static str, (i32, i32)>::new();
    for cx in 65..=145 {
        for cz in (-20..=20).step_by(4) {
            let qx = cx * 4;
            let qz = cz * 4;
            let from_sampler = island_sampler.biome(qx, qz).expect("sampler biome");
            let from_generator = end.sample_biome(qx, 16, qz).expect("generator biome");
            assert_eq!(
                from_sampler, from_generator,
                "EndIslandSampler and EndGenerator disagreed at chunk ({cx},{cz})"
            );
            let e = island_sampler.erosion(cx * 16 + 8, cz * 16 + 8);
            let expected = if e > 0.25 {
                "minecraft:end_highlands"
            } else if e >= -0.0625 {
                "minecraft:end_midlands"
            } else if e < -0.21875 {
                "minecraft:small_end_islands"
            } else {
                "minecraft:end_barrens"
            };
            assert_eq!(from_generator, expected);
            outer_biomes.entry(from_generator).or_insert((cx, cz));
            if outer_biomes.len() == 4 {
                break;
            }
        }
        if outer_biomes.len() == 4 {
            break;
        }
    }
    for required in [
        "minecraft:end_highlands",
        "minecraft:end_midlands",
        "minecraft:end_barrens",
        "minecraft:small_end_islands",
    ] {
        assert!(
            outer_biomes.contains_key(required),
            "expected outer End biome {required}, found {outer_biomes:?}"
        );
    }

    // Generate an outer end_highlands chunk and verify end_stone + outer biome + 0 spike crystals.
    let (hx, hz) = outer_biomes["minecraft:end_highlands"];
    let outer_chunk = end
        .generate_chunk(hx, hz)
        .expect("outer end_highlands chunk");
    assert!(outer_chunk.end_crystal_intents().is_empty());
    let outer_stone: usize = (0..8usize)
        .map(|s| {
            outer_chunk
                .block_section(s)
                .unwrap()
                .iter()
                .filter(|&&st| st == end_stone)
                .count()
        })
        .sum();
    assert!(
        outer_stone > 100,
        "outer end_highlands chunk ({hx},{hz}) must contain end_stone, got {outer_stone}"
    );
    assert!(
        outer_chunk
            .biome_section(4)
            .unwrap()
            .iter()
            .all(|b| b == "minecraft:end_highlands")
    );
}

#[test]
fn wg43_end_spikes_and_podium_placement_and_dragon_fight_selection() {
    let assets = pinned_assets();
    let obsidian = default_state(&assets.transforms, "minecraft:obsidian").unwrap();
    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
    let end_stone = default_state(&assets.transforms, "minecraft:end_stone").unwrap();
    let end_portal = default_state(&assets.transforms, "minecraft:end_portal").unwrap();

    // 1. Validate 10 spikes across multiple seeds (radius 42, heights 76+3v, guarded v=1|2).
    for seed in [12345i64, 0, -42] {
        let spikes = end_spikes(seed).expect("end_spikes");
        assert_eq!(spikes.len(), 10);
        let mut heights = BTreeSet::new();
        let mut guarded_heights = BTreeSet::new();
        for (i, s) in spikes.iter().enumerate() {
            let angle = 2.0 * (-std::f64::consts::PI + 0.3141592653589793 * i as f64);
            assert_eq!(s.center_x, (42.0 * angle.cos()).floor() as i32);
            assert_eq!(s.center_z, (42.0 * angle.sin()).floor() as i32);
            assert!((s.height - 76) % 3 == 0);
            let v = (s.height - 76) / 3;
            assert!((0..10).contains(&v));
            assert_eq!(s.radius, 2 + v / 3);
            assert_eq!(s.guarded, v == 1 || v == 2);
            assert!(heights.insert(s.height));
            if s.guarded {
                assert!(guarded_heights.insert(s.height));
            }
        }
        assert_eq!(heights.len(), 10);
        assert_eq!(guarded_heights, BTreeSet::from([79, 82]));
    }

    // 2. Plan a guarded spike across all overlapping chunks and inspect pillar + iron bars cage + crystal.
    let spikes = end_spikes(12345).unwrap();
    let guarded_spike = spikes
        .iter()
        .copied()
        .find(|s| s.guarded)
        .expect("must have guarded spike");
    let spike_chunks = chunks_for_bounds(
        guarded_spike.center_x - guarded_spike.radius - 2,
        guarded_spike.center_x + guarded_spike.radius + 2,
        guarded_spike.center_z - guarded_spike.radius - 2,
        guarded_spike.center_z + guarded_spike.radius + 2,
    );
    let mut spike_blocks = BTreeMap::<[i32; 3], u32>::new();
    let mut crystals = Vec::new();
    for (cx, cz) in spike_chunks {
        let clip = ChunkClip::new(cx, cz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
        let plan = plan_spike_chunk(assets, 12345, clip).expect("plan_spike_chunk");
        for w in plan.blocks {
            assert_eq!(w.operation, BlockPlanOperation::Set);
            spike_blocks.insert(w.position, w.state);
        }
        crystals.extend(plan.crystals);
    }
    // Pillar center is obsidian from y=0..height.
    for y in 0..guarded_spike.height {
        assert_eq!(
            spike_blocks.get(&[guarded_spike.center_x, y, guarded_spike.center_z]),
            Some(&obsidian)
        );
    }
    // Guarded iron_bars cage corner (-2, height, -2) connects south & east only; roof center connects all 4.
    let corner_pos = [
        guarded_spike.center_x - 2,
        guarded_spike.height,
        guarded_spike.center_z - 2,
    ];
    let corner_state = *spike_blocks
        .get(&corner_pos)
        .expect("guarded cage corner must be placed");
    assert_eq!(block_name(assets, corner_state), "minecraft:iron_bars");
    assert_eq!(block_prop(assets, corner_state, "north"), "false");
    assert_eq!(block_prop(assets, corner_state, "south"), "true");
    assert_eq!(block_prop(assets, corner_state, "west"), "false");
    assert_eq!(block_prop(assets, corner_state, "east"), "true");

    let roof_pos = [
        guarded_spike.center_x,
        guarded_spike.height + 3,
        guarded_spike.center_z,
    ];
    let roof_state = *spike_blocks
        .get(&roof_pos)
        .expect("guarded cage roof center must be placed");
    assert_eq!(block_name(assets, roof_state), "minecraft:iron_bars");
    for dir in ["north", "south", "west", "east"] {
        assert_eq!(block_prop(assets, roof_state, dir), "true");
    }
    let matching_crystal = crystals
        .iter()
        .find(|c| {
            c.pedestal
                == [
                    guarded_spike.center_x,
                    guarded_spike.height,
                    guarded_spike.center_z,
                ]
        })
        .expect("guarded spike must emit crystal placement");
    assert_eq!(
        matching_crystal.position,
        [
            f64::from(guarded_spike.center_x) + 0.5,
            f64::from(guarded_spike.height + 1),
            f64::from(guarded_spike.center_z) + 0.5,
        ]
    );

    // 3. EndGenerator::generate_chunk integrates spike obsidian + iron bars + crystal intent.
    let end = end_seed_12345();
    let scx = guarded_spike.center_x.div_euclid(16);
    let scz = guarded_spike.center_z.div_euclid(16);
    let spike_chunk = end
        .generate_chunk(scx, scz)
        .expect("end spike chunk generation");
    assert_eq!(
        spike_chunk
            .block([
                guarded_spike.center_x,
                guarded_spike.height - 1,
                guarded_spike.center_z,
            ])
            .unwrap(),
        obsidian
    );
    assert!(spike_chunk.end_crystal_intents().iter().any(|c| {
        c.pedestal
            == [
                guarded_spike.center_x,
                guarded_spike.height,
                guarded_spike.center_z,
            ]
    }));

    // Invalid vertical clip fails closed.
    let bad_clip = ChunkClip::new(0, 0, -64, 320).unwrap();
    assert!(plan_spike_chunk(assets, 12345, bad_clip).is_err());

    // 4. EndPodium inactive & active placement across all 4 origin-adjacent chunks (-1..=0, -1..=0).
    let mut inactive_map = BTreeMap::<[i32; 3], BlockPlacement>::new();
    let mut active_map = BTreeMap::<[i32; 3], BlockPlacement>::new();
    for (cx, cz) in [(-1, -1), (-1, 0), (0, -1), (0, 0)] {
        let clip = ChunkClip::new(cx, cz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
        for w in plan_end_podium(assets, 64, false, clip).expect("inactive podium") {
            assert_eq!(w.operation, BlockPlanOperation::Set);
            inactive_map.insert(w.position, w);
        }
        for w in plan_end_podium(assets, 64, true, clip).expect("active podium") {
            active_map.insert(w.position, w);
        }
    }
    for y in 64..68 {
        assert_eq!(inactive_map[&[0, y, 0]].state, bedrock);
        assert_eq!(active_map[&[0, y, 0]].state, bedrock);
    }
    for (dx, dz, dir) in [
        (0, -1, "north"),
        (1, 0, "east"),
        (0, 1, "south"),
        (-1, 0, "west"),
    ] {
        let st = inactive_map[&[dx, 66, dz]].state;
        assert_eq!(block_name(assets, st), "minecraft:wall_torch");
        assert_eq!(block_prop(assets, st, "facing"), dir);
    }
    // Floor y=63: inner bedrock, outer rim end_stone.
    assert_eq!(inactive_map[&[0, 63, 0]].state, bedrock);
    assert_eq!(inactive_map[&[3, 63, 0]].state, end_stone);
    // Basin y=64 at (1, 64, 0): inactive -> air (Set), active -> end_portal (DropPreviousIfDifferentThenSet).
    assert_eq!(inactive_map[&[1, 64, 0]].state, air);
    assert_eq!(inactive_map[&[1, 64, 0]].operation, BlockPlanOperation::Set);
    assert_eq!(active_map[&[1, 64, 0]].state, end_portal);
    assert_eq!(
        active_map[&[1, 64, 0]].operation,
        BlockPlanOperation::DropPreviousIfDifferentThenSet
    );

    // apply_static_block_plan accepts inactive podium (all Set) and rejects active podium drop-ops.
    let mut chunk00 = end.generate_chunk(0, 0).expect("end (0,0)");
    let clip00 = ChunkClip::new(0, 0, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
    let inactive00 = plan_end_podium(assets, 64, false, clip00).unwrap();
    let active00 = plan_end_podium(assets, 64, true, clip00).unwrap();
    assert!(chunk00.apply_static_block_plan(assets, &active00).is_err());
    chunk00
        .apply_static_block_plan(assets, &inactive00)
        .expect("inactive podium static plan applies cleanly");
    assert_eq!(chunk00.block([0, 67, 0]).unwrap(), bedrock);

    // 5. EndFightPodium::select + EndGenerator::project_fight_podium.
    let saved = EndFightPodium::select(
        assets,
        Some([0, 72, 0]),
        0,
        0,
        true,
        |_, _| unreachable!("saved podium must not query heightmap"),
        |_| unreachable!("saved podium must not query terrain"),
    )
    .expect("saved fight podium");
    assert_eq!(saved.position, [0, 72, 0]);
    assert!(saved.active);

    let projected = end
        .project_fight_podium(0, 0, saved)
        .expect("project_fight_podium");
    let direct = plan_end_podium_at(assets, [0, 72, 0], true, clip00).unwrap();
    assert_eq!(projected.len(), direct.len());

    // Unsaved selection descends through existing bedrock above y=63 and clamps low height to y=1.
    let descended = EndFightPodium::select(
        assets,
        None,
        0,
        0,
        false,
        |_, _| Ok(68),
        |p| Ok(if p[1] >= 65 { bedrock } else { end_stone }),
    )
    .expect("unsaved descended podium");
    assert_eq!(descended.position, [0, 64, 0]);

    let clamped = EndFightPodium::select(assets, None, 0, 0, false, |_, _| Ok(0), |_| Ok(air))
        .expect("clamped podium");
    assert_eq!(clamped.position, [0, 1, 0]);

    assert!(
        EndFightPodium::select(
            assets,
            Some([0, 0, 0]),
            0,
            0,
            false,
            |_, _| Ok(64),
            |_| Ok(air)
        )
        .is_err()
    );
    assert!(
        EndFightPodium::select(
            assets,
            Some([0, 253, 0]),
            0,
            0,
            false,
            |_, _| Ok(64),
            |_| Ok(air)
        )
        .is_err()
    );
}

#[test]
fn wg43_world_spawn_finder_and_initial_mob_spawner() {
    let assets = pinned_assets();
    let overworld_settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .expect("official overworld noise settings");
    let end_cfg = end_settings(assets).unwrap();
    let nether_cfg = nether_settings(assets).unwrap();

    // 1. NoiseSpawnFinder against real Overworld CompiledDensityGraph + official spawn_target.
    let ow_graph = CompiledDensityGraph::compile_overworld(assets, 12345)
        .expect("overworld compiled density graph");
    let mut cursor = ow_graph.cursor();
    let real_suggestion =
        WorldSpawnFinder::noise_suggestion(overworld_settings, |name, x, y, z| {
            if let Ok(v) = cursor.named(name, x, y, z) {
                Ok(v)
            } else {
                let key = name.strip_prefix("minecraft:").unwrap_or(name);
                Ok(cursor.router(key, x, y, z)?)
            }
        })
        .expect("real overworld NoiseSpawnFinder must succeed");
    let mut cursor2 = ow_graph.cursor();
    let real_suggestion_repeat =
        WorldSpawnFinder::noise_suggestion(overworld_settings, |name, x, y, z| {
            if let Ok(v) = cursor2.named(name, x, y, z) {
                Ok(v)
            } else {
                let key = name.strip_prefix("minecraft:").unwrap_or(name);
                Ok(cursor2.router(key, x, y, z)?)
            }
        })
        .expect("repeat real overworld NoiseSpawnFinder");
    assert_eq!(real_suggestion, real_suggestion_repeat);
    assert!(real_suggestion.fitness >= 0);
    assert!(real_suggestion.x.abs() <= 2560 && real_suggestion.z.abs() <= 2560);

    // Analytic pocket test verifies spiral finds zero-distance climate pocket, plus fail-closed guards.
    let analytic = WorldSpawnFinder::noise_suggestion(overworld_settings, |_name, x, _y, z| {
        let dx = f64::from(x - 128);
        let dz = f64::from(z + 96);
        let dist = (dx * dx + dz * dz).sqrt();
        Ok(if dist <= 40.0 { 0.0 } else { 5.0 })
    })
    .expect("analytic NoiseSpawnFinder");
    assert!(
        (analytic.x - 128).abs() <= 40 && (analytic.z + 96).abs() <= 40,
        "expected spawn suggestion near (128,-96), got {analytic:?}"
    );
    assert!(
        WorldSpawnFinder::noise_suggestion(overworld_settings, |_, _, _, _| Ok(f32::NAN)).is_err()
    );
    // Nether/End have empty spawn_target -> fail closed.
    assert!(WorldSpawnFinder::noise_suggestion(nether_cfg, |_, _, _, _| Ok(0.0)).is_err());
    assert!(WorldSpawnFinder::noise_suggestion(end_cfg, |_, _, _, _| Ok(0.0)).is_err());

    // 2. WorldSpawnFinder::find_spawn 11x11 chunk spiral order + fluid/surface/ceiling/none guards.
    let mut visited_chunks = Vec::new();
    let mut seen_chunks = BTreeSet::new();
    let no_spawn = WorldSpawnFinder::find_spawn(
        NoiseSpawnSuggestion {
            x: 0,
            z: 0,
            fitness: 0,
        },
        |bx, bz| {
            let c = (bx.div_euclid(16), bz.div_euclid(16));
            if seen_chunks.insert(c) {
                visited_chunks.push(c);
            }
            Ok(SpawnColumn {
                min_y: -64,
                max_y_exclusive: 320,
                motion_blocking: 62,
                world_surface: 62,
                ocean_floor: 40, // water-covered -> skipped
                ceiling_generator_spawn_height: None,
            })
        },
        |_, _, _| unreachable!("water-covered column must be skipped before block checks"),
    )
    .expect("empty 11x11 search returns Ok(None)");
    assert_eq!(no_spawn, None);
    assert_eq!(visited_chunks.len(), 121, "must visit all 11x11=121 chunks");
    assert_eq!(
        &visited_chunks[..9],
        &[
            (0, 0),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
            (0, -1),
            (1, -1),
        ]
    );
    for &(cx, cz) in &visited_chunks {
        assert!((-5..=5).contains(&cx) && (-5..=5).contains(&cz));
    }

    // Finds first full upward collision face scanning downward, skipping fluid-blocked column (0,0).
    let found = WorldSpawnFinder::find_spawn(
        NoiseSpawnSuggestion {
            x: 0,
            z: 0,
            fitness: 0,
        },
        |_bx, _bz| {
            Ok(SpawnColumn {
                min_y: -64,
                max_y_exclusive: 320,
                motion_blocking: 70,
                world_surface: 70,
                ocean_floor: 70,
                ceiling_generator_spawn_height: Some(68),
            })
        },
        |bx, y, bz| {
            if bx == 0 && bz == 0 {
                // Fluid at top breaks scan for column (0,0).
                Ok(SpawnBlockGeometry {
                    fluid_empty: false,
                    full_upward_collision_face: false,
                })
            } else {
                Ok(SpawnBlockGeometry {
                    fluid_empty: true,
                    full_upward_collision_face: y == 67,
                })
            }
        },
    )
    .expect("valid spawn column must be found");
    assert_eq!(found, Some([0, 68, 1]));

    // 3. InitialMobSpawner against real MC 26.3 biome creature tables.
    const {
        assert!(
            arrow_protocol::generated::REPORTS_REGISTRIES_LOADED,
            "InitialMobSpawner::creature_table requires official MC 26.3 entity_type registry \
                 (run in main repo with generated/reports/ or set ARROW_REPORTS_DIR=<main-repo>/generated/reports)"
        );
    };
    let plains_table = InitialMobSpawner::creature_table(assets, "minecraft:plains")
        .expect("plains creature table");
    assert!(plains_table.probability > 0.0 && plains_table.probability < 1.0);
    assert!(
        !plains_table.entries.is_empty(),
        "minecraft:plains must have natural creature spawns"
    );
    let plains_entities: BTreeSet<&str> = plains_table
        .entries
        .iter()
        .map(|e| e.entity.as_str())
        .collect();
    assert!(plains_entities.contains("minecraft:sheep"));
    assert!(plains_entities.contains("minecraft:cow"));
    assert!(plains_entities.contains("minecraft:pig"));

    let end_table = InitialMobSpawner::creature_table(assets, "minecraft:the_end")
        .expect("the_end creature table");
    assert!(end_table.entries.is_empty());
    assert!(InitialMobSpawner::creature_table(assets, "minecraft:nonexistent_biome").is_err());

    // Disabled by dimension settings (End) or spawn_mobs=false.
    assert!(
        InitialMobSpawner::first_group(assets, end_cfg, 12345, 0, 0, "minecraft:plains", true)
            .unwrap()
            .is_none()
    );
    assert!(
        InitialMobSpawner::first_group(
            assets,
            overworld_settings,
            12345,
            0,
            0,
            "minecraft:plains",
            false
        )
        .unwrap()
        .is_none()
    );

    // Scan 64 plains chunks to verify both Some(FirstCreatureGroup) and None outcomes + determinism.
    let mut spawned = Vec::new();
    let mut skipped = 0usize;
    for cx in 0..64 {
        let group = InitialMobSpawner::first_group(
            assets,
            overworld_settings,
            12345,
            cx,
            0,
            "minecraft:plains",
            true,
        )
        .expect("first_group plains");
        if let Some(g) = group {
            let entry = plains_table
                .entries
                .iter()
                .find(|e| e.entity == g.entity)
                .expect("spawned creature must belong to plains table");
            assert!((entry.min_count..=entry.max_count).contains(&g.count));
            assert!((cx * 16..cx * 16 + 16).contains(&g.origin_x));
            assert!((0..16).contains(&g.origin_z));
            // Determinism check on first spawned chunk.
            if spawned.is_empty() {
                let repeat = InitialMobSpawner::first_group(
                    assets,
                    overworld_settings,
                    12345,
                    cx,
                    0,
                    "minecraft:plains",
                    true,
                )
                .unwrap()
                .expect("deterministic repeat");
                assert_eq!(g.entity, repeat.entity);
                assert_eq!(g.count, repeat.count);
                assert_eq!(g.origin_x, repeat.origin_x);
                assert_eq!(g.origin_z, repeat.origin_z);
            }
            spawned.push(g);
        } else {
            skipped += 1;
        }
    }
    assert!(
        !spawned.is_empty(),
        "expected at least one plains creature group"
    );
    assert!(skipped > 0, "expected probability gate to skip most chunks");
}

#[test]
fn wg43_buried_treasure_igloo_and_shipwreck_structures() {
    let assets = pinned_assets();
    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let sand = default_state(&assets.transforms, "minecraft:sand").unwrap();
    let water = default_state(&assets.transforms, "minecraft:water").unwrap();
    let stone = default_state(&assets.transforms, "minecraft:stone").unwrap();

    // --- Structure 1: minecraft:buried_treasure ---
    let clip00 = ChunkClip::new(0, 0, -64, 320).unwrap();
    for support_name in [
        "minecraft:sandstone",
        "minecraft:stone",
        "minecraft:andesite",
        "minecraft:granite",
        "minecraft:diorite",
    ] {
        let support_id = default_state(&assets.transforms, support_name).unwrap();
        let plan = plan_buried_treasure(assets, clip00, 62, |p| {
            if p == [9, 58, 9] {
                Ok(StructureTerrainBlock {
                    state: support_id,
                    solid_render: true,
                })
            } else if p == [9, 59, 8] {
                // Single solid north neighbor -> chest must face away (south).
                Ok(StructureTerrainBlock {
                    state: stone,
                    solid_render: true,
                })
            } else if p[1] == 59 {
                Ok(StructureTerrainBlock {
                    state: water,
                    solid_render: false,
                })
            } else if p[1] <= 58 {
                Ok(StructureTerrainBlock {
                    state: sand,
                    solid_render: true,
                })
            } else {
                Ok(StructureTerrainBlock {
                    state: air,
                    solid_render: false,
                })
            }
        })
        .expect("buried treasure plan")
        .expect("must locate support block");
        let chest = plan.chest.expect("must plan buried treasure chest");
        assert_eq!(chest.position, [9, 59, 9]);
        assert_eq!(block_name(assets, chest.state), "minecraft:chest");
        // Adjacent water neighbors are filled with sand (solid_render=true) before reorientation,
        // so all 4 horizontal sides are solid -> north->south->west->east.
        assert_eq!(block_prop(assets, chest.state, "facing"), "east");
        assert!(!plan.fills.is_empty());

        // Stamp created chest NBT (nonzero seed + zero seed omission + negative guards).
        let mut chest_nbt = new_be_nbt("minecraft:chest", chest.position);
        chest
            .stamp_created_chest(&mut chest_nbt, || 424242)
            .expect("stamp buried treasure chest");
        assert_eq!(
            chest_nbt.get_str("LootTable"),
            Some(BuriedTreasureChest::LOOT_TABLE)
        );
        assert_eq!(chest_nbt.get_long("LootTableSeed"), Some(424242));
        // Re-stamping fails closed.
        assert!(chest.stamp_created_chest(&mut chest_nbt, || 1).is_err());

        let mut zero_nbt = new_be_nbt("minecraft:chest", chest.position);
        chest
            .stamp_created_chest(&mut zero_nbt, || 0)
            .expect("stamp with zero seed");
        assert!(zero_nbt.get("LootTableSeed").is_none());
    }
    // Single solid-render neighbor (north) with non-liquid non-solid_render glass on other 3 sides -> faces south.
    let glass = default_state(&assets.transforms, "minecraft:glass").unwrap();
    let sandstone_id = default_state(&assets.transforms, "minecraft:sandstone").unwrap();
    let single_solid = plan_buried_treasure(assets, clip00, 62, |p| {
        if p == [9, 58, 9] {
            Ok(StructureTerrainBlock {
                state: sandstone_id,
                solid_render: true,
            })
        } else if p == [9, 59, 8] {
            Ok(StructureTerrainBlock {
                state: stone,
                solid_render: true,
            })
        } else {
            Ok(StructureTerrainBlock {
                state: glass,
                solid_render: false,
            })
        }
    })
    .expect("single-solid buried treasure")
    .expect("must locate sandstone support");
    let single_chest = single_solid.chest.expect("chest expected");
    assert_eq!(block_prop(assets, single_chest.state, "facing"), "south");

    // Existing chest at anchor returns chest: None.
    let chest_default = default_state(&assets.transforms, "minecraft:chest").unwrap();
    let existing_chest = plan_buried_treasure(assets, clip00, 62, |p| {
        if p == [9, 58, 9] {
            Ok(StructureTerrainBlock {
                state: sandstone_id,
                solid_render: true,
            })
        } else if p == [9, 59, 9] {
            Ok(StructureTerrainBlock {
                state: chest_default,
                solid_render: false,
            })
        } else {
            Ok(StructureTerrainBlock {
                state: sand,
                solid_render: true,
            })
        }
    })
    .expect("existing-chest scan")
    .expect("must locate support");
    assert!(existing_chest.chest.is_none());
    // No valid support block returns Ok(None).
    let no_support = plan_buried_treasure(assets, clip00, 62, |_| {
        Ok(StructureTerrainBlock {
            state: sand,
            solid_render: true,
        })
    })
    .expect("no-support scan");
    assert!(no_support.is_none());

    // --- Structure 2: minecraft:igloo ---
    let mut igloo_plain = None;
    let mut igloo_basement = None;
    for cx in 0..64 {
        let start = IglooStart::selected_start(assets, 12345, cx, 0).expect("igloo start");
        if start.basement_units().is_none() && igloo_plain.is_none() {
            igloo_plain = Some(start);
        } else if start.basement_units().is_some() && igloo_basement.is_none() {
            igloo_basement = Some(start);
        }
        if igloo_plain.is_some() && igloo_basement.is_some() {
            break;
        }
    }
    let plain = igloo_plain.expect("must find no-basement igloo");
    let plain_pieces = plain
        .adjust_pieces(assets, |map, _, _| {
            assert_eq!(map, StructureHeightmap::WorldSurfaceWg);
            Ok(70)
        })
        .expect("plain igloo pieces");
    assert_eq!(plain_pieces.len(), 1);
    assert_eq!(plain_pieces[0].template, "minecraft:igloo/top");

    let with_basement = igloo_basement.expect("must find basement igloo");
    let units = with_basement.basement_units().unwrap();
    assert!((4..=11).contains(&units));
    let basement_pieces = with_basement
        .adjust_pieces(assets, |_, _, _| Ok(72))
        .expect("basement igloo pieces");
    assert_eq!(basement_pieces.len(), (units + 1) as usize);
    assert_eq!(basement_pieces[0].template, "minecraft:igloo/bottom");
    assert_eq!(
        basement_pieces.last().unwrap().template,
        "minecraft:igloo/top"
    );

    let mut igloo_blocks = 0usize;
    let mut igloo_entities = 0usize;
    let mut igloo_snow_caps = 0usize;
    let mut igloo_loot = Vec::new();
    let mut igloo_marker_writes = 0usize;
    for piece in basement_pieces {
        for (cx, cz) in piece_covering_chunks(assets, &piece) {
            let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
            let projected = plan_igloo_piece_chunk(assets, piece.clone(), clip)
                .expect("plan_igloo_piece_chunk");
            igloo_blocks += projected.blocks.len();
            igloo_entities += projected.entities.len();
            if let Some(cap) = projected.snow_cap {
                assert_eq!(block_name(assets, cap.snow_state), "minecraft:snow_block");
                assert_eq!(
                    cap.below,
                    [cap.position[0], cap.position[1] - 1, cap.position[2]]
                );
                igloo_snow_caps += 1;
            }
            igloo_marker_writes += projected.marker_writes.len();
            igloo_loot.extend(projected.loot);
        }
    }
    assert!(
        igloo_blocks > 200,
        "igloo must project real template blocks"
    );
    assert_eq!(
        igloo_snow_caps, 1,
        "igloo/top must emit one ConditionalSnowCap"
    );
    assert_eq!(
        igloo_loot.len(),
        1,
        "igloo/bottom must emit chest loot marker"
    );
    assert_eq!(igloo_loot[0].loot_table, "minecraft:chests/igloo_chest");
    assert_eq!(igloo_marker_writes, 1);
    assert!(
        igloo_entities >= 2,
        "igloo/bottom template must project villager + zombie_villager entities, got {igloo_entities}"
    );
    let mut igloo_chest_nbt = new_be_nbt("minecraft:chest", igloo_loot[0].position);
    igloo_loot[0]
        .stamp_created_chest(&mut igloo_chest_nbt, || 777)
        .expect("stamp igloo chest");
    assert_eq!(
        igloo_chest_nbt.get_str("LootTable"),
        Some("minecraft:chests/igloo_chest")
    );

    // --- Structures 3 & 4: minecraft:shipwreck & minecraft:shipwreck_beached ---
    for name in SHIPWRECK_BEACHED {
        let id = format!("minecraft:shipwreck/{name}");
        assert!(assets.templates.contains_key(&id), "missing template {id}");
    }
    for name in SHIPWRECK_OCEAN {
        let id = format!("minecraft:shipwreck/{name}");
        assert!(assets.templates.contains_key(&id), "missing template {id}");
    }

    for beached in [false, true] {
        let mut found_loot = false;
        let mut total_blocks = 0usize;
        for cx in 0..24 {
            let start = ShipwreckStart::selected_start(assets, 12345, cx, 0, beached)
                .expect("shipwreck start");
            assert!(start.template().starts_with("minecraft:shipwreck/"));
            let piece = start
                .adjust_piece(
                    assets,
                    |map, _, _| {
                        let expected = if beached {
                            StructureHeightmap::WorldSurfaceWg
                        } else {
                            StructureHeightmap::OceanFloorWg
                        };
                        assert_eq!(map, expected);
                        Ok(if beached { 65 } else { 42 })
                    },
                    || Ok(1),
                )
                .expect("shipwreck adjust_piece");
            for (pcx, pcz) in piece_covering_chunks(assets, &piece) {
                let clip = ChunkClip::new(pcx, pcz, -64, 320).unwrap();
                let proj = plan_shipwreck_piece_chunk(assets, piece.clone(), clip)
                    .expect("plan_shipwreck_piece_chunk");
                for b in &proj.blocks {
                    let bname = block_name(assets, b.state);
                    assert_ne!(bname, "minecraft:air");
                    assert_ne!(bname, "minecraft:structure_block");
                }
                total_blocks += proj.blocks.len();
                for loot in &proj.loot {
                    assert!(matches!(
                        loot.loot_table,
                        "minecraft:chests/shipwreck_map"
                            | "minecraft:chests/shipwreck_treasure"
                            | "minecraft:chests/shipwreck_supply"
                    ));
                    found_loot = true;
                }
            }
            if found_loot && total_blocks > 200 {
                break;
            }
        }
        assert!(
            total_blocks > 200,
            "shipwreck beached={beached} must place blocks"
        );
        assert!(
            found_loot,
            "shipwreck beached={beached} must emit chest loot markers"
        );
    }
    // Negative guard: beached stagger >= 3 fails closed.
    let beached_start =
        ShipwreckStart::selected_start(assets, 12345, 0, 0, true).expect("beached start");
    assert!(
        beached_start
            .adjust_piece(assets, |_, _, _| Ok(65), || Ok(3))
            .is_err()
    );
}

#[test]
fn wg43_ocean_ruin_cold_and_warm_with_global_five_block_cap() {
    let assets = pinned_assets();

    // --- Structures 5 & 6: minecraft:ocean_ruin_cold & minecraft:ocean_ruin_warm ---
    for temp in [OceanRuinTemperature::Warm, OceanRuinTemperature::Cold] {
        let (expected_suspicious, expected_arch_loot) = match temp {
            OceanRuinTemperature::Warm => (
                "minecraft:suspicious_sand",
                "minecraft:archaeology/ocean_ruin_warm",
            ),
            OceanRuinTemperature::Cold => (
                "minecraft:suspicious_gravel",
                "minecraft:archaeology/ocean_ruin_cold",
            ),
        };

        let mut saw_cluster = false;
        let mut verified_five_cap_cross_chunk = false;
        let mut saw_chest = false;
        let mut saw_drowned = false;

        for cx in 0..80 {
            let start = OceanRuinStart::selected_start(assets, 12345, cx, 0, temp)
                .expect("ocean ruin start");
            assert!(!start.pieces.is_empty());
            let min_cluster_len = match temp {
                OceanRuinTemperature::Warm => 2,
                OceanRuinTemperature::Cold => 4,
            };
            if start.pieces.len() >= min_cluster_len {
                saw_cluster = true;
            }

            // Shift the first piece across a chunk boundary to stress the global 5-block cap!
            let primary = &start.pieces[0];
            let adjusted_flat = primary
                .adjust(
                    assets,
                    -64,
                    |map, _, _| {
                        assert_eq!(map, StructureHeightmap::OceanFloorWg);
                        Ok(48)
                    },
                    |_| {
                        Ok(OceanRuinTerrain {
                            air: false,
                            fluid_water: false,
                            ice_tag: false,
                        })
                    },
                )
                .expect("ocean ruin adjust flat");
            assert_eq!(adjusted_flat.piece.transform.origin[1], 48);

            // Exercise deep slope lowering on the first chunk.
            if cx == 0 {
                let adjusted_slope = primary
                    .adjust(
                        assets,
                        -64,
                        |_, _, _| Ok(48),
                        |p| {
                            Ok(OceanRuinTerrain {
                                air: false,
                                fluid_water: p[1] > 40,
                                ice_tag: false,
                            })
                        },
                    )
                    .expect("ocean ruin adjust slope");
                assert_eq!(adjusted_slope.piece.transform.origin[1], 41);
            }

            // Move origin X so the piece deliberately straddles two chunks (x % 16 == 13).
            let mut straddling = adjusted_flat.clone();
            let base_chunk_x = straddling.piece.transform.origin[0].div_euclid(16);
            straddling.piece.transform.origin[0] = base_chunk_x * 16 + 13;
            let covering = piece_covering_chunks(assets, &straddling.piece);

            let mut total_suspicious_across_chunks = 0usize;
            let mut expected_whole_count: Option<usize> = None;
            for (pcx, pcz) in &covering {
                let clip = ChunkClip::new(*pcx, *pcz, -64, 320).unwrap();
                let plan = plan_ocean_ruin_piece_chunk(assets, 12345, &straddling, clip, 63)
                    .expect("plan_ocean_ruin_piece_chunk");
                assert!(
                    plan.whole_piece_suspicious_count <= 5,
                    "global archaeology cap must never exceed 5"
                );
                if let Some(prev) = expected_whole_count {
                    assert_eq!(
                        prev, plan.whole_piece_suspicious_count,
                        "whole_piece_suspicious_count must be identical across all chunk clips"
                    );
                } else {
                    expected_whole_count = Some(plan.whole_piece_suspicious_count);
                }
                for b in &plan.blocks {
                    if block_name(assets, b.state) == expected_suspicious {
                        let nbt = b
                            .nbt
                            .as_ref()
                            .expect("suspicious block must carry archaeology NBT");
                        assert_eq!(nbt.get_str("LootTable"), Some(expected_arch_loot));
                        assert!(nbt.get_long("LootTableSeed").is_some());
                        total_suspicious_across_chunks += 1;
                    }
                }
                for chest in &plan.chests {
                    let expected_loot = if straddling.large {
                        "minecraft:chests/underwater_ruin_big"
                    } else {
                        "minecraft:chests/underwater_ruin_small"
                    };
                    assert_eq!(chest.loot.loot_table, expected_loot);
                    let wet = chest.state(assets, true).expect("waterlogged chest");
                    let dry = chest.state(assets, false).expect("dry chest");
                    assert_eq!(block_prop(assets, wet, "waterlogged"), "true");
                    assert_eq!(block_prop(assets, dry, "waterlogged"), "false");
                    saw_chest = true;
                }
                for drowned in &plan.drowned {
                    assert!(drowned.persistent);
                    let expected_repl = if drowned.block_position[1] > 63 {
                        "minecraft:air"
                    } else {
                        "minecraft:water"
                    };
                    assert_eq!(
                        block_name(assets, drowned.marker_replacement_after_native_spawn),
                        expected_repl
                    );
                    saw_drowned = true;
                }
            }
            let whole = expected_whole_count.expect("covering chunks non-empty");
            assert_eq!(
                total_suspicious_across_chunks, whole,
                "sum of suspicious blocks across all covering chunks must equal global count"
            );
            if covering.len() >= 2 && whole == 5 {
                verified_five_cap_cross_chunk = true;
            }
            if saw_cluster && verified_five_cap_cross_chunk && saw_chest && saw_drowned {
                break;
            }
        }
        assert!(saw_cluster, "expected clustered ocean ruin for {temp:?}");
        assert!(
            verified_five_cap_cross_chunk,
            "expected cross-chunk global 5-block cap hit for {temp:?}"
        );
        assert!(saw_chest, "expected ocean ruin chest marker for {temp:?}");
        assert!(
            saw_drowned,
            "expected ocean ruin drowned marker for {temp:?}"
        );
    }
}

#[test]
fn wg43_swamp_hut_and_end_city_structures() {
    let assets = pinned_assets();
    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let dirt = default_state(&assets.transforms, "minecraft:dirt").unwrap();

    // --- Structure 7: minecraft:swamp_hut ---
    let hut = SwampHutStart::selected_start(assets, 12345, 0, 0).expect("swamp hut start");
    let mut hut_blocks = BTreeMap::<[i32; 3], u32>::new();
    let mut fence_postprocess = BTreeSet::new();
    let mut hut_entities = Vec::new();
    let mut persisted_ground = None;

    for (cx, cz) in [(0, 0), (1, 0), (0, 1)] {
        let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
        let maybe = hut
            .plan(
                assets,
                clip,
                SwampHutProgress {
                    previous_ground: persisted_ground,
                    witch_attempted: false,
                    cat_attempted: false,
                },
                |map, _, _| {
                    assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                    Ok(65)
                },
                |p| {
                    Ok(StructureSupportBlock {
                        state: if p[1] >= 62 { air } else { dirt },
                        liquid: false,
                    })
                },
            )
            .expect("swamp hut plan");
        if let Some(plan) = maybe {
            assert_eq!(plan.ground_y, 65);
            persisted_ground = Some(plan.ground_y);
            for w in plan.block_writes {
                hut_blocks.insert(w.position, w.state);
            }
            fence_postprocess.extend(plan.shape_postprocess);
            hut_entities.extend(plan.entities);
        }
    }
    let hut_names: BTreeSet<&str> = hut_blocks
        .values()
        .map(|&s| block_name(assets, s))
        .collect();
    for required in [
        "minecraft:spruce_planks",
        "minecraft:oak_log",
        "minecraft:oak_fence",
        "minecraft:potted_red_mushroom",
        "minecraft:crafting_table",
        "minecraft:cauldron",
        "minecraft:spruce_stairs",
    ] {
        assert!(
            hut_names.contains(required),
            "swamp hut missing expected block {required}"
        );
    }
    assert_eq!(
        fence_postprocess.len(),
        4,
        "swamp hut must record 4 oak fences"
    );
    // Verify downward oak_log support posts extended down to y=62 (stopping before y=61 dirt).
    let support_logs = hut_blocks
        .iter()
        .filter(|(p, st)| p[1] < 65 && block_name(assets, **st) == "minecraft:oak_log")
        .count();
    assert_eq!(
        support_logs, 12,
        "4 posts x 3 air rows (y=64,63,62) = 12 logs"
    );
    assert_eq!(hut_entities.len(), 2);
    assert!(hut_entities.iter().any(|e| e.entity == "minecraft:witch"
        && e.once_flag == "Witch"
        && e.persistent
        && !e.black_cat_structure_tag));
    assert!(hut_entities.iter().any(|e| e.entity == "minecraft:cat"
        && e.once_flag == "Cat"
        && e.persistent
        && e.black_cat_structure_tag));
    // Attempted flags suppress duplicate entity intents.
    let repeat_plan = hut
        .plan(
            assets,
            ChunkClip::new(0, 0, -64, 320).unwrap(),
            SwampHutProgress {
                previous_ground: Some(65),
                witch_attempted: true,
                cat_attempted: true,
            },
            |_, _, _| Ok(65),
            |_| {
                Ok(StructureSupportBlock {
                    state: dirt,
                    liquid: false,
                })
            },
        )
        .unwrap()
        .unwrap();
    assert!(repeat_plan.entities.is_empty());

    // --- Structure 8: minecraft:end_city ---
    // Negative start guards.
    assert!(
        EndCityStart::selected_start(assets, 12345, 80, 0, false, |_, _| Ok(64), |_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(
        EndCityStart::selected_start(assets, 12345, 80, 0, true, |_, _| Ok(59), |_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(
        EndCityStart::selected_start(assets, 12345, 80, 0, true, |_, _| Ok(64), |_| Ok(false))
            .unwrap()
            .is_none()
    );

    // Scan seeds/chunks for an End City that includes a ship (for ElytraFrame) + chests + shulkers.
    let mut city_with_ship = None;
    for cx in 80..220 {
        if let Some(city) =
            EndCityStart::selected_start(assets, 12345, cx, 0, true, |_, _| Ok(64), |_| Ok(true))
                .expect("end city start")
            && city
                .pieces
                .iter()
                .any(|p| p.piece.template == "minecraft:end_city/ship")
        {
            city_with_ship = Some(city);
            break;
        }
    }
    let city = city_with_ship.expect("must find End City generating minecraft:end_city/ship");
    assert!(city.pieces.len() > 5);
    assert!(city.tower_attached);

    let mut total_blocks = 0usize;
    let mut chest_loot = 0usize;
    let mut shulkers = 0usize;
    let mut elytra_frames = 0usize;
    for piece_plan in &city.pieces {
        for (pcx, pcz) in piece_covering_chunks(assets, &piece_plan.piece) {
            let clip = ChunkClip::new(pcx, pcz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
            let proj = plan_end_city_piece_chunk(assets, piece_plan, clip, |_| Ok(true))
                .expect("plan_end_city_piece_chunk");
            total_blocks += proj.blocks.len();
            for loot in &proj.loot {
                assert_eq!(loot.loot_table, "minecraft:chests/end_city_treasure");
                chest_loot += 1;
            }
            for ent in &proj.entities {
                match ent {
                    EndCityEntityIntent::Shulker { .. } => shulkers += 1,
                    EndCityEntityIntent::ElytraFrame { facing, .. } => {
                        assert!(matches!(*facing, "north" | "east" | "south" | "west"));
                        elytra_frames += 1;
                    }
                }
            }
            // spawnable=false suppresses all entity intents cleanly.
            let suppressed = plan_end_city_piece_chunk(assets, piece_plan, clip, |_| Ok(false))
                .expect("suppressed end city projection");
            assert!(suppressed.entities.is_empty());
        }
    }
    assert!(
        total_blocks > 500,
        "end city must place real purpur/brick blocks"
    );
    assert!(chest_loot > 0, "end city must emit end_city_treasure loot");
    assert!(shulkers > 0, "end city must emit Shulker intents");
    assert_eq!(
        elytra_frames, 1,
        "end city ship must emit exactly 1 ElytraFrame intent"
    );
}

#[test]
fn wg43_all_seven_ruined_portal_structures_and_processors() {
    let assets = pinned_assets();
    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
    let lava = default_state(&assets.transforms, "minecraft:lava").unwrap();

    // --- Structures 9..15: All 7 pinned ruined_portal variants ---
    let variants = [
        ("minecraft:ruined_portal", -64, 320, false, false),
        ("minecraft:ruined_portal_desert", -64, 320, false, false),
        ("minecraft:ruined_portal_jungle", -64, 320, false, false),
        ("minecraft:ruined_portal_mountain", -64, 320, false, false),
        ("minecraft:ruined_portal_nether", 0, 128, true, false),
        ("minecraft:ruined_portal_ocean", -64, 320, false, true),
        ("minecraft:ruined_portal_swamp", -64, 320, false, false),
    ];

    let mut saw_jigsaw_followup = false;
    let mut saw_aged_or_crying = false;

    for (id, min_y, max_y, expect_blackstone, expect_ocean_floor) in variants {
        let start = RuinedPortalStart::selected_start(
            assets,
            id,
            RuinedPortalSelection {
                seed: 12345,
                chunk: [4, 7],
                min_y,
                max_y_exclusive: max_y,
            },
            |_map, _, _| Ok(68),
            |_map, p| Ok(p[1] <= 66),
            |_| Ok(true),
            |_| Ok(id == "minecraft:ruined_portal_mountain"),
        )
        .expect("ruined portal start")
        .expect("valid biome must yield RuinedPortalStart");

        assert!(start.piece.template.starts_with("minecraft:ruined_portal/"));
        assert_eq!(start.properties.replace_with_blackstone, expect_blackstone);
        if expect_ocean_floor {
            assert_eq!(start.placement, PortalVerticalPlacement::OnOceanFloor);
        }
        if id == "minecraft:ruined_portal_nether" {
            assert_eq!(start.placement, PortalVerticalPlacement::InNether);
        }
        if id == "minecraft:ruined_portal_desert" {
            assert_eq!(start.placement, PortalVerticalPlacement::PartlyBuried);
        }
        if id == "minecraft:ruined_portal_jungle" {
            assert!(start.properties.mossiness > 0.0);
            assert!(start.properties.vines);
            assert!(start.properties.overgrown);
        }

        let covering = piece_covering_chunks(assets, &start.piece);
        let mut variant_blocks = 0usize;
        let mut blackstone_blocks = 0usize;
        for (pcx, pcz) in covering {
            let clip = ChunkClip::new(pcx, pcz, min_y, max_y).unwrap();
            let proj = plan_ruined_portal_template_chunk(
                assets,
                &start,
                clip,
                |_| Ok(air),
                |_, _| Ok(true),
            )
            .expect("plan_ruined_portal_template_chunk");
            variant_blocks += proj.template_blocks.len();
            if !proj.after_successful_template_place.is_empty() {
                saw_jigsaw_followup = true;
            }
            for b in &proj.template_blocks {
                let bname = block_name(assets, b.state);
                assert_ne!(bname, "minecraft:structure_block");
                if expect_blackstone {
                    assert_ne!(bname, "minecraft:stone_bricks");
                    assert_ne!(bname, "minecraft:iron_bars");
                    if bname.contains("blackstone") || bname == "minecraft:iron_chain" {
                        blackstone_blocks += 1;
                    }
                }
                if expect_ocean_floor {
                    assert_ne!(bname, "minecraft:lava");
                }
                if matches!(
                    bname,
                    "minecraft:crying_obsidian"
                        | "minecraft:cracked_stone_bricks"
                        | "minecraft:mossy_stone_bricks"
                        | "minecraft:mossy_stone_brick_stairs"
                        | "minecraft:mossy_stone_brick_slab"
                        | "minecraft:mossy_stone_brick_wall"
                        | "minecraft:cracked_polished_blackstone_bricks"
                ) {
                    saw_aged_or_crying = true;
                }
            }
        }
        assert!(
            variant_blocks > 20,
            "ruined portal variant {id} must project blocks, got {variant_blocks}"
        );
        if expect_blackstone {
            assert!(
                blackstone_blocks > 0,
                "ruined_portal_nether must apply BlackstoneReplaceProcessor"
            );
        }
    }
    assert!(
        saw_aged_or_crying,
        "expected BlockAgeProcessor to emit aged/crying variants"
    );

    // Explicitly verify features_cannot_replace (bedrock skipped), lava non-full-shape preservation,
    // and jigsaw post-place writes across portals.
    let mut checked_bedrock_and_lava = false;
    for cx in 0..32 {
        let start = RuinedPortalStart::selected_start(
            assets,
            "minecraft:ruined_portal",
            RuinedPortalSelection {
                seed: 12345,
                chunk: [cx, 0],
                min_y: -64,
                max_y_exclusive: 320,
            },
            |_, _, _| Ok(68),
            |_, p| Ok(p[1] <= 66),
            |_| Ok(true),
            |_| Ok(false),
        )
        .unwrap()
        .unwrap();
        let covering = piece_covering_chunks(assets, &start.piece);
        for (pcx, pcz) in covering {
            let clip = ChunkClip::new(pcx, pcz, -64, 320).unwrap();
            let protected = plan_ruined_portal_template_chunk(
                assets,
                &start,
                clip,
                |_| Ok(bedrock),
                |_, _| Ok(true),
            )
            .unwrap();
            assert!(
                protected.template_blocks.is_empty(),
                "bedrock (minecraft:features_cannot_replace) must block all template writes"
            );
            let lava_non_full = plan_ruined_portal_template_chunk(
                assets,
                &start,
                clip,
                |_| Ok(lava),
                |_, _| Ok(false),
            )
            .unwrap();
            for b in &lava_non_full.template_blocks {
                assert_eq!(
                    b.state, lava,
                    "non-full block over lava must revert to lava"
                );
            }
            if !lava_non_full.template_blocks.is_empty() {
                checked_bedrock_and_lava = true;
            }
            if !lava_non_full.after_successful_template_place.is_empty() {
                saw_jigsaw_followup = true;
            }
        }
        if checked_bedrock_and_lava && saw_jigsaw_followup {
            break;
        }
    }
    assert!(checked_bedrock_and_lava);
    assert!(
        saw_jigsaw_followup,
        "pinned ruined portal templates with jigsaw markers must emit post-place writes"
    );

    // Negative guards: unknown portal ID fails closed; valid_biome=false returns Ok(None).
    assert!(
        RuinedPortalStart::selected_start(
            assets,
            "minecraft:ruined_portal_end",
            RuinedPortalSelection {
                seed: 12345,
                chunk: [0, 0],
                min_y: -64,
                max_y_exclusive: 320
            },
            |_, _, _| Ok(64),
            |_, _| Ok(true),
            |_| Ok(true),
            |_| Ok(false)
        )
        .is_err()
    );
    assert!(
        RuinedPortalStart::selected_start(
            assets,
            "minecraft:ruined_portal",
            RuinedPortalSelection {
                seed: 12345,
                chunk: [0, 0],
                min_y: -64,
                max_y_exclusive: 320
            },
            |_, _, _| Ok(64),
            |_, _| Ok(true),
            |_| Ok(false),
            |_| Ok(false)
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn wg43_jungle_pyramid_and_desert_pyramid_with_cellar_archaeology() {
    let assets = pinned_assets();
    let air = default_state(&assets.transforms, "minecraft:air").unwrap();
    let sand = default_state(&assets.transforms, "minecraft:sand").unwrap();
    let sandstone = default_state(&assets.transforms, "minecraft:sandstone").unwrap();

    // --- Structure 16: minecraft:jungle_pyramid ---
    assert!(
        JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, false, |_, _| Ok(70))
            .unwrap()
            .is_none()
    );
    assert!(
        JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(60))
            .unwrap()
            .is_none()
    );

    let jungle = JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(70))
        .expect("jungle start")
        .expect("valid jungle start");

    let mut jungle_progress = JungleTempleProgress::new();
    let mut jungle_blocks = BTreeMap::<[i32; 3], u32>::new();
    let mut jungle_loots = Vec::new();
    let mut moss_rng = LegacyWorldgenRandom::from_seed(77777);

    for (cx, cz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
        let Some(mut state) = jungle
            .begin_chunk(assets, clip, jungle_progress, |map, _, _| {
                assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                Ok(68)
            })
            .expect("jungle begin_chunk")
        else {
            continue;
        };
        loop {
            match state
                .next_step(assets, || Ok(moss_rng.next_float()))
                .expect("jungle next_step")
            {
                JungleTempleStep::Blocks(batch) => {
                    for w in batch {
                        jungle_blocks.insert(w.position, w.state);
                    }
                }
                JungleTempleStep::NativeLoot(intent) => {
                    let expected_table = match intent.flag {
                        JungleLootFlag::Trap1 | JungleLootFlag::Trap2 => {
                            assert!(intent.dispenser_state.is_some());
                            "minecraft:chests/jungle_temple_dispenser"
                        }
                        JungleLootFlag::MainChest | JungleLootFlag::HiddenChest => {
                            assert!(intent.dispenser_state.is_none());
                            "minecraft:chests/jungle_temple"
                        }
                    };
                    assert_eq!(intent.loot_table, expected_table);
                    let be_id = if intent.dispenser_state.is_some() {
                        "minecraft:dispenser"
                    } else {
                        "minecraft:chest"
                    };
                    let mut nbt = new_be_nbt(be_id, intent.position);
                    intent
                        .stamp_created_container(&mut nbt, || 555)
                        .expect("stamp jungle container");
                    assert_eq!(nbt.get_str("LootTable"), Some(expected_table));
                    jungle_loots.push(intent);
                    state
                        .complete_loot(JungleLootReceipt {
                            flag: intent.flag,
                            position: intent.position,
                            placed: true,
                        })
                        .expect("complete_loot");
                }
                JungleTempleStep::Finished(done) => {
                    jungle_progress = done;
                    break;
                }
            }
        }
    }
    assert_eq!(jungle_progress.ground_y, Some(68));
    assert_eq!(jungle_progress.placed, [true; 4]);
    assert_eq!(jungle_loots.len(), 4);
    let jungle_names: BTreeSet<&str> = jungle_blocks
        .values()
        .map(|&s| block_name(assets, s))
        .collect();
    for required in [
        "minecraft:cobblestone",
        "minecraft:mossy_cobblestone",
        "minecraft:chiseled_stone_bricks",
        "minecraft:tripwire_hook",
        "minecraft:tripwire",
        "minecraft:redstone_wire",
        "minecraft:lever",
        "minecraft:sticky_piston",
        "minecraft:repeater",
        "minecraft:vine",
    ] {
        assert!(
            jungle_names.contains(required),
            "jungle pyramid missing expected block {required}"
        );
    }

    // Negative poison guard: invalid RNG float >= 1.0 fails closed and poisons chunk.
    let mut bad_jungle = jungle
        .begin_chunk(
            assets,
            ChunkClip::new(0, 0, -64, 320).unwrap(),
            JungleTempleProgress::new(),
            |_, _, _| Ok(68),
        )
        .unwrap()
        .unwrap();
    assert!(bad_jungle.next_step(assets, || Ok(1.0)).is_err());
    assert!(bad_jungle.next_step(assets, || Ok(0.5)).is_err());

    // --- Structure 17: minecraft:desert_pyramid + cellar archaeology ---
    assert!(
        DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, false, |_, _| Ok(70))
            .unwrap()
            .is_none()
    );
    assert!(
        DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(62))
            .unwrap()
            .is_none()
    );

    let desert = DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(70))
        .expect("desert pyramid start")
        .expect("valid desert start");

    let mut desert_progress = DesertPyramidProgress::default();
    let mut desert_main_blocks = BTreeMap::<[i32; 3], u32>::new();
    let mut desert_cellar_blocks = BTreeMap::<[i32; 3], u32>::new();
    let mut desert_chest_dirs = BTreeSet::new();
    let mut total_archaeology = Vec::new();
    let mut total_arch_suspicious = 0usize;
    let mut total_arch_sand = 0usize;
    let mut roof_rng = LegacyWorldgenRandom::from_seed(88888);

    for (cx, cz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
        let mut main = desert
            .begin_chunk(
                assets,
                clip,
                desert_progress,
                |bound| {
                    assert_eq!(bound, 3);
                    Ok(1)
                },
                |map, _, _| {
                    assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                    Ok(68)
                },
                |p| {
                    Ok(StructureSupportBlock {
                        state: if p[1] >= 60 { air } else { sandstone },
                        liquid: false,
                    })
                },
            )
            .expect("desert begin_chunk");

        for w in &main.blocks {
            desert_main_blocks.insert(w.position, w.state);
        }
        let pending_chests = main.chests.clone();
        for chest in &pending_chests {
            assert_eq!(chest.loot.loot_table, "minecraft:chests/desert_pyramid");
            assert!(desert_chest_dirs.insert(chest.direction_id));
            main.complete_chest(chest.direction_id, chest.loot.position, true)
                .expect("complete desert chest");
        }
        let cellar = main
            .finish_cellar(
                assets,
                12345,
                true,
                || Ok(roof_rng.next_float()),
                |_| Ok(sandstone),
            )
            .expect("finish_cellar");
        desert_progress = cellar.progress;
        for w in cellar.blocks {
            desert_cellar_blocks.insert(w.position, w.state);
        }
        for w in cellar.archaeology_blocks {
            let name = block_name(assets, w.state);
            if name == "minecraft:suspicious_sand" {
                total_arch_suspicious += 1;
            } else if name == "minecraft:sand" {
                total_arch_sand += 1;
            } else {
                panic!("unexpected desert archaeology block {name}");
            }
        }
        total_archaeology.extend(cellar.archaeology);
    }

    assert_eq!(desert_progress.height_position, Some(68));
    assert_eq!(desert_progress.origin_y, Some(67));
    assert_eq!(desert_progress.chests, [true; 4]);
    assert_eq!(desert_chest_dirs, BTreeSet::from([0, 1, 2, 3]));

    let main_names: BTreeSet<&str> = desert_main_blocks
        .values()
        .map(|&s| block_name(assets, s))
        .collect();
    for required in [
        "minecraft:sandstone",
        "minecraft:cut_sandstone",
        "minecraft:chiseled_sandstone",
        "minecraft:orange_terracotta",
        "minecraft:blue_terracotta",
        "minecraft:sandstone_stairs",
        "minecraft:sandstone_slab",
        "minecraft:stone_pressure_plate",
        "minecraft:tnt",
    ] {
        assert!(
            main_names.contains(required),
            "desert pyramid missing expected block {required}"
        );
    }
    let tnt_count = desert_main_blocks
        .values()
        .filter(|&&s| block_name(assets, s) == "minecraft:tnt")
        .count();
    assert_eq!(
        tnt_count, 9,
        "desert pyramid trap pit must place exactly 9 TNT blocks"
    );
    assert!(!desert_cellar_blocks.is_empty());

    // Cellar archaeology: 1 roof + 5..=7 shuffled candidates = 6..=8 suspicious_sand blocks total across all chunks.
    assert!(
        (6..=8).contains(&total_archaeology.len()),
        "expected 6..=8 desert cellar archaeology intents, got {}",
        total_archaeology.len()
    );
    assert_eq!(total_arch_suspicious, total_archaeology.len());
    assert!(
        total_arch_sand > 0,
        "non-selected cellar candidates must become sand"
    );
    let mut unique_arch_pos = BTreeSet::new();
    for intent in &total_archaeology {
        assert_eq!(intent.loot_table, "minecraft:archaeology/desert_pyramid");
        assert!(unique_arch_pos.insert(intent.position));
        let [x, y, z] = intent.position;
        let expected_seed = ((i64::from(x) & 0x3ffffff) << 38)
            | ((i64::from(z) & 0x3ffffff) << 12)
            | (i64::from(y) & 0xfff);
        assert_eq!(intent.loot_seed, expected_seed);

        let mut brush_nbt = new_be_nbt("minecraft:brushable_block", intent.position);
        intent
            .stamp_created_brushable(&mut brush_nbt)
            .expect("stamp brushable block");
        assert_eq!(
            brush_nbt.get_str("LootTable"),
            Some("minecraft:archaeology/desert_pyramid")
        );
        assert_eq!(brush_nbt.get_long("LootTableSeed"), Some(expected_seed));
        assert!(intent.stamp_created_brushable(&mut brush_nbt).is_err());
    }

    // Negative guard: finish_cellar refuses when a chest receipt is still pending.
    let pending_main = desert
        .begin_chunk(
            assets,
            ChunkClip::new(0, 0, -64, 320).unwrap(),
            DesertPyramidProgress::default(),
            |_| Ok(0),
            |_, _, _| Ok(68),
            |_| {
                Ok(StructureSupportBlock {
                    state: sand,
                    liquid: false,
                })
            },
        )
        .unwrap();
    assert!(!pending_main.chests.is_empty());
    assert!(
        pending_main
            .finish_cellar(assets, 12345, false, || Ok(0.5), |_| Ok(sandstone))
            .is_err()
    );
}
