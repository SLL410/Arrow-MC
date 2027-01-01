use super::*;
use std::num::NonZeroUsize;

#[derive(Default)]
struct RecordingHooks {
    calls: Vec<TickPhase>,
    fail_at: Option<TickPhase>,
    sampled_after_phase: Option<TickPhase>,
    sampled_tick_index: Option<u64>,
}
impl TickPhaseHook for RecordingHooks {
    fn run_phase(&mut self, phase: TickPhase) -> Result<Option<u64>, TickPhaseError> {
        self.calls.push(phase);
        match self.fail_at == Some(phase) {
            true => Err(TickPhaseError::new(
                phase,
                "owner reported fatal phase error",
            )),
            false => Ok(None), // CPU time is not measured in this fixture.
        }
    }
}
impl TickHooks for RecordingHooks {
    fn sample_telemetry(&mut self, tick_index: u64) -> TickTelemetry {
        self.sampled_after_phase = self.calls.last().copied();
        self.sampled_tick_index = Some(tick_index);
        TickTelemetry::default() // Explicitly missing owner samplers.
    }
}

#[test]
fn tick_scheduler_executes_phases_in_strict_deterministic_order() {
    let mut scheduler = TickScheduler::new(NonZeroUsize::new(2).expect("nonzero history"));
    let mut hooks = RecordingHooks::default();
    let report = scheduler
        .run_tick(17, &mut hooks)
        .expect("all phases succeed");
    // Independent expected sequence, not generated from the registration table.
    let expected = [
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
    assert_eq!(hooks.calls, expected);
    assert_eq!(hooks.sampled_after_phase, Some(TickPhase::MetricsFinalize));
    assert_eq!(hooks.sampled_tick_index, Some(17));
    assert_eq!(report.tick_index, 17);
    assert_eq!(
        report.phase_timings.keys().copied().collect::<Vec<_>>(),
        expected
    );
    assert_eq!(report.phase_cpu_timings.len(), expected.len());
    assert!(report.phase_cpu_timings.values().all(Option::is_none));
    let summary = scheduler.metrics().export_report();
    assert_eq!(summary.window_samples, 1);
    assert_eq!(summary.tick_duration.max_us, Some(report.duration_us));
    assert!(!summary.complete_for_load_evaluation);

    // Existing order contract also proves the fatal boundary: the first
    // failing phase stops the schedule and never records a successful report.
    let mut failed_hooks = RecordingHooks {
        fail_at: Some(TickPhase::PersistDispatch),
        ..RecordingHooks::default()
    };
    let err = scheduler
        .run_tick(18, &mut failed_hooks)
        .expect_err("fatal phase must abort the tick");
    assert_eq!(
        err,
        TickPhaseError::new(
            TickPhase::PersistDispatch,
            "owner reported fatal phase error"
        )
    );
    assert_eq!(
        failed_hooks.calls,
        [
            TickPhase::LifecycleAdmission,
            TickPhase::InboxDrain,
            TickPhase::MiningAndPlayerActions,
            TickPhase::DropTickAndMerge,
            TickPhase::EffectTick,
            TickPhase::WorldChunkStageAndLight,
            TickPhase::PersistDispatch,
        ]
    );
    assert_eq!(failed_hooks.sampled_after_phase, None);
    assert_eq!(failed_hooks.sampled_tick_index, None);
    assert_eq!(scheduler.metrics().export_report(), summary);
}

/// Arithmetic fixture: explicitly specified observations, not purported runtime
/// measurements. Production reports are captured through TickScheduler.
fn observed(tick_index: u64, duration_us: u64, telemetry: TickTelemetry) -> TickReport {
    TickReport {
        tick_index,
        duration_us,
        telemetry,
        phase_timings: TickPhaseTimings::new(),
        phase_cpu_timings: TickPhaseCpuTimings::new(),
    }
}

#[test]
fn tick_metrics_computes_avg_p99_max_and_skipped_ticks_accurately() {
    let mut metrics = TickMetrics::new(NonZeroUsize::new(3).expect("nonzero history"));
    for (index, duration) in [(0, 51_000), (1, 10_000), (3, 50_000), (4, 60_000)] {
        metrics.record(observed(index, duration, TickTelemetry::default()));
    }
    let report = metrics.export_report();
    assert_eq!(report.total_recorded, 4);
    assert_eq!(report.window_samples, 3);
    assert_eq!(report.first_tick_index, Some(1));
    assert_eq!(report.last_tick_index, Some(4));
    assert_eq!(report.tick_duration.avg_us, Some(40_000.0));
    assert_eq!(report.tick_duration.p99_us, Some(60_000));
    assert_eq!(report.tick_duration.max_us, Some(60_000));
    assert_eq!(report.skipped_ticks, 2); // Lifetime, including evicted overrun.
    assert_eq!(report.window_skipped_ticks, 1); // Exactly 50 ms is not over budget.
    assert_eq!(report.missed_tick_indices, Some(1)); // Index gap is separate.
    assert!(!report.history_covers_full_run); // Eviction cannot establish full-run load coverage.
    assert_eq!(report.non_monotonic_tick_indices, 0);
}

#[test]
fn tick_report_tracks_backlog_and_flags_non_zero_critical_or_snapshot_overflow() {
    let mut metrics = TickMetrics::new(NonZeroUsize::new(3).expect("nonzero history"));
    let first = TickTelemetry {
        backlog: BacklogDepths {
            pending_inputs: Some(9),
            reservations: Some(2),
            ..BacklogDepths::default()
        },
        traffic: TrafficCounters {
            critical_overflows: Some(1),
            snapshot_overflows: Some(0),
            ..TrafficCounters::default()
        },
        completed: WorkCounters {
            completed_bot_goals: Some(2),
            ..WorkCounters::default()
        },
        threads: Some(ThreadTelemetry {
            active_threads: 2,
            interval_elapsed_us: 50_000,
        }),
        memory: MemoryTelemetry {
            resident_bytes: Some(1000),
            ..MemoryTelemetry::default()
        },
        ..TickTelemetry::default()
    };
    let second = TickTelemetry {
        backlog: BacklogDepths {
            pending_inputs: Some(3),
            reservations: Some(4),
            ..BacklogDepths::default()
        },
        traffic: TrafficCounters {
            critical_overflows: Some(0),
            snapshot_overflows: Some(2),
            ..TrafficCounters::default()
        },
        completed: WorkCounters {
            completed_bot_goals: Some(3),
            ..WorkCounters::default()
        },
        threads: Some(ThreadTelemetry {
            active_threads: 4,
            interval_elapsed_us: 50_000,
        }),
        memory: MemoryTelemetry {
            resident_bytes: Some(1200),
            ..MemoryTelemetry::default()
        },
        ..TickTelemetry::default()
    };
    metrics.record(observed(10, 20_000, first));
    metrics.record(observed(11, 22_000, second));
    let report = metrics.export_report();
    assert_eq!(report.backlog_latest.pending_inputs, Some(3));
    assert_eq!(report.backlog_peak.pending_inputs, Some(9));
    assert_eq!(report.backlog_peak.reservations, Some(4));
    assert_eq!(report.traffic.critical_overflows, Some(1));
    assert_eq!(report.traffic.snapshot_overflows, Some(2));
    assert_eq!(report.critical_or_snapshot_overflow, Some(true));
    assert_eq!(report.completed.completed_bot_goals, Some(5));
    assert_eq!(report.memory.resident_growth_bytes, Some(200));
    let throughput = report
        .thread_throughput
        .as_ref()
        .expect("measured intervals");
    assert_eq!(throughput[&2].completed_goals_per_second, 40.0);
    assert_eq!(throughput[&4].completed_goals_per_second, 60.0);
    assert!(!report.complete_for_load_evaluation);
    let json = serde_json::to_value(report).expect("serializable telemetry");
    assert!(json["backlog_peak"]["pending_saves"].is_null());
    assert!(json["traffic"]["dropped_inputs"].is_null());
    assert_eq!(json["critical_or_snapshot_overflow"], true);

    // A later unknown interval must not erase an already observed failure.
    metrics.record(observed(12, 20_000, TickTelemetry::default()));
    metrics.record(observed(13, 20_000, TickTelemetry::default()));
    metrics.record(observed(14, 20_000, TickTelemetry::default()));
    let evicted = metrics.export_report();
    assert_eq!(evicted.traffic.critical_overflows, None);
    assert_eq!(evicted.critical_or_snapshot_overflow, Some(true));
    assert!(!evicted.complete_for_load_evaluation);
}
