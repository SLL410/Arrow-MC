//! Single-tick-thread world owner. Validated transaction operations stage
//! here; snapshots are immutable inputs for background work. No receipt is
//! issued here, and no mutable chunk/section reference leaves the owner.
//! Verify with `cargo test --locked -p arrow-engine --lib state::world::`.

mod chunk;
mod metrics;
mod spatial;
mod stager;

pub use chunk::{BlockEntityData, Chunk, ChunkSection, ChunkSnapshot, LightResult, LightRevisionStamp,
    SECTION_COUNT, SECTION_VOLUME};
pub use metrics::ChunkMetrics;
pub use spatial::{SpatialCellGrid, SpatialChange, SpatialEntry, SpatialError, SpatialId, SpatialQuery};
pub use stager::{ChunkTickStager, PreparedWorldAndSpatial, StagedWorldChange};

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::{Arc, Weak};

use arrow_game::types::{BlockPos, BlockRead, BlockStateId, ChunkPos, ChunkRev, ItemRead, LocalPos, WorldRev};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldError {
    InvalidBlockPosition,
    InvalidSectionCount,
    UnloadedChunk,
    AlreadyLoaded,
    MissingBlockEntityDisposition,
    RevisionExhausted,
    IncarnationExhausted,
    StartupRestoreClosed,
    DuplicateChunkRestore,
    InvalidPersistenceSchema,
    InvalidChunkPosition,
    InvalidFlatLayers,
    InvalidBiomeRegistryId,
    UnknownOfficialBlockState(BlockStateId),
    UnsupportedBaseBlockEntity,
    Spatial(SpatialError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BackgroundKind {
    Lighting,
    Encode,
    Save,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackgroundRevision {
    Chunk(ChunkRev),
    Lighting(LightRevisionStamp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundTicket {
    serial: u64,
    chunk: ChunkPos,
    kind: BackgroundKind,
    revision: BackgroundRevision,
}

impl BackgroundTicket {
    pub fn chunk(self) -> ChunkPos { self.chunk }
    pub fn kind(self) -> BackgroundKind { self.kind }
    pub fn light_stamp(self) -> Option<LightRevisionStamp> {
        match self.revision {
            BackgroundRevision::Lighting(stamp) => Some(stamp),
            BackgroundRevision::Chunk(_) => None,
        }
    }
}

#[derive(Debug)]
pub struct BackgroundJob {
    ticket: Arc<BackgroundTicket>,
    snapshots: Vec<(ChunkPos, ChunkSnapshot)>,
}

impl BackgroundJob {
    pub fn ticket(&self) -> BackgroundTicket { *self.ticket }
    pub fn snapshots(&self) -> &[(ChunkPos, ChunkSnapshot)] { &self.snapshots }
}

#[derive(Debug)]
pub enum BackgroundRequest {
    Started(Box<BackgroundJob>),
    Coalesced,
    AtCapacity,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundCompletion {
    Completed { current: bool, refresh_required: bool },
    LightAccepted { refresh_required: bool },
    LightDiscarded { refresh_required: bool },
    InvalidLightData,
    WrongKind,
}

#[derive(Debug)]
struct InFlight {
    ticket: Arc<BackgroundTicket>,
    // At most one newer request, without retaining any additional snapshots.
    newer: Option<BackgroundRevision>,
    snapshot_sections: Vec<(ChunkPos, Box<[Weak<ChunkSection>]>)>,
    stale_sections: usize,
}

pub type LightSections<'a> = (&'a [Vec<u8>], &'a [Vec<u8>]);

/// Single startup/lifecycle owner supplies a fresh nonzero starting
/// incarnation for its session. No process-global mutable state is used.
#[derive(Debug)]
pub struct WorldIncarnationAllocator {
    next: Option<NonZeroU64>,
}

impl WorldIncarnationAllocator {
    pub fn new(first: NonZeroU64) -> Self {
        Self { next: Some(first) }
    }

    pub fn create_world(&mut self, max_bg_jobs: usize) -> Result<WorldState, WorldError> {
        let incarnation = self.next.ok_or(WorldError::IncarnationExhausted)?;
        self.next = incarnation.get().checked_add(1).and_then(NonZeroU64::new);
        Ok(WorldState::new_with_incarnation(max_bg_jobs, incarnation))
    }
}

/// Owned read image for the wire encoder. Block states retain the
/// authoritative section/index order; no lighting or biome is synthesized.
#[derive(Debug)]
pub struct ChunkWireSnapshot {
    pub sections: Vec<[u32; SECTION_VOLUME]>,
    pub biome_registry_id: i32,
    pub has_unsupported_block_entities: bool,
}

/// Each world owns its chunks, spatial index and background budget.
/// Chunk revisions are allocated from the world revision so a reload never
/// reuses a revision from an earlier chunk at the same coordinates.
#[derive(Debug)]
pub struct WorldState {
    chunks: BTreeMap<ChunkPos, Chunk>,
    // Latest committed values at changed positions, retained across saves.
    dirty_overlay: BTreeMap<ChunkPos, BTreeMap<LocalPos, BlockStateId>>,
    spatial: SpatialCellGrid,
    metrics: ChunkMetrics,
    revision: WorldRev,
    jobs: BTreeMap<(ChunkPos, BackgroundKind), InFlight>,
    // Each dispatch watches only its actual loaded snapshot subset.
    jobs_watching_chunk: BTreeMap<ChunkPos, BTreeSet<(ChunkPos, BackgroundKind)>>,
    coalesced_refreshes: usize,
    max_bg_jobs: usize,
    next_ticket: u64,
    world_incarnation: Option<NonZeroU64>,
    restore_open: bool,
}

impl WorldState {
    pub fn new(max_bg_jobs: usize) -> Self {
        Self {
            chunks: BTreeMap::new(),
            dirty_overlay: BTreeMap::new(),
            spatial: SpatialCellGrid::new(),
            metrics: ChunkMetrics::default(),
            revision: WorldRev(0),
            jobs: BTreeMap::new(),
            jobs_watching_chunk: BTreeMap::new(),
            coalesced_refreshes: 0,
            max_bg_jobs,
            next_ticket: 0,
            world_incarnation: None,
            restore_open: true,
        }
    }

    /// Registered live world. The startup allocator, not a fixture/default
    /// constant, supplies the unique incarnation for SDK handles.
    pub fn new_with_incarnation(max_bg_jobs: usize, incarnation: NonZeroU64) -> Self {
        let mut world = Self::new(max_bg_jobs);
        world.world_incarnation = Some(incarnation);
        world
    }

    pub fn world_incarnation(&self) -> Option<NonZeroU64> { self.world_incarnation }

    /// Close the startup restore gate permanently before live processing.
    pub fn finish_startup_restore(&mut self) { self.restore_open = false; }

    pub fn revision(&self) -> WorldRev { self.revision }
    pub fn metrics(&self) -> &ChunkMetrics { &self.metrics }
    pub fn spatial(&self) -> &SpatialCellGrid { &self.spatial }

    /// Cumulative committed overlay for the persistence owner. Repeated
    /// saves must retain earlier edits as well as the latest edits, including
    /// a later change back to a base value. No full-chunk scan is performed.
    /// The persistence scheduler owns save generations and acknowledgement.
    pub fn dirty_chunk_deltas(&self) -> Vec<(ChunkPos, BTreeMap<LocalPos, BlockStateId>)> {
        self.dirty_overlay.iter().filter(|(_, blocks)| !blocks.is_empty())
            .map(|(&pos, blocks)| (pos, blocks.clone())).collect()
    }


    /// Derived-index write access for the state owner after a committed
    /// entity/player lifecycle transition, not an authoritative state map.
    pub fn spatial_mut(&mut self) -> &mut SpatialCellGrid { &mut self.spatial }

    pub fn begin_tick(&mut self) {
        self.finish_startup_restore();
        self.metrics.begin_tick();
        self.refresh_pending();
    }

    fn advance_revision(&mut self) -> ChunkRev {
        self.revision = self.revision.next();
        ChunkRev(self.revision.0)
    }

    pub fn insert_chunk(&mut self, pos: ChunkPos, mut chunk: Chunk) -> Result<(), WorldError> {
        if self.chunks.contains_key(&pos) {
            return Err(WorldError::AlreadyLoaded);
        }
        if self.revision.0 == u64::MAX { return Err(WorldError::RevisionExhausted); }
        Self::validate_chunk_position(pos)?;
        chunk.revision = self.advance_revision();
        chunk.light_stamp = None;
        self.chunks.insert(pos, chunk);
        self.refresh_chunk_watchers(pos);
        self.refresh_pending();
        Ok(())
    }

    /// Deterministic flat block column from an explicit caller-resolved
    /// official recipe. Each (positive thickness, state) begins at MIN_Y;
    /// remaining height is decoded air. No biome ID is invented.
    pub fn seed_flat_chunk(
        &mut self,
        pos: ChunkPos,
        layers: &[(i32, BlockStateId)],
    ) -> Result<(), WorldError> {
        if !self.restore_open { return Err(WorldError::StartupRestoreClosed); }
        if self.chunks.contains_key(&pos) { return Err(WorldError::AlreadyLoaded); }
        Self::validate_chunk_position(pos)?;
        use arrow_world::types::{CHUNK_WIDTH, MAX_Y_EXCLUSIVE, MIN_Y};
        if layers.is_empty() { return Err(WorldError::InvalidFlatLayers); }
        let mut upper = MIN_Y;
        for &(height, _) in layers {
            if height <= 0 { return Err(WorldError::InvalidFlatLayers); }
            upper = upper.checked_add(height).ok_or(WorldError::InvalidFlatLayers)?;
            if upper > MAX_Y_EXCLUSIVE { return Err(WorldError::InvalidFlatLayers); }
        }
        let mut decoded = arrow_world::anvil::DecodedChunk::empty(pos.x, pos.z);
        let mut bottom = MIN_Y;
        for &(height, state) in layers {
            let top = bottom + height;
            for y in bottom..top {
                for z in 0..CHUNK_WIDTH {
                    for x in 0..CHUNK_WIDTH {
                        decoded.set_block(x, y, z, state.0);
                    }
                }
            }
            bottom = top;
        }
        let sections = decoded.sections.iter().map(|section| {
            let mut blocks = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
            for (index, block) in blocks.iter_mut().enumerate() {
                *block = BlockStateId(section.get_block_by_index(index));
            }
            Arc::new(ChunkSection::from_blocks(blocks))
        }).collect();
        self.insert_chunk(pos, Chunk::new(sections, BTreeMap::new())?)
    }

    /// Import the real reusable courtyard block grid at startup. The caller
    /// supplies the validated official plains protocol registry ID. Generated
    /// frames/collision copies are not retained as competing state owners.
    pub fn ensure_courtyard_chunks(
        &mut self,
        official: &crate::official::OfficialData,
        biome_registry_id: u32,
    ) -> Result<usize, WorldError> {
        if !self.restore_open { return Err(WorldError::StartupRestoreClosed); }
        let wire_biome = i32::try_from(biome_registry_id).map_err(|_| WorldError::InvalidBiomeRegistryId)?;
        let loaded = arrow_world::map::build_demo_courtyard_with_biome("minecraft:plains", wire_biome, None);
        let base = loaded.collision.chunks();
        let mut positions: Vec<_> = base.keys().copied().collect();
        positions.sort_unstable();
        let mut pending = Vec::new();
        let mut validated = BTreeSet::new();
        // Validate and allocate every needed chunk before installing any.
        for (x, z) in positions {
            let pos = ChunkPos { x, z };
            if self.chunks.contains_key(&pos) { continue; }
            Self::validate_chunk_position(pos)?;
            if !loaded.chunk_block_entities(x,z).is_empty() {
                // No lossy NBT/type conversion in this base world seeder.
                return Err(WorldError::UnsupportedBaseBlockEntity);
            }
            let data = &base[&(x,z)];
            let mut sections = Vec::with_capacity(SECTION_COUNT);
            for section in &data.sections {
                let mut blocks = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
                for (index, block) in blocks.iter_mut().enumerate() {
                    let state = BlockStateId(section.get(index));
                    if validated.insert(state) && official.block_id(state).is_none() {
                        return Err(WorldError::UnknownOfficialBlockState(state));
                    }
                    *block = state;
                }
                sections.push(Arc::new(ChunkSection::from_blocks(blocks)));
            }
            let mut chunk = Chunk::new(sections.into_boxed_slice(), BTreeMap::new())?;
            chunk.uniform_biome_registry_id = Some(biome_registry_id);
            pending.push((pos, chunk));
        }
        let count = pending.len();
        let increments = u64::try_from(count).map_err(|_| WorldError::RevisionExhausted)?;
        self.revision.0.checked_add(increments).ok_or(WorldError::RevisionExhausted)?;
        for (pos, mut chunk) in pending {
            chunk.revision = self.advance_revision();
            self.chunks.insert(pos, chunk);
            self.refresh_chunk_watchers(pos);
        }
        self.refresh_pending();
        Ok(count)
    }

    fn validate_chunk_position(pos: ChunkPos) -> Result<(), WorldError> {
        if pos.x.checked_mul(16).is_none() || pos.z.checked_mul(16).is_none() {
            return Err(WorldError::InvalidChunkPosition);
        }
        Ok(())
    }

    /// Apply a real loaded persistent overlay once, during startup only.
    /// The startup persistence/official owner validates the storage key and
    /// state IDs and seeds the independently owned SaveGen from the record.
    /// This method validates the schema, coordinate and all touched state
    /// preimages before installing any section, preserving cumulative values.
    pub fn apply_chunk_delta(&mut self, record: &crate::persist::ChunkDeltaRecord) -> Result<(), WorldError> {
        if !self.restore_open { return Err(WorldError::StartupRestoreClosed); }
        if record.schema_version != crate::persist::PERSIST_SCHEMA_VERSION {
            return Err(WorldError::InvalidPersistenceSchema);
        }
        Self::validate_chunk_position(record.chunk)?;
        if self.dirty_overlay.contains_key(&record.chunk) {
            return Err(WorldError::DuplicateChunkRestore);
        }
        let chunk = self.chunks.get(&record.chunk).ok_or(WorldError::UnloadedChunk)?;
        let mut replacements = BTreeMap::new();
        for (&local, &state) in &record.blocks {
            let section = local.section_index().ok_or(WorldError::InvalidBlockPosition)?;
            let index = local.section_block_index().ok_or(WorldError::InvalidBlockPosition)?;
            if chunk.sections[section].blocks()[index] == state { continue; }
            if chunk.block_entities.contains_key(&local) {
                return Err(WorldError::MissingBlockEntityDisposition);
            }
            let value = replacements.entry(section)
                .or_insert_with(|| chunk.sections[section].as_ref().clone());
            value.set(index,state);
        }
        let changed = !replacements.is_empty();
        if changed && self.revision.0 == u64::MAX { return Err(WorldError::RevisionExhausted); }
        let revision = changed.then(|| self.advance_revision());
        let chunk = self.chunks.get_mut(&record.chunk).expect("prevalidated restore chunk");
        for (section,value) in replacements {
            chunk.sections[section] = Arc::new(value);
        }
        if let Some(revision) = revision { chunk.revision = revision; }
        self.dirty_overlay.insert(record.chunk, record.blocks.clone());
        if changed {
            self.refresh_chunk_watchers(record.chunk);
        }
        self.refresh_pending();
        Ok(())
    }

    pub fn remove_chunk(&mut self, pos: ChunkPos) -> Option<Chunk> {
        let chunk = self.chunks.remove(&pos)?;
        self.advance_revision();
        // The returned chunk may be moved into a save; its old generation
        // can never be accepted as light for a replacement.
        self.refresh_chunk_watchers(pos);
        self.refresh_pending();
        Some(chunk)
    }

    pub fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> { self.chunks.get(&pos) }

    /// Deterministic catalog of the currently loaded authoritative chunks.
    pub fn loaded_chunk_positions(&self) -> Vec<ChunkPos> {
        self.chunks.keys().copied().collect()
    }

    /// Capture the current blocks for the real wire encoder. Unloaded
    /// chunks or absent/unrepresentable biome IDs are not wire snapshots.
    /// The encoder must reject the unsupported-block-entity flag rather
    /// than dropping data. No stale pre-encoded base frame is used.
    pub fn chunk_wire_snapshot(&self, pos: ChunkPos) -> Option<ChunkWireSnapshot> {
        let chunk = self.chunk(pos)?;
        let biome_registry_id = i32::try_from(chunk.uniform_biome_registry_id()?).ok()?;
        let sections = chunk.sections.iter()
            .map(|section| section.blocks().map(|state| state.0))
            .collect();
        Some(ChunkWireSnapshot {
            sections,
            biome_registry_id,
            has_unsupported_block_entities: !chunk.block_entities().is_empty(),
        })
    }

    /// One buffer per validated tick/batch. Uncommitted staging does not
    /// mutate game state. This method is for the transaction owner.
    pub fn stage_tick(&mut self) -> ChunkTickStager<'_> { ChunkTickStager::new(self) }

    /// A loaded center has a full 3x3 stamp even at the finite world edge.
    /// Revision zero denotes an absent neighbor, never a loaded chunk.
    pub fn light_stamp(&self, center: ChunkPos) -> Option<LightRevisionStamp> {
        self.chunks.get(&center)?;
        let mut stamp = [(center, ChunkRev(0)); 9];
        let mut index = 0;
        for dz in -1..=1 {
            for dx in -1..=1 {
                let pos = ChunkPos {
                    x: center.x.checked_add(dx)?,
                    z: center.z.checked_add(dz)?,
                };
                stamp[index] = (pos, self.chunks.get(&pos).map_or(ChunkRev(0), Chunk::revision));
                index += 1;
            }
        }
        Some(LightRevisionStamp(stamp))
    }

    /// A previously accepted light image is readable only while the complete
    /// neighbor stamp remains current.
    pub fn light(&self, center: ChunkPos) -> Option<LightSections<'_>> {
        let chunk = self.chunks.get(&center)?;
        let stored = chunk.light_stamp?;
        if self.light_stamp(center)? != stored {
            return None;
        }
        Some((&chunk.sky_light, &chunk.block_light))
    }

    fn bg_revision(&self, pos: ChunkPos, kind: BackgroundKind) -> Option<BackgroundRevision> {
        match kind {
            BackgroundKind::Lighting => self.light_stamp(pos).map(BackgroundRevision::Lighting),
            BackgroundKind::Encode | BackgroundKind::Save => self.chunk(pos)
                .map(|chunk| BackgroundRevision::Chunk(chunk.revision())),
        }
    }

    fn refresh_pending(&mut self) {
        self.metrics.pending_bg_jobs = self.jobs.len() + self.coalesced_refreshes;
    }

    /// A section replacement can affect only jobs that captured this chunk:
    /// at most nine lighting centers plus its own encode/save jobs. Recount
    /// each such job's bounded snapshot to preserve the exact stale gauge,
    /// without scanning unrelated in-flight jobs.
    fn refresh_chunk_watchers(&mut self, pos: ChunkPos) {
        let Some(watchers) = self.jobs_watching_chunk.get(&pos) else {
            return;
        };
        let chunks = &self.chunks;
        for key in watchers {
            let job = self.jobs.get_mut(key).expect("registered snapshot watcher");
            let stale_sections = job.snapshot_sections.iter().map(|(pos, old)| {
                let current = chunks.get(pos);
                old.iter().enumerate().filter(|(index, section)| {
                    section.strong_count() != 0 && current
                        .and_then(|chunk| chunk.sections.get(*index))
                        .is_none_or(|current| !std::ptr::eq(Arc::as_ptr(current), section.as_ptr()))
                }).count()
            }).sum::<usize>();
            self.metrics.stale_arc_snapshots -= job.stale_sections;
            self.metrics.stale_arc_snapshots += stale_sections;
            job.stale_sections = stale_sections;
        }
    }

    /// Exactly one active snapshot per (chunk, kind); subsequent requests
    /// coalesce to the newest revision without pinning more Arcs. Global
    /// capacity is explicit, not a silent drop. The caller must retry
    /// AtCapacity and completed jobs requesting refresh.
    pub fn request_background(&mut self, pos: ChunkPos, kind: BackgroundKind) -> BackgroundRequest {
        let Some(revision) = self.bg_revision(pos, kind) else {
            return BackgroundRequest::Unavailable;
        };
        let key = (pos, kind);
        if let Some(job) = self.jobs.get_mut(&key) {
            let had_newer = job.newer.is_some();
            job.newer = (job.ticket.revision != revision).then_some(revision);
            match (had_newer, job.newer.is_some()) {
                (false, true) => self.coalesced_refreshes += 1,
                (true, false) => self.coalesced_refreshes -= 1,
                _ => {}
            }
            self.refresh_pending();
            return BackgroundRequest::Coalesced;
        }
        if self.jobs.len() >= self.max_bg_jobs {
            return BackgroundRequest::AtCapacity;
        }
        let snapshots: Vec<(ChunkPos, ChunkSnapshot)> = match revision {
            BackgroundRevision::Chunk(_) => vec![(pos, self.chunks[&pos].snapshot())],
            BackgroundRevision::Lighting(stamp) => stamp.0.into_iter()
                .filter_map(|(chunk_pos, _)| self.chunks.get(&chunk_pos)
                    .map(|chunk| (chunk_pos, chunk.snapshot()))).collect(),
        };
        self.next_ticket = self.next_ticket.checked_add(1).expect("background ticket exhausted");
        let ticket = Arc::new(BackgroundTicket { serial: self.next_ticket, chunk: pos, kind, revision });
        let snapshot_sections: Vec<(ChunkPos, Box<[Weak<ChunkSection>]>)> =
            snapshots.iter().map(|(pos, snapshot)| {
                (*pos, snapshot.sections.iter().map(Arc::downgrade).collect())
            }).collect();
        for (chunk_pos, _) in &snapshot_sections {
            self.jobs_watching_chunk.entry(*chunk_pos).or_default().insert(key);
        }
        self.jobs.insert(key, InFlight {
            ticket: Arc::clone(&ticket), newer: None, snapshot_sections, stale_sections: 0,
        });
        self.refresh_pending();
        BackgroundRequest::Started(Box::new(BackgroundJob { ticket, snapshots }))
    }

    /// Match the allocated dispatch ticket, not only its numeric fields.
    /// Two worlds can have equal chunk coordinates, revisions and serial.
    /// Returning a misrouted job intact lets the caller route it correctly
    /// without consuming either owner's in-flight budget.
    fn take_job(&mut self, job: BackgroundJob) -> Result<InFlight, Box<BackgroundJob>> {
        let key = (job.ticket.chunk, job.ticket.kind);
        if !self.jobs.get(&key).is_some_and(|active| Arc::ptr_eq(&active.ticket, &job.ticket)) {
            return Err(Box::new(job));
        }
        drop(job); // release snapshot references before freeing capacity
        let active = self.jobs.remove(&key).expect("matched active ticket");
        if active.newer.is_some() {
            self.coalesced_refreshes -= 1;
        }
        self.metrics.stale_arc_snapshots -= active.stale_sections;
        for (pos, _) in &active.snapshot_sections {
            let watchers = self.jobs_watching_chunk.get_mut(pos).expect("registered snapshot watcher");
            let removed = watchers.remove(&key);
            debug_assert!(removed);
            if watchers.is_empty() {
                self.jobs_watching_chunk.remove(pos);
            }
        }
        self.refresh_pending();
        Ok(active)
    }

    /// Report completion of encoding or ordered persistence work. This
    /// does not authorize sending stale encoded data or claim save success;
    /// the corresponding boundary owner checks current and its generations.
    pub fn finish_background(
        &mut self,
        job: BackgroundJob,
    ) -> Result<BackgroundCompletion, Box<BackgroundJob>> {
        let ticket = job.ticket();
        let active = self.take_job(job)?;
        if ticket.kind == BackgroundKind::Lighting {
            // The snapshot was consumed; the caller must re-request lighting.
            return Ok(BackgroundCompletion::WrongKind);
        }
        let current = self.bg_revision(ticket.chunk, ticket.kind) == Some(ticket.revision);
        if !current && ticket.kind == BackgroundKind::Encode {
            self.metrics.revision_mismatch_discards += 1;
        }
        Ok(BackgroundCompletion::Completed {
            current,
            refresh_required: !current || active.newer.is_some(),
        })
    }

    /// Explicit cancellation/failure consumes the owned snapshot and frees
    /// the in-flight budget. A misrouted job is returned intact in Err.
    pub fn abort_background(&mut self, job: BackgroundJob) -> Result<(), Box<BackgroundJob>> {
        self.take_job(job)?;
        Ok(())
    }

    pub fn finish_lighting(
        &mut self,
        job: BackgroundJob,
        result: LightResult,
    ) -> Result<BackgroundCompletion, Box<BackgroundJob>> {
        let ticket = job.ticket();
        let active = self.take_job(job)?;
        let Some(stamp) = ticket.light_stamp() else {
            return Ok(BackgroundCompletion::WrongKind);
        };
        if self.light_stamp(ticket.chunk) != Some(stamp) {
            self.metrics.revision_mismatch_discards += 1;
            return Ok(BackgroundCompletion::LightDiscarded { refresh_required: true });
        }
        if !result.is_valid() {
            return Ok(BackgroundCompletion::InvalidLightData);
        }
        let chunk = self.chunks.get_mut(&ticket.chunk).expect("current nine-chunk stamp");
        chunk.sky_light = result.sky_light;
        chunk.block_light = result.block_light;
        chunk.light_stamp = Some(stamp);
        Ok(BackgroundCompletion::LightAccepted { refresh_required: active.newer.is_some() })
    }
}

impl BlockRead for WorldState {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        self.chunk(pos.chunk_pos())?.block_state(pos.local_pos()?)
    }
}

#[cfg(test)]
mod tests;
