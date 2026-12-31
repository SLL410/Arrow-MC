//! Fixed, non-blocking tick execution order and measured load-test telemetry.
//! Feature rules live in the phase-hook implementations, not in this module.
mod metrics;
mod schedule;

pub use metrics::{
    BacklogDepths, DurationStats, MemoryTelemetry, MemoryTrend, PhaseTimingSummary, ThreadTelemetry,
    ThreadThroughput, TickMetrics, TickReport, TickSummaryReport, TickTelemetry, TrafficCounters,
    WorkCounters, WorkWaitTelemetry, TICK_BUDGET_US,
};
pub use schedule::{
    TickHooks, TickPhase, TickPhaseCpuTimings, TickPhaseError, TickPhaseHook, TickPhaseTimings,
    TickScheduler,
    TICK_PHASE_ORDER,
};

#[cfg(test)]
mod tests;
