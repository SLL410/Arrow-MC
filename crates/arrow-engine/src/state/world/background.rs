//! Owned background jobs, revision fences and bounded snapshot telemetry.

use std::ops::Index;
use std::sync::{Arc, Weak};
use arrow_game::types::{ChunkPos, ChunkRev};

use super::{Chunk, ChunkSection, ChunkSnapshot, LightResult, LightRevisionStamp, WorldError, WorldState, chunk::LIGHT_BYTES};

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
pub(super) struct InFlight {
    ticket: Arc<BackgroundTicket>,
    // At most one newer request, without retaining any additional snapshots.
    newer: Option<BackgroundRevision>,
    snapshot_sections: Vec<(ChunkPos, Box<[Weak<ChunkSection>]>)>,
    stale_sections: usize,
}

/// An accepted immutable light section; Uniform stores a nibble (0..=15),
/// not an arbitrary repeated byte. Nibbles preserves the exact wire bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LightSection {
    Uniform(u8),
    Nibbles(Box<[u8; LIGHT_BYTES]>),
}

static UNIFORM_LIGHT_BYTES: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
    0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
];

impl LightSection {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WorldError> {
        let bytes: &[u8; LIGHT_BYTES] = bytes.try_into().map_err(|_| WorldError::InvalidLightData)?;
        let nibble = bytes[0] & 0xf;
        if bytes.iter().all(|&byte| byte == UNIFORM_LIGHT_BYTES[usize::from(nibble)]) {
            Ok(Self::Uniform(nibble))
        } else {
            Ok(Self::Nibbles(Box::new(*bytes)))
        }
    }

    pub fn len(&self) -> usize { LIGHT_BYTES }
    pub fn is_empty(&self) -> bool { false }

    /// Minecraft packs the even block index in the low nibble.
    pub fn get_nibble(&self, block_idx: usize) -> u8 {
        let byte = self[block_idx / 2];
        if block_idx.is_multiple_of(2) { byte & 0xf } else { byte >> 4 }
    }

    pub fn to_vec(&self) -> Vec<u8> {
        match self {
            Self::Uniform(nibble) => vec![UNIFORM_LIGHT_BYTES[usize::from(*nibble)]; LIGHT_BYTES],
            Self::Nibbles(bytes) => bytes.to_vec(),
        }
    }

    /// Actual owned byte payload, excluding enum/allocator metadata.
    pub fn heap_bytes(&self) -> usize {
        match self { Self::Uniform(_) => 0, Self::Nibbles(_) => LIGHT_BYTES }
    }
}

impl Index<usize> for LightSection {
    type Output = u8;

    fn index(&self, index: usize) -> &Self::Output {
        assert!(index < LIGHT_BYTES, "light section index out of bounds");
        match self {
            Self::Uniform(nibble) => &UNIFORM_LIGHT_BYTES[usize::from(*nibble)],
            Self::Nibbles(bytes) => &bytes[index],
        }
    }
}

pub type LightSections<'a> = (&'a [LightSection], &'a [LightSection]);

impl WorldState {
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

    pub(super) fn refresh_pending(&mut self) {
        self.metrics.pending_bg_jobs = self.jobs.len() + self.coalesced_refreshes;
    }

    /// A section replacement can affect only jobs that captured this chunk:
    /// at most nine lighting centers plus its own encode/save jobs. Recount
    /// each such job's bounded snapshot to preserve the exact stale gauge,
    /// without scanning unrelated in-flight jobs.
    pub(super) fn refresh_chunk_watchers(&mut self, pos: ChunkPos) {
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
        let compact = |sections: Vec<Vec<u8>>| sections.into_iter()
            .map(|section| LightSection::from_bytes(&section)).collect::<Result<Vec<_>, _>>();
        let (Ok(sky_light), Ok(block_light)) = (compact(result.sky_light), compact(result.block_light)) else {
            return Ok(BackgroundCompletion::InvalidLightData);
        };
        let chunk = self.chunks.get_mut(&ticket.chunk).expect("current nine-chunk stamp");
        chunk.sky_light = sky_light;
        chunk.block_light = block_light;
        chunk.light_stamp = Some(stamp);
        Ok(BackgroundCompletion::LightAccepted { refresh_required: active.newer.is_some() })
    }
}
