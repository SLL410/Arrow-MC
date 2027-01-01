use std::{
    collections::BTreeMap,
    mem::size_of,
    sync::{Arc, Weak},
};

use super::ChunkSection;

/// Tick-local work counters and current asynchronous backlog gauges.
#[derive(Debug, Default)]
pub struct ChunkMetrics {
    pub sections_cloned_tick: usize,
    pub blocks_changed_tick: usize,
    pub pending_bg_jobs: usize,
    pub pending_light_jobs: usize,
    pub pending_chunk_encodes: usize,
    pub pending_save_jobs: usize,
    /// Retained loaded-chunk and cumulative overlay payload, excluding allocator
    /// and private map/Arc headers (R416/R479), not process RSS.
    pub resident_chunk_bytes: usize,
    /// Distinct section allocation payload pinned by registered background tickets.
    pub snapshot_retained_bytes: usize,
    /// Distinct obsolete-by-slot pinned section payload, a subset of snapshot bytes.
    /// A shared allocation may still be resident in another slot.
    pub stale_arc_bytes: usize,
    /// Obsolete section references still pinned by registered in-flight jobs.
    pub stale_arc_snapshots: usize,
    pub revision_mismatch_discards: u64,
}

impl ChunkMetrics {
    pub(super) fn begin_tick(&mut self) {
        self.sections_cloned_tick = 0;
        self.blocks_changed_tick = 0;
    }
}

pub(super) fn section_address(section: &Arc<ChunkSection>) -> usize {
    Arc::as_ptr(section) as usize
}

pub(super) fn section_payload(section: &ChunkSection) -> usize {
    size_of::<ChunkSection>() + section.heap_bytes()
}

#[derive(Clone, Copy)]
pub(super) enum SectionUse {
    Resident,
    Snapshot,
    Stale,
}

#[derive(Debug)]
struct SectionAccount {
    // Keep the allocation identity reserved until the final accounting
    // membership disappears, without a strong pin on the section value.
    _identity: Weak<ChunkSection>,
    bytes: usize,
    members: [usize; 3],
}

/// Derived payload accounting, never authoritative world state. One membership
/// per distinct section of a loaded chunk, registered job or stale job subset.
/// Counts tolerate the same allocation in many slots/chunks/jobs without
/// charging its payload more than once in each (non-additive) gauge.
#[derive(Debug, Default)]
pub(super) struct SectionLedger {
    allocations: BTreeMap<usize, SectionAccount>,
    bytes: [usize; 3],
}

impl SectionLedger {
    pub(super) fn retain(&mut self, owner: SectionUse, section: &Arc<ChunkSection>) {
        let id = section_address(section);
        self.allocations
            .entry(id)
            .or_insert_with(|| SectionAccount {
                _identity: Arc::downgrade(section),
                bytes: section_payload(section),
                members: [0; 3],
            });
        self.retain_existing(owner, id);
    }

    pub(super) fn retain_existing(&mut self, owner: SectionUse, id: usize) {
        let account = self.allocations.get_mut(&id);
        let kind = owner as usize;
        debug_assert!(account.is_some(), "accounted section identity");
        if let Some(account) = account {
            if account.members[kind] == 0 {
                let fits = self.bytes[kind].checked_add(account.bytes).is_some();
                debug_assert!(fits, "section byte total exhausted");
                if !fits {
                    tracing::error!(
                        section_id = id,
                        category = kind,
                        "section byte total exhausted"
                    );
                }
                self.bytes[kind] = self.bytes[kind].saturating_add(account.bytes);
            }
            let fits = account.members[kind] != usize::MAX;
            debug_assert!(fits, "section membership exhausted");
            if !fits {
                tracing::error!(
                    section_id = id,
                    category = kind,
                    "section membership exhausted"
                );
            }
            account.members[kind] = account.members[kind].saturating_add(1);
        } else {
            tracing::error!(
                section_id = id,
                category = kind,
                "missing accounted section identity"
            );
        }
    }

    pub(super) fn release(&mut self, owner: SectionUse, id: usize) {
        let account = self.allocations.get_mut(&id);
        let kind = owner as usize;
        debug_assert!(account.is_some(), "accounted section identity");
        if let Some(account) = account {
            let present = account.members[kind] != 0;
            debug_assert!(present, "missing section membership");
            if !present {
                tracing::error!(
                    section_id = id,
                    category = kind,
                    "missing section membership"
                );
                return;
            }
            account.members[kind] = account.members[kind].saturating_sub(1);
            if account.members[kind] == 0 {
                let charged = self.bytes[kind] >= account.bytes;
                debug_assert!(charged, "missing section byte charge");
                if !charged {
                    tracing::error!(
                        section_id = id,
                        category = kind,
                        "missing section byte charge"
                    );
                }
                self.bytes[kind] = self.bytes[kind].saturating_sub(account.bytes);
            }
            if account.members.iter().all(|&count| count == 0) {
                self.allocations.remove(&id);
            }
        } else {
            tracing::error!(
                section_id = id,
                category = kind,
                "missing accounted section identity"
            );
        }
    }

    pub(super) fn bytes(&self, owner: SectionUse) -> usize {
        self.bytes[owner as usize]
    }
}
