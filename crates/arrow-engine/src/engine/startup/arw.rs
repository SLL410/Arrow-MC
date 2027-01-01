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
        in_startup_pool(|| {
            baseline.ensure_courtyard_chunks_with_radius(
                official,
                plains,
                config.startup_chunk_radius,
            )
        })?
        .map_err(StartupError::World)?;
        build_regions(&baseline, &world_key, plains, &store)?
    };
    // The sole worker owns format discovery, generation creation and real
    // intent recovery, before any ordinary persistence command is accepted.
    // The existing marker/catalog preflight binds the complete baseline
    // before any writer, staged archive, recovery or incarnation change.
    // No new marker or relaxed identity check is needed for another radius.
    PersistHandle::open_or_bootstrap_arw_v2(
        &config.world_path,
        config.runtime.persist_cap,
        schema,
        store,
        Arc::new(StdDirectorySync),
        baseline_regions,
    )
    .map_err(|error| {
        let error = match error {
            PersistError::InvalidFormat(message)
                if matches!(
                    message.as_str(),
                    "ARW region catalog differs from startup baseline"
                        | "ARWWLD02 marker/schema/catalog mismatch"
                        | "published ARW region catalog mismatch"
                        | "ARW restored chunk/biome catalog mismatch"
                ) =>
            {
                PersistError::InvalidFormat(format!(
                    "startup_chunk_radius={}: {message}",
                    config.startup_chunk_radius
                ))
            }
            other => other,
        };
        StartupError::from(error)
    })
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

#[cfg(test)]
#[cfg(unix)]
mod startup_radius_identity_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        path::{Path, PathBuf},
        time::{Duration, SystemTime},
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p =
                std::env::temp_dir().join(format!("arrow-startup-radius-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn path(&self, label: &str) -> PathBuf {
            let p = self.0.join(label);
            fs::create_dir(&p).unwrap();
            p
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct FileWitness {
        directory: bool,
        modified: SystemTime,
        byte_sha: Option<[u8; 32]>,
    }
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, FileWitness> {
        fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, FileWitness>) {
            let meta = fs::symlink_metadata(path).unwrap();
            assert!(meta.is_file() || meta.is_dir());
            let byte_sha = meta
                .is_file()
                .then(|| Sha256::digest(fs::read(path).unwrap()).into());
            assert!(
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    FileWitness {
                        directory: meta.is_dir(),
                        modified: meta.modified().unwrap(),
                        byte_sha,
                    }
                )
                .is_none()
            );
            if meta.is_dir() {
                for entry in fs::read_dir(path).unwrap() {
                    visit(root, &entry.unwrap().path(), out);
                }
            }
        }
        let mut result = BTreeMap::new();
        visit(root, root, &mut result);
        result
    }
    fn archive_bytes(root: &Path) -> Vec<[u8; 32]> {
        // Region writers may choose different generation file names. Compare
        // actual immutable archive content hashes, not naming coincidence.
        let mut hashes = snapshot(root)
            .into_iter()
            .filter_map(|(path, witness)| {
                if path.extension().is_some_and(|e| e == "arw") {
                    witness.byte_sha
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        hashes.sort_unstable();
        assert!(!hashes.is_empty());
        hashes
    }
    fn drain(mut handle: PersistHandle) {
        let report = handle.shutdown_and_drain(Duration::from_secs(30)).unwrap();
        assert_eq!(
            (
                report.metrics.pending_commands,
                report.metrics.pending_saves,
                report.metrics.unresolved_failed_saves,
                report.metrics.failed
            ),
            (0, 0, 0, 0)
        );
    }
    fn legacy_seed(config: &EngineConfig, official: &Arc<OfficialData>) {
        // Exactly the old bootstrap recipe/call surface, which uses the
        // unchanged radius-one demo. Compare this real marker/archive with
        // the new default entry point, not a constructed marker string.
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
            .unwrap(),
        );
        let plains = official.biome_id("minecraft:plains").unwrap();
        let mut world = WorldState::new(config.runtime.bg_cap);
        assert_eq!(
            in_startup_pool(|| world.ensure_courtyard_chunks(official, plains))
                .unwrap()
                .unwrap(),
            9
        );
        let baseline = build_regions(
            &world,
            &WorldStorageKey::new(PRIMARY_WORLD).unwrap(),
            plains,
            &store,
        )
        .unwrap();
        drain(
            PersistHandle::open_or_bootstrap_arw_v2(
                &config.world_path,
                config.runtime.persist_cap,
                schema,
                store,
                Arc::new(StdDirectorySync),
                baseline,
            )
            .unwrap(),
        );
    }
    fn assert_read_only_mismatch(config: &EngineConfig, official: &Arc<OfficialData>) {
        let before = snapshot(&config.world_path);
        let error = match open(config, official) {
            Ok(handle) => {
                drain(handle);
                panic!("a changed radius opened an existing ARW world");
            }
            Err(error) => error,
        };
        let message = error.to_string();
        assert!(message.contains(&format!(
            "startup_chunk_radius={}",
            config.startup_chunk_radius
        )));
        assert!(message.contains("marker/schema/catalog mismatch"));
        assert_eq!(
            snapshot(&config.world_path),
            before,
            "mismatched radius touched existing files/directories"
        );
    }

    #[test]
    fn startup_radius_legacy_identity_and_mismatch_is_read_only() {
        let scratch = Scratch::new();
        let official = Arc::new(
            OfficialData::load_from_env_or_root(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
            )
            .unwrap(),
        );
        let config = EngineConfig {
            world_path: scratch.path("legacy"),
            storage_format: crate::config::WorldStorageFormat::ArwV2Wal,
            ..EngineConfig::default()
        };
        legacy_seed(&config, &official);
        let legacy_archives = archive_bytes(&config.world_path);
        let legacy_mode = fs::read(config.world_path.join("arw_v2.mode")).unwrap();
        let legacy_ready = fs::read(config.world_path.join("arw_v2.ready")).unwrap();

        let default = EngineConfig {
            world_path: scratch.path("new-default"),
            ..config.clone()
        };
        drain(open(&default, &official).unwrap());
        assert_eq!(archive_bytes(&default.world_path), legacy_archives);
        assert_eq!(
            fs::read(default.world_path.join("arw_v2.mode")).unwrap(),
            legacy_mode
        );
        assert_eq!(
            fs::read(default.world_path.join("arw_v2.ready")).unwrap(),
            legacy_ready
        );
        drain(open(&config, &official).unwrap());
        assert_eq!(archive_bytes(&config.world_path), legacy_archives);
        assert_eq!(
            fs::read(config.world_path.join("arw_v2.mode")).unwrap(),
            legacy_mode
        );
        assert_read_only_mismatch(
            &EngineConfig {
                startup_chunk_radius: 2,
                ..config.clone()
            },
            &official,
        );

        let expanded = EngineConfig {
            world_path: scratch.path("radius-two"),
            startup_chunk_radius: 2,
            ..config
        };
        let handle = open(&expanded, &official).unwrap();
        let mut positions = BTreeSet::new();
        for (world, region) in handle.tracked_regions() {
            for chunk in handle.read_arw_region(world, region).unwrap() {
                assert!(positions.insert(chunk.pos));
            }
        }
        assert_eq!(
            positions,
            (-2..=2)
                .flat_map(|x| (-2..=2).map(move |z| ChunkPos::new(x, z)))
                .collect::<BTreeSet<_>>()
        );
        drain(handle);
        assert_read_only_mismatch(
            &EngineConfig {
                startup_chunk_radius: 1,
                ..expanded.clone()
            },
            &official,
        );
        drain(open(&expanded, &official).unwrap());
    }
}
