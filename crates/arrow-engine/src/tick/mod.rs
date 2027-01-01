//! Fixed, non-blocking tick execution order and measured load-test telemetry.
//! Feature rules live in the phase-hook implementations, not in this module.
pub mod cpu_clock;
mod metrics;
mod schedule;

pub use cpu_clock::{ThreadCpuSpan, current_thread_cpu_time};
pub use metrics::{
    BacklogDepths, DurationStats, MemoryTelemetry, MemoryTrend, MovementDispatch,
    PhaseTimingSummary, TICK_BUDGET_US, ThreadTelemetry, ThreadThroughput, TickMetrics, TickReport,
    TickSummaryReport, TickTelemetry, TrafficCounters, WorkCounters, WorkWaitTelemetry,
    WorldSubstepTiming, WorldSubstepTimings,
};
pub use schedule::{
    TICK_PHASE_ORDER, TickHooks, TickPhase, TickPhaseCpuTimings, TickPhaseError, TickPhaseHook,
    TickPhaseTimings, TickScheduler,
};

#[cfg(test)]
mod tests;
