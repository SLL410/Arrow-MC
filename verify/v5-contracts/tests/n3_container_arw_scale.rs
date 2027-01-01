#![forbid(unsafe_code)]
#![cfg(unix)]
//! Independent explicit N3 mixed ARW load. The reduced invocation is a
//! functional witness, not a full load pass. Run the full three-scale gate
//! only on the coordinator's exclusive fixed host with the explicit flag.

use arrow_engine::{
    ENGINE_ID,
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistedBlockEntity, PersistedContainer, WorldStorageKey,
        region_store::ArwV2RegionStore,
    },
    state::world::{BlockEntityData, WorldState},
};
use arrow_game::{
    item::ItemStack,
    types::{
        BlockEntityGen, BlockPos, BlockStateId, ChunkPos, ItemId, ItemRead, LocalPos, SaveGen,
    },
};
use arrow_protocol::{
    PROTOCOL_VERSION, PacketReader, RawPacket, ServerboundPacket,
    generated::packet_ids::play,
    packets::{
        play::{MovePlayerFlags, MovePlayerPos, PlayerPositionFlags},
        play_s2c_world_blocks::read_combined_chunk_coords,
    },
};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes,
            RegionCoord, ZlibCompressor,
        },
        wal::{StdDirectorySync, WalSchemaBinding},
    },
    nbt::{TypedNbtCompound, TypedNbtValue},
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3},
};
use bytes::BytesMut;
use glam::DVec3;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};
use uuid::Uuid;
use v5_contracts::TestClient;

const CASE: &str = "n3_container_arw_scale";
const CHILD: &str = "ARROW_N3_CONTAINER_SCALE_CHILD";
const CHILD_WORLD: &str = "ARROW_N3_CONTAINER_SCALE_WORLD";
const FULL: &str = "ARROW_N3_CONTAINER_SCALE_FULL";
const PLAYERS: &str = "ARROW_N3_CONTAINER_SCALE_PLAYERS";
const WAIT: Duration = Duration::from_secs(30);
const ORE_COUNT: u16 = 64;
const SOURCE_STONE: u16 = 192;
const HOPPER_STONE: u16 = 1;
const SPAWN: DVec3 = DVec3::new(0.5, 65.0, 0.5);
const MAX_PLAYERS: usize = 300;
const JOIN_TIMEOUT: Duration = Duration::from_secs(40);
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);
const FAILURE_LOG_TAIL_BYTES: u64 = 32 * 1024;
const POLL: Duration = Duration::from_millis(50);
const MOVE_PERIOD: Duration = Duration::from_secs(1);
const QUIET_DRAIN: Duration = Duration::from_millis(500);
// Actual KeepAliveConfig::default at this base: interval 15 s, timeout 30 s.
const KEEPALIVE_SOAK: Duration = Duration::from_secs(30);
const STOP_FIELDS: [&str; 8] = [
    "pending_saves",
    "unresolved_failed_saves",
    "critical_overflows",
    "sdk_snapshot_overflows",
    "sdk_command_overflows",
    "sdk_callback_faults",
    "closed_unsent_frames",
    "written",
];
const TICK_FIELDS: [&str; 6] = [
    "tick_count",
    "tick_p50_us",
    "tick_p95_us",
    "tick_p99_us",
    "tick_max_us",
    "overruns",
];
type Counters = BTreeMap<String, u64>;

fn setting(name: &str, default: usize, max: usize) -> usize {
    let value = match std::env::var(name) {
        Ok(value) => value
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("invalid {name}: {value}")),
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => panic!("invalid {name}: {error}"),
    };
    assert!((1..=max).contains(&value), "{name} must be in 1..={max}");
    value
}

fn executable_sha(path: &Path) -> String {
    let mut file = File::open(path).expect("read actual integration-test executable");
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).expect("read executable bytes");
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    hex::encode(hash.finalize())
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("arrow-n3-container-scale-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("exclusive load scratch");
        let scratch = Self(path);
        fs::create_dir(scratch.world()).expect("exclusive fresh world");
        scratch
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}
fn failure_log_tail(path: &Path) -> io::Result<(u64, Vec<u8>)> {
    let mut file = File::open(path)?;
    let start = file
        .metadata()?
        .len()
        .saturating_sub(FAILURE_LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(FAILURE_LOG_TAIL_BYTES).read_to_end(&mut tail)?;
    Ok((start, tail))
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // LiveEngine is declared after this scratch owner and is reaped
        // before this runs, including bot task errors propagated as panics.
        // Print physical log bytes before removing the isolated directory.
        if std::thread::panicking() {
            let mut stderr = io::stderr().lock();
            for name in ["engine.out", "engine.err"] {
                match failure_log_tail(&self.0.join(name)) {
                    Ok((omitted, tail)) => {
                        let _ = writeln!(
                            stderr,
                            "ARROW_LOAD_FAILURE_DIAGNOSTICS {name} (omitted prefix {omitted} bytes):\n{}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "ARROW_LOAD_FAILURE_DIAGNOSTICS {name} unavailable: {error}"
                        );
                    }
                }
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.0) {
            let _ = writeln!(io::stderr().lock(), "load scratch cleanup: {error}");
        }
    }
}

fn generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}

static OFFICIAL: OnceLock<Arc<OfficialData>> = OnceLock::new();

fn official() -> &'static Arc<OfficialData> {
    OFFICIAL.get_or_init(|| {
        // Same manifest-relative repository root and env override policy as
        // t2_official_and_config and t2_engine_contracts, regardless of cwd.
        Arc::new(
            OfficialData::load_from_env_or_root(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
            )
            .expect("pinned official 26.3 data"),
        )
    })
}

pub fn shared_official_data() -> &'static OfficialData {
    official().as_ref()
}

pub fn shared_official_arc() -> Arc<OfficialData> {
    Arc::clone(official())
}
fn state_name(o: &OfficialData, id: u32) -> String {
    let s = BlockStateId(id);
    let name = o.block_name(o.block_id(s).unwrap()).unwrap();
    let props = o.block_state_properties(s).unwrap();
    if props.is_empty() {
        name.to_owned()
    } else {
        format!(
            "{name}[{}]",
            props
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}
type RegionInputs = BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>;
fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").unwrap()
}
fn courtyard_baseline(o: &OfficialData) -> RegionInputs {
    // Match the real boot's canonical courtyard: the durable marker includes
    // exact global section state data, not merely a matching region name.
    let mut world = WorldState::new(64);
    let biome = o.biome_id("minecraft:plains").unwrap();
    assert!(world.ensure_courtyard_chunks(o, biome).unwrap() > 0);
    let positions = world.loaded_chunk_positions();
    let mut ids = BTreeSet::from([BlockStateId::AIR.0]);
    for &pos in &positions {
        let chunk = world.chunk(pos).unwrap();
        assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        for n in 0..section_count {
            ids.extend(chunk.section(n).unwrap().to_dense_u32());
        }
    }
    let names = ids.iter().map(|&id| state_name(o, id)).collect::<Vec<_>>();
    let local = ids
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, u32::try_from(i).unwrap()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(local[&BlockStateId::AIR.0], 0);
    let mut regions = RegionInputs::new();
    for pos in positions {
        let chunk = world.chunk(pos).unwrap();
        let region = RegionCoord::from_chunk(pos.x, pos.z);
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        assert_eq!(section_count, 24);
        let sections = (0..section_count)
            .map(|n| {
                let section = chunk.section(n).unwrap();
                Arc::new(if let Some(id) = section.is_uniform() {
                    CompactSection::Uniform(local[&id.0])
                } else {
                    CompactSection::Dense(Box::new(section.to_dense_u32().map(|id| local[&id])))
                })
            })
            .collect();
        regions
            .entry((world_key(), region))
            .or_insert_with(|| ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
                section_min_y: -4,
                section_count: 24,
                palettes: GlobalPalettes {
                    blocks: names.clone(),
                    biomes: vec!["minecraft:plains".to_owned()],
                },
                chunks: Vec::new(),
            })
            .chunks
            .push(ArwV2ChunkInput {
                cx: pos.x,
                cz: pos.z,
                block_sections: sections,
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: Vec::new(),
                wire_cache: None,
            });
    }
    regions
}
fn persist(root: &Path) -> PersistHandle {
    let official = shared_official_arc();
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let baseline = courtyard_baseline(&official);
    let store = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    let handle = PersistHandle::open_or_bootstrap_arw_v2(
        root,
        16,
        schema,
        store,
        Arc::new(StdDirectorySync),
        baseline,
    )
    .unwrap();
    assert!(handle.arw_only());
    handle
}
type Entry = (BlockPos, BlockStateId, PersistedBlockEntity);
fn entry(
    pos: BlockPos,
    name: &str,
    generation: u64,
    capacity: usize,
    slots: BTreeMap<usize, ItemStack>,
    nbt: TypedNbtCompound,
) -> Entry {
    let o = shared_official_data();
    let state = o.block_state_by_name(name).unwrap();
    let kind = o
        .block_entity_type_name(o.block_entity_type_for_state(state).unwrap())
        .unwrap()
        .to_owned();
    (
        pos,
        state,
        PersistedBlockEntity {
            kind,
            generation: BlockEntityGen(generation),
            nbt,
            container: Some(PersistedContainer {
                capacity,
                revision: 0,
                slots,
            }),
            container_rev: 0,
        },
    )
}
fn clean_persist(handle: &mut PersistHandle) -> arrow_engine::persist::ShutdownReport {
    let r = handle.shutdown_and_drain(WAIT).unwrap();
    assert_eq!(
        (
            r.metrics.pending_commands,
            r.metrics.pending_saves,
            r.metrics.unresolved_failed_saves,
            r.metrics.failed
        ),
        (0, 0, 0, 0)
    );
    r
}
fn arw_only(root: &Path) {
    fn visit(dir: &Path, archives: &mut usize) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                visit(&p, archives);
            } else {
                assert!(
                    !(dir.file_name().is_some_and(|s| s == "chunks")
                        && p.extension().is_some_and(|s| s == "json"))
                );
                if p.extension().is_some_and(|s| s == "arw") {
                    *archives += 1;
                }
            }
        }
    }
    assert!(
        fs::read(root.join("arw_v2.mode"))
            .unwrap()
            .starts_with(b"ARWWLD02:durable-v1")
    );
    assert!(root.join("arw_v2.ready").is_file());
    let mut archives = 0;
    visit(root, &mut archives);
    assert!(archives > 0);
}

#[derive(Clone, Copy)]
struct MachineCell {
    furnace: BlockPos,
    hopper: BlockPos,
    target: BlockPos,
    source: BlockPos,
}

struct MachineSpec {
    ore: ItemId,
    result: ItemId,
    fuel: ItemId,
    stone: ItemId,
    result_count: u16,
    recipe_id: String,
}

struct MachineSeed {
    entries: Vec<Entry>,
    machines: Vec<MachineCell>,
    spec: MachineSpec,
}

fn machine_seed(containers: usize) -> MachineSeed {
    assert!(containers.is_multiple_of(4) && containers > 0);
    let o = shared_official_data();
    let ore = o.item_by_name("minecraft:iron_ore").unwrap();
    let stone = o.item_by_name("minecraft:stone").unwrap();
    let fuel = o.item_by_name("minecraft:coal_block").unwrap();
    let recipe = o.smelting_recipe_for(ore).unwrap();
    let fuel_rule = o.cooking_fuel(fuel).unwrap();
    assert_eq!(
        recipe.result,
        o.item_by_name("minecraft:iron_ingot").unwrap()
    );
    assert_eq!(recipe.result_count, 1);
    assert!(recipe.cooking_ticks > 0 && fuel_rule.burn_ticks_normal >= recipe.cooking_ticks);
    assert_eq!(fuel_rule.speed_multiplier_normal, 1.0);
    assert!(fuel_rule.crafting_remainder.is_none());
    let spec = MachineSpec {
        ore,
        result: recipe.result,
        fuel,
        stone,
        result_count: recipe.result_count,
        recipe_id: recipe.recipe_id.clone(),
    };

    // Actual nine loaded courtyard chunks; separate machine tiers at y>=80
    // leave the established TCP movement route/initial spawn untouched.
    let mut world = WorldState::new(64);
    assert!(
        world
            .ensure_courtyard_chunks(o, o.biome_id("minecraft:plains").unwrap())
            .unwrap()
            > 0
    );
    let loaded = world.loaded_chunk_positions();
    assert_eq!(loaded.len(), 9);
    let mut entries = Vec::with_capacity(containers);
    let mut machines = Vec::with_capacity(containers / 4);
    let mut occupied = BTreeSet::new();
    for index in 0..containers / 4 {
        let slot = index / loaded.len();
        let chunk = loaded[index % loaded.len()];
        let x = chunk.x * 16 + 1 + i32::try_from((slot % 4) * 4).unwrap();
        let z = chunk.z * 16 + 1 + i32::try_from((slot / 4 % 4) * 4).unwrap();
        let y = 80 + i32::try_from(slot / 16 * 4).unwrap();
        let cell = MachineCell {
            furnace: BlockPos::new(x, y, z),
            hopper: BlockPos::new(x + 1, y, z),
            target: BlockPos::new(x + 2, y, z),
            source: BlockPos::new(x + 1, y + 1, z),
        };
        for pos in [cell.furnace, cell.hopper, cell.target, cell.source] {
            assert!(occupied.insert(pos) && pos.chunk_pos() == chunk);
        }
        let base = u64::try_from(index * 4).unwrap() + 1;
        let mut nbt = TypedNbtCompound::new();
        nbt.insert("TransferCooldown", TypedNbtValue::Int(0));
        entries.extend([
            entry(
                cell.furnace,
                "minecraft:furnace[lit=false]",
                base,
                3,
                BTreeMap::from([
                    (0, ItemStack::new(ore, ORE_COUNT)),
                    (1, ItemStack::new(fuel, 1)),
                ]),
                TypedNbtCompound::new(),
            ),
            entry(
                cell.hopper,
                "minecraft:hopper[facing=east,enabled=true]",
                base + 1,
                5,
                BTreeMap::from([(0, ItemStack::new(stone, HOPPER_STONE))]),
                nbt,
            ),
            entry(
                cell.target,
                "minecraft:chest[facing=north,type=single]",
                base + 2,
                27,
                BTreeMap::new(),
                TypedNbtCompound::new(),
            ),
            entry(
                cell.source,
                "minecraft:chest[facing=north,type=single]",
                base + 3,
                27,
                BTreeMap::from([
                    (0, ItemStack::new(stone, 64)),
                    (1, ItemStack::new(stone, 64)),
                    (2, ItemStack::new(stone, 64)),
                ]),
                TypedNbtCompound::new(),
            ),
        ]);
        machines.push(cell);
    }
    assert_eq!(entries.len(), containers);
    MachineSeed {
        entries,
        machines,
        spec,
    }
}

type ChunkSeed = (
    BTreeMap<LocalPos, BlockStateId>,
    BTreeMap<LocalPos, Option<PersistedBlockEntity>>,
);

fn seed(root: &Path, entries: &[Entry]) -> usize {
    let mut by_chunk = BTreeMap::<ChunkPos, ChunkSeed>::new();
    for (pos, state, be) in entries {
        let (blocks, block_entities) = by_chunk.entry(pos.chunk_pos()).or_default();
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
    }
    let mut expected = Vec::new();
    let ops = by_chunk
        .into_iter()
        .map(|(chunk, (blocks, block_entities))| {
            expected.push((
                PersistKey::Chunk {
                    world: world_key(),
                    chunk,
                },
                SaveGen(1),
            ));
            CoupledSaveOp::ArwChunk {
                world: world_key(),
                record: ArwChunkDeltaRecord {
                    schema_version: PERSIST_SCHEMA_VERSION,
                    chunk,
                    save_gen: SaveGen(1),
                    blocks,
                    block_entities,
                },
            }
        })
        .collect();
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled { tx_id: 1, ops })
        .unwrap();
    let drained = clean_persist(&mut handle);
    assert!(matches!(drained.events.as_slice(),
        [PersistEvent::CoupledSaved { tx_id: 1, generations }] if *generations == expected));
    assert!(drained.metrics.written > 0);
    expected.len()
}

type DurableImage = BTreeMap<BlockPos, (BlockStateId, BlockEntityData)>;

fn durable_postimage(root: &Path, entries: &[Entry]) -> (DurableImage, BTreeMap<ChunkPos, u64>) {
    // Open the actual typed startup reader only after the child fully stopped.
    // No simultaneous writable lease, no raw JSON simulation or invented receipt.
    let mut handle = persist(root);
    let regions = handle.initial_region_coords();
    let expected = entries
        .iter()
        .map(|(pos, _, be)| (*pos, be.generation))
        .collect::<BTreeMap<_, _>>();
    let mut images = BTreeMap::new();
    let mut generations = BTreeMap::new();
    for region in regions {
        for chunk in handle.read_arw_region(world_key(), region).unwrap() {
            for (&local, be) in &chunk.block_entities {
                let pos = BlockPos::new(
                    chunk.pos.x * 16 + i32::from(local.x),
                    i32::from(local.y),
                    chunk.pos.z * 16 + i32::from(local.z),
                );
                let Some(&expected_generation) = expected.get(&pos) else {
                    panic!("unexpected durable BE at {pos:?}");
                };
                assert_eq!(be.r#gen, expected_generation);
                let state = chunk.sections[local.section_index().unwrap()]
                    .get(local.section_block_index().unwrap());
                assert!(images.insert(pos, (state, be.clone())).is_none());
                generations.insert(chunk.pos, chunk.durability.save_gen);
            }
        }
    }
    assert_eq!(images.len(), entries.len());
    for (&chunk, &generation) in &generations {
        assert!(
            generation > 1,
            "actual runtime durable chunk save missing: {chunk:?}"
        );
    }
    clean_persist(&mut handle);
    (images, generations)
}

fn slots(be: &BlockEntityData) -> BTreeMap<usize, ItemStack> {
    be.container()
        .unwrap()
        .iter()
        .map(|(slot, item)| (slot, item.clone()))
        .collect()
}

fn stone_total(be: &BlockEntityData, stone: ItemId) -> u64 {
    be.container()
        .unwrap()
        .iter()
        .map(|(_, item)| {
            assert_eq!(*item, ItemStack::new(stone, item.count));
            u64::from(item.count)
        })
        .sum()
}

fn furnace_stack(slots: &BTreeMap<usize, ItemStack>, slot: usize, item: ItemId) -> u16 {
    slots.get(&slot).map_or(0, |stack| {
        assert_eq!(*stack, ItemStack::new(item, stack.count));
        stack.count
    })
}

fn machine_work(seed: &MachineSeed, images: &DurableImage) -> Value {
    let s = &seed.spec;
    let mut smelted = 0u64;
    let mut transferred_out = 0u64;
    let mut pulled = 0u64;
    let mut consumed_fuel = 0u64;
    let mut conserving = 0usize;
    let mut furnace_working = 0usize;
    let mut hopper_working = 0usize;
    let mut target_working = 0usize;
    let mut source_working = 0usize;
    for cell in &seed.machines {
        let f = &images[&cell.furnace].1;
        let h = &images[&cell.hopper].1;
        let target = &images[&cell.target].1;
        let source = &images[&cell.source].1;
        let contents = slots(f);
        assert!(contents.keys().all(|slot| *slot <= 2));
        let remaining = furnace_stack(&contents, 0, s.ore);
        let fuel_remaining = furnace_stack(&contents, 1, s.fuel);
        let output = furnace_stack(&contents, 2, s.result);
        let completed = ORE_COUNT.checked_sub(remaining).unwrap();
        assert!(fuel_remaining <= 1);
        let recipe_uses = match f.nbt.get("RecipesUsed") {
            Some(TypedNbtValue::Compound(recipes)) => {
                assert_eq!(recipes.iter().count(), 1);
                match recipes.get(&s.recipe_id) {
                    Some(TypedNbtValue::Int(n)) => u16::try_from(*n).unwrap(),
                    other => panic!("actual recipe count missing: {other:?}"),
                }
            }
            None => 0,
            other => panic!("noncanonical recipe counts: {other:?}"),
        };
        let h_count = stone_total(h, s.stone);
        let target_count = stone_total(target, s.stone);
        let source_count = stone_total(source, s.stone);
        let taken = u64::from(SOURCE_STONE).checked_sub(source_count).unwrap();
        let conservation = output == completed.checked_mul(s.result_count).unwrap()
            && recipe_uses == completed
            && h_count + target_count + source_count == u64::from(SOURCE_STONE + HOPPER_STONE);
        conserving += usize::from(conservation);
        furnace_working += usize::from(completed > 0 && recipe_uses == completed);
        hopper_working += usize::from(taken > 0 && target_count > 0);
        target_working += usize::from(target_count > 0);
        source_working += usize::from(taken > 0);
        smelted += u64::from(completed);
        transferred_out += target_count;
        pulled += taken;
        consumed_fuel += u64::from(1 - fuel_remaining);
    }
    json!({
        "furnaces_working": furnace_working, "hoppers_working": hopper_working,
        "source_chests_working": source_working, "target_chests_working": target_working,
        "working_total": furnace_working + hopper_working + target_working + source_working,
        "cell_count": seed.machines.len(), "conserving_cells": conserving,
        "observed_recipe_completions": smelted, "observed_hopper_pushes": transferred_out,
        "observed_hopper_pulls": pulled, "observed_consumed_fuel_items": consumed_fuel,
        "operation_evidence": "directed net transfers and actual persistent RecipesUsed; no client container mutations"
    })
}

fn stop_is_clean(report: &arrow_engine::engine::EngineStopReport) -> bool {
    let m = report.persistence.metrics;
    (
        m.pending_commands,
        m.pending_saves,
        m.unresolved_failed_saves,
        m.failed,
        report.critical_overflows,
        report.snapshot_overflows,
        report.sdk_command_overflows,
        report.sdk_callback_faults,
        report.closed_unsent_frames,
    ) == (0, 0, 0, 0, 0, 0, 0, 0, 0)
}

async fn restart_verify(root: &Path, players: usize, image: &DurableImage) {
    let boot = ArrowEngine::boot(EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: root.to_owned(),
        plugins_dir: root.join("plugins"),
        generated_dir: generated_dir(),
        offline_login: true,
        max_players: players,
        view_distance: 2,
        storage_format: WorldStorageFormat::ArwV2Wal,
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    assert!(boot.persistence_arw_only());
    for (&pos, (state, be)) in image {
        assert_eq!(boot.world_block_state(pos), Some(*state));
        assert_eq!(boot.world_block_entity(pos), Some(be));
    }
    assert!(stop_is_clean(&boot.shutdown().await.unwrap()));
}
async fn child_engine(players: usize) -> bool {
    let Some(marker) = std::env::var_os(CHILD) else {
        assert!(
            std::env::var_os(CHILD_WORLD).is_none(),
            "unpaired load child world"
        );
        return false;
    };
    assert_eq!(marker.to_str(), Some(CASE));
    let world = PathBuf::from(std::env::var_os(CHILD_WORLD).expect("paired load child world"));
    assert!(world.is_absolute() && world.is_dir());
    assert_eq!(ENGINE_ID, "arrow-engine");
    assert_eq!(PROTOCOL_VERSION, 777);
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        world_path: world.clone(),
        plugins_dir: world.join("plugins"),
        generated_dir: generated_dir(),
        offline_login: true,
        max_players: players,
        view_distance: 2,
        storage_format: WorldStorageFormat::ArwV2Wal,
        // Preserve the actual default transport caps, tick rate, timing,
        // compression, and persistence limits. No trusted plugins/operators.
        ..EngineConfig::default()
    };
    let sha = executable_sha(&std::env::current_exe().expect("actual child executable"));
    println!("ARROW_LOAD_ENGINE_ID {ENGINE_ID} {sha}");
    assert_eq!(config.storage_format, WorldStorageFormat::ArwV2Wal);
    println!("ARROW_DISTRIBUTED_STORAGE arw_v2_wal");
    // Register the same Unix shutdown signals before the dedicated owner
    // can publish readiness, and forward only an actual received signal.
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .expect("register actual child SIGINT");
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("register actual child SIGTERM");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let dedicated = ArrowEngine::run_dedicated_with_report(config, shutdown_rx);
    tokio::pin!(dedicated);
    let signal = tokio::select! {
        result = &mut dedicated => panic!("dedicated owner exited before requested shutdown: {result:?}"),
        received = interrupt.recv() => received,
        received = terminate.recv() => received,
    };
    assert!(signal.is_some(), "actual child signal stream closed");
    shutdown_tx
        .send(())
        .expect("dedicated shutdown receiver alive");
    let report = dedicated
        .await
        .expect("real listener/tick owner and graceful shutdown");
    // Only shutdown-consumed events are exposed by this public API.
    // Never present them as a full regular-checkpoint history.
    let observed = report
        .stop
        .persistence
        .events
        .iter()
        .filter_map(|event| {
            let PersistEvent::CoupledSaved { tx_id, generations } = event else {
                return None;
            };
            let keys = generations
                .iter()
                .map(|(key, _)| key)
                .collect::<BTreeSet<_>>();
            assert_eq!(keys.len(), generations.len());
            Some(json!({"tx_id": tx_id, "distinct_keys": keys.len()}))
        })
        .collect::<Vec<_>>();
    println!("ARROW_CONTAINER_SHUTDOWN_CHECKPOINTS {}", json!(observed));
    // R523: the owner already emits ARROW_READY/TICK_METRICS/STOP exactly
    // once. Only this additive receipt crosses the child boundary.
    println!(
        "ARROW_DEDICATED_SUMMARY {}",
        json!({
            "tick_thread_name": report.tick_thread_name,
            "threads": report.last_tick.as_ref().and_then(|tick| tick.telemetry.threads),
            "summary": report.summary,
        })
    );
    true
}

struct LiveEngine {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    shutdown_requested: bool,
}
impl Drop for LiveEngine {
    fn drop(&mut self) {
        let failed = std::thread::panicking();
        let running = match self.child.try_wait() {
            Ok(Some(status)) => {
                if failed {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "ARROW_LOAD_FAILURE_CLEANUP child already reaped: {status}"
                    );
                }
                return;
            }
            Ok(None) => true,
            Err(error) => {
                if failed {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "ARROW_LOAD_FAILURE_CLEANUP status unavailable: {error}"
                    );
                }
                false
            }
        };
        // Failure cleanup only. On a bot/parent panic, allow the actual
        // engine to drain and emit its fault receipt if still alive.
        // Never send a second SIGINT after stop() already requested it.
        if running && failed && !self.shutdown_requested {
            let pid = self.child.id().to_string();
            if Command::new("/bin/kill")
                .args(["-s", "INT", &pid])
                .status()
                .is_ok_and(|s| s.success())
            {
                let deadline = Instant::now() + CHILD_TIMEOUT;
                while Instant::now() < deadline {
                    match self.child.try_wait() {
                        Ok(Some(status)) => {
                            let _ = writeln!(
                                io::stderr().lock(),
                                "ARROW_LOAD_FAILURE_CLEANUP child reaped: {status}"
                            );
                            return;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
            }
        }
        // Only this owned child; no process-group/name kill. Ensure its
        // log files can be read before Scratch removes them.
        let kill = self.child.kill();
        let wait = self.child.wait();
        if failed {
            let _ = writeln!(
                io::stderr().lock(),
                "ARROW_LOAD_FAILURE_CLEANUP forced child reap: kill={kill:?}, wait={wait:?}"
            );
        }
    }
}

fn receipts<'a>(text: &'a str, marker: &str) -> Vec<&'a str> {
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .filter_map(|line| line.split_once(marker).map(|(_, value)| value.trim()))
        .collect()
}

fn parse_fields(receipt: &str, names: &[&str]) -> Counters {
    let fields: Vec<_> = receipt.split_whitespace().collect();
    assert_eq!(fields.len(), names.len(), "actual receipt field count");
    fields
        .iter()
        .zip(names.iter().copied())
        .map(|(field, name)| {
            let (key, value) = field.split_once('=').expect("actual key=value metric");
            assert_eq!(key, name);
            (
                name.to_owned(),
                value.parse::<u64>().expect("actual numeric metric"),
            )
        })
        .collect()
}

impl LiveEngine {
    async fn start(scratch: &Scratch, players: usize, sha: &str) -> (Self, SocketAddr) {
        let stdout = scratch.0.join("engine.out");
        let stderr = scratch.0.join("engine.err");
        let create = |path: &Path| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap()
        };
        let mut command = Command::new(std::env::current_exe().expect("exact same-binary child"));
        command.args([
            "--exact",
            CASE,
            "--nocapture",
            "--test-threads=1",
            "--ignored",
        ]);
        let child = command
            .env(CHILD, CASE)
            .env(CHILD_WORLD, scratch.world())
            .env(PLAYERS, players.to_string())
            .stdin(Stdio::null())
            .stdout(create(&stdout))
            .stderr(create(&stderr))
            .spawn()
            .expect("spawn actual isolated engine child");
        let mut live = Self {
            child,
            stdout,
            stderr,
            shutdown_requested: false,
        };
        let deadline = Instant::now() + CHILD_TIMEOUT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "child exited before readiness: {}",
                live.diagnostics()
            );
            let output = fs::read_to_string(&live.stdout).expect("real engine stdout");
            let ready = receipts(&output, "ARROW_READY ");
            if let Some(value) = ready.first() {
                let identity = receipts(&output, "ARROW_LOAD_ENGINE_ID ");
                assert_eq!(identity.len(), 1);
                assert_eq!(identity[0], format!("arrow-engine {sha}"));
                assert_eq!(
                    receipts(&output, "ARROW_DISTRIBUTED_STORAGE "),
                    ["arw_v2_wal"]
                );
                assert_eq!(ready.len(), 1);
                let addr: SocketAddr = value.parse().expect("real kernel-assigned ready address");
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(
                Instant::now() < deadline,
                "actual readiness timeout: {}",
                live.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn diagnostics(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }

    async fn stop(mut self) -> (Counters, Option<Counters>, Value, Value, Duration) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "child exited before stop: {}",
            self.diagnostics()
        );
        let began = Instant::now();
        let pid = self.child.id().to_string();
        assert!(
            Command::new("/bin/kill")
                .args(["-s", "INT", &pid])
                .status()
                .expect("SIGINT to exact owned child")
                .success()
        );
        self.shutdown_requested = true;
        let deadline = Instant::now() + CHILD_TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "actual graceful shutdown timeout: {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let elapsed = began.elapsed();
        assert!(
            status.success(),
            "real child shutdown failed: {}",
            self.diagnostics()
        );
        let output = fs::read_to_string(&self.stdout).unwrap();
        assert_eq!(receipts(&output, "ARROW_READY ").len(), 1);
        assert_eq!(receipts(&output, "ARROW_LOAD_ENGINE_ID ").len(), 1);
        let stop = receipts(&output, "ARROW_STOP ");
        assert_eq!(stop.len(), 1, "exactly one stop receipt: {output}");
        let counters = parse_fields(stop[0], &STOP_FIELDS);
        let ticks = receipts(&output, "ARROW_TICK_METRICS ");
        assert!(ticks.len() <= 1, "duplicate actual tick metric receipt");
        let ticks = ticks.first().map(|line| {
            let metrics = parse_fields(line, &TICK_FIELDS);
            assert!(metrics["tick_count"] > 0 && metrics["overruns"] <= metrics["tick_count"]);
            assert!(
                metrics["tick_p50_us"] <= metrics["tick_p95_us"]
                    && metrics["tick_p95_us"] <= metrics["tick_p99_us"]
                    && metrics["tick_p99_us"] <= metrics["tick_max_us"]
            );
            metrics
        });
        let summaries = receipts(&output, "ARROW_DEDICATED_SUMMARY ");
        assert_eq!(
            summaries.len(),
            1,
            "exactly one actual dedicated summary: {output}"
        );
        let dedicated: Value =
            serde_json::from_str(summaries[0]).expect("actual dedicated report JSON");
        assert_eq!(dedicated["tick_thread_name"].as_str(), Some("arrow-tick"));
        assert!(
            dedicated["summary"].is_object(),
            "actual dedicated summary missing"
        );
        let checkpoints = receipts(&output, "ARROW_CONTAINER_SHUTDOWN_CHECKPOINTS ");
        assert_eq!(checkpoints.len(), 1, "actual exposed checkpoint subset");
        let checkpoints: Value = serde_json::from_str(checkpoints[0]).unwrap();
        assert!(checkpoints.is_array());
        (counters, ticks, dedicated, checkpoints, elapsed)
    }
}

#[derive(Default)]
struct Observed {
    own_entity: Option<i32>,
    initial_position: bool,
    batch: Option<usize>,
    initial_chunks: BTreeSet<(i32, i32)>,
    chunks_received: u64,
    keepalives: u64,
    last_keepalive: Option<i64>,
    soak_keepalives: u64,
}

impl Observed {
    fn joined(&self) -> bool {
        self.own_entity.is_some()
            && self.initial_position
            && self.initial_chunks.len() == 9
            && self.batch.is_none()
    }

    fn packet(&mut self, packet: &RawPacket, joining: bool, soaking: bool) {
        let mut reader = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::DISCONNECT => {
                panic!("unexpected real server disconnect: {:?}", packet.payload)
            }
            play::clientbound::LOGIN => {
                // TestClient already validates the full official Play Login.
                let id = reader.read_i32().expect("actual own entity ID");
                assert!(joining && id > 0 && self.own_entity.replace(id).is_none());
            }
            play::clientbound::PLAYER_POSITION => {
                // TestClient has already sent the actual teleport ACK.
                assert!(
                    joining && !self.initial_position,
                    "unexpected movement correction"
                );
                assert!(reader.read_varint().unwrap() > 0);
                let pos = reader.read_dvec3().unwrap();
                let motion = reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().unwrap()).unwrap();
                assert!(
                    reader.is_empty()
                        && pos == SPAWN
                        && motion.is_finite()
                        && yaw.is_finite()
                        && pitch.is_finite()
                        && flags.is_empty()
                );
                self.initial_position = true;
            }
            play::clientbound::CHUNK_BATCH_START => {
                assert!(reader.is_empty() && self.batch.replace(0).is_none());
            }
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let (x, z) = read_combined_chunk_coords(&mut reader)
                    .expect("actual framed terrain coordinates");
                assert!(reader.remaining() > 0 && (-1..=1).contains(&x) && (-1..=1).contains(&z));
                *self.batch.as_mut().expect("actual chunk batch start") += 1;
                self.chunks_received += 1;
                if joining {
                    self.initial_chunks.insert((x, z));
                }
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                let stated =
                    usize::try_from(reader.read_varint().unwrap()).expect("nonnegative batch size");
                assert!(reader.is_empty() && stated > 0 && self.batch.take() == Some(stated));
                // Real TestClient sent the actual chunk batch reply before return.
            }
            play::clientbound::KEEP_ALIVE => {
                let id = reader.read_i64().unwrap();
                assert!(reader.is_empty() && self.last_keepalive.is_none_or(|last| id > last));
                self.last_keepalive = Some(id);
                // recv_packet_timeout only returns after successful TCP reply.
                self.keepalives += 1;
                if soaking {
                    self.soak_keepalives += 1;
                }
            }
            _ => {}
        }
    }

    async fn poll(
        &mut self,
        client: &mut TestClient,
        wait: Duration,
        joining: bool,
        soaking: bool,
    ) {
        // No cancellation around a control-frame reply: the client's
        // timeout is on the cancellation-safe receive, not its wire write.
        if let Some(packet) = client
            .recv_packet_timeout(wait)
            .await
            .expect("live TCP frame/control reply")
        {
            self.packet(&packet, joining, soaking);
        }
    }
}

fn quantile_ms(values: &[Duration], percentile: usize) -> f64 {
    assert!(!values.is_empty() && (1..=100).contains(&percentile));
    let rank = (percentile * values.len()).div_ceil(100);
    values[rank - 1].as_secs_f64() * 1000.0
}

const DIST_GROUPS: usize = 9;
const ROUTE_WINDOW: Duration = Duration::from_secs(25);
const ROUTE_STEP_PERIOD: Duration = Duration::from_millis(100);

fn dist_center(group: usize) -> DVec3 {
    let axes = [-8.5, 8.5, 24.5];
    DVec3::new(axes[group % 3], SPAWN.y, axes[group / 3])
}

#[derive(Default)]
struct DistObserved {
    wire: Observed,
    seen: BTreeMap<i32, BTreeSet<usize>>,
    moves: u64,
}
impl DistObserved {
    async fn poll(&mut self, client: &mut TestClient, wait: Duration, soak: bool) {
        let Some(packet) = client
            .recv_packet_timeout(wait)
            .await
            .expect("actual diagnostic TCP frame")
        else {
            return;
        };
        match packet.id {
            play::clientbound::LEVEL_CHUNK_WITH_LIGHT => {
                let mut reader = PacketReader::new(&packet.payload);
                read_combined_chunk_coords(&mut reader)
                    .expect("actual streamed terrain coordinates");
                assert!(reader.remaining() > 0);
                *self.wire.batch.as_mut().expect("actual batch start") += 1;
                self.wire.chunks_received += 1;
            }
            play::clientbound::TELEPORT_ENTITY => {
                let mut reader = PacketReader::new(&packet.payload);
                let id = reader.read_varint().unwrap();
                let pos = reader.read_dvec3().unwrap();
                let motion = reader.read_dvec3().unwrap();
                let yaw = reader.read_f32().unwrap();
                let pitch = reader.read_f32().unwrap();
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().unwrap()).unwrap();
                reader.read_bool().unwrap();
                assert!(
                    reader.is_empty()
                        && id > 0
                        && pos.is_finite()
                        && motion.is_finite()
                        && yaw.is_finite()
                        && pitch.is_finite()
                );
                if soak
                    && flags
                        == (PlayerPositionFlags::DELTA_X
                            | PlayerPositionFlags::DELTA_Y
                            | PlayerPositionFlags::DELTA_Z)
                    && let Some(group) = (0..DIST_GROUPS).find(|&g| {
                        let center = dist_center(g);
                        pos == center + DVec3::new(0.25, 0.0, 0.0)
                            || pos == center - DVec3::new(0.25, 0.0, 0.0)
                    })
                {
                    assert_ne!(self.wire.own_entity, Some(id));
                    self.moves += 1;
                    self.seen.entry(id).or_default().insert(group);
                }
            }
            // Existing checks: real batch/keepalive/ACK, fail on correction or disconnect.
            _ => self.wire.packet(&packet, false, soak),
        }
    }
}

async fn dist_write(client: &mut TestClient, position: DVec3) {
    let packet = MovePlayerPos {
        position,
        flags: MovePlayerFlags::ON_GROUND,
    };
    let mut body = BytesMut::new();
    packet.encode(&mut body).unwrap();
    client
        .send_packet(MovePlayerPos::PACKET_ID, &body)
        .await
        .expect("actual movement TCP write");
}

struct DistResult {
    login: Duration,
    ready: Duration,
    route_writes: u64,
    moves_sent: u64,
    observed: DistObserved,
}

async fn dist_bot(
    addr: SocketAddr,
    index: usize,
    ready_tx: mpsc::Sender<(usize, i32)>,
    start_rx: watch::Receiver<Option<Instant>>,
) -> DistResult {
    let name = format!("Scale{index:03}");
    let began = Instant::now();
    let mut client = TestClient::connect_and_login(addr, &name)
        .await
        .expect("actual diagnostic login");
    let login = began.elapsed();
    let mut observed = DistObserved::default();
    while !observed.wire.joined() {
        let left = (began + JOIN_TIMEOUT).saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "initial terrain deadline {name}");
        observed
            .wire
            .poll(&mut client, POLL.min(left), true, false)
            .await;
    }
    client
        .send_player_loaded()
        .await
        .expect("actual PlayerLoaded");
    let ready = began.elapsed();
    ready_tx
        .send((index, observed.wire.own_entity.unwrap()))
        .await
        .unwrap();
    drop(ready_tx);
    let route_start = loop {
        if let Some(at) = *start_rx.borrow() {
            break at;
        }
        assert!(start_rx.has_changed().is_ok());
        observed.poll(&mut client, POLL, false).await;
    };
    let start = route_start + ROUTE_WINDOW;
    let center = dist_center(index % DIST_GROUPS);
    let mut pos = SPAWN;
    let mut next =
        route_start + Duration::from_millis(u64::try_from(index * 100 / MAX_PLAYERS).unwrap());
    let mut route_writes = 0u64;
    while Instant::now() < start {
        let now = Instant::now();
        if now >= next && pos != center {
            if pos.x != center.x {
                pos.x += (center.x - pos.x).clamp(-0.25, 0.25);
            } else {
                pos.z += (center.z - pos.z).clamp(-0.25, 0.25);
            }
            dist_write(&mut client, pos).await;
            route_writes += 1;
            next = Instant::now() + ROUTE_STEP_PERIOD;
        }
        let wake = if pos == center {
            start
        } else {
            next.min(start)
        };
        let wait = wake.saturating_duration_since(Instant::now()).min(POLL);
        if !wait.is_zero() {
            observed.poll(&mut client, wait, false).await;
        }
    }
    assert_eq!(
        pos, center,
        "route writes incomplete {name}; never count as placed"
    );
    let end = start + KEEPALIVE_SOAK;
    let finish = end + QUIET_DRAIN;
    let mut next =
        start + Duration::from_millis(u64::try_from(index * 1000 / MAX_PLAYERS).unwrap());
    let mut moves_sent = 0u64;
    while Instant::now() < finish {
        let now = Instant::now();
        if now >= next && now < end {
            let dx = if moves_sent.is_multiple_of(2) {
                0.25
            } else {
                -0.25
            };
            dist_write(&mut client, center + DVec3::new(dx, 0.0, 0.0)).await;
            moves_sent += 1;
            next = Instant::now() + MOVE_PERIOD;
        }
        let now = Instant::now();
        let wake = if now < end { next.min(end) } else { finish };
        let wait = wake.saturating_duration_since(now).min(POLL);
        if !wait.is_zero() {
            observed.poll(&mut client, wait, now >= start).await;
        }
    }
    assert!(moves_sent > 0 && observed.wire.soak_keepalives > 0);
    DistResult {
        login,
        ready,
        route_writes,
        moves_sent,
        observed,
    }
}

async fn one_scale(containers: usize, players: usize, full: bool) -> bool {
    let started = Instant::now();
    let sha = executable_sha(&std::env::current_exe().unwrap());
    let scratch = Scratch::new();
    let world = scratch.world();
    let seeded = machine_seed(containers);
    let seed_keys = seed(&world, &seeded.entries);
    arw_only(&world);
    let (live, addr) = LiveEngine::start(&scratch, players, &sha).await;
    let (ready_tx, mut ready_rx) = mpsc::channel(players);
    let (start_tx, start_rx) = watch::channel(None);
    let mut tasks = JoinSet::new();
    for index in 0..players {
        tasks.spawn(dist_bot(addr, index, ready_tx.clone(), start_rx.clone()));
    }
    drop(ready_tx);
    drop(start_rx);
    let joined = tokio::time::timeout(JOIN_TIMEOUT, async {
        let mut members = BTreeMap::new();
        let mut unique = BTreeSet::new();
        while members.len() < players {
            tokio::select! {
                witness = ready_rx.recv() => {
                    let (index, id) = witness.expect("actual join witness");
                    assert!(index < players && unique.insert(id) && members.insert(index, id).is_none());
                }
                result = tasks.join_next() => panic!("bot exited before route: {:?}", result.map(|r| r.err())),
            }
        }
        members
    }).await.expect("all real joins");
    let route_start = Instant::now() + Duration::from_millis(100);
    start_tx.send(Some(route_start)).unwrap();
    let mut results = Vec::with_capacity(players);
    tokio::time::timeout(
        ROUTE_WINDOW + KEEPALIVE_SOAK + QUIET_DRAIN + Duration::from_secs(15),
        async {
            while let Some(result) = tasks.join_next().await {
                results.push(result.expect("actual diagnostic bot survived"));
            }
        },
    )
    .await
    .expect("bounded route and soak");
    let soak_elapsed = (route_start + ROUTE_WINDOW).elapsed();
    let mut login = results.iter().map(|r| r.login).collect::<Vec<_>>();
    let mut ready = results.iter().map(|r| r.ready).collect::<Vec<_>>();
    login.sort_unstable();
    ready.sort_unstable();
    let mut observed = BTreeMap::<i32, BTreeSet<usize>>::new();
    for result in &results {
        for (&id, groups) in &result.observed.seen {
            observed
                .entry(id)
                .or_default()
                .extend(groups.iter().copied());
        }
    }
    let mut group_counts = [0usize; DIST_GROUPS];
    let mut placement_ok = 0usize;
    for (&index, &id) in &joined {
        if observed
            .get(&id)
            .is_some_and(|groups| groups.len() == 1 && groups.contains(&(index % DIST_GROUPS)))
        {
            group_counts[index % DIST_GROUPS] += 1;
            placement_ok += 1;
        }
    }
    let unexpected = observed
        .keys()
        .filter(|id| !joined.values().any(|known| known == *id))
        .count();
    let (stop, ticks, dedicated, shutdown_checkpoints, stop_elapsed) = live.stop().await;
    arw_only(&world);
    let (durable, chunk_save_generations) = durable_postimage(&world, &seeded.entries);
    let work = machine_work(&seeded, &durable);
    // Emit the collected result before restart so a subsequent reload failure
    // cannot suppress the real workload and server measurements.
    eprintln!(
        "ARROW_N3_CONTAINER_SCALE_PRE_RESTART {}",
        json!({
            "containers": containers, "joined": joined.len(), "placement_observed": placement_ok,
            "machines": work, "tick_metrics": ticks, "arrow_stop": stop, "dedicated": dedicated,
            "shutdown_checkpoint_subset": shutdown_checkpoints,
            "seed_checkpoint_key_count": seed_keys, "runtime_checkpoint_key_counts": Value::Null,
            "restart_exact_postimages": Value::Null,
        })
    );
    // Typed disk rows are compared in every field against a second real boot,
    // not just an aggregate count or a reused in-memory fixture.
    restart_verify(&world, players, &durable).await;
    arw_only(&world);

    // This beta has no export of regular CoupledSaved generation lists, and
    // the coupled journal truncates after each acknowledged save. Tick
    // unsaved depth and chunk save generations are different observables.
    let checkpoint_keys: Option<Vec<usize>> = None;
    let peak_checkpoint_keys = checkpoint_keys
        .as_ref()
        .and_then(|v| v.iter().copied().max());
    let summary = &dedicated["summary"];
    let complete = summary["complete_for_load_evaluation"].as_bool() == Some(true)
        && checkpoint_keys.is_some();
    let strict_numeric = ticks
        .as_ref()
        .is_some_and(|t| t["tick_p99_us"] < 50_000 && t["overruns"] == 0)
        && summary["skipped_ticks"].as_u64() == Some(0)
        && summary["missed_tick_indices"].as_u64() == Some(0)
        && summary["history_covers_full_run"].as_bool() == Some(true)
        && [
            "critical_overflows",
            "snapshot_overflows",
            "abnormal_disconnects",
            "dropped_inputs",
            "rejected_inputs",
        ]
        .iter()
        .all(|name| summary["traffic"][name].as_u64() == Some(0))
        && summary["critical_or_snapshot_overflow"].as_bool() == Some(false);
    let clean = STOP_FIELDS.iter().all(|name| {
        if *name == "written" {
            stop[*name] > 0
        } else {
            stop[*name] == 0
        }
    });
    let actual_saved = summary["completed"]["completed_saves"]
        .as_u64()
        .is_some_and(|n| n > 0);
    let working = work["working_total"].as_u64() == Some(u64::try_from(containers).unwrap())
        && work["conserving_cells"].as_u64() == Some(u64::try_from(seeded.machines.len()).unwrap());
    let movement_ok = placement_ok == players && unexpected == 0 && results.len() == players;
    let all_known = strict_numeric && clean && actual_saved && working && movement_ok;
    eprintln!(
        "ARROW_N3_CONTAINER_SCALE {}",
        json!({
            "engine_id": ENGINE_ID, "protocol": PROTOCOL_VERSION, "executable_sha256": sha,
            "storage": "arw_v2_wal", "diagnostic_only": !full, "containers": containers, "players_requested": players,
            "actual_joined": joined.len(), "placement_observed": placement_ok, "group_counts": group_counts,
            "unexpected_observed_entities": unexpected,
            "route_writes": results.iter().map(|r| r.route_writes).sum::<u64>(),
            "moves_sent": results.iter().map(|r| r.moves_sent).sum::<u64>(),
            "observer_packets": results.iter().map(|r| r.observed.moves).sum::<u64>(),
            "chunks_received": results.iter().map(|r| r.observed.wire.chunks_received).sum::<u64>(),
            "keepalives_answered": results.iter().map(|r| r.observed.wire.keepalives).sum::<u64>(),
            "login_p99_ms": quantile_ms(&login, 99), "ready_p99_ms": quantile_ms(&ready, 99),
            "soak_elapsed_ms": soak_elapsed.as_millis(), "stop_elapsed_ms": stop_elapsed.as_millis(),
            "total_elapsed_ms": started.elapsed().as_millis(), "machines": work,
            "restart_exact_postimages": durable.len(), "seed_checkpoint_key_count": seed_keys,
            "runtime_checkpoint_key_counts": checkpoint_keys, "runtime_peak_checkpoint_keys": peak_checkpoint_keys,
            "runtime_exceeded_256": peak_checkpoint_keys.map(|n| n > 256),
            "shutdown_checkpoint_subset": shutdown_checkpoints,
            "durable_touched_chunk_generations": chunk_save_generations.iter().map(|(c,g)| (c.x,c.z,*g)).collect::<Vec<_>>(),
            "measurement_gaps": ["all regular checkpoint key lists/peak: not measurable through current public owner",
                "thread-count variation throughput: not measurable on this one fixed thread topology",
                "long-duration unsaved growth beyond this bounded sample: not measurable"],
            "tick_metrics": ticks, "arrow_stop": stop, "dedicated": dedicated,
            "known_numeric_gates_pass": all_known, "measurement_complete": complete,
            "full_gate_pass": full && complete && all_known,
        })
    );
    // These are real functional gates even on the reduced invocation.
    assert!(
        clean && actual_saved,
        "actual durable writes and clean drain required"
    );
    assert!(
        working,
        "every seeded machine role must do real work and preserve material"
    );
    assert!(
        movement_ok,
        "all actual mover IDs must reach their assigned group"
    );
    all_known && complete
}

fn require_release() {
    #[cfg(debug_assertions)]
    panic!("full mixed gate requires release");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "explicit mixed N3 load; run this binary alone on an approved host"]
async fn n3_container_arw_scale() {
    let players = setting(PLAYERS, DIST_GROUPS, MAX_PLAYERS);
    if child_engine(players).await {
        return;
    }
    let full = match std::env::var(FULL) {
        Err(std::env::VarError::NotPresent) => false,
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        other => panic!("invalid {FULL}: {other:?}"),
    };
    if full {
        require_release();
        assert_eq!(players, MAX_PLAYERS, "full gate requires all 300 players");
        let mut passed = true;
        for containers in [100, 300, 1000] {
            // Evaluate every scale before declaring a performance failure.
            passed &= one_scale(containers, players, true).await;
        }
        assert!(
            passed,
            "mixed gate failed or has unmeasurable required evidence"
        );
    } else {
        assert!(
            (2..=18).contains(&players),
            "shared-host reduced witness uses 2..=18 players"
        );
        let _ = one_scale(100, players, false).await;
    }
}
