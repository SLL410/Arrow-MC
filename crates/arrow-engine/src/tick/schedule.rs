use super::{TickMetrics, TickReport, TickTelemetry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TickPhase {
    LifecycleAdmission,
    InboxDrain,
    MiningAndPlayerActions,
    DropTickAndMerge,
    EffectTick,
    WorldChunkStageAndLight,
    PersistDispatch,
    PublishFlush,
    MetricsFinalize,
}

/// Single explicit schedule. A phase implementation cannot reorder another
/// phase. In particular, drop plans and commits stay in DropTickAndMerge.
pub const TICK_PHASE_ORDER: [TickPhase; 9] = [
    TickPhase::LifecycleAdmission,
    TickPhase::InboxDrain,
    TickPhase::MiningAndPlayerActions,
    TickPhase::DropTickAndMerge,
    TickPhase::EffectTick,
    TickPhase::WorldChunkStageAndLight,
    TickPhase::PersistDispatch,
    TickPhase::PublishFlush,
    TickPhase::MetricsFinalize,
];

pub type TickPhaseTimings = BTreeMap<TickPhase, u64>;
pub type TickPhaseCpuTimings = BTreeMap<TickPhase, Option<u64>>;

/// A fatal phase failure from the actual owner. No subsequent phase may run
/// and no successful tick report may be recorded after this error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("tick phase {phase:?}: {message}")]
pub struct TickPhaseError {
    pub phase: TickPhase,
    pub message: String,
}

impl TickPhaseError {
    pub fn new(phase: TickPhase, message: impl Into<String>) -> Self {
        Self { phase, message: message.into() }
    }
}

/// The engine owns the actual phase logic. Calls must finish synchronously
/// without waiting on disk, network, or other threads. Return measured CPU
/// microseconds for this phase, or None if CPU time is unavailable; wall
/// time is independently measured by the scheduler. Return Err on a fatal
/// phase error; the scheduler aborts without calling any remaining phases.
pub trait TickPhaseHook {
    fn run_phase(&mut self, phase: TickPhase) -> Result<Option<u64>, TickPhaseError>;
}

pub trait TickHooks: TickPhaseHook {
    /// Observe actual owner-side counters and gauges at the end of the tick.
    /// Snapshotting here must not wait on background work or poll external I/O.
    fn sample_telemetry(&mut self, tick_index: u64) -> TickTelemetry;
}

pub struct TickScheduler {
    metrics: TickMetrics,
}

impl TickScheduler {
    pub fn new(history_capacity: NonZeroUsize) -> Self {
        Self { metrics: TickMetrics::new(history_capacity) }
    }

    /// Deterministic single step; no wall-clock pacing, sleeping, retry, or
    /// game-specific branching. Wall time covers phase execution and the final
    /// telemetry snapshot and bounded history insertion, not external tick
    /// pacing or report serialization.
    pub fn run_tick(&mut self, tick_index: u64, hooks: &mut impl TickHooks) -> Result<TickReport, TickPhaseError> {
        let tick_started = Instant::now();
        let mut phase_timings = TickPhaseTimings::new();
        let mut phase_cpu_timings = TickPhaseCpuTimings::new();
        for phase in TICK_PHASE_ORDER {
            let phase_started = Instant::now();
            let cpu_us = hooks.run_phase(phase)?;
            phase_timings.insert(phase, elapsed_us(phase_started.elapsed()));
            phase_cpu_timings.insert(phase, cpu_us);
        }

        // Sampling is accounted in the tick wall duration, not mislabelled as
        // CPU time or attributed to a different phase callback.
        let telemetry = hooks.sample_telemetry(tick_index);

        let mut report = TickReport {
            tick_index,
            duration_us: elapsed_us(tick_started.elapsed()),
            phase_timings,
            phase_cpu_timings,
            telemetry,
        };
        report.duration_us = self.metrics.record_with_duration(
            report.clone(), || elapsed_us(tick_started.elapsed()),
        );
        Ok(report)
    }

    pub fn metrics(&self) -> &TickMetrics {
        &self.metrics
    }
}

/// Round positive sub-microsecond observations upward so a duration strictly
/// longer than the budget cannot be silently classified as within it.
fn elapsed_us(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000)).unwrap_or(u64::MAX)
}
