/// Tick-local work counters and current asynchronous backlog gauges.
#[derive(Debug, Default)]
pub struct ChunkMetrics {
    pub sections_cloned_tick: usize,
    pub blocks_changed_tick: usize,
    pub pending_bg_jobs: usize,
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
