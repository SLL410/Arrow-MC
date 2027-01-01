//! Runtime world wire cache and the sole bounded lighting/bake pool.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arrow_game::types::{BlockStateId, ChunkPos, ItemRead};
use arrow_protocol::{EncodedPacket, PacketFramer, TaggedPacket};
use arrow_world::light::ChunkLightData;
use arrow_world::nbt::TypedNbtCompound;
use arrow_world::v5_chunk_wire::{
    V5BorrowedChunkSnapshot, V5ChunkSnapshot, V5SectionRead, V5WireBlockEntity,
    encode_borrowed_world_chunk_with_lighting, encode_world_chunk_with_block_entities_and_light,
};
use rayon::prelude::{IntoParallelIterator, ParallelIterator};
use rayon::{ThreadPool, ThreadPoolBuilder};
use tokio::sync::oneshot;

use crate::official::OfficialData;
use crate::state::world::{
    BackgroundCompletion, BackgroundJob, BackgroundKind, BackgroundRequest, ChunkSection,
    ChunkSnapshot, LightRevisionStamp, WorldState,
};

use super::startup::StartupError;

fn official_biomes(official: &OfficialData) -> Result<BTreeMap<String, i32>, StartupError> {
    let mut registries = official
        .config_registries()
        .iter()
        .filter(|registry| registry.registry_id.as_str() == "minecraft:worldgen/biome");
    let registry = registries
        .next()
        .ok_or_else(|| StartupError::ChunkWire("official biome registry missing".into()))?;
    if registries.next().is_some() || registry.entries.len() != official.biome_registry_size() {
        return Err(StartupError::ChunkWire(
            "ambiguous or incomplete official biome registry".into(),
        ));
    }
    let mut biome_registry = BTreeMap::new();
    for (index, entry) in registry.entries.iter().enumerate() {
        let id = i32::try_from(index)
            .map_err(|_| StartupError::ChunkWire("biome ID outside i32".into()))?;
        let name = entry.id.as_str();
        if official.biome_by_name(name) != Some(id)
            || biome_registry.insert(name.to_owned(), id).is_some()
        {
            return Err(StartupError::ChunkWire(format!(
                "official biome order mismatch: {name}"
            )));
        }
    }

    Ok(biome_registry)
}

/// Immutable framed packet associated with the exact nine-position revision
/// stamp, including explicit absent-neighbor markers from the world owner.
struct CachedChunkFrame {
    stamp: LightRevisionStamp,
    frame: TaggedPacket,
    // An accepted bake is always an availability event. Only an already
    // visible chunk may elide a byte-identical neighbor-only refresh.
    resend_visible: bool,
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
            return Err(StartupError::ChunkWire(
                "authoritative loaded chunk catalog is empty".into(),
            ));
        }
        let mut cache = Self {
            compression,
            frames: BTreeMap::new(),
            isolated: BTreeMap::new(),
            startup_isolations: 0,
        };
        // Only actual available tickets are queued before binding. Unqueued
        // loaded targets have no cache entry and their original install
        // events remain queued for ordinary tick requests. A large catalog
        // is not a boot failure.
        let mut jobs = Vec::new();
        for pos in catalog {
            match world.request_background(pos, BackgroundKind::Lighting) {
                BackgroundRequest::Started(job) => jobs.push(*job),
                BackgroundRequest::AtCapacity => break,
                BackgroundRequest::Coalesced => {}
                BackgroundRequest::Unavailable => {
                    for job in jobs {
                        world.abort_background(job).map_err(|_| {
                            StartupError::ChunkWire(
                                "misrouted cancelled startup lighting job".into(),
                            )
                        })?;
                    }
                    return Err(StartupError::ChunkWire(format!(
                        "loaded startup target has no lighting stamp: {pos:?}"
                    )));
                }
            }
        }
        // The same single bounded pool serves boot and subsequent ticks;
        // nested Rayon work inside the real baker stays within that pool.
        let biome_registry = Arc::clone(&queue.biome_registry);
        let block_entity_states = Arc::clone(&queue.block_entity_states);
        let container_types = Arc::clone(&queue.container_types);
        let results = queue.pool.install(move || {
            bake_jobs(
                jobs,
                &biome_registry,
                compression,
                &block_entity_states,
                &container_types,
            )
        });
        let mut completion = WorldWireCompletion::default();
        let mut failure = None;
        for (job, result) in results {
            if let Err(error) = adopt_bake(world, &mut cache, job, result, &mut completion)
                && failure.is_none()
            {
                failure = Some(error);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        cache.startup_isolations = completion.isolated_chunks.len() as u64;
        Ok(cache)
    }

    pub(super) fn take_startup_isolations(&mut self) -> u64 {
        std::mem::take(&mut self.startup_isolations)
    }

    // Both a current frame and an exact failed-stamp quarantine satisfy
    // this wire generation. A later neighbor change invalidates either.
    fn covers_current_stamp(&self, world: &WorldState, pos: ChunkPos) -> bool {
        world.light_stamp(pos).is_some_and(|stamp| {
            self.frames
                .get(&pos)
                .is_some_and(|cached| cached.stamp == stamp)
                || self.isolated.get(&pos) == Some(&stamp)
        })
    }

    pub(super) fn frame_if_current(
        &self,
        world: &WorldState,
        pos: ChunkPos,
        compression: Option<usize>,
    ) -> Option<&EncodedPacket> {
        self.tagged_frame_if_current(world, pos, compression)
            .map(TaggedPacket::packet)
    }

    pub(super) fn tagged_frame_if_current(
        &self,
        world: &WorldState,
        pos: ChunkPos,
        compression: Option<usize>,
    ) -> Option<&TaggedPacket> {
        if self.compression != compression {
            return None;
        }
        let cached = self.frames.get(&pos)?;
        (world.light_stamp(pos) == Some(cached.stamp)).then_some(&cached.frame)
    }

    pub(super) fn resend_visible(&self, pos: ChunkPos) -> bool {
        self.frames
            .get(&pos)
            .is_none_or(|cached| cached.resend_visible)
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

/// Linux threads inherit their creator's name; without an explicit one every
/// worker would show up as another `arrow-tick`.
fn bounded_pool(name: &'static str) -> Result<ThreadPool, StartupError> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4);
    ThreadPoolBuilder::new()
        .thread_name(move |index| format!("{name}-{index}"))
        .num_threads(threads)
        .build()
        .map_err(|error| StartupError::ChunkWire(format!("bounded chunk worker pool: {error}")))
}

/// Run one startup job whose lighting uses Rayon. On the tick thread itself
/// it would start the global pool, one idle thread per core for the whole
/// run; this pool ends with the job.
pub(super) fn in_startup_pool<R: Send>(job: impl FnOnce() -> R + Send) -> Result<R, StartupError> {
    Ok(bounded_pool("arrow-startup")?.install(job))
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
    pub(super) fn new(official: &OfficialData) -> Result<Self, StartupError> {
        // One immutable projection of the verified OfficialData owner for
        // all startup/background wire jobs; no per-job registry scans.
        let biome_registry = Arc::new(official_biomes(official)?);
        let count = u32::try_from(official.state_count()).map_err(|_| {
            StartupError::ChunkWire("official block state count exceeds u32".into())
        })?;
        let mut block_entity_states = BTreeSet::new();
        let mut container_types = BTreeMap::new();
        for id in 0..count {
            let state = BlockStateId(id);
            let block = official.block_id(state).ok_or_else(|| {
                StartupError::ChunkWire(format!("missing official block state ID {id}"))
            })?;
            if let Some(be_id) = official.block_entity_type_for_state(state) {
                block_entity_states.insert(id);
                if matches!(
                    official.block_name(block),
                    Some(
                        "minecraft:chest"
                            | "minecraft:trapped_chest"
                            | "minecraft:barrel"
                            | "minecraft:dispenser"
                            | "minecraft:dropper"
                            | "minecraft:furnace"
                            | "minecraft:blast_furnace"
                            | "minecraft:smoker"
                            | "minecraft:hopper"
                    )
                ) {
                    let kind = official.block_entity_type_name(be_id).ok_or_else(|| {
                        StartupError::ChunkWire(format!(
                            "missing official container BE type {be_id}"
                        ))
                    })?;
                    container_types.insert(id, (be_id, kind.to_owned()));
                }
            }
        }
        let pool = bounded_pool("arrow-compute")?;
        let queue = Self {
            pool,
            biome_registry,
            block_entity_states: Arc::new(block_entity_states),
            container_types: Arc::new(container_types),
            dirty: BTreeSet::new(),
            pending: None,
        };
        tracing::debug!(
            worker_threads = queue.worker_thread_count(),
            "world wire worker pool initialized"
        );
        Ok(queue)
    }

    /// Actual configured threads in this owned Rayon pool, not active tasks.
    pub(super) fn worker_thread_count(&self) -> u32 {
        self.pool.current_num_threads() as u32
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn request(
        &mut self,
        _official: &OfficialData,
        world: &mut WorldState,
        cache: &InitialChunkFrames,
        compression: Option<usize>,
    ) -> Result<(), StartupError> {
        if self.pending.is_some() {
            return Ok(());
        }
        if cache.compression != compression {
            return Err(StartupError::ChunkWire(
                "chunk cache compression profile changed".into(),
            ));
        }
        // poll() has drained the actual producer events. Consume only dirty
        // candidates; no copy or scan of the unprocessed suffix at capacity.
        let mut jobs = Vec::new();
        let mut deferred = Vec::new();
        while let Some(pos) = self.dirty.pop_first() {
            if cache.covers_current_stamp(world, pos) {
                continue;
            }
            match world.request_background(pos, BackgroundKind::Lighting) {
                BackgroundRequest::Started(job) => jobs.push(*job),
                BackgroundRequest::AtCapacity => {
                    self.dirty.insert(pos);
                    break;
                }
                BackgroundRequest::Coalesced => deferred.push(pos),
                BackgroundRequest::Unavailable => {
                    for job in jobs {
                        world.abort_background(job).map_err(|_| {
                            StartupError::ChunkWire("misrouted cancelled lighting job".into())
                        })?;
                    }
                    return Err(StartupError::ChunkWire(format!(
                        "loaded target has no lighting stamp: {pos:?}"
                    )));
                }
            }
        }
        // Reinsert coalesced candidates once per dispatch attempt, so an
        // existing owner cannot spin on the same head or lose a refresh.
        self.dirty.extend(deferred);
        if jobs.is_empty() {
            return Ok(());
        }
        let (send, receive) = oneshot::channel();
        let biome_registry = Arc::clone(&self.biome_registry);
        let block_entity_states = Arc::clone(&self.block_entity_states);
        let container_types = Arc::clone(&self.container_types);
        self.pool.spawn(move || {
            let results = bake_jobs(
                jobs,
                &biome_registry,
                compression,
                &block_entity_states,
                &container_types,
            );
            let _ = send.send(BakeCompletion { results });
        });
        self.pending = Some(receive);
        Ok(())
    }

    pub(super) fn poll(
        &mut self,
        world: &mut WorldState,
        cache: &mut InitialChunkFrames,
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
            cache.isolated.remove(&pos);
            if loaded {
                // Keep at most the last accepted image for comparison. Its
                // stale stamp prevents every current-frame access until rebake.
                self.dirty.insert(pos);
            } else {
                cache.frames.remove(&pos);
                self.dirty.remove(&pos);
            }
        }
        let Some(receiver) = self.pending.as_mut() else {
            return Ok(completion);
        };
        let complete = match receiver.try_recv() {
            Ok(complete) => complete,
            Err(oneshot::error::TryRecvError::Empty) => return Ok(completion),
            Err(oneshot::error::TryRecvError::Closed) => {
                return Err(StartupError::ChunkWire(
                    "lighting worker lost owned background tickets".into(),
                ));
            }
        };
        self.pending = None;
        // Consume every ticket even if one encode fails. Never discard a
        // valid unrelated completion because another target became stale.
        let mut failure = None;
        for (job, result) in complete.results {
            let pos = job.ticket().chunk();
            if let Err(error) = adopt_bake(world, cache, job, result, &mut completion)
                && failure.is_none()
            {
                failure = Some(error);
            }
            // Fences are authoritative: a stale completion must retry the
            // latest loaded stamp, but can never resurrect an unloaded key.
            if world.chunk(pos).is_some() && !cache.covers_current_stamp(world, pos) {
                self.dirty.insert(pos);
            } else {
                self.dirty.remove(&pos);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(completion)
    }
}

fn bake_jobs(
    jobs: Vec<BackgroundJob>,
    biome_registry: &BTreeMap<String, i32>,
    compression: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
    container_types: &BTreeMap<u32, (i32, String)>,
) -> Vec<(BackgroundJob, BakeResult)> {
    let bake = |job: BackgroundJob| {
        let result = bake_job(
            &job,
            biome_registry,
            compression,
            block_entity_states,
            container_types,
        );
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
    world: &mut WorldState,
    cache: &mut InitialChunkFrames,
    job: BackgroundJob,
    result: BakeResult,
    completion: &mut WorldWireCompletion,
) -> Result<(), StartupError> {
    let pos = job.ticket().chunk();
    let (mut frame, light) = match result {
        Ok(result) => result,
        Err(error) => {
            let stamp = job.ticket().light_stamp();
            world
                .abort_background(job)
                .map_err(|_| StartupError::ChunkWire("misrouted failed lighting job".into()))?;
            match error {
                BakeFailure::Invariant(error) => return Err(error),
                BakeFailure::Encode(error) => {
                    let stamp = stamp.ok_or_else(|| {
                        StartupError::ChunkWire("failed lighting job has no stamp".into())
                    })?;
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
    match world
        .finish_baked_lighting(job, light)
        .map_err(|_| StartupError::ChunkWire("misrouted lighting completion".into()))?
    {
        BackgroundCompletion::LightAccepted { .. } => {
            completion.completed_lighting = completion
                .completed_lighting
                .checked_add(1)
                .ok_or_else(|| {
                    StartupError::ChunkWire("accepted lighting count overflow".into())
                })?;
            if world.light_stamp(pos) == Some(frame.stamp) {
                // Index 4 is the center in the owner's dz/dx 3x3 stamp.
                // Its unchanged revision rules out center edits/reloads; it
                // does NOT prove that neighbor-influenced wire data is equal.
                frame.resend_visible = !cache.frames.get(&pos).is_some_and(|previous| {
                    previous.stamp.0[4].0 == pos
                        && frame.stamp.0[4].0 == pos
                        && previous.stamp.0[4] == frame.stamp.0[4]
                        && previous.frame.packet().as_bytes() == frame.frame.packet().as_bytes()
                });
                cache.isolated.remove(&pos);
                cache.frames.insert(pos, frame);
                // Keep every fresh availability event even when no existing
                // member needs a resend: unseen viewers may now be eligible.
                completion.updated.push(pos);
            }
        }
        BackgroundCompletion::LightDiscarded { .. } => {} // request latest stamp next tick
        other => {
            return Err(StartupError::ChunkWire(format!(
                "invalid lighting completion: {other:?}"
            )));
        }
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
    pos: ChunkPos,
    snapshot: &ChunkSnapshot,
    container_types: &BTreeMap<u32, (i32, String)>,
    empty_tag: &[u8],
) -> Result<Vec<V5WireBlockEntity>, BakeFailure> {
    let mut rows = Vec::with_capacity(snapshot.block_entities().len());
    for (&local, be) in snapshot.block_entities() {
        let invalid = || {
            BakeFailure::Encode(format!(
                "chunk {pos:?} invalid or unsupported block entity at {local:?}"
            ))
        };
        let section = snapshot
            .section(local.section_index().ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        let state = section.get(local.section_block_index().ok_or_else(invalid)?);
        let (type_id, kind) = container_types.get(&state.0).ok_or_else(invalid)?;
        if be.kind.as_str() != kind.as_str() {
            return Err(invalid());
        }
        rows.push(V5WireBlockEntity {
            local_x: local.x,
            y: i32::from(local.y),
            local_z: local.z,
            block_entity_type_id: *type_id,
            nbt_bytes: empty_tag.to_vec(),
        });
    }
    Ok(rows)
}

fn bake_job(
    job: &BackgroundJob,
    biome_registry: &BTreeMap<String, i32>,
    compression: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
    container_types: &BTreeMap<u32, (i32, String)>,
) -> BakeResult {
    let target = job.ticket().chunk();
    let stamp = job.ticket().light_stamp().ok_or_else(|| {
        BakeFailure::Invariant(StartupError::ChunkWire(
            "lighting ticket has no 3x3 stamp".into(),
        ))
    })?;
    let mut input = BTreeMap::new();
    for (pos, snapshot) in job.snapshots() {
        let biome = snapshot
            .uniform_biome_registry_id()
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| {
                BakeFailure::Encode(format!("chunk {pos:?} actual encoded biome missing"))
            })?;
        let mut sections = Vec::with_capacity(snapshot.section_count());
        for index in 0..snapshot.section_count() {
            let section = snapshot.section(index).ok_or_else(|| {
                BakeFailure::Invariant(StartupError::ChunkWire(
                    "actual snapshot section missing".into(),
                ))
            })?;
            sections.push(section);
        }
        if input
            .insert(
                (pos.x, pos.z),
                V5BorrowedChunkSnapshot {
                    sections,
                    biome_registry_id: biome,
                    has_unsupported_block_entities: !snapshot.block_entities().is_empty(),
                },
            )
            .is_some()
        {
            return Err(BakeFailure::Invariant(StartupError::ChunkWire(
                "duplicate lighting snapshot".into(),
            )));
        }
    }
    // R369: every actual loaded neighbor must retain its influence and
    // pass its own BE validation. Keep the borrowed path when the entire
    // neighborhood has no BE records. The explicit BE encoder currently
    // requires dense input, so use it only when real BE rows are present.
    let (frame, light) = if job
        .snapshots()
        .iter()
        .any(|(_, snapshot)| !snapshot.block_entities().is_empty())
    {
        let mut rows = BTreeMap::new();
        let mut dense = BTreeMap::new();
        let empty_tag = TypedNbtCompound::new()
            .encode_network()
            .map_err(|error| BakeFailure::Encode(error.to_string()))?;
        for (pos, snapshot) in job.snapshots() {
            let coord = (pos.x, pos.z);
            let borrowed = input.get(&coord).ok_or_else(|| {
                BakeFailure::Invariant(StartupError::ChunkWire(
                    "missing validated neighborhood input".into(),
                ))
            })?;
            if !snapshot.block_entities().is_empty() {
                rows.insert(
                    coord,
                    project_container_rows(*pos, snapshot, container_types, &empty_tag)?,
                );
            }
            dense.insert(
                coord,
                V5ChunkSnapshot {
                    sections: borrowed
                        .sections
                        .iter()
                        .map(|section| section.to_dense_u32())
                        .collect(),
                    biome_registry_id: borrowed.biome_registry_id,
                    has_unsupported_block_entities: false,
                },
            );
        }
        encode_world_chunk_with_block_entities_and_light(
            &dense,
            &rows,
            (target.x, target.z),
            biome_registry,
            compression,
            block_entity_states,
        )
        .map_err(BakeFailure::Encode)?
    } else {
        encode_borrowed_world_chunk_with_lighting(
            &input,
            (target.x, target.z),
            biome_registry,
            compression,
            block_entity_states,
        )
        .map_err(|error| BakeFailure::Encode(error.to_string()))?
    };
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(compression);
    let frame = framer
        .verify_tagged(EncodedPacket(frame))
        .map_err(|error| BakeFailure::Encode(error.to_string()))?;
    Ok((
        CachedChunkFrame {
            stamp,
            frame,
            resend_visible: true,
        },
        light,
    ))
}

#[cfg(test)]
#[path = "parallel_merge_tests.rs"]
mod parallel_merge_tests;
