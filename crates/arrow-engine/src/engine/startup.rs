//! Startup preparation before any connection can be admitted.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use arrow_game::types::{
    BlockPos, BlockStateId, ChunkPos, EntityId, EntityKey, ItemId, ItemRead, SaveGen,
};
use arrow_sdk::HostCommandBatch;
use thiserror::Error;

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
use crate::state::world::{WorldError, WorldIncarnationAllocator};

use super::connections::{AdmissionError, AdmissionIds, inbox_config, listener_config};
use super::persistence::load_startup_drops;
use super::world_wire::{InitialChunkFrames, WorldWireQueue, in_startup_pool};
use super::{EngineState, PRIMARY_WORLD, WorldRegistry};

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
    UnknownPersistedState {
        chunk: ChunkPos,
        state: BlockStateId,
    },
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
            in_startup_pool(|| {
                world.ensure_courtyard_chunks_with_radius(
                    official,
                    plains,
                    config.startup_chunk_radius,
                )
            })?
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
                if record
                    .blocks
                    .keys()
                    .any(|local| local.section_block_index().is_none())
                {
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
                || world
                    .chunk(BlockPos::new(x as i32, 0, z as i32).chunk_pos())
                    .is_none()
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
        WorldStorageFormat::JsonBootstrap => {
            PersistHandle::start(&config.world_path, config.runtime.persist_cap)?
        }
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
                return Err(abort_prepared_start(
                    error.into(),
                    Some(sdk),
                    &mut persist,
                    deadline,
                ));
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
