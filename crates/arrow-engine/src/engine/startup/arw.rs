//! Startup-only ARW v2 baseline construction and authoritative restoration.
//! No mutable terrain shadow or archived wire frames survive this boundary.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use arrow_game::types::{BlockStateId, ChunkPos, ChunkRev, SaveGen};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes,
            ZlibCompressor,
        },
        wal::{RegionCoord, StdDirectorySync, WalError, WalSchemaBinding},
    },
    types::{
        BIOME_SECTION_VOLUME, DATA_VERSION_26_3, MIN_SECTION_Y, SECTION_COUNT, SECTION_VOLUME,
    },
};

use crate::{
    config::EngineConfig,
    official::OfficialData,
    persist::{
        ArwRestoredChunk, PersistError, PersistHandle, WorldStorageKey,
        region_store::ArwV2RegionStore,
    },
    state::world::{Chunk, ChunkSection, WorldError, WorldState},
};

use super::{PRIMARY_WORLD, StartupError, in_startup_pool};

fn invalid(message: &str) -> StartupError {
    PersistError::InvalidFormat(message.into()).into()
}

pub(super) fn open(
    config: &EngineConfig,
    official: &Arc<OfficialData>,
) -> Result<PersistHandle, StartupError> {
    // The standard provider supplies a native directory barrier on Unix
    // only. Fail before creating a marker or staged base on other platforms.
    if !cfg!(unix) {
        return Err(PersistError::Wal(WalError::DurabilityUnavailable(
            "native durable directory provider required for ARW v2",
        ))
        .into());
    }
    let schema = WalSchemaBinding {
        data_version: DATA_VERSION_26_3 as u32,
        palette_hash: official.blocks_report_sha256(),
    };
    let store = Arc::new(
        ArwV2RegionStore::new(
            Arc::clone(official),
            schema,
            Arc::new(ZlibCompressor::default()),
        )
        .map_err(PersistError::from)?,
    );
    let world_key = WorldStorageKey::new(PRIMARY_WORLD)?;
    let plains = official
        .biome_id("minecraft:plains")
        .ok_or(StartupError::MissingPlains)?;
    let baseline_regions = {
        // The same real courtyard recipe as JSON bootstrap, but no
        // incarnation or live state: only canonical archive inputs survive.
        let mut baseline = WorldState::new(config.runtime.bg_cap);
        in_startup_pool(|| baseline.ensure_courtyard_chunks(official, plains))?
            .map_err(StartupError::World)?;
        build_regions(&baseline, &world_key, plains, &store)?
    };
    // The sole worker owns format discovery, generation creation and real
    // intent recovery, before any ordinary persistence command is accepted.
    Ok(PersistHandle::open_or_bootstrap_arw_v2(
        &config.world_path,
        config.runtime.persist_cap,
        schema,
        store,
        Arc::new(StdDirectorySync),
        baseline_regions,
    )?)
}

fn build_regions(
    world: &WorldState,
    world_key: &WorldStorageKey,
    plains: u32,
    store: &ArwV2RegionStore,
) -> Result<BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>, StartupError> {
    let mut regions = BTreeMap::<RegionCoord, Vec<ChunkPos>>::new();
    for pos in world.loaded_chunk_positions() {
        regions
            .entry(RegionCoord::from_chunk(pos.x, pos.z))
            .or_default()
            .push(pos);
    }
    if regions.is_empty() {
        return Err(invalid("empty ARW startup baseline"));
    }
    let mut inputs = BTreeMap::new();
    for (region, mut positions) in regions {
        positions.sort_unstable();
        // Archive-local IDs are deterministic ascending official state IDs
        // with air at index zero; full names include official properties.
        let mut states = BTreeSet::from([BlockStateId::AIR]);
        for &pos in &positions {
            let chunk = world
                .chunk(pos)
                .ok_or_else(|| invalid("missing baseline chunk"))?;
            if chunk.uniform_biome_registry_id() != Some(plains)
                || !chunk.block_entities().is_empty()
            {
                return Err(invalid("unsupported baseline biome or block entities"));
            }
            for index in 0..SECTION_COUNT {
                let section = chunk
                    .section(index)
                    .ok_or_else(|| invalid("missing baseline section"))?;
                if let Some(state) = section.is_uniform() {
                    states.insert(state);
                } else {
                    states.extend((0..SECTION_VOLUME).map(|cell| section.get(cell)));
                }
            }
        }
        let mut indices = BTreeMap::new();
        let mut blocks = Vec::with_capacity(states.len());
        for state in states {
            let local =
                u32::try_from(blocks.len()).map_err(|_| invalid("baseline palette limit"))?;
            indices.insert(state, local);
            blocks.push(store.state_name(state.0).map_err(PersistError::from)?);
        }
        if indices.get(&BlockStateId::AIR) != Some(&0) {
            return Err(invalid("baseline air palette identity"));
        }

        let mut chunks = Vec::with_capacity(positions.len());
        for pos in positions {
            let chunk = world
                .chunk(pos)
                .ok_or_else(|| invalid("missing baseline chunk"))?;
            let mut block_sections = Vec::with_capacity(SECTION_COUNT);
            for index in 0..SECTION_COUNT {
                let section = chunk
                    .section(index)
                    .ok_or_else(|| invalid("missing baseline section"))?;
                block_sections.push(Arc::new(encode_section(section, &indices)?));
            }
            chunks.push(ArwV2ChunkInput {
                cx: pos.x,
                cz: pos.z,
                block_sections,
                // The actual verified plains registry ID maps to local
                // biome ordinal zero throughout the uniform courtyard.
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; SECTION_COUNT],
                block_entities: Vec::new(),
                wire_cache: None,
            });
        }
        inputs.insert(
            (world_key.clone(), region),
            ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: DATA_VERSION_26_3 as u32,
                section_min_y: MIN_SECTION_Y as i16,
                section_count: SECTION_COUNT as u16,
                palettes: GlobalPalettes {
                    blocks,
                    biomes: vec!["minecraft:plains".into()],
                },
                chunks,
            },
        );
    }
    Ok(inputs)
}

fn encode_section(
    section: &ChunkSection,
    indices: &BTreeMap<BlockStateId, u32>,
) -> Result<CompactSection, StartupError> {
    let local = |state| {
        indices
            .get(&state)
            .copied()
            .ok_or_else(|| invalid("unmapped baseline state"))
    };
    if let Some(state) = section.is_uniform() {
        return Ok(CompactSection::Uniform(local(state)?));
    }
    let mut cells = Box::new([0; SECTION_VOLUME]);
    for (index, cell) in cells.iter_mut().enumerate() {
        *cell = local(section.get(index))?;
    }
    Ok(CompactSection::Dense(cells))
}

pub(super) fn restore_chunks(
    persist: &PersistHandle,
    world: &mut WorldState,
) -> Result<BTreeMap<ChunkPos, SaveGen>, StartupError> {
    if !persist.arw_only() {
        return Err(invalid(
            "ARW v2 startup requires an ARW-only persistence handle",
        ));
    }
    let expected_world = WorldStorageKey::new(PRIMARY_WORLD)?;
    let regions = persist.tracked_regions();
    if regions.is_empty() || regions.iter().any(|(key, _)| *key != expected_world) {
        return Err(invalid(
            "ARW startup region catalog is empty or not primary world",
        ));
    }
    let mut generations = BTreeMap::new();
    for (key, region) in regions {
        for ArwRestoredChunk {
            pos,
            sections,
            biome,
            block_entities,
            durability,
        } in persist.read_arw_region(key, region)?
        {
            if RegionCoord::from_chunk(pos.x, pos.z) != region || generations.contains_key(&pos) {
                return Err(invalid("duplicate or misrouted ARW restored chunk"));
            }
            if durability.save_gen == u64::MAX {
                return Err(StartupError::ChunkSaveGenExhausted(pos));
            }
            if durability.be_gen_high_water == u64::MAX {
                return Err(StartupError::World(WorldError::RevisionExhausted));
            }
            let rev = ChunkRev(
                world
                    .revision()
                    .0
                    .checked_add(1)
                    .ok_or(StartupError::World(WorldError::RevisionExhausted))?,
            );
            let chunk = Chunk::with_biome(sections, biome, block_entities, rev)
                .map_err(StartupError::World)?;
            // The world owner seeds the global historical BE generation
            // maximum (including deleted BEs), indexes timed BEs, and emits
            // fresh wire-dirty state. SaveGen remains distinct from ChunkRev.
            world
                .restore_arw_chunk(pos, chunk, durability.be_gen_high_water)
                .map_err(StartupError::World)?;
            if world.revision().0 == u64::MAX {
                return Err(StartupError::World(WorldError::RevisionExhausted));
            }
            generations.insert(pos, SaveGen(durability.save_gen));
        }
    }
    if generations.is_empty() {
        return Err(invalid("empty ARW restored chunk catalog"));
    }
    Ok(generations)
}
