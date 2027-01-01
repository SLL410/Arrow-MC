//! Release-only manual worldgen baseline (no engine wiring or full chunk claim).
//! Stable auto-discovered bench target: cargo test --locked --release -p arrow-world
//! --bench worldgen_bench worldgen_baseline -- --exact --nocapture --test-threads=1
//! Internal noise/surface/carver timers are private: report combined public
//! entrypoints, not subtraction-based fictional per-stage numbers.

use arrow_world::{
    anvil::DecodedChunk,
    light::{ChunkLightData, bake_world_lighting},
    types::SECTION_VOLUME,
    worldgen::{GeneratedOverworldChunk, OverworldGenerator, WorldgenAssets},
    worldgen_features::{
        DecorationRegion, FeatureSorter, OfficialFeatureData, decorate_sorted_region,
    },
    worldgen_p1::StructurePlanner,
};
use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const SEED: i64 = 12_345;
const BASE: &str = "78cbe37e2705c71860225538b0161a41ac64c82f";
const TREE: &str = "5f816334d08039160f6eb617b643887cff26a2f9";

#[derive(Clone, Copy)]
struct Area {
    label: &'static str,
    x: i32,
    z: i32,
    quart_y: i32,
}
#[derive(Clone, Copy)]
struct Sample {
    area: &'static str,
    x: i32,
    z: i32,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    TerrainSurface,
    CarvedTerrain,
}
impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::TerrainSurface => "P0_biomes_noise_aquifer_surface",
            Self::CarvedTerrain => "P1_P0_plus_configured_carvers_no_beardifier",
        }
    }
    fn generate(self, g: &OverworldGenerator<'_>, x: i32, z: i32) -> GeneratedOverworldChunk {
        match self {
            Self::TerrainSurface => g.generate_chunk_with_updates(x, z),
            Self::CarvedTerrain => g.generate_chunk_carved(x, z, None),
        }
        .unwrap_or_else(|e| panic!("{} chunk ({x},{z}): {e}", self.label()))
    }
}

fn is_mountain(name: &str) -> bool {
    matches!(
        name,
        "minecraft:frozen_peaks" | "minecraft:jagged_peaks" | "minecraft:stony_peaks"
    )
}

fn choose_areas(g: &OverworldGenerator<'_>) -> [Area; 3] {
    // The existing seed-12345 26.3 oracle witnesses ocean in chunk 0,0
    // and locates plains at block -288,64,320 (quart -72,16,80).
    assert!(g.sample_biome(0, 16, 0).unwrap().ends_with("ocean"));
    assert_eq!(g.sample_biome(-72, 16, 80).unwrap(), "minecraft:plains");
    // Deterministic bounded grid search, outside measured chunk batches.
    // A real peak-biome sample, not a guessed coordinate or "mountain" label.
    let mut mountain = None;
    'search: for ring in 0_i32..=24 {
        for dx in -ring..=ring {
            for dz in -ring..=ring {
                if dx.abs().max(dz.abs()) != ring {
                    continue;
                }
                let (x, z) = (dx * 16, dz * 16);
                for y in [40, 48, 32, 24] {
                    if is_mountain(g.sample_biome(x * 4, y, z * 4).unwrap()) {
                        mountain = Some(Area {
                            label: "mountain",
                            x,
                            z,
                            quart_y: y,
                        });
                        break 'search;
                    }
                }
            }
        }
    }
    [
        Area {
            label: "ocean",
            x: 0,
            z: 0,
            quart_y: 16,
        },
        Area {
            label: "plains",
            x: -18,
            z: 20,
            quart_y: 16,
        },
        mountain.expect("no peak biome in fixed search grid; cannot label mountain"),
    ]
}

fn samples(areas: &[Area; 3]) -> Vec<Sample> {
    // 2x2 generated patch per actual selected area, no artificial chunks
    // or missing samples. 12 observations per batch; p99 is the maximum.
    areas
        .iter()
        .flat_map(|a| {
            (0..2).flat_map(move |dx| {
                (0..2).map(move |dz| Sample {
                    area: a.label,
                    x: a.x + dx,
                    z: a.z + dz,
                })
            })
        })
        .collect()
}

fn observe_areas(g: &OverworldGenerator<'_>, areas: &[Area; 3], coords: &[Sample]) {
    for a in areas {
        let name = g.sample_biome(a.x * 4, a.quart_y, a.z * 4).unwrap();
        println!(
            "WORLDGEN_AREA {}",
            json!({
                "area": a.label, "anchor_chunk": [a.x, a.z], "quart_y": a.quart_y,
                "actual_anchor_biome": name,
                "samples": coords.iter().filter(|s| s.area == a.label)
                    .map(|s| json!({"chunk":[s.x,s.z],
                        "quart_biome":g.sample_biome(s.x*4,a.quart_y,s.z*4).unwrap()}))
                    .collect::<Vec<_>>(),
            })
        );
    }
}

fn hash_chunk(h: &mut Sha256, result: &GeneratedOverworldChunk) {
    let chunk = &result.chunk;
    h.update(chunk.chunk_x.to_le_bytes());
    h.update(chunk.chunk_z.to_le_bytes());
    // These entrypoints currently return terrain/biomes and fluid marks only.
    // Fail rather than silently omit a future entity/BE output from the digest.
    assert!(chunk.inline_displays.is_empty() && chunk.block_entities.is_empty());
    for section in &chunk.sections {
        for i in 0..SECTION_VOLUME {
            h.update(section.get_block_by_index(i).to_le_bytes());
        }
        for by in 0..4 {
            for bz in 0..4 {
                for bx in 0..4 {
                    let b = section.biomes.get_biome(bx, by, bz).as_bytes();
                    h.update(u64::try_from(b.len()).unwrap().to_le_bytes());
                    h.update(b);
                }
            }
        }
    }
    h.update(
        u64::try_from(result.fluid_updates.len())
            .unwrap()
            .to_le_bytes(),
    );
    for pos in &result.fluid_updates {
        for v in pos {
            h.update(v.to_le_bytes());
        }
    }
}

fn hash_lighting(coords: &[Sample], light: &HashMap<(i32, i32), ChunkLightData>) -> String {
    assert_eq!(light.len(), coords.len());
    let mut h = Sha256::new();
    for s in coords {
        h.update(s.x.to_le_bytes());
        h.update(s.z.to_le_bytes());
        let l = &light[&(s.x, s.z)];
        for mask in [
            l.sky_y_mask,
            l.block_y_mask,
            l.empty_sky_y_mask,
            l.empty_block_y_mask,
        ] {
            h.update(mask.to_le_bytes());
        }
        for section in l.sky_sections.iter().chain(&l.block_sections) {
            match section {
                Some(bytes) => {
                    h.update([1]);
                    h.update(&bytes[..]);
                }
                None => h.update([0]),
            }
        }
    }
    format!("{:x}", h.finalize())
}

fn process_memory_kib() -> (Option<u64>, Option<u64>) {
    // Linux /proc reports process-wide current RSS and lifetime high-water.
    // Other platforms/absent proc produce null, never an invented peak.
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return (None, None);
    };
    let field = |key: &str| {
        status.lines().find_map(|line| {
            let rest = line.strip_prefix(key)?;
            let mut parts = rest.split_whitespace();
            let n = parts.next()?.parse().ok()?;
            (parts.next()? == "kB").then_some(n)
        })
    };
    (field("VmRSS:"), field("VmHWM:"))
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
fn percentile(durations: &[Duration], p: usize) -> f64 {
    assert!(!durations.is_empty() && (1..=100).contains(&p));
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    ms(sorted[(sorted.len() * p).div_ceil(100) - 1])
}
type TimedChunk = (Sample, Duration, GeneratedOverworldChunk);

fn run_batch(
    pool: &ThreadPool,
    g: &OverworldGenerator<'_>,
    coords: &[Sample],
    stage: Stage,
    instance: &str,
    expected: &mut BTreeMap<Stage, String>,
    expected_light: &mut Option<String>,
) {
    let started = Instant::now();
    let batch: Vec<TimedChunk> = pool.install(|| {
        coords
            .par_iter()
            .map(|&s| {
                let start = Instant::now();
                let generated = stage.generate(g, s.x, s.z);
                (s, start.elapsed(), generated)
            })
            .collect()
    });
    let wall = started.elapsed();
    // Keep output hashing outside both per-chunk and batch timing.
    let mut hash = Sha256::new();
    for (_, _, result) in &batch {
        hash_chunk(&mut hash, result);
    }
    let digest = format!("{:x}", hash.finalize());
    if let Some(first) = expected.get(&stage) {
        assert_eq!(first, &digest);
    } else {
        expected.insert(stage, digest.clone());
    }
    let timings: Vec<_> = batch.iter().map(|(_, t, _)| *t).collect();
    let (rss, hwm) = process_memory_kib();
    println!(
        "WORLDGEN_BATCH {}",
        json!({
            "stage":stage.label(),"threads":pool.current_num_threads(),"instance":instance,
            "chunks":batch.len(),"wall_ms":ms(wall),"chunks_per_second":batch.len() as f64 / wall.as_secs_f64(),
            "p50_ms":percentile(&timings,50),"p99_ms":percentile(&timings,99),
            "sha256":digest,"rss_kib":rss,"process_lifetime_hwm_kib":hwm,
            "per_chunk":batch.iter().map(|(s,t,_)|json!({"area":s.area,"chunk":[s.x,s.z],"ms":ms(*t)})).collect::<Vec<_>>(),
        })
    );
    if stage == Stage::CarvedTerrain {
        // Existing light baker's public HashMap API, not a new world owner.
        // Finite 2x2 patches only: no missing-neighbor world parity claim.
        let chunks: HashMap<(i32, i32), DecodedChunk> = batch
            .into_iter()
            .map(|(s, _, result)| ((s.x, s.z), result.chunk))
            .collect();
        let started = Instant::now();
        let lighting = pool.install(|| bake_world_lighting(&chunks));
        let light_wall = started.elapsed();
        let digest = hash_lighting(coords, &lighting);
        if let Some(first) = expected_light.as_ref() {
            assert_eq!(first, &digest);
        } else {
            *expected_light = Some(digest.clone());
        }
        let (rss, hwm) = process_memory_kib();
        println!(
            "WORLDGEN_LIGHT {}",
            json!({
                "threads":pool.current_num_threads(),"instance":instance,"chunks":chunks.len(),
                "wall_ms":ms(light_wall),"chunks_per_second":chunks.len() as f64 / light_wall.as_secs_f64(),
                "per_chunk_latency":null,"sha256":digest,"rss_kib":rss,"process_lifetime_hwm_kib":hwm,
                "scope":"separate offline light baker on incomplete carved 2x2 patches",
            })
        );
    }
}

fn structure_observation(g: &OverworldGenerator<'_>, area: Area) {
    let mut planner = StructurePlanner::new(g);
    for instance in ["first_planner_call", "same_planner_repeat"] {
        let start = Instant::now();
        let result = planner.plan_chunk_structures(SEED, area.x, area.z);
        let elapsed = start.elapsed();
        match result {
            Ok(plan) => println!(
                "WORLDGEN_STRUCTURE_PLAN {}",
                json!({
                    "instance":instance,"chunk":[area.x,area.z],"wall_ms":ms(elapsed),
                    "starts":plan.starts.len(),"references":plan.references.values().map(Vec::len).sum::<usize>(),
                    "clips":plan.clips.len(),"unresolved_specialized":plan.unresolved_non_jigsaw.len(),
                    "scope":"start/reference planning only; no raster/template placement or structure-adjusted terrain",
                })
            ),
            Err(e) => println!(
                "WORLDGEN_STRUCTURE_PLAN {}",
                json!({
                    "instance":instance,"chunk":[area.x,area.z],"attempt_wall_ms":ms(elapsed),
                    "completed":false,"error":e.to_string(),
                })
            ),
        }
    }
}

fn feature_observation(
    assets: &WorldgenAssets,
    g: &OverworldGenerator<'_>,
    jar: &Path,
    reports: &Path,
    area: Area,
) {
    let start = Instant::now();
    let data = match OfficialFeatureData::load(assets, jar, reports) {
        Ok(data) => data,
        Err(e) => {
            println!(
                "WORLDGEN_FEATURES {}",
                json!({"completed":false,"asset_attempt_ms":ms(start.elapsed()),"error":e.to_string()})
            );
            return;
        }
    };
    let asset_wall = start.elapsed();
    let start = Instant::now();
    let sorter = match FeatureSorter::overworld(&data) {
        Ok(s) => s,
        Err(e) => {
            println!(
                "WORLDGEN_FEATURES {}",
                json!({"completed":false,"asset_ms":ms(asset_wall),"sort_attempt_ms":ms(start.elapsed()),"error":e.to_string()})
            );
            return;
        }
    };
    let sort_wall = start.elapsed();
    // Real full 3x3 neighborhood required by select_for_chunk. This separate
    // probe is on carved terrain without structure adjustment/placement.
    let start = Instant::now();
    let mut chunks = BTreeMap::new();
    for dx in -1..=1 {
        for dz in -1..=1 {
            let (x, z) = (area.x + dx, area.z + dz);
            let result = match g.generate_chunk_carved(x, z, None) {
                Ok(c) => c,
                Err(e) => {
                    println!(
                        "WORLDGEN_FEATURES {}",
                        json!({"completed":false,"region_attempt_ms":ms(start.elapsed()),"error":e.to_string()})
                    );
                    return;
                }
            };
            assert!(chunks.insert((x, z), result.chunk).is_none());
        }
    }
    let region_wall = start.elapsed();
    let mut region = DecorationRegion::new(chunks, 63).unwrap();
    let start = Instant::now();
    let result = decorate_sorted_region(&data, &mut region, SEED, (area.x, area.z), &sorter);
    let attempt_wall = start.elapsed();
    match result {
        Ok(r) => println!(
            "WORLDGEN_FEATURES {}",
            json!({
                "chunk":[area.x,area.z],"asset_ms":ms(asset_wall),"sort_ms":ms(sort_wall),
                "region_generation_ms":ms(region_wall),"decoration_attempt_ms":ms(attempt_wall),
                "placed":r.placed,"skipped":r.skipped,"changed_blocks":r.changed_blocks,
                "postprocess_positions":r.postprocess_positions,"errors":r.errors.iter().map(|x| &x.error).collect::<Vec<_>>(),
                "scope":"local decoration report only; unexecuted native intents and full structure pipeline not certified",
            })
        ),
        Err(e) => println!(
            "WORLDGEN_FEATURES {}",
            json!({
                "chunk":[area.x,area.z],"asset_ms":ms(asset_wall),"sort_ms":ms(sort_wall),
                "region_generation_ms":ms(region_wall),"decoration_attempt_ms":ms(attempt_wall),
                "completed":false,"error":e.to_string(),
            })
        ),
    }
}

fn generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}

#[test]
#[cfg_attr(debug_assertions, ignore = "manual release-only measurement")]
fn worldgen_baseline() {
    let total_started = Instant::now();
    let generated = generated_dir();
    let jar = generated.join("server.jar");
    let reports = std::env::var_os("ARROW_REPORTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| generated.join("reports"));
    let started = Instant::now();
    let assets = WorldgenAssets::load(&jar, &reports).expect("actual pinned 26.3 assets");
    let asset_wall = started.elapsed();
    println!(
        "WORLDGEN_SCOPE {}",
        json!({
            "base":BASE,"tree":TREE,"seed":SEED,"asset_load_ms":ms(asset_wall),
            "machine_parallelism":std::thread::available_parallelism().ok().map(|v|v.get()),
            "cache_definition":"first fresh generator vs repeat same generator; fresh per-chunk cursors both; OS cache uncontrolled",
            "scope":"P0 and P1 terrain only; independent finite light, structure-planning, feature probes; not finished chunk or live engine generation",
        })
    );
    let selection_started = Instant::now();
    let selection = OverworldGenerator::new(&assets, SEED).unwrap();
    let areas = choose_areas(&selection);
    let coords = samples(&areas);
    observe_areas(&selection, &areas, &coords);
    println!(
        "WORLDGEN_SELECTION_MS {:.3}",
        ms(selection_started.elapsed())
    );
    drop(selection);
    let mut expected = BTreeMap::new();
    let mut expected_light = None;
    for threads in [1, 2, 4] {
        let pool = ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        for stage in [Stage::TerrainSurface, Stage::CarvedTerrain] {
            let start = Instant::now();
            let generator = OverworldGenerator::new(&assets, SEED).unwrap();
            println!(
                "WORLDGEN_INIT {}",
                json!({"threads":threads,"stage":stage.label(),"generator_init_ms":ms(start.elapsed())})
            );
            for instance in ["first_fresh_generator", "repeat_same_generator"] {
                run_batch(
                    &pool,
                    &generator,
                    &coords,
                    stage,
                    instance,
                    &mut expected,
                    &mut expected_light,
                );
            }
        }
    }
    // These real public APIs are separate, not additional fabricated stages
    // of the measured chunks. Their attempt timing is not in P0/P1 throughput.
    let generator = OverworldGenerator::new(&assets, SEED).unwrap();
    structure_observation(&generator, areas[1]);
    feature_observation(&assets, &generator, &jar, &reports, areas[1]);
    let (rss, hwm) = process_memory_kib();
    println!(
        "WORLDGEN_FINAL {}",
        json!({
            "wall_ms":ms(total_started.elapsed()),"rss_kib":rss,"process_lifetime_hwm_kib":hwm,
            "all_thread_and_repeat_output_hashes_equal":true,
            "separate_noise_surface_carver_timings":null,
            "finished_chunk_pipeline":false,
        })
    );
}
