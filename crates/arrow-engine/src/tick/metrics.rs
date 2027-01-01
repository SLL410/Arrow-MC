use super::{TICK_PHASE_ORDER, TickPhase, TickPhaseCpuTimings, TickPhaseTimings};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;

pub const TICK_BUDGET_US: u64 = 50_000;
const MAX_EXPORTED_OVERRUN_TICKS: usize = 32;

/// All counters are actual completed operations in this tick, not scheduled
/// requests or accepted work. Missing observation is None, not observed zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WorkCounters {
    pub completed_bot_goals: Option<u64>,
    pub processed_inputs: Option<u64>,
    pub completed_neighbor_updates: Option<u64>,
    pub completed_reservations: Option<u64>,
    pub spawned_entities: Option<u64>,
    pub completed_saves: Option<u64>,
    pub completed_lighting: Option<u64>,
    pub completed_chunk_encodes: Option<u64>,
}

impl WorkCounters {
    fn complete(self) -> bool {
        [
            self.completed_bot_goals,
            self.processed_inputs,
            self.completed_neighbor_updates,
            self.completed_reservations,
            self.spawned_entities,
            self.completed_saves,
            self.completed_lighting,
            self.completed_chunk_encodes,
        ]
        .iter()
        .all(Option::is_some)
    }
}

/// Current depths sampled from the actual queues/owners at the tick boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BacklogDepths {
    pub pending_inputs: Option<u64>,
    pub neighbor_updates: Option<u64>,
    pub reservations: Option<u64>,
    pub pending_entity_spawns: Option<u64>,
    pub pending_saves: Option<u64>,
    pub pending_light_jobs: Option<u64>,
    pub pending_chunk_encodes: Option<u64>,
    pub pending_snapshot_jobs: Option<u64>,
    pub unsaved_changes: Option<u64>,
}

impl BacklogDepths {
    fn complete(self) -> bool {
        [
            self.pending_inputs,
            self.neighbor_updates,
            self.reservations,
            self.pending_entity_spawns,
            self.pending_saves,
            self.pending_light_jobs,
            self.pending_chunk_encodes,
            self.pending_snapshot_jobs,
            self.unsaved_changes,
        ]
        .iter()
        .all(Option::is_some)
    }
}

/// Per-tick actual loss/defer/rejection/overflow deltas. These are distinct:
/// a deferred input is not a dropped input, and a visual loss is not critical.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TrafficCounters {
    pub dropped_inputs: Option<u64>,
    pub deferred_inputs: Option<u64>,
    pub rejected_inputs: Option<u64>,
    pub dropped_visual_frames: Option<u64>,
    pub critical_overflows: Option<u64>,
    pub abnormal_disconnects: Option<u64>,
    pub snapshot_overflows: Option<u64>,
}

impl TrafficCounters {
    fn complete(self) -> bool {
        [
            self.dropped_inputs,
            self.deferred_inputs,
            self.rejected_inputs,
            self.dropped_visual_frames,
            self.critical_overflows,
            self.abnormal_disconnects,
            self.snapshot_overflows,
        ]
        .iter()
        .all(Option::is_some)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MemoryTelemetry {
    pub resident_bytes: Option<u64>,
    pub snapshot_bytes: Option<u64>,
    pub stale_arc_bytes: Option<u64>,
    pub unsaved_bytes: Option<u64>,
}

impl MemoryTelemetry {
    fn complete(self) -> bool {
        [
            self.resident_bytes,
            self.snapshot_bytes,
            self.stale_arc_bytes,
            self.unsaved_bytes,
        ]
        .iter()
        .all(Option::is_some)
    }
}

/// Cumulative measured work-wait distribution for the current load run, as
/// reported by its owner. The owner does not substitute queue depth for time.
/// Zero samples is a real observation; its quantiles are then unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WorkWaitTelemetry {
    pub samples_since_start: u64,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
}

impl WorkWaitTelemetry {
    fn complete(self) -> bool {
        match self.samples_since_start {
            0 => self.p99_us.is_none() && self.max_us.is_none(),
            _ => self
                .p99_us
                .zip(self.max_us)
                .is_some_and(|(p99, max)| p99 <= max),
        }
    }
}

/// Measured elapsed time for the non-overlapping sampling interval represented
/// by this tick's completed_bot_goals counter. Include pacing/idle time, do not
/// derive throughput from only time spent inside the phase callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ThreadTelemetry {
    pub active_threads: u32,
    pub interval_elapsed_us: u64,
}

/// Actual monotonic wall and current-thread CPU time for one completed
/// synchronous WorldChunkStageAndLight callback. Missing CPU remains None.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WorldSubstepTiming {
    pub wall_us: u64,
    pub cpu_us: Option<u64>,
}

/// Counts are per dispatch run. A viewer can participate in several runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MovementDispatch {
    pub attempts: usize,
    pub position_hints: usize,
    pub fallback_runs: usize,
    pub sparse_runs: usize,
    pub batch_viewers: usize,
    pub pending_viewers: usize,
    pub capacity_limited_viewers: usize,
}

/// Four fixed, ordered WorldChunkStageAndLight substeps from the same tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WorldSubstepTimings {
    pub tick_containers: WorldSubstepTiming,
    pub advance_world_wire: WorldSubstepTiming,
    pub reconcile_visibility: WorldSubstepTiming,
    pub dispatch_receipts: WorldSubstepTiming,
    pub movement: MovementDispatch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TickTelemetry {
    pub completed: WorkCounters,
    pub backlog: BacklogDepths,
    pub traffic: TrafficCounters,
    pub work_wait: Option<WorkWaitTelemetry>,
    pub memory: MemoryTelemetry,
    pub threads: Option<ThreadTelemetry>,
    pub world_substeps: Option<WorldSubstepTimings>,
}

/// A monotonic measured tick observation. The scheduler builds these from
/// actual hook invocations; the statistics accumulator also accepts explicit
/// observations so exact deterministic arithmetic can be contract-tested.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TickReport {
    pub tick_index: u64,
    pub duration_us: u64,
    pub phase_timings: TickPhaseTimings,
    pub phase_cpu_timings: TickPhaseCpuTimings,
    pub telemetry: TickTelemetry,
}

impl TickReport {
    pub fn over_budget(&self) -> bool {
        self.duration_us > TICK_BUDGET_US
    }
}

/// Shutdown diagnostic projection of one actual retained tick. A missing
/// phase remains absent; a present CPU observation of unavailable time is null.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct TickSampleExport {
    pub tick_index: u64,
    pub duration_us: u64,
    pub phase_wall_us: BTreeMap<TickPhase, u64>,
    pub phase_cpu_us: BTreeMap<TickPhase, Option<u64>>,
    pub world_substeps: Option<WorldSubstepTimings>,
    pub backlog: BacklogDepths,
    pub traffic: TrafficCounters,
    pub completed: WorkCounters,
}

impl From<&TickReport> for TickSampleExport {
    fn from(report: &TickReport) -> Self {
        Self {
            tick_index: report.tick_index,
            duration_us: report.duration_us,
            phase_wall_us: report
                .phase_timings
                .iter()
                .map(|(&phase, &us)| (phase, us))
                .collect(),
            phase_cpu_us: report
                .phase_cpu_timings
                .iter()
                .map(|(&phase, &us)| (phase, us))
                .collect(),
            world_substeps: report.telemetry.world_substeps,
            backlog: report.telemetry.backlog,
            traffic: report.telemetry.traffic,
            completed: report.telemetry.completed,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DurationStats {
    pub observed_samples: usize,
    pub avg_us: Option<f64>,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
}

impl DurationStats {
    fn from_samples(samples: impl Iterator<Item = Option<u64>>, expected: usize) -> Self {
        let mut measured: Vec<u64> = samples.flatten().collect();
        let observed_samples = measured.len();
        match (observed_samples == 0, observed_samples == expected) {
            (true, _) => Self::default(),
            (false, true) => {
                measured.sort_unstable();
                let sum: u128 = measured.iter().map(|&sample| u128::from(sample)).sum();
                // Nearest rank: ceil(99*n/100) = n - floor(n/100).
                let rank = observed_samples - observed_samples / 100;
                Self {
                    observed_samples,
                    avg_us: Some(sum as f64 / observed_samples as f64),
                    p99_us: Some(measured[rank - 1]),
                    max_us: measured.last().copied(),
                }
            }
            (false, false) => Self {
                observed_samples,
                ..Self::default()
            },
        }
    }

    fn complete(&self, expected: usize) -> bool {
        expected > 0
            && self.observed_samples == expected
            && self.avg_us.is_some()
            && self.p99_us.is_some()
            && self.max_us.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhaseTimingSummary {
    pub wall: DurationStats,
    pub cpu: DurationStats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MemoryTrend {
    pub first: MemoryTelemetry,
    pub latest: MemoryTelemetry,
    pub peak: MemoryTelemetry,
    pub resident_growth_bytes: Option<i64>,
    pub snapshot_growth_bytes: Option<i64>,
    pub stale_arc_growth_bytes: Option<i64>,
    pub unsaved_growth_bytes: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ThreadThroughput {
    pub interval_elapsed_us: u64,
    pub completed_bot_goals: u64,
    pub completed_goals_per_second: f64,
}

/// Deterministic export. Duration percentiles, counter sums, backlog peaks,
/// memory trend and thread buckets describe the bounded recent window. Full-run
/// pacing failures are retained separately even when old samples are evicted.
/// The task's skipped_ticks count means ticks over 50 ms; missed_tick_indices
/// separately reports observed gaps in actual tick indices.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TickSummaryReport {
    pub history_capacity: usize,
    pub window_samples: usize,
    pub history_covers_full_run: bool,
    pub first_tick_index: Option<u64>,
    pub last_tick_index: Option<u64>,
    pub total_recorded: u64,
    pub tick_duration: DurationStats,
    pub phase_timings: BTreeMap<TickPhase, PhaseTimingSummary>,
    pub skipped_ticks: u64,
    pub window_skipped_ticks: usize,
    pub missed_tick_indices: Option<u64>,
    pub non_monotonic_tick_indices: u64,
    pub completed: WorkCounters,
    pub backlog_latest: BacklogDepths,
    pub backlog_peak: BacklogDepths,
    pub traffic: TrafficCounters,
    /// Lifetime flag, never cleared by history eviction. True if either
    /// actual overflow was observed; None if an unmeasured interval prevents
    /// establishing absence of overflows.
    pub critical_or_snapshot_overflow: Option<bool>,
    pub work_wait: Option<WorkWaitTelemetry>,
    pub memory: MemoryTrend,
    pub thread_throughput: Option<BTreeMap<u32, ThreadThroughput>>,
    /// False whenever a required measurement is absent. This is an
    /// observation-completeness marker, not a performance/behavior pass.
    pub complete_for_load_evaluation: bool,
    /// Max duration among retained observations, ties by earliest tick index.
    pub max_duration_tick: Option<TickSampleExport>,
    /// At most 32 actual over-budget observations; duration descending,
    /// then tick index ascending (identical ties in retained order).
    pub retained_overrun_ticks: Vec<TickSampleExport>,
    /// All actual over-budget observations in the retained window, before cap.
    pub retained_overrun_count: usize,
    /// Lifetime over-budget observations omitted by history eviction or export cap.
    pub omitted_overrun_count: u64,
}

pub struct TickMetrics {
    capacity: NonZeroUsize,
    samples: VecDeque<TickReport>,
    total_recorded: u64,
    skipped_ticks: u64,
    missed_tick_indices: Option<u64>,
    non_monotonic_tick_indices: u64,
    last_tick_index: Option<u64>,
    overflow_seen: bool,
    overflow_measurement_missing: bool,
}

impl TickMetrics {
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            samples: VecDeque::new(),
            total_recorded: 0,
            skipped_ticks: 0,
            missed_tick_indices: Some(0),
            non_monotonic_tick_indices: 0,
            last_tick_index: None,
            overflow_seen: false,
            overflow_measurement_missing: false,
        }
    }

    pub fn record(&mut self, report: TickReport) {
        let duration_us = report.duration_us;
        self.record_with_duration(report, || duration_us);
    }

    /// The scheduler finalizes its monotonic measurement after inserting the
    /// observation so telemetry-storage work is included in elapsed tick time.
    pub(super) fn record_with_duration(
        &mut self,
        report: TickReport,
        finalize: impl FnOnce() -> u64,
    ) -> u64 {
        self.total_recorded = self
            .total_recorded
            .checked_add(1)
            .expect("tick count exhausted");
        let (gap, backwards) = self.last_tick_index.map_or((0, false), |last| {
            (
                report.tick_index.saturating_sub(last).saturating_sub(1),
                report.tick_index <= last,
            )
        });
        self.missed_tick_indices = match backwards {
            true => None,
            false => self
                .missed_tick_indices
                .and_then(|total| total.checked_add(gap)),
        };
        self.non_monotonic_tick_indices += backwards as u64;
        self.last_tick_index = Some(report.tick_index);
        let overflow = overflow_flag(
            report.telemetry.traffic.critical_overflows,
            report.telemetry.traffic.snapshot_overflows,
        );
        self.overflow_seen |= overflow == Some(true);
        self.overflow_measurement_missing |= overflow.is_none();
        let excess = self
            .samples
            .len()
            .saturating_add(1)
            .saturating_sub(self.capacity.get());
        drop(self.samples.drain(..excess));
        self.samples.push_back(report);
        let duration_us = finalize();
        let latest = self.samples.back_mut().expect("just inserted tick report");
        latest.duration_us = duration_us;
        self.skipped_ticks = self
            .skipped_ticks
            .checked_add(latest.over_budget() as u64)
            .expect("over-budget count exhausted");
        duration_us
    }

    /// Number of actual completed tick observations over the entire run,
    /// including samples already evicted from the bounded history.
    pub fn tick_count(&self) -> u64 {
        self.total_recorded
    }

    /// Full-run count of recorded ticks exceeding the 50 ms budget.
    pub fn overrun_count(&self) -> u64 {
        self.skipped_ticks
    }

    /// [p50, p95, p99, max] wall duration in microseconds, from the retained
    /// history only (at most the configured capacity, 1200 by default).
    /// Nearest-rank percentiles: ceil(p*n/100), indexed from one. With zero
    /// observations all four values are zero; tick_count distinguishes this
    /// case. Sort a duration-only copy on demand, never on the tick path.
    pub fn duration_quantiles_us(&self) -> [u64; 4] {
        let mut durations: Vec<_> = self
            .samples
            .iter()
            .map(|report| report.duration_us)
            .collect();
        let count = durations.len();
        if count == 0 {
            return [0; 4];
        }
        durations.sort_unstable();
        [
            durations[count.div_ceil(2) - 1],
            durations[count - count / 20 - 1],
            durations[count - count / 100 - 1],
            durations[count - 1],
        ]
    }

    pub fn export_report(&self) -> TickSummaryReport {
        let window_samples = self.samples.len();
        let phase_timings = self.phase_summary(window_samples);
        let completed = self.completed_summary();
        let traffic = self.traffic_summary();
        let backlog_latest = self
            .samples
            .back()
            .map_or_else(BacklogDepths::default, |r| r.telemetry.backlog);
        let backlog_peak = self.backlog_peak();
        let work_wait = self.samples.back().and_then(|r| r.telemetry.work_wait);
        let memory = self.memory_trend();
        let thread_throughput = self.thread_throughput();
        let tick_duration = DurationStats::from_samples(
            self.samples.iter().map(|r| Some(r.duration_us)),
            window_samples,
        );
        let history_covers_full_run =
            u64::try_from(window_samples).ok() == Some(self.total_recorded);
        // Export-only diagnostics; never capture, allocate or sort on record().
        let max_duration_tick = self
            .samples
            .iter()
            .min_by_key(|r| (Reverse(r.duration_us), r.tick_index))
            .map(TickSampleExport::from);
        let mut retained: Vec<_> = self.samples.iter().filter(|r| r.over_budget()).collect();
        let retained_overrun_count = retained.len();
        retained.sort_by_key(|r| (Reverse(r.duration_us), r.tick_index));
        let retained_overrun_ticks: Vec<_> = retained
            .into_iter()
            .take(MAX_EXPORTED_OVERRUN_TICKS)
            .map(TickSampleExport::from)
            .collect();
        // Every exported row is a counted lifetime overrun; the cap bounds
        // conversion to u64 and subtraction is exact for that subset.
        let omitted_overrun_count = self
            .overrun_count()
            .saturating_sub(retained_overrun_ticks.len() as u64);
        let complete_for_load_evaluation = history_covers_full_run
            && self.missed_tick_indices.is_some()
            && tick_duration.complete(window_samples)
            && phase_timings
                .values()
                .all(|p| p.wall.complete(window_samples) && p.cpu.complete(window_samples))
            && completed.complete()
            && traffic.complete()
            && backlog_latest.complete()
            && backlog_peak.complete()
            && work_wait.is_some_and(WorkWaitTelemetry::complete)
            && memory.first.complete()
            && memory.latest.complete()
            && memory.peak.complete()
            && memory.resident_growth_bytes.is_some()
            && memory.snapshot_growth_bytes.is_some()
            && memory.stale_arc_growth_bytes.is_some()
            && memory.unsaved_growth_bytes.is_some()
            && thread_throughput.is_some();
        TickSummaryReport {
            history_capacity: self.capacity.get(),
            window_samples,
            history_covers_full_run,
            first_tick_index: self.samples.front().map(|r| r.tick_index),
            last_tick_index: self.last_tick_index,
            total_recorded: self.total_recorded,
            tick_duration,
            phase_timings,
            skipped_ticks: self.skipped_ticks,
            window_skipped_ticks: retained_overrun_count,
            missed_tick_indices: self.missed_tick_indices,
            non_monotonic_tick_indices: self.non_monotonic_tick_indices,
            completed,
            backlog_latest,
            backlog_peak,
            traffic,
            critical_or_snapshot_overflow: match (
                self.overflow_seen,
                self.overflow_measurement_missing,
                self.total_recorded > 0,
            ) {
                (true, _, _) => Some(true),
                (false, false, true) => Some(false),
                _ => None,
            },
            work_wait,
            memory,
            thread_throughput,
            complete_for_load_evaluation,
            max_duration_tick,
            retained_overrun_ticks,
            retained_overrun_count,
            omitted_overrun_count,
        }
    }

    fn phase_summary(&self, window: usize) -> BTreeMap<TickPhase, PhaseTimingSummary> {
        TICK_PHASE_ORDER
            .into_iter()
            .map(|phase| {
                let wall = DurationStats::from_samples(
                    self.samples
                        .iter()
                        .map(|r| r.phase_timings.get(&phase).copied()),
                    window,
                );
                let cpu = DurationStats::from_samples(
                    self.samples
                        .iter()
                        .map(|r| r.phase_cpu_timings.get(&phase).copied().flatten()),
                    window,
                );
                (phase, PhaseTimingSummary { wall, cpu })
            })
            .collect()
    }

    fn sum_at(&self, value: impl Fn(&TickTelemetry) -> Option<u64>) -> Option<u64> {
        self.samples.front()?;
        self.samples.iter().try_fold(0u64, |acc, report| {
            acc.checked_add(value(&report.telemetry)?)
        })
    }

    fn max_at(&self, value: impl Fn(&TickTelemetry) -> Option<u64>) -> Option<u64> {
        self.samples.front()?;
        self.samples
            .iter()
            .try_fold(0u64, |acc, report| Some(acc.max(value(&report.telemetry)?)))
    }

    fn completed_summary(&self) -> WorkCounters {
        WorkCounters {
            completed_bot_goals: self.sum_at(|t| t.completed.completed_bot_goals),
            processed_inputs: self.sum_at(|t| t.completed.processed_inputs),
            completed_neighbor_updates: self.sum_at(|t| t.completed.completed_neighbor_updates),
            completed_reservations: self.sum_at(|t| t.completed.completed_reservations),
            spawned_entities: self.sum_at(|t| t.completed.spawned_entities),
            completed_saves: self.sum_at(|t| t.completed.completed_saves),
            completed_lighting: self.sum_at(|t| t.completed.completed_lighting),
            completed_chunk_encodes: self.sum_at(|t| t.completed.completed_chunk_encodes),
        }
    }

    fn traffic_summary(&self) -> TrafficCounters {
        TrafficCounters {
            dropped_inputs: self.sum_at(|t| t.traffic.dropped_inputs),
            deferred_inputs: self.sum_at(|t| t.traffic.deferred_inputs),
            rejected_inputs: self.sum_at(|t| t.traffic.rejected_inputs),
            dropped_visual_frames: self.sum_at(|t| t.traffic.dropped_visual_frames),
            critical_overflows: self.sum_at(|t| t.traffic.critical_overflows),
            abnormal_disconnects: self.sum_at(|t| t.traffic.abnormal_disconnects),
            snapshot_overflows: self.sum_at(|t| t.traffic.snapshot_overflows),
        }
    }

    fn backlog_peak(&self) -> BacklogDepths {
        BacklogDepths {
            pending_inputs: self.max_at(|t| t.backlog.pending_inputs),
            neighbor_updates: self.max_at(|t| t.backlog.neighbor_updates),
            reservations: self.max_at(|t| t.backlog.reservations),
            pending_entity_spawns: self.max_at(|t| t.backlog.pending_entity_spawns),
            pending_saves: self.max_at(|t| t.backlog.pending_saves),
            pending_light_jobs: self.max_at(|t| t.backlog.pending_light_jobs),
            pending_chunk_encodes: self.max_at(|t| t.backlog.pending_chunk_encodes),
            pending_snapshot_jobs: self.max_at(|t| t.backlog.pending_snapshot_jobs),
            unsaved_changes: self.max_at(|t| t.backlog.unsaved_changes),
        }
    }

    fn memory_trend(&self) -> MemoryTrend {
        let first = self
            .samples
            .front()
            .map_or_else(MemoryTelemetry::default, |r| r.telemetry.memory);
        let latest = self
            .samples
            .back()
            .map_or_else(MemoryTelemetry::default, |r| r.telemetry.memory);
        let peak = MemoryTelemetry {
            resident_bytes: self.max_at(|t| t.memory.resident_bytes),
            snapshot_bytes: self.max_at(|t| t.memory.snapshot_bytes),
            stale_arc_bytes: self.max_at(|t| t.memory.stale_arc_bytes),
            unsaved_bytes: self.max_at(|t| t.memory.unsaved_bytes),
        };
        MemoryTrend {
            first,
            latest,
            peak,
            resident_growth_bytes: growth(first.resident_bytes, latest.resident_bytes),
            snapshot_growth_bytes: growth(first.snapshot_bytes, latest.snapshot_bytes),
            stale_arc_growth_bytes: growth(first.stale_arc_bytes, latest.stale_arc_bytes),
            unsaved_growth_bytes: growth(first.unsaved_bytes, latest.unsaved_bytes),
        }
    }

    fn thread_throughput(&self) -> Option<BTreeMap<u32, ThreadThroughput>> {
        self.samples.front()?;
        let mut buckets = BTreeMap::<u32, (u64, u64)>::new();
        for report in &self.samples {
            let thread = report
                .telemetry
                .threads
                .filter(|t| t.active_threads > 0 && t.interval_elapsed_us > 0)?;
            let completed = report.telemetry.completed.completed_bot_goals?;
            let (elapsed, goals) = buckets.entry(thread.active_threads).or_default();
            *elapsed = elapsed.checked_add(thread.interval_elapsed_us)?;
            *goals = goals.checked_add(completed)?;
        }
        Some(
            buckets
                .into_iter()
                .map(|(threads, (elapsed, goals))| {
                    (
                        threads,
                        ThreadThroughput {
                            interval_elapsed_us: elapsed,
                            completed_bot_goals: goals,
                            completed_goals_per_second: goals as f64 * 1_000_000.0 / elapsed as f64,
                        },
                    )
                })
                .collect(),
        )
    }
}

fn growth(first: Option<u64>, latest: Option<u64>) -> Option<i64> {
    let (a, b) = first.zip(latest)?;
    i64::try_from(i128::from(b) - i128::from(a)).ok()
}

fn overflow_flag(critical: Option<u64>, snapshot: Option<u64>) -> Option<bool> {
    let observed_positive = critical.is_some_and(|n| n > 0) || snapshot.is_some_and(|n| n > 0);
    match (observed_positive, critical.is_some() && snapshot.is_some()) {
        (true, _) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    }
}
