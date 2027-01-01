//! Startup preparation before any connection can be admitted.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use arrow_game::types::{BlockPos, BlockStateId, ChunkPos, EntityId, EntityKey, ItemId, ItemRead, SaveGen};
use arrow_protocol::EncodedPacket;
use arrow_sdk::HostCommandBatch;
use arrow_world::light::ChunkLightData;
use arrow_world::nbt::TypedNbtCompound;
use arrow_world::v5_chunk_wire::{encode_borrowed_world_chunk_with_lighting, encode_world_chunk_with_block_entities_and_light, V5BorrowedChunkSnapshot, V5ChunkSnapshot, V5SectionRead, V5WireBlockEntity};
use thiserror::Error;
use rayon::{ThreadPool, ThreadPoolBuilder};
use rayon::prelude::{IntoParallelIterator, ParallelIterator};

use crate::config::{ConfigError, EngineConfig, WorldStorageFormat};
use crate::config_packets::build_configuration_packets;
use crate::features::command::CommandMetadata;
use crate::features::mining::MiningTables;
use crate::net::{ConfigurationPackets, InboxConfig, ListenerConfig};
use crate::official::{OfficialData, OfficialError};
use crate::persist::{PersistError, PersistHandle, SubmitError, WorldStorageKey};
use crate::sdk::{SdkHost, SdkHostError, SdkSnapshot};
use crate::state::entity::EntityStore;
use crate::state::player::PlayerStore;
use crate::state::shared::{SharedStore, StoreError};
use crate::state::world::{BackgroundJob, BackgroundKind, BackgroundRequest, BackgroundCompletion, ChunkSection, ChunkSnapshot, LightRevisionStamp, WorldError, WorldIncarnationAllocator, WorldState};

use super::{EngineState, PRIMARY_WORLD, WorldRegistry};
use super::connections::{inbox_config, listener_config, AdmissionIds, AdmissionError};
use super::persistence::load_startup_drops;
use tokio::sync::oneshot;

mod arw;

#[derive(Debug, Error)]
pub(super) enum StartupError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Official(#[from] OfficialError),
    #[error("configuration packets: {0}")]
    ConfigurationPackets(String),
    #[error("feature startup data: {0}")]
    FeatureData(String),
    #[error(transparent)]
    Sdk(#[from] SdkHostError),
    #[error("authoritative initial chunk wire encoding: {0}")]
    ChunkWire(String),
    #[error("listener binding failed: {0}")]
    Listener(std::io::Error),
    #[error("startup failed: {cause}; cleanup failed: {cleanup}")]
    AbortCleanup { cause: String, cleanup: String },
    #[error(transparent)]
    Persist(#[from] PersistError),
    #[error(transparent)]
    Submit(#[from] SubmitError),
    #[error("world startup failed: {0:?}")]
    World(WorldError),
    #[error("official configuration has no minecraft:plains biome")]
    MissingPlains,
    #[error("world startup has no allocated durable incarnation")]
    UnregisteredWorld,
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("persisted chunk {chunk:?} has unknown official state {state:?}")]
    UnknownPersistedState { chunk: ChunkPos, state: BlockStateId },
    #[error("persisted chunk {0:?} cannot advance its exhausted save generation")]
    ChunkSaveGenExhausted(ChunkPos),
    #[error("persisted drop {entity:?} has unknown official item {item:?}")]
    UnknownPersistedItem { entity: EntityKey, item: ItemId },
    #[error("persisted drop {0:?} has no loaded world chunk")]
    UnloadedPersistedDrop(EntityKey),
    #[error("entity startup failed: {0:?}")]
    Store(StoreError),
    #[error("ground-item startup restore exceeded the configured persistence wait deadline")]
    RestoreTimeout,
    #[error("unexpected persistence event during ground-item restore")]
    UnexpectedRestoreEvent,
}

/// Restored startup state, still private to the engine until actual listener
/// and tick owner initialization succeeds.
pub(super) struct RestoredStartupWorld {
    pub(super) state: EngineState,
    pub(super) registry: WorldRegistry,
    pub(super) storage_key: WorldStorageKey,
    pub(super) chunk_save_generations: BTreeMap<ChunkPos, SaveGen>,
    pub(super) drop_save_generation: Option<SaveGen>,
    pub(super) admission_ids: AdmissionIds,
}

pub(super) async fn prepare_startup_world(
    config: &EngineConfig,
    official: &OfficialData,
    persist: &mut PersistHandle,
) -> Result<RestoredStartupWorld, StartupError> {
    // Both startup-only requests go to the sole persistence worker before any
    // ordinary command. No filesystem operations happen in engine assembly.
    let first = persist.load_and_bump_world_incarnation()?;
    let mut allocator = WorldIncarnationAllocator::new(first);
    let mut world = allocator
        .create_world(config.runtime.bg_cap)
        .map_err(StartupError::World)?;
    let registry = WorldRegistry::register_primary(&world)?;
    let chunk_save_generations = match config.storage_format {
        WorldStorageFormat::JsonBootstrap => {
            let plains = official
                .biome_id("minecraft:plains")
                .ok_or(StartupError::MissingPlains)?;
            world
                .ensure_courtyard_chunks(official, plains)
                .map_err(StartupError::World)?;

            let mut chunk_save_generations = BTreeMap::new();
            for mut record in persist.list_chunk_deltas()? {
                if record.save_gen.0 == u64::MAX {
                    return Err(StartupError::ChunkSaveGenExhausted(record.chunk));
                }
                if let Some(&state) = record
                    .blocks
                    .values()
                    .find(|&&state| official.block_id(state).is_none())
                {
                    return Err(StartupError::UnknownPersistedState {
                        chunk: record.chunk,
                        state,
                    });
                }
                if record.blocks.keys().any(|local| local.section_block_index().is_none()) {
                    return Err(StartupError::World(WorldError::InvalidBlockPosition));
                }
                // Unknown IDs above are still fatal registry/asset mismatches.
                // Known states requiring a BE owner are outside N2. Quarantine
                // only those entries, preserving every other durable overlay.
                let before = record.blocks.len();
                record.blocks.retain(|local, state| {
                    let supported = !official.block_requires_block_entity(*state);
                    if !supported {
                        tracing::warn!(chunk = ?record.chunk, ?local, ?state, "quarantined unsupported N2 persisted block entity state");
                    }
                    supported
                });
                let quarantined = before - record.blocks.len();
                if quarantined != 0 {
                    tracing::warn!(chunk = ?record.chunk, quarantined, "quarantined persisted block entries");
                }
                world
                    .apply_chunk_delta(&record)
                    .map_err(StartupError::World)?;
                chunk_save_generations.insert(record.chunk, record.save_gen);
            }
            world.finish_startup_restore();
            chunk_save_generations
        }
        WorldStorageFormat::ArwV2Wal => arw::restore_chunks(persist, &mut world)?,
    };

    let storage_key = WorldStorageKey::new(PRIMARY_WORLD)?;
    let mut entities = EntityStore::new(EntityId(1));
    let mut admission_ids = AdmissionIds::new();
    // Use the configured bounded persistence wait budget during startup as
    // well as shutdown. No admission occurs while waiting for the record.
    let record = load_startup_drops(
        persist,
        &storage_key,
        Duration::from_millis(config.runtime.stop_timeout_ms),
    )
    .await?;
    let drop_save_generation = if let Some(record) = record {
        // Validate world placement and official registry values at this
        // owner boundary, then consume the entity owner's atomic index stage.
        for drop in &record.drops {
            if official.item_name(drop.item.item).is_none() {
                return Err(StartupError::UnknownPersistedItem {
                    entity: drop.entity,
                    item: drop.item.item,
                });
            }
            let x = drop.pos.x.floor();
            let z = drop.pos.z.floor();
            if !drop.pos.is_finite()
                || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&x)
                || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&z)
                || world.chunk(BlockPos::new(x as i32, 0, z as i32).chunk_pos()).is_none()
            {
                return Err(StartupError::UnloadedPersistedDrop(drop.entity));
            }
        }
        // Reserve real logical IDs, including owners not admitted this run.
        // This stable map outlives connection generations.
        for uuid in record.drops.iter().filter_map(|drop| drop.pickup_owner) {
            admission_ids.reserve(uuid)?;
        }
        let prepared = entities
            .restore_drops_from_record_with_owner_ids(&record, admission_ids.owner_ids())
            .map_err(StartupError::Store)?;
        let generation = prepared.save_gen();
        prepared
            .install(world.spatial_mut())
            .map_err(StartupError::Store)?;
        Some(generation)
    } else {
        None
    };
    if config.storage_format == WorldStorageFormat::ArwV2Wal {
        world.finish_startup_restore();
    }
    Ok(RestoredStartupWorld {
        state: EngineState {
            world,
            players: PlayerStore::new(),
            entities,
            shared: SharedStore::new(),
        },
        registry,
        storage_key,
        chunk_save_generations,
        drop_save_generation,
        admission_ids,
    })
}


fn official_biomes(official: &OfficialData) -> Result<BTreeMap<String,i32>, StartupError> {
        let mut registries = official.config_registries().iter().filter(|registry| {
            registry.registry_id.as_str() == "minecraft:worldgen/biome"
        });
        let registry = registries.next().ok_or_else(|| {
            StartupError::ChunkWire("official biome registry missing".into())
        })?;
        if registries.next().is_some() || registry.entries.len() != official.biome_registry_size() {
            return Err(StartupError::ChunkWire("ambiguous or incomplete official biome registry".into()));
        }
        let mut biome_registry = BTreeMap::new();
        for (index, entry) in registry.entries.iter().enumerate() {
            let id = i32::try_from(index).map_err(|_| StartupError::ChunkWire("biome ID outside i32".into()))?;
            let name = entry.id.as_str();
            if official.biome_by_name(name) != Some(id) || biome_registry.insert(name.to_owned(), id).is_some() {
                return Err(StartupError::ChunkWire(format!("official biome order mismatch: {name}")));
            }
        }

        Ok(biome_registry)
}

/// Immutable framed packet associated with the exact nine-position revision
/// stamp, including explicit absent-neighbor markers from the world owner.
struct CachedChunkFrame {
    stamp: LightRevisionStamp,
    frame: EncodedPacket,
}

/// Sole cache for one negotiated compression profile. A changed target or
/// neighbor invalidates only that target's stamp; unrelated frames survive.
pub(super) struct InitialChunkFrames {
    compression: Option<usize>,
    frames: BTreeMap<ChunkPos, CachedChunkFrame>,
    // A failed exact stamp is quarantined until the actual terrain changes.
    // Unchanged corrupt targets cannot repeatedly consume the job budget.
    isolated: BTreeMap<ChunkPos, LightRevisionStamp>,
    startup_isolations: u64,
}

impl InitialChunkFrames {
    pub(super) fn build(
        _official: &OfficialData,
        world: &mut WorldState,
        compression: Option<usize>,
        queue: &WorldWireQueue,
    ) -> Result<Self, StartupError> {
        let catalog = world.loaded_chunk_positions();
        if catalog.is_empty() {
            return Err(StartupError::ChunkWire("authoritative loaded chunk catalog is empty".into()));
        }
        let mut cache = Self { compression, frames: BTreeMap::new(), isolated: BTreeMap::new(), startup_isolations: 0 };
        // Only actual available tickets are queued before binding. Unqueued
        // loaded targets have no cache entry and their original install
        // events remain queued for ordinary tick requests. A large catalog
        // is not a boot failure.
        let mut jobs = Vec::new();
        for pos in catalog {
            match world.request_background(pos, BackgroundKind::Lighting) {
                BackgroundRequest::Started(job) => jobs.push(*job),
                BackgroundRequest::AtCapacity => break,
                BackgroundRequest::Coalesced => {},
                BackgroundRequest::Unavailable => {
                    for job in jobs {
                        world.abort_background(job).map_err(|_| StartupError::ChunkWire("misrouted cancelled startup lighting job".into()))?;
                    }
                    return Err(StartupError::ChunkWire(format!("loaded startup target has no lighting stamp: {pos:?}")));
                }
            }
        }
        // The same single bounded pool serves boot and subsequent ticks;
        // nested Rayon work inside the real baker stays within that pool.
        let biome_registry = Arc::clone(&queue.biome_registry);
        let block_entity_states = Arc::clone(&queue.block_entity_states);
        let container_types = Arc::clone(&queue.container_types);
        let results = queue.pool.install(move || bake_jobs(jobs, &biome_registry, compression, &block_entity_states, &container_types));
        let mut completion = WorldWireCompletion::default();
        let mut failure = None;
        for (job, result) in results {
            if let Err(error) = adopt_bake(world, &mut cache, job, result, &mut completion)
                && failure.is_none() { failure = Some(error); }
        }
        if let Some(error) = failure { return Err(error); }
        cache.startup_isolations = completion.isolated_chunks.len() as u64;
        Ok(cache)
    }


    pub(super) fn take_startup_isolations(&mut self) -> u64 { std::mem::take(&mut self.startup_isolations) }

    // Both a current frame and an exact failed-stamp quarantine satisfy
    // this wire generation. A later neighbor change invalidates either.
    fn covers_current_stamp(&self, world: &WorldState, pos: ChunkPos) -> bool {
        world.light_stamp(pos).is_some_and(|stamp|
            self.frames.get(&pos).is_some_and(|cached| cached.stamp == stamp)
                || self.isolated.get(&pos) == Some(&stamp))
    }

    pub(super) fn frame_if_current(
        &self, world: &WorldState, pos: ChunkPos, compression: Option<usize>,
    ) -> Option<&EncodedPacket> {
        if self.compression != compression { return None; }
        let cached = self.frames.get(&pos)?;
        (world.light_stamp(pos) == Some(cached.stamp)).then_some(&cached.frame)
    }

}

/// All resources which must be prepared before binding a listener. This
/// value is not a ready server: pending startup SDK commands still belong
/// to the real command/flow owner before live admission is enabled.
pub(super) struct PreparedRuntime {
    pub(super) config: EngineConfig,
    pub(super) official: Arc<OfficialData>,
    pub(super) mining_tables: MiningTables,
    pub(super) command_metadata: CommandMetadata,
    pub(super) restored: RestoredStartupWorld,
    pub(super) initial_chunks: InitialChunkFrames,
    pub(super) world_bakes: WorldWireQueue,
    pub(super) persist: PersistHandle,
    pub(super) sdk: SdkHost,
    pub(super) startup_sdk_batches: Vec<HostCommandBatch>,
    pub(super) configuration_packets: ConfigurationPackets,
    pub(super) listener_config: ListenerConfig,
    pub(super) inbox_config: InboxConfig,
}

pub(super) async fn prepare_runtime(config: EngineConfig) -> Result<PreparedRuntime, StartupError> {
    config.validate()?;
    let official = Arc::new(OfficialData::load(&config.generated_dir)?);
    let configuration_packets =
        build_configuration_packets(&official).map_err(StartupError::ConfigurationPackets)?;
    // Immutable feature tables compile once from the same verified owner.
    // No independent registry or disk reads in a tick or command.
    let mining_tables = MiningTables::compile(&official)
        .map_err(|error| StartupError::FeatureData(error.to_string()))?;
    let command_metadata = CommandMetadata::from_official(&official)
        .map_err(|error| StartupError::FeatureData(format!("{error:?}")))?;
    let listener_config = listener_config(&config);
    let inbox_config = inbox_config(&config);
    let world_bakes = WorldWireQueue::new(&official)?;
    let mut persist = match config.storage_format {
        WorldStorageFormat::JsonBootstrap => PersistHandle::start(&config.world_path, config.runtime.persist_cap)?,
        WorldStorageFormat::ArwV2Wal => arw::open(&config, &official)?,
    };
    let deadline = Duration::from_millis(config.runtime.stop_timeout_ms);
    let mut restored = match prepare_startup_world(&config, &official, &mut persist).await {
        Ok(restored) => restored,
        Err(error) => return Err(abort_prepared_start(error, None, &mut persist, deadline)),
    };

    // Startup-only full authoritative bake. W10's actual reusable adapter
    // computes cross-chunk light and heightmaps; no precomputed base frame
    // is retained after the persisted overlays have been applied.
    let initial_chunks = match InitialChunkFrames::build(
        &official,
        &mut restored.state.world,
        config.network.compression_threshold,
        &world_bakes,
    ) {
        Ok(frames) => frames,
        Err(error) => return Err(abort_prepared_start(error, None, &mut persist, deadline)),
    };

    // Actual empty player store at startup. Only explicit operator-approved
    // manifest entries are loaded by their real SDK owner.
    let mut sdk = SdkHost::new(config.network.max_connections);
    let snapshot = SdkSnapshot::empty();
    let mut startup_sdk_batches = Vec::new();
    for spec in &config.trusted_plugins {
        let batch = match sdk.load_approved_native(spec, &snapshot) {
            Ok(batch) => batch,
            Err(error) => {
                return Err(abort_prepared_start(error.into(), Some(sdk), &mut persist, deadline));
            }
        };
        // Do not pretend the callback's commands ran or discard overflow
        // evidence. The real command owner must resolve these first.
        startup_sdk_batches.push(batch);
    }
    Ok(PreparedRuntime {
        config,
        official,
        mining_tables,
        command_metadata,
        restored,
        initial_chunks,
        world_bakes,
        persist,
        sdk,
        startup_sdk_batches,
        configuration_packets,
        listener_config,
        inbox_config,
    })
}

pub(super) fn abort_prepared_start(
    cause: StartupError,
    sdk: Option<SdkHost>,
    persist: &mut PersistHandle,
    deadline: Duration,
) -> StartupError {
    let mut cleanup = Vec::new();
    if let Some(sdk) = sdk {
        for result in sdk.shutdown() {
            if let Err(error) = result.state {
                cleanup.push(format!("plugin {} export: {error}", result.plugin_id));
            }
            if let Err(error) = result.disable {
                cleanup.push(format!("plugin {} disable: {error}", result.plugin_id));
            }
        }
    }
    if let Err(error) = persist.shutdown_and_drain(deadline) {
        cleanup.push(format!("persistence drain: {error}"));
    }
    if cleanup.is_empty() {
        cause
    } else {
        StartupError::AbortCleanup {
            cause: cause.to_string(),
            cleanup: cleanup.join("; "),
        }
    }
}


enum BakeFailure {
    Encode(String),
    Invariant(StartupError),
}

type BakeResult = Result<(CachedChunkFrame, ChunkLightData), BakeFailure>;

struct BakeCompletion {
    results: Vec<(BackgroundJob, BakeResult)>,
}

/// Only actual accepted lighting jobs are counted. The updated list is exactly
/// the individually accepted cache entries, never the catalog or queued count.
#[derive(Default)]
pub(super) struct WorldWireCompletion {
    pub(super) updated: Vec<ChunkPos>,
    pub(super) completed_lighting: u64,
    pub(super) isolated_chunks: Vec<ChunkPos>,
}

/// One bounded batch in the common background pool. Each target owns its
/// actual Lighting ticket and immutable COW neighborhood snapshots.
pub(super) struct WorldWireQueue {
    pool: ThreadPool,
    biome_registry: Arc<BTreeMap<String, i32>>,
    block_entity_states: Arc<BTreeSet<u32>>,
    container_types: Arc<BTreeMap<u32, (i32, String)>>,
    // Deduplicated coordinates, not snapshots. Unloaded keys are evicted
    // by events; the existing world budget bounds actual accepted jobs.
    dirty: BTreeSet<ChunkPos>,
    pending: Option<oneshot::Receiver<BakeCompletion>>,
}

impl WorldWireQueue {
    fn new(official: &OfficialData) -> Result<Self, StartupError> {
        // One immutable projection of the verified OfficialData owner for
        // all startup/background wire jobs; no per-job registry scans.
        let biome_registry = Arc::new(official_biomes(official)?);
        let count = u32::try_from(official.state_count())
            .map_err(|_| StartupError::ChunkWire("official block state count exceeds u32".into()))?;
        let mut block_entity_states = BTreeSet::new();
        let mut container_types = BTreeMap::new();
        for id in 0..count {
            let state = BlockStateId(id);
            let block = official.block_id(state)
                .ok_or_else(|| StartupError::ChunkWire(format!("missing official block state ID {id}")))?;
            if let Some(be_id) = official.block_entity_type_for_state(state) {
                block_entity_states.insert(id);
                if matches!(official.block_name(block), Some(
                    "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:furnace" | "minecraft:hopper"
                )) {
                    let kind = official.block_entity_type_name(be_id)
                        .ok_or_else(|| StartupError::ChunkWire(format!("missing official container BE type {be_id}")))?;
                    container_types.insert(id, (be_id, kind.to_owned()));
                }
            }
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
        let pool = ThreadPoolBuilder::new().num_threads(threads).build()
            .map_err(|error| StartupError::ChunkWire(format!("bounded chunk worker pool: {error}")))?;
        let queue = Self { pool, biome_registry, block_entity_states: Arc::new(block_entity_states),
            container_types: Arc::new(container_types), dirty: BTreeSet::new(), pending: None };
        tracing::debug!(worker_threads = queue.worker_thread_count(), "world wire worker pool initialized");
        Ok(queue)
    }

    /// Actual configured threads in this owned Rayon pool, not active tasks.
    pub(super) fn worker_thread_count(&self) -> u32 { self.pool.current_num_threads() as u32 }

    pub(super) fn pending(&self) -> bool { self.pending.is_some() }

    pub(super) fn request(
        &mut self, _official: &OfficialData, world: &mut WorldState,
        cache: &InitialChunkFrames, compression: Option<usize>,
    ) -> Result<(), StartupError> {
        if self.pending.is_some() { return Ok(()); }
        if cache.compression != compression {
            return Err(StartupError::ChunkWire("chunk cache compression profile changed".into()));
        }
        // poll() has drained the actual producer events. Consume only dirty
        // candidates; no copy or scan of the unprocessed suffix at capacity.
        let mut jobs = Vec::new();
        let mut deferred = Vec::new();
        while let Some(pos) = self.dirty.pop_first() {
            if cache.covers_current_stamp(world, pos) { continue; }
            match world.request_background(pos, BackgroundKind::Lighting) {
                BackgroundRequest::Started(job) => jobs.push(*job),
                BackgroundRequest::AtCapacity => {
                    self.dirty.insert(pos);
                    break;
                }
                BackgroundRequest::Coalesced => deferred.push(pos),
                BackgroundRequest::Unavailable => {
                    for job in jobs {
                        world.abort_background(job).map_err(|_| StartupError::ChunkWire("misrouted cancelled lighting job".into()))?;
                    }
                    return Err(StartupError::ChunkWire(format!("loaded target has no lighting stamp: {pos:?}")));
                }
            }
        }
        // Reinsert coalesced candidates once per dispatch attempt, so an
        // existing owner cannot spin on the same head or lose a refresh.
        self.dirty.extend(deferred);
        if jobs.is_empty() { return Ok(()); }
        let (send, receive) = oneshot::channel();
        let biome_registry = Arc::clone(&self.biome_registry);
        let block_entity_states = Arc::clone(&self.block_entity_states);
        let container_types = Arc::clone(&self.container_types);
        self.pool.spawn(move || {
            let results = bake_jobs(jobs, &biome_registry, compression, &block_entity_states, &container_types);
            let _ = send.send(BakeCompletion { results });
        });
        self.pending = Some(receive);
        Ok(())
    }

    pub(super) fn poll(
        &mut self, world: &mut WorldState, cache: &mut InitialChunkFrames,
    ) -> Result<WorldWireCompletion, StartupError> {
        let mut completion = WorldWireCompletion::default();
        // Even a pending worker does not own cache eviction. Drain actual
        // change/unload keys each tick, never iterate the loaded catalog or
        // unrelated cached entries. A reload has a fresh revision stamp.
        for pos in world.take_wire_dirty() {
            let loaded = world.chunk(pos).is_some();
            if loaded && cache.covers_current_stamp(world, pos) {
                self.dirty.remove(&pos);
                continue;
            }
            cache.frames.remove(&pos);
            cache.isolated.remove(&pos);
            if loaded {
                self.dirty.insert(pos);
            } else {
                self.dirty.remove(&pos);
            }
        }
        let Some(receiver) = self.pending.as_mut() else { return Ok(completion); };
        let complete = match receiver.try_recv() {
            Ok(complete) => complete,
            Err(oneshot::error::TryRecvError::Empty) => return Ok(completion),
            Err(oneshot::error::TryRecvError::Closed) => {
                return Err(StartupError::ChunkWire("lighting worker lost owned background tickets".into()));
            }
        };
        self.pending = None;
        // Consume every ticket even if one encode fails. Never discard a
        // valid unrelated completion because another target became stale.
        let mut failure = None;
        for (job, result) in complete.results {
            let pos = job.ticket().chunk();
            if let Err(error) = adopt_bake(world, cache, job, result, &mut completion)
                && failure.is_none() { failure = Some(error); }
            // Fences are authoritative: a stale completion must retry the
            // latest loaded stamp, but can never resurrect an unloaded key.
            if world.chunk(pos).is_some() && !cache.covers_current_stamp(world, pos) {
                self.dirty.insert(pos);
            } else {
                self.dirty.remove(&pos);
            }
        }
        if let Some(error) = failure { return Err(error); }
        Ok(completion)
    }
}

fn bake_jobs(
    jobs: Vec<BackgroundJob>, biome_registry: &BTreeMap<String,i32>, compression: Option<usize>,
    block_entity_states: &BTreeSet<u32>, container_types: &BTreeMap<u32, (i32, String)>,
) -> Vec<(BackgroundJob, BakeResult)> {
    let bake = |job: BackgroundJob| {
        let result = bake_job(&job, biome_registry, compression, block_entity_states, container_types);
        (job, result)
    };
    // Both callers execute within the same bounded owned Rayon pool.
    // Indexed Vec parallel collection preserves deterministic adoption order.
    if jobs.len() <= 1 {
        jobs.into_iter().map(bake).collect()
    } else {
        jobs.into_par_iter().map(bake).collect()
    }
}

fn adopt_bake(
    world: &mut WorldState, cache: &mut InitialChunkFrames, job: BackgroundJob,
    result: BakeResult, completion: &mut WorldWireCompletion,
) -> Result<(), StartupError> {
    let pos = job.ticket().chunk();
    let (frame, light) = match result {
        Ok(result) => result,
        Err(error) => {
            let stamp = job.ticket().light_stamp();
            world.abort_background(job).map_err(|_| StartupError::ChunkWire("misrouted failed lighting job".into()))?;
            match error {
                BakeFailure::Invariant(error) => return Err(error),
                BakeFailure::Encode(error) => {
                    let stamp = stamp.ok_or_else(|| StartupError::ChunkWire("failed lighting job has no stamp".into()))?;
                    if world.light_stamp(pos) == Some(stamp) {
                        cache.frames.remove(&pos);
                        cache.isolated.insert(pos, stamp);
                    }
                    completion.isolated_chunks.push(pos);
                    tracing::warn!(?pos, %error, "isolated chunk wire encode failure");
                    return Ok(());
                }
            }
        }
    };
    match world.finish_baked_lighting(job, light)
        .map_err(|_| StartupError::ChunkWire("misrouted lighting completion".into()))? {
        BackgroundCompletion::LightAccepted { .. } => {
            completion.completed_lighting = completion.completed_lighting.checked_add(1)
                .ok_or_else(|| StartupError::ChunkWire("accepted lighting count overflow".into()))?;
            if world.light_stamp(pos) == Some(frame.stamp) {
                cache.isolated.remove(&pos);
                cache.frames.insert(pos, frame);
                completion.updated.push(pos);
            }
        }
        BackgroundCompletion::LightDiscarded { .. } => {} // request latest stamp next tick
        other => return Err(StartupError::ChunkWire(format!("invalid lighting completion: {other:?}"))),
    }
    Ok(())
}

// The actual immutable job retains the COW pins throughout the bake.
// The world crate reads the sealed section representation without
// introducing an arrow-world -> arrow-engine dependency.
impl V5SectionRead for ChunkSection {
    fn is_uniform(&self) -> Option<u32> {
        ChunkSection::is_uniform(self).map(|state| state.0)
    }

    fn get(&self, index: usize) -> u32 {
        ChunkSection::get(self, index).0
    }
}

/// The official type table is captured once from actual state/type/name
/// records. In particular trapped chests use the official chest BE type.
/// No private NBT, SlotBox, timers or recipe data is ever read here.
fn project_container_rows(
    pos: ChunkPos, snapshot: &ChunkSnapshot, container_types: &BTreeMap<u32, (i32, String)>,
    empty_tag: &[u8],
) -> Result<Vec<V5WireBlockEntity>, BakeFailure> {
    let mut rows = Vec::with_capacity(snapshot.block_entities().len());
    for (&local, be) in snapshot.block_entities() {
        let invalid = || BakeFailure::Encode(format!("chunk {pos:?} invalid or unsupported block entity at {local:?}"));
        let section = snapshot.section(local.section_index().ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        let state = section.get(local.section_block_index().ok_or_else(invalid)?);
        let (type_id, kind) = container_types.get(&state.0).ok_or_else(invalid)?;
        if be.kind.as_str() != kind.as_str() { return Err(invalid()); }
        rows.push(V5WireBlockEntity {
            local_x: local.x, y: i32::from(local.y), local_z: local.z,
            block_entity_type_id: *type_id, nbt_bytes: empty_tag.to_vec(),
        });
    }
    Ok(rows)
}

fn bake_job(
    job: &BackgroundJob, biome_registry: &BTreeMap<String,i32>, compression: Option<usize>,
    block_entity_states: &BTreeSet<u32>, container_types: &BTreeMap<u32, (i32, String)>,
) -> BakeResult {
    let target = job.ticket().chunk();
    let stamp = job.ticket().light_stamp().ok_or_else(||
        BakeFailure::Invariant(StartupError::ChunkWire("lighting ticket has no 3x3 stamp".into())))?;
    let mut input = BTreeMap::new();
    for (pos, snapshot) in job.snapshots() {
        let biome = snapshot.uniform_biome_registry_id()
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| BakeFailure::Encode(format!("chunk {pos:?} actual encoded biome missing")))?;
        let mut sections = Vec::with_capacity(snapshot.section_count());
        for index in 0..snapshot.section_count() {
            let section = snapshot.section(index).ok_or_else(|| BakeFailure::Invariant(StartupError::ChunkWire("actual snapshot section missing".into())))?;
            sections.push(section);
        }
        if input.insert((pos.x, pos.z), V5BorrowedChunkSnapshot {
            sections, biome_registry_id: biome, has_unsupported_block_entities: !snapshot.block_entities().is_empty(),
        }).is_some() { return Err(BakeFailure::Invariant(StartupError::ChunkWire("duplicate lighting snapshot".into()))); }
    }
    // R369: every actual loaded neighbor must retain its influence and
    // pass its own BE validation. Keep the borrowed path when the entire
    // neighborhood has no BE records. The explicit BE encoder currently
    // requires dense input, so use it only when real BE rows are present.
    let (frame, light) = if job.snapshots().iter().any(|(_, snapshot)| !snapshot.block_entities().is_empty()) {
        let mut rows = BTreeMap::new();
        let mut dense = BTreeMap::new();
        let empty_tag = TypedNbtCompound::new().encode_network()
            .map_err(|error| BakeFailure::Encode(error.to_string()))?;
        for (pos, snapshot) in job.snapshots() {
            let coord = (pos.x, pos.z);
            let borrowed = input.get(&coord).ok_or_else(||
                BakeFailure::Invariant(StartupError::ChunkWire("missing validated neighborhood input".into())))?;
            if !snapshot.block_entities().is_empty() {
                rows.insert(coord, project_container_rows(*pos, snapshot, container_types, &empty_tag)?);
            }
            dense.insert(coord, V5ChunkSnapshot {
                sections: borrowed.sections.iter().map(|section| section.to_dense_u32()).collect(),
                biome_registry_id: borrowed.biome_registry_id,
                has_unsupported_block_entities: false,
            });
        }
        encode_world_chunk_with_block_entities_and_light(
            &dense, &rows, (target.x, target.z), biome_registry, compression, block_entity_states,
        ).map_err(BakeFailure::Encode)?
    } else {
        encode_borrowed_world_chunk_with_lighting(
            &input, (target.x, target.z), biome_registry, compression, block_entity_states,
        ).map_err(|error| BakeFailure::Encode(error.to_string()))?
    };
    Ok((CachedChunkFrame { stamp, frame: EncodedPacket(frame) }, light))
}
