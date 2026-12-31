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
pub use spatial::{SpatialCellGrid, SpatialEntry, SpatialError, SpatialId, SpatialQuery};
pub use stager::{ChunkTickStager, StagedWorldChange};

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use arrow_game::types::{BlockPos, BlockRead, BlockStateId, ChunkPos, ChunkRev, WorldRev};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldError {
    InvalidBlockPosition,
    InvalidSectionCount,
    UnloadedChunk,
    AlreadyLoaded,
    MissingBlockEntityDisposition,
    RevisionExhausted,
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
}

pub type LightSections<'a> = (&'a [Vec<u8>], &'a [Vec<u8>]);

/// Each world owns its chunks, spatial index and background budget.
/// Chunk revisions are allocated from the world revision so a reload never
/// reuses a revision from an earlier chunk at the same coordinates.
#[derive(Debug)]
pub struct WorldState {
    chunks: BTreeMap<ChunkPos, Chunk>,
    spatial: SpatialCellGrid,
    metrics: ChunkMetrics,
    revision: WorldRev,
    jobs: BTreeMap<(ChunkPos, BackgroundKind), InFlight>,
    max_bg_jobs: usize,
    next_ticket: u64,
}

impl WorldState {
    pub fn new(max_bg_jobs: usize) -> Self {
        Self {
            chunks: BTreeMap::new(),
            spatial: SpatialCellGrid::new(),
            metrics: ChunkMetrics::default(),
            revision: WorldRev(0),
            jobs: BTreeMap::new(),
            max_bg_jobs,
            next_ticket: 0,
        }
    }

    pub fn revision(&self) -> WorldRev { self.revision }
    pub fn metrics(&self) -> &ChunkMetrics { &self.metrics }
    pub fn spatial(&self) -> &SpatialCellGrid { &self.spatial }

    /// Derived-index write access for the state owner after a committed
    /// entity/player lifecycle transition, not an authoritative state map.
    pub fn spatial_mut(&mut self) -> &mut SpatialCellGrid { &mut self.spatial }

    pub fn begin_tick(&mut self) {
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
        chunk.revision = self.advance_revision();
        chunk.light_stamp = None;
        self.chunks.insert(pos, chunk);
        self.refresh_pending();
        Ok(())
    }

    pub fn remove_chunk(&mut self, pos: ChunkPos) -> Option<Chunk> {
        let chunk = self.chunks.remove(&pos)?;
        self.advance_revision();
        // The returned chunk may be moved into a save; its old generation
        // can never be accepted as light for a replacement.
        self.refresh_pending();
        Some(chunk)
    }

    pub fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> { self.chunks.get(&pos) }

    /// One buffer per validated tick/batch. Uncommitted staging does not
    /// mutate game state. This method is for the transaction owner.
    pub fn stage_tick(&mut self) -> ChunkTickStager<'_> { ChunkTickStager::new(self) }

    pub fn light_stamp(&self, center: ChunkPos) -> Option<LightRevisionStamp> {
        let mut stamp = [(center, ChunkRev(0)); 9];
        let mut index = 0;
        for dz in -1..=1 {
            for dx in -1..=1 {
                let pos = ChunkPos {
                    x: center.x.checked_add(dx)?,
                    z: center.z.checked_add(dz)?,
                };
                stamp[index] = (pos, self.chunks.get(&pos)?.revision());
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
        self.metrics.pending_bg_jobs = self.jobs.len()
            + self.jobs.values().filter(|job| job.newer.is_some()).count();
        // The gauge counts obsolete references in registered in-flight
        // snapshots, not sections merely shared by two loaded chunks.
        self.metrics.stale_arc_snapshots = self.jobs.values()
            .flat_map(|job| &job.snapshot_sections)
            .map(|(pos, old)| {
                let current = self.chunks.get(pos);
                old.iter().enumerate().filter(|(index, section)| {
                    section.strong_count() != 0 && current
                        .and_then(|chunk| chunk.sections.get(*index))
                        .is_none_or(|current| !std::ptr::eq(Arc::as_ptr(current), section.as_ptr()))
                }).count()
            }).sum();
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
            job.newer = (job.ticket.revision != revision).then_some(revision);
            self.refresh_pending();
            return BackgroundRequest::Coalesced;
        }
        if self.jobs.len() >= self.max_bg_jobs {
            return BackgroundRequest::AtCapacity;
        }
        let snapshots: Vec<(ChunkPos, ChunkSnapshot)> = match revision {
            BackgroundRevision::Chunk(_) => vec![(pos, self.chunks[&pos].snapshot())],
            BackgroundRevision::Lighting(stamp) => stamp.0.into_iter()
                .map(|(chunk_pos, _)| (chunk_pos, self.chunks[&chunk_pos].snapshot())).collect(),
        };
        self.next_ticket = self.next_ticket.checked_add(1).expect("background ticket exhausted");
        let ticket = Arc::new(BackgroundTicket { serial: self.next_ticket, chunk: pos, kind, revision });
        let snapshot_sections = snapshots.iter().map(|(pos, snapshot)| {
            (*pos, snapshot.sections.iter().map(Arc::downgrade).collect())
        }).collect();
        self.jobs.insert(key, InFlight { ticket: Arc::clone(&ticket), newer: None, snapshot_sections });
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
