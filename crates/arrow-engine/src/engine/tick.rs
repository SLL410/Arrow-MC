//! Nonblocking lifecycle and persistence phase inputs. No successful tick
//! report is produced here; the full actual phase runner is separate.

mod receipt_sink;

use crate::features::drops::{DropTickInterruption, DropTickReport, run_drop_tick};
use crate::flow::CommitExecutor;
use crate::official::OfficialData;
use crate::publish::{PublishSink, RecipientRead};

use super::EngineState;
use super::packets::EventFreeHooks;
use super::persistence::PersistenceQueue;

// W9's caller keeps the same interface; actual lifecycle ownership lives next
// to connection identity, rather than adding another tick-owned state map.
pub(super) use super::connections::{
    CompletionDisposition, drain_lifecycle, drain_persistence_completions,
};

/// Actual DropTickAndMerge phase owner. Its report is not interpreted as a
/// successful whole tick; interruptions and publication suffixes stay owned
/// by the caller, and only real observed mutations schedule a drop save.
pub(super) struct DropPhaseObservations {
    pub(super) report: DropTickReport,
    pub(super) unexpected_event: Option<String>,
}

pub(super) fn run_drop_phase(
    state: &mut EngineState,
    dispatcher: &mut crate::flow::PostCommitDispatcher,
    official: &OfficialData,
    persistence: &mut PersistenceQueue,
    recipients: &impl RecipientRead,
    sink: &mut impl PublishSink,
) -> DropPhaseObservations {
    let mut hooks = EventFreeHooks::default();
    let mut executor = CommitExecutor::new_with_official(
        &mut state.world,
        &mut state.players,
        &mut state.entities,
        &mut state.shared,
        dispatcher,
        official,
    );
    let report = run_drop_tick(&mut executor, official, &mut hooks, recipients, sink);
    if report.has_structural_mutations() {
        persistence.mark_drops_dirty();
    }
    DropPhaseObservations {
        report,
        unexpected_event: hooks.into_fault(),
    }
}

// The engine invokes these exact phase owners in TickScheduler order. A
// failure is propagated, not converted into a successful empty tick report.
use super::{ArrowEngine, EngineFault};
use crate::flow::{FlowOutcome, FlowRunner};
use crate::publish::PublishReport;
use crate::tick::{
    BacklogDepths, MemoryTelemetry, ThreadCpuSpan, ThreadTelemetry, TickHooks, TickPhase,
    TickPhaseError, TickPhaseHook, TickTelemetry, TrafficCounters, WorkCounters, WorkWaitTelemetry,
    WorldSubstepTiming, WorldSubstepTimings,
};
use arrow_game::change::RejectCode;

impl ArrowEngine {
    fn ensure_reservation_ledger(&self) -> Result<(), EngineFault> {
        let faults = self.post_commit.reservation_faults();
        if faults != 0 {
            return Err(EngineFault::InvariantFault(format!(
                "commit reservation ledger corrupted ({faults} recorded faults)"
            )));
        }
        Ok(())
    }

    pub(super) fn retain_report(&mut self, report: PublishReport) -> Result<(), EngineFault> {
        let result = self
            .connections
            .retain_publication(report, self.config.network.critical_cap);
        if result.indeterminate_frames > 0 {
            // Delivery owner already closed the exact affected connections.
            tracing::warn!(
                frames = result.indeterminate_frames,
                "isolated publication progress"
            );
        }
        Ok(())
    }

    fn drops(&mut self) -> Result<(), EngineFault> {
        let observations = {
            let (read, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            run_drop_phase(
                &mut self.state,
                &mut self.post_commit,
                &self.official,
                &mut self.persistence,
                &read,
                &mut sink,
            )
        };
        if let Some(fault) = observations.unexpected_event {
            return Err(EngineFault::InvariantFault(fault));
        }
        self.connections.entity_isolations = self
            .connections
            .entity_isolations
            .saturating_add(observations.report.skipped_invalid_drops);
        for (key, error) in &observations.report.invalid_drop_errors {
            tracing::warn!(?key, ?error, "isolated invalid drop wire conversion");
        }
        for report in observations.report.pickup_publications {
            self.retain_report(report.map_err(|e| EngineFault::InvariantFault(e.to_string()))?)?;
        }
        for (recipient, error) in observations.report.pickup_recipient_faults {
            let _ = self
                .connections
                .isolate_publication::<(), _>(recipient, Err(error));
        }
        if let Some(error) = observations.report.interrupted {
            match &error {
                DropTickInterruption::Flow(outcome) => match outcome.as_ref() {
                    FlowOutcome::Indeterminate(ticket)
                        if self.post_commit.isolated_plan(ticket.id()).is_some() =>
                    {
                        self.connections.entity_isolations =
                            self.connections.entity_isolations.saturating_add(1);
                        tracing::warn!(?ticket, "isolated uncertain drop footprint");
                    }
                    FlowOutcome::Rejected(reject)
                        if reject.code == RejectCode::IsolatedFootprint =>
                    {
                        self.connections.entity_isolations =
                            self.connections.entity_isolations.saturating_add(1);
                    }
                    _ => {
                        return Err(EngineFault::InvariantFault(format!(
                            "drop phase interrupted: {error:?}"
                        )));
                    }
                },
                _ => {
                    return Err(EngineFault::InvariantFault(format!(
                        "drop phase interrupted: {error:?}"
                    )));
                }
            }
        }
        for reject in observations.report.rejected_pickups {
            if reject.code == RejectCode::InternalInvariant {
                return Err(EngineFault::InvariantFault(reject.message));
            }
            tracing::debug!(?reject, "drop pickup rejected");
        }
        Ok(())
    }

    pub(super) fn reconcile_visibility(&mut self) -> Result<(), EngineFault> {
        self.player_visibility
            .reconcile(
                &self.config,
                &self.official,
                &self.state,
                &mut self.connections,
                self.inbox.metrics_mut(),
            )
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        let isolated = self
            .drop_visibility
            .reconcile(
                &self.config,
                &self.official,
                &self.state,
                &mut self.connections,
                self.inbox.metrics_mut(),
            )
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        self.connections.entity_isolations = self
            .connections
            .entity_isolations
            .saturating_add(isolated.len() as u64);
        for entity in isolated {
            tracing::warn!(?entity, "isolated invalid drop visibility");
        }
        Ok(())
    }

    pub(super) fn publish_player_wire(&mut self) -> Result<(), EngineFault> {
        self.player_wire
            .reconcile(
                &self.config,
                &self.state,
                &mut self.connections,
                self.inbox.metrics_mut(),
            )
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))
    }

    fn tick_effects(&mut self) -> Result<(), EngineFault> {
        // Skip the effect planner on idle ticks, but retain the wire owner's
        // generation baseline and pruning even when no effects remain.
        if !self.state.players.has_active_effects() {
            return self.publish_player_wire();
        }
        let plans = crate::features::effects::plan_player_effect_ticks(&self.state.players)
            .map_err(|error| EngineFault::InvariantFault(format!("{error:?}")))?;
        for plan in plans {
            if self.post_commit.is_footprint_isolated(plan.footprint()) {
                continue;
            }
            let mut hooks = EventFreeHooks::default();
            let result = {
                let mut executor = CommitExecutor::new_with_official(
                    &mut self.state.world,
                    &mut self.state.players,
                    &mut self.state.entities,
                    &mut self.state.shared,
                    &mut self.post_commit,
                    &self.official,
                );
                FlowRunner::run(&mut executor, Ok(plan), &mut hooks)
            };
            if let Some(fault) = hooks.into_fault() {
                return Err(EngineFault::InvariantFault(fault));
            }
            match &result {
                FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_) => {}
                FlowOutcome::Indeterminate(ticket)
                    if self.post_commit.isolated_plan(ticket.id()).is_some() =>
                {
                    self.connections.entity_isolations =
                        self.connections.entity_isolations.saturating_add(1);
                }
                FlowOutcome::Rejected(reject)
                    if reject.code == RejectCode::StalePrecondition
                        || reject.code == RejectCode::IsolatedFootprint => {}
                _ => {
                    return Err(EngineFault::InvariantFault(format!(
                        "effect tick not applied: {result:?}"
                    )));
                }
            }
        }
        self.publish_player_wire()
    }

    pub(super) fn advance_world_wire(&mut self) -> Result<(u64, u64), EngineFault> {
        let completed = self
            .world_bakes
            .poll(&mut self.state.world, &mut self.initial_chunks)
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        self.connections.chunk_encode_isolations = self
            .connections
            .chunk_encode_isolations
            .saturating_add(self.initial_chunks.take_startup_isolations())
            .saturating_add(completed.isolated_chunks.len() as u64);
        self.connections
            .publish_current_chunks(
                &self.config,
                &self.state,
                &self.initial_chunks,
                self.inbox.metrics_mut(),
                &completed.updated,
            )
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        if !self.world_bakes.pending() {
            self.world_bakes
                .request(
                    &self.official,
                    &mut self.state.world,
                    &self.initial_chunks,
                    self.config.network.compression_threshold,
                )
                .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        }
        Ok((completed.updated.len() as u64, completed.completed_lighting))
    }
}

/// Preserve the actual typed checkpoint policy at the tick/shutdown boundary.
fn resolve_checkpoint_error(
    error: super::persistence::PersistQueueError,
    shutdown: bool,
) -> Result<(), EngineFault> {
    use super::persistence::{CheckpointDelay, CheckpointFailure, PersistQueueError};
    match error.classify() {
        CheckpointFailure::Deferred(reason @ CheckpointDelay::EpochTooLarge { count, limit }) => {
            // Never split an atomic transfer or report a clean shutdown.
            if shutdown {
                return Err(EngineFault::Persistence(Box::new(
                    PersistQueueError::Deferred(reason),
                )));
            }
            tracing::error!(
                count,
                limit,
                "checkpoint exceeds journal capacity; dirty owners retained"
            );
            Ok(())
        }
        CheckpointFailure::Deferred(
            reason @ (CheckpointDelay::OutstandingOwners | CheckpointDelay::QueueFull),
        ) => {
            tracing::debug!(?reason, "checkpoint pending");
            Ok(())
        }
        CheckpointFailure::Fatal(source) => Err(EngineFault::Persistence(Box::new(source))),
    }
}

impl ArrowEngine {
    pub(super) fn persist_dispatch(
        &mut self,
        tick: u64,
        shutdown: bool,
    ) -> Result<(), EngineFault> {
        let Err(error) = self.persistence.flush_periodic(
            &mut self.state,
            &self.connections.ids,
            &self.post_commit,
            tick,
            shutdown,
        ) else {
            return Ok(());
        };
        resolve_checkpoint_error(error, shutdown)
    }

    fn publication_flush(&mut self) -> Result<(), EngineFault> {
        let observed = self.connections.flush_publication(self.inbox.metrics_mut());
        if observed.indeterminate_frames > 0 {
            tracing::warn!(
                frames = observed.indeterminate_frames,
                "publication retry connection isolated"
            );
        }
        self.connections
            .flush_mining_acks(self.inbox.metrics_mut(), self.config.network.critical_cap)
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        Ok(())
    }
}

/// Scheduler adapter retains actual per-tick observations; missing metric
/// owners remain None. Never infer a completed workload from scheduled work.
pub(super) struct RuntimePhases<'a> {
    pub(super) engine: &'a mut ArrowEngine,
    pub(super) tick: u64,
    pub(super) dropped: usize,
    pub(super) processed: usize,
    pub(super) neighbors: usize,
    pub(super) encodes: u64,
    pub(super) lighting: u64,
    pub(super) before_inbox: crate::net::InboxMetrics,
    pub(super) before_persist: crate::persist::PersistMetrics,
    pub(super) before_snapshot: crate::sdk::SnapshotMetrics,
    pub(super) before_closed_inputs: u64,
    pub(super) before_abnormal_disconnects: u64,
    pub(super) before_completed_reservations: u64,
    pub(super) before_spawned_entities: u64,
    pub(super) world_substeps: Option<WorldSubstepTimings>,
    pub(super) failure: Option<EngineFault>,
}

/// Nested diagnostic only; the existing scheduler and phase CPU span retain
/// their complete original scope. The timing wrapper adds no allocation or wait.
fn measure_world_substep<T, E>(
    run: impl FnOnce() -> Result<T, E>,
) -> Result<(T, WorldSubstepTiming), E> {
    let wall_started = std::time::Instant::now();
    let cpu_span = ThreadCpuSpan::start();
    let value = run()?;
    let cpu_elapsed = cpu_span.elapsed();
    let wall_elapsed = wall_started.elapsed();
    let wall_us = u64::try_from(wall_elapsed.as_nanos().div_ceil(1_000)).unwrap_or(u64::MAX);
    let cpu_us =
        cpu_elapsed.and_then(|duration| u64::try_from(duration.as_nanos().div_ceil(1_000)).ok());
    Ok((value, WorldSubstepTiming { wall_us, cpu_us }))
}

impl TickPhaseHook for RuntimePhases<'_> {
    fn run_phase(&mut self, phase: TickPhase) -> Result<Option<u64>, TickPhaseError> {
        let cpu_span = ThreadCpuSpan::start();
        let result = (|| -> Result<(), EngineFault> {
            // Check even if no transaction is attempted: isolated-footprint
            // skips must not hide an already-corrupt reservation ledger.
            self.engine.ensure_reservation_ledger()?;
            match phase {
                TickPhase::LifecycleAdmission => {
                    self.dropped += self.engine.capture_lifecycle(self.tick)?;
                }
                TickPhase::InboxDrain => {
                    self.dropped += self.engine.collect_inputs(self.tick)?;
                }
                TickPhase::MiningAndPlayerActions => {
                    self.processed = self.engine.player_actions(self.tick)?;
                }
                TickPhase::DropTickAndMerge => self.engine.drops()?,
                TickPhase::EffectTick => self.engine.tick_effects()?,
                TickPhase::WorldChunkStageAndLight => {
                    let (_, tick_containers) =
                        measure_world_substep(|| self.engine.tick_containers())?;
                    let (wire, advance_world_wire) =
                        measure_world_substep(|| self.engine.advance_world_wire())?;
                    (self.encodes, self.lighting) = wire;
                    let (_, reconcile_visibility) =
                        measure_world_substep(|| self.engine.reconcile_visibility())?;
                    self.engine.connections.movement_dispatch = Default::default();
                    let (neighbors, dispatch_receipts) =
                        measure_world_substep(|| self.engine.dispatch_receipts())?;
                    self.neighbors = neighbors;
                    self.world_substeps = Some(WorldSubstepTimings {
                        tick_containers,
                        advance_world_wire,
                        reconcile_visibility,
                        dispatch_receipts,
                        movement: self.engine.connections.movement_dispatch,
                    });
                    tracing::trace!(
                        discarded_no_rule = self.neighbors,
                        "actual neighbor dispositions"
                    );
                }
                TickPhase::PersistDispatch => self.engine.persist_dispatch(self.tick, false)?,
                TickPhase::PublishFlush => self.engine.publication_flush()?,
                TickPhase::MetricsFinalize => {
                    self.engine
                        .net
                        .collect_overflow_metrics(self.engine.inbox.metrics_mut());
                }
            }
            self.engine.ensure_reservation_ledger()
        })();
        let cpu_us = cpu_span
            .elapsed()
            .and_then(|duration| u64::try_from(duration.as_nanos().div_ceil(1_000)).ok());
        if let Err(error) = result {
            let phase_error = TickPhaseError::new(phase, error.to_string());
            self.failure = Some(error);
            return Err(phase_error);
        }
        Ok(cpu_us)
    }
}

impl TickHooks for RuntimePhases<'_> {
    fn sample_telemetry(&mut self, _tick_index: u64) -> TickTelemetry {
        let engine = &mut *self.engine;
        // Each boundary starts the next interval; this includes previous
        // sampling/history work, pacing, idle and actual phase work.
        let now = std::time::Instant::now();
        let previous = std::mem::replace(&mut engine.last_telemetry_boundary, now);
        let interval_elapsed_us = now
            .checked_duration_since(previous)
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos().div_ceil(1_000).max(1)).ok());
        // Configured non-overlapping lanes: dedicated tick owner, actual
        // alive persistence worker, supplied Tokio runtime and actual
        // dedicated world-wire Rayon pool. Not busy time or process RSS.
        // For legacy/direct callers topology is unproven and remains None.
        let threads = engine.runtime_worker_lanes.and_then(|lanes| {
            let active_threads = lanes
                .checked_add(1)?
                .checked_add(u32::from(engine.persistence.is_worker_alive()))?
                .checked_add(engine.world_bakes.worker_thread_count())?;
            Some(ThreadTelemetry {
                active_threads,
                interval_elapsed_us: interval_elapsed_us?,
            })
        });
        let inbox = engine.inbox.metrics();
        let persist = engine.persistence.metrics();
        let snapshot = engine.sdk.snapshot_metrics();
        let world = engine.state.world.metrics();
        let wait = engine.inbox.wait_us_summary();
        let pending_inputs = engine
            .inputs
            .len()
            .checked_add(engine.inbox.pending_packets())
            .and_then(|count| {
                engine
                    .connections
                    .endpoints
                    .values()
                    .try_fold(count, |sum, io| sum.checked_add(io.pending_packets()))
            })
            .and_then(|count| u64::try_from(count).ok());
        let spawned = engine.state.entities.spawned_entities_total();
        let reservations = engine.post_commit.completed_reservation_slots();
        let unsaved = engine.persistence.retained_unsaved_bytes();
        let dirty = engine.persistence.dirty_key_count();
        TickTelemetry {
            completed: WorkCounters {
                completed_bot_goals: None, // external workload owner, not inferred from packets
                processed_inputs: u64::try_from(self.processed).ok(),
                completed_neighbor_updates: None, // R491: discarded_no_rule is not completed work
                completed_reservations: (reservations != u64::MAX)
                    .then(|| reservations.checked_sub(self.before_completed_reservations))
                    .flatten(),
                spawned_entities: (spawned != u64::MAX)
                    .then(|| spawned.checked_sub(self.before_spawned_entities))
                    .flatten(),
                completed_saves: Some(persist.written.saturating_sub(self.before_persist.written)),
                completed_chunk_encodes: Some(self.encodes),
                completed_lighting: Some(self.lighting),
            },
            backlog: BacklogDepths {
                pending_inputs,
                neighbor_updates: u64::try_from(engine.post_commit.pending_neighbors()).ok(),
                reservations: u64::try_from(engine.post_commit.reserved_neighbor_slots()).ok(),
                // Spawn operations are synchronous sealed commits, with no
                // separate asynchronous entity spawn queue at this boundary.
                pending_entity_spawns: Some(0),
                pending_saves: persist
                    .pending_saves
                    .checked_add(engine.persistence.pending_save_commands())
                    .and_then(|count| u64::try_from(count).ok()),
                pending_light_jobs: u64::try_from(world.pending_light_jobs).ok(),
                // R506: registered Encode-kind tickets only; the combined
                // Lighting + wire-bake queue is not measured by this gauge.
                pending_chunk_encodes: u64::try_from(world.pending_chunk_encodes).ok(),
                pending_snapshot_jobs: u64::try_from(engine.sdk.pending_snapshots()).ok(),
                unsaved_changes: (dirty != usize::MAX)
                    .then(|| {
                        engine
                            .post_commit
                            .pending_dirty_players()
                            .checked_add(engine.post_commit.pending_dirty_chunks())?
                            .checked_add(dirty)
                    })
                    .flatten()
                    .and_then(|count| u64::try_from(count).ok()),
            },
            work_wait: Some(WorkWaitTelemetry {
                samples_since_start: wait.samples,
                p99_us: (wait.samples != 0).then_some(wait.p99_us),
                max_us: (wait.samples != 0).then_some(wait.max_us),
            }),
            // R479/R485: logical retained owner payloads, not process RSS,
            // allocator overhead or unsnapshotted live dirty data.
            memory: MemoryTelemetry {
                resident_bytes: u64::try_from(world.resident_chunk_bytes).ok(),
                snapshot_bytes: world
                    .snapshot_retained_bytes
                    .checked_add(engine.sdk.retained_snapshot_bytes())
                    .and_then(|bytes| u64::try_from(bytes).ok()),
                stale_arc_bytes: u64::try_from(world.stale_arc_bytes).ok(),
                unsaved_bytes: (unsaved != usize::MAX)
                    .then(|| u64::try_from(unsaved).ok())
                    .flatten(),
            },
            traffic: TrafficCounters {
                dropped_inputs: Some(
                    (self.dropped as u64).saturating_add(
                        engine
                            .connections
                            .closed_input_packets
                            .saturating_sub(self.before_closed_inputs),
                    ),
                ),
                deferred_inputs: Some(
                    inbox
                        .deferred_count
                        .saturating_sub(self.before_inbox.deferred_count),
                ),
                rejected_inputs: Some(
                    inbox
                        .rejected_count
                        .saturating_sub(self.before_inbox.rejected_count),
                ),
                dropped_visual_frames: Some(
                    inbox
                        .visual_drops
                        .saturating_sub(self.before_inbox.visual_drops),
                ),
                critical_overflows: Some(
                    inbox
                        .critical_overflows
                        .saturating_sub(self.before_inbox.critical_overflows),
                ),
                snapshot_overflows: Some(
                    snapshot
                        .overflow_failures
                        .saturating_sub(self.before_snapshot.overflow_failures),
                ),
                abnormal_disconnects: Some(
                    engine
                        .connections
                        .abnormal_disconnects
                        .saturating_sub(self.before_abnormal_disconnects),
                ),
            },
            threads,
            world_substeps: self.world_substeps,
        }
    }
}

#[cfg(test)]
mod checkpoint_fault_tests {
    use super::{EngineFault, resolve_checkpoint_error};
    use crate::engine::persistence::{CheckpointDelay, CheckpointFailure, PersistQueueError};
    use crate::persist::PersistError;
    use crate::state::shared::StoreError;
    use arrow_game::types::ChunkPos;

    fn persistence_source(result: Result<(), EngineFault>) -> PersistQueueError {
        match result {
            Err(EngineFault::Persistence(source)) => *source
                .downcast::<PersistQueueError>()
                .expect("retain actual typed queue source"),
            other => panic!("expected typed persistence failure, got {other:?}"),
        }
    }

    #[test]
    fn every_checkpoint_delay_stays_deferred_in_live_tick() {
        let delays = [
            CheckpointDelay::OutstandingOwners,
            CheckpointDelay::QueueFull,
            CheckpointDelay::EpochTooLarge {
                count: 257,
                limit: 256,
            },
        ];
        for reason in delays {
            assert!(matches!(
                PersistQueueError::Deferred(reason).classify(),
                CheckpointFailure::Deferred(actual) if actual == reason
            ));
            assert!(resolve_checkpoint_error(PersistQueueError::Deferred(reason), false).is_ok());
        }
    }

    #[test]
    fn shutdown_waits_for_transient_delay_but_rejects_permanent_oversize_with_exact_source() {
        for reason in [
            CheckpointDelay::OutstandingOwners,
            CheckpointDelay::QueueFull,
        ] {
            assert!(resolve_checkpoint_error(PersistQueueError::Deferred(reason), true).is_ok());
        }
        let reason = CheckpointDelay::EpochTooLarge {
            count: 257,
            limit: 256,
        };
        assert!(matches!(
            persistence_source(resolve_checkpoint_error(PersistQueueError::Deferred(reason), true)),
            PersistQueueError::Deferred(actual) if actual == reason
        ));
    }

    #[test]
    fn actual_queue_faults_retain_fatal_type_in_both_modes() {
        for shutdown in [false, true] {
            let pos = ChunkPos { x: 3, z: -2 };
            let faults = [
                PersistQueueError::Persist(PersistError::InvalidRecord("invalid record".into())),
                PersistQueueError::Store(StoreError::MissingPlayer),
                PersistQueueError::Closed,
                PersistQueueError::GenerationExhausted,
                PersistQueueError::FinalSaveFenceMismatch,
                PersistQueueError::MissingChunkOverlay(pos),
            ];
            for fault in faults {
                let expected = std::mem::discriminant(&fault);
                let CheckpointFailure::Fatal(source) = fault.classify() else {
                    panic!("real queue error must classify fatal");
                };
                assert_eq!(std::mem::discriminant(&source), expected);
                let retained = persistence_source(resolve_checkpoint_error(source, shutdown));
                assert_eq!(std::mem::discriminant(&retained), expected);
                match retained {
                    PersistQueueError::Persist(PersistError::InvalidRecord(reason)) => {
                        assert_eq!(reason, "invalid record");
                    }
                    PersistQueueError::Store(StoreError::MissingPlayer)
                    | PersistQueueError::Closed
                    | PersistQueueError::GenerationExhausted
                    | PersistQueueError::FinalSaveFenceMismatch => {}
                    PersistQueueError::MissingChunkOverlay(actual) => assert_eq!(actual, pos),
                    other => panic!("unexpected retained source: {other:?}"),
                }
            }
        }
    }
}
