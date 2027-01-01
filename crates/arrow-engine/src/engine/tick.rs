//! Nonblocking lifecycle and persistence phase inputs. No successful tick
//! report is produced here; the full actual phase runner is separate.

use crate::config::EngineConfig;
use crate::features::drops::{run_drop_tick, DropTickInterruption, DropTickReport};
use crate::flow::CommitExecutor;
use crate::publish::{RecipientRead, PublishSink};
use crate::official::OfficialData;

use super::ingress::ConnectionLifecycle;
use super::packets::EventFreeHooks;
use super::persistence::PersistenceQueue;
use super::EngineState;

// W9's caller keeps the same interface; actual lifecycle ownership lives next
// to connection identity, rather than adding another tick-owned state map.
pub(super) use super::connections::{CompletionDisposition, drain_lifecycle, drain_persistence_completions};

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
    DropPhaseObservations { report, unexpected_event: hooks.into_fault() }
}

// The engine invokes these exact phase owners in TickScheduler order. A
// failure is propagated, not converted into a successful empty tick report.
use arrow_game::change::{PublishHint, RejectCode, ResyncHint};
use arrow_game::types::{BlockPos, BlockRead, ChunkPos, ConnGen, PlayerId};
use crate::features::{flight::publish_current_abilities, movement::{MovementPublishError, publish_committed_movement}};
use crate::flow::{FlowOutcome, FlowRunner, NeighborDelivery, PostCommitSink, PublicationOrigin};
use crate::net::InboxMetrics;
use crate::publish::{PublishError, PublishReport, Recipient, VISIBILITY_RADIUS};
use crate::state::world::SpatialId;
use arrow_protocol::ProtocolError;
use crate::tick::{BacklogDepths, MemoryTelemetry, ThreadCpuSpan, ThreadTelemetry, TickHooks, TickPhase, TickPhaseError, TickPhaseHook, TickTelemetry, TrafficCounters, WorkCounters, WorkWaitTelemetry};
use super::delivery::{chunk_of, inventory_content, within_view};
use super::{ArrowEngine, EngineFault};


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
        let result = self.connections.retain_publication(report, self.config.network.critical_cap);
        if result.indeterminate_frames > 0 {
            // Delivery owner already closed the exact affected connections.
            tracing::warn!(frames = result.indeterminate_frames, "isolated publication progress");
        }
        Ok(())
    }

    fn drops(&mut self) -> Result<(), EngineFault> {
        let observations = {
            let (read, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            run_drop_phase(&mut self.state, &mut self.post_commit, &self.official,
                &mut self.persistence, &read, &mut sink)
        };
        if let Some(fault) = observations.unexpected_event { return Err(EngineFault::InvariantFault(fault)); }
        self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(observations.report.skipped_invalid_drops);
        for (key, error) in &observations.report.invalid_drop_errors {
            tracing::warn!(?key, ?error, "isolated invalid drop wire conversion");
        }
        for report in observations.report.pickup_publications { self.retain_report(report.map_err(|e| EngineFault::InvariantFault(e.to_string()))?)?; }
        for (recipient, error) in observations.report.pickup_recipient_faults {
            let _ = self.connections.isolate_publication::<(), _>(recipient, Err(error));
        }
        if let Some(error) = observations.report.interrupted {
            match &error {
                DropTickInterruption::Flow(outcome) => match outcome.as_ref() {
                    FlowOutcome::Indeterminate(ticket)
                        if self.post_commit.isolated_plan(ticket.id()).is_some() =>
                    {
                        self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(1);
                        tracing::warn!(?ticket, "isolated uncertain drop footprint");
                    }
                    FlowOutcome::Rejected(reject)
                        if reject.code == RejectCode::IsolatedFootprint =>
                    {
                        self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(1);
                    }
                    _ => return Err(EngineFault::InvariantFault(format!("drop phase interrupted: {error:?}"))),
                },
                _ => return Err(EngineFault::InvariantFault(format!("drop phase interrupted: {error:?}"))),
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
        self.player_visibility.reconcile(&self.config, &self.official, &self.state, &mut self.connections, self.inbox.metrics_mut())
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        let isolated = self.drop_visibility.reconcile(&self.config, &self.official, &self.state, &mut self.connections, self.inbox.metrics_mut())
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(isolated.len() as u64);
        for entity in isolated { tracing::warn!(?entity, "isolated invalid drop visibility"); }
        Ok(())
    }

    pub(super) fn publish_player_wire(&mut self) -> Result<(), EngineFault> {
        self.player_wire.reconcile(&self.config, &self.state, &mut self.connections, self.inbox.metrics_mut())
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
            if self.post_commit.is_footprint_isolated(plan.footprint()) { continue; }
            let mut hooks = EventFreeHooks::default();
            let result = {
                let mut executor = CommitExecutor::new_with_official(&mut self.state.world, &mut self.state.players,
                    &mut self.state.entities, &mut self.state.shared, &mut self.post_commit, &self.official);
                FlowRunner::run(&mut executor, Ok(plan), &mut hooks)
            };
            if let Some(fault) = hooks.into_fault() { return Err(EngineFault::InvariantFault(fault)); }
            match &result {
                FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_) => {}
                FlowOutcome::Indeterminate(ticket) if self.post_commit.isolated_plan(ticket.id()).is_some() => {
                    self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(1);
                }
                FlowOutcome::Rejected(reject) if reject.code == RejectCode::StalePrecondition
                    || reject.code == RejectCode::IsolatedFootprint => {}
                _ => return Err(EngineFault::InvariantFault(format!("effect tick not applied: {result:?}"))),
            }
        }
        self.publish_player_wire()
    }

    pub(super) fn advance_world_wire(&mut self) -> Result<(u64, u64), EngineFault> {
        let completed = self.world_bakes.poll(&mut self.state.world, &mut self.initial_chunks)
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        self.connections.chunk_encode_isolations = self.connections.chunk_encode_isolations
            .saturating_add(self.initial_chunks.take_startup_isolations())
            .saturating_add(completed.isolated_chunks.len() as u64);
        self.connections.publish_current_chunks(
            &self.config, &self.state, &self.initial_chunks, self.inbox.metrics_mut(), &completed.updated,
        ).map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        if !self.world_bakes.pending() {
            self.world_bakes.request(&self.official, &mut self.state.world, &self.initial_chunks,
                self.config.network.compression_threshold).map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
        }
        Ok((completed.updated.len() as u64, completed.completed_lighting))
    }
}

/// Dispatch receipt-derived work against the current authoritative owners.
/// Boolean acceptance means actual downstream ownership (including retained
/// bounded FIFO); no absence is silently converted into a saved player.
struct ReceiptSink<'a> {
    config: &'a EngineConfig,
    official: &'a OfficialData,
    state: &'a mut EngineState,
    connections: &'a mut ConnectionLifecycle,
    persistence: &'a mut PersistenceQueue,
    drop_visibility: &'a mut super::delivery::DropVisibility,
    metrics: &'a mut InboxMetrics,
    fault: Option<EngineFault>,
}

// A narrowed view of the actual directory recipient, used only after a
// grouped pre-encode failure. It never substitutes a different generation.
struct MovementRecipient(Recipient);

impl RecipientRead for MovementRecipient {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        (self.0.player == player).then_some(self.0)
    }
}

impl ReceiptSink<'_> {
    fn retain(&mut self, report: PublishReport) -> Result<(), EngineFault> {
        let observed = self.connections.retain_publication(report, self.config.network.critical_cap);
        if observed.indeterminate_frames != 0 {
            tracing::warn!(frames = observed.indeterminate_frames, "receipt publication connection isolated");
        }
        Ok(())
    }

    fn publication(
        &mut self, origin: PublicationOrigin, generation: Option<ConnGen>, hint: &PublishHint,
    ) -> Result<(), EngineFault> {
        use crate::publish::{publish_inventory_content, publish_block_update};
        use crate::features::inventory::{publish_current_cursor, publish_current_held_slot};
        use arrow_protocol::packets::play::BlockUpdate;
        match hint {
            PublishHint::Resync(ResyncHint::PlayerInventory(player)) => {
                let Some(record) = self.state.players.get(*player) else { return Ok(()); };
                if generation != Some(record.conn_gen()) { return Ok(()); }
                let generation = record.conn_gen();
                if super::delivery::container::publish_active_menu_resync_for_owners(
                    self.config, self.official, self.state, self.connections, self.metrics, *player, generation,
                )? { return Ok(()); }
                let Some(recipient) = self.connections.read_directory().recipient(*player) else { return Ok(()); };
                let content = inventory_content(record, self.official);
                let Some(content) = self.connections.isolate_publication(recipient, content) else { return Ok(()); };
                let report = {
                    let (_, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_inventory_content(&mut sink, &[recipient], &content)
                };
                let Some(report) = self.connections.isolate_publication(recipient, report) else { return Ok(()); };
                self.retain(report)?;
                let report = {
                    let (_, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_current_held_slot(&self.state.players, *player, generation, recipient, &mut sink)
                };
                let Some(report) = self.connections.isolate_publication(recipient, report) else { return Ok(()); };
                self.retain(report)?;
                let report = {
                    let (_, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_current_cursor(&self.state.players, *player, generation, recipient, self.official, &mut sink)
                };
                if let Some(report) = self.connections.isolate_publication(recipient, report) { self.retain(report)?; }
                Ok(())
            }
            PublishHint::Resync(ResyncHint::PlayerPosition(player)) => {
                let Some(record) = self.state.players.get(*player) else { return Ok(()); };
                if generation != Some(record.conn_gen()) { return Ok(()); }
                match origin {
                    PublicationOrigin::Rejected => {
                        if let Some(recipient) = self.connections.read_directory().recipient(*player) {
                            let result = self.connections.correct_player_position(*player, record.conn_gen(), self.state, self.metrics,
                                self.config.network.critical_cap);
                            let _ = self.connections.isolate_publication(recipient, result);
                        }
                        Ok(())
                    }
                    PublicationOrigin::Committed => {
                        let report = {
                            let (read, mut sink) = self.connections.publish_owners(self.metrics);
                            publish_committed_movement(*player, record.conn_gen(), record, self.state.world.spatial(), &read, &mut sink)
                        };
                        match report {
                            Ok(report) => self.retain(report),
                            Err(MovementPublishError::Publish(PublishError::Protocol(
                                ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                            ))) => {
                                // Grouped framing fails before any enqueue. Reuse the
                                // production movement publisher for each actual observer
                                // only on this exceptional path, with no frame replay.
                                let query = self.state.world.spatial().query_radius(record.position(), VISIBILITY_RADIUS)
                                    .map_err(|error| EngineFault::InvariantFault(format!("{error:?}")))?;
                                for entry in query.entries {
                                    let SpatialId::Player(observer) = entry.id else { continue; };
                                    if observer == *player { continue; }
                                    let Some(recipient) = self.connections.read_directory().recipient(observer) else { continue; };
                                    let result = {
                                        let record = self.state.players.get(*player).ok_or_else(|| {
                                            EngineFault::InvariantFault("movement subject missing from owner".into())
                                        })?;
                                        let (_, mut sink) = self.connections.publish_owners(self.metrics);
                                        publish_committed_movement(*player, record.conn_gen(), record, self.state.world.spatial(),
                                            &MovementRecipient(recipient), &mut sink)
                                    };
                                    match result {
                                        Ok(report) => self.retain(report)?,
                                        Err(error @ MovementPublishError::Publish(PublishError::Protocol(
                                            ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                                        ))) => {
                                            let _ = self.connections.isolate_publication::<(), _>(recipient, Err(error));
                                        }
                                        Err(error) => return Err(EngineFault::InvariantFault(format!("{error:?}"))),
                                    }
                                }
                                Ok(())
                            }
                            // Invalid authoritative pose/ID, spatial lookup or
                            // recipient owner contract failures are not wire isolation.
                            Err(error) => Err(EngineFault::InvariantFault(format!("{error:?}"))),
                        }
                    }
                }
            }
            PublishHint::Resync(ResyncHint::PlayerAbilities(player)) => {
                let Some(record) = self.state.players.get(*player) else { return Ok(()); };
                if generation != Some(record.conn_gen()) { return Ok(()); }
                let Some(recipient) = self.connections.read_directory().recipient(*player) else { return Ok(()); };
                let report = {
                    let (_, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_current_abilities(*player, record.conn_gen(), record, recipient, &mut sink)
                };
                if let Some(report) = self.connections.isolate_publication(recipient, report) { self.retain(report)?; }
                Ok(())
            }
            PublishHint::Resync(ResyncHint::Block(pos)) => {
                let Some(state) = self.state.world.block_state(*pos) else {
                    self.connections.unloaded_block_hints_discarded = self.connections.unloaded_block_hints_discarded.saturating_add(1);
                    return Ok(());
                };
                let mut recipients = Vec::new();
                let query = self.state.world.spatial().query_chunk_square(pos.chunk_pos(), self.config.view_distance);
                for entry in query.entries {
                    let SpatialId::Player(id) = entry.id else { continue; };
                    let player = self.state.players.get(id).ok_or_else(|| EngineFault::InvariantFault("block resync spatial player missing from owner".into()))?;
                    if within_view(chunk_of(player.position()).map_err(|e| EngineFault::InvariantFault(e.to_string()))?, pos.chunk_pos(), self.config.view_distance)
                        && let Some(recipient) = self.connections.read_directory().recipient(id)
                        && self.connections.block_corrections.get(&(id, recipient.conn_gen, *pos)) != Some(&state)
                    {
                        recipients.push(recipient);
                    }
                }
                let packet = BlockUpdate {
                    pos: arrow_protocol::BlockPos { x: pos.x, y: pos.y, z: pos.z },
                    block_state_id: i32::try_from(state.0).map_err(|_| EngineFault::InvariantFault("block state outside i32".into()))?,
                };
                let report = {
                    let (_, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_block_update(&mut sink, &recipients, &packet)
                };
                match report {
                    Ok(report) => self.retain(report),
                    // Grouped publication pre-encodes every profile before
                    // enqueueing. Only a framing failure can be retried per
                    // exact recipient here, without replaying any frame.
                    Err(PublishError::Protocol(ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. })) => {
                        for recipient in recipients {
                            let result = {
                                let (_, mut sink) = self.connections.publish_owners(self.metrics);
                                publish_block_update(&mut sink, &[recipient], &packet)
                            };
                            match result {
                                Err(error @ PublishError::Protocol(ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. })) => {
                                    let _ = self.connections.isolate_publication::<(), _>(recipient, Err(error));
                                }
                                Ok(report) => self.retain(report)?,
                                Err(error) => return Err(EngineFault::InvariantFault(error.to_string())),
                            }
                        }
                        Ok(())
                    }
                    Err(error) => Err(EngineFault::InvariantFault(error.to_string())),
                }
            }
            PublishHint::Entity(entity) => {
                self.persistence.mark_drops_dirty();
                if let Err(error) = self.drop_visibility.entity_change(*entity, &mut super::delivery::DropWireOwners {
                    config: self.config, official: self.official, state: self.state,
                    connections: self.connections, metrics: self.metrics,
                }) {
                    self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(1);
                    tracing::warn!(?entity, %error, "isolated drop receipt projection");
                }
                Ok(())
            }
            PublishHint::Chunk(chunk) => {
                // Actual spawn hint from the sealed receipt. Regional item
                // visibility has been reconciled; aggregate drops need saving.
                if self.state.world.chunk(*chunk).is_none() {
                    self.connections.unloaded_chunk_hints_discarded = self.connections.unloaded_chunk_hints_discarded.saturating_add(1);
                    tracing::warn!(?chunk, "discarded unloaded chunk publication hint");
                    return Ok(());
                }
                self.persistence.mark_drops_dirty();
                Ok(())
            }
            PublishHint::Resync(ResyncHint::Batch(_)) => Err(EngineFault::InvariantFault("unflattened resync hint".into())),
        }
    }

    fn fail(&mut self, message: EngineFault) {
        self.fault.get_or_insert(message);
    }
}

impl PostCommitSink for ReceiptSink<'_> {
    fn neighbor(&mut self, _pos: BlockPos) -> NeighborDelivery {
        // N2 does not execute block physics. W2's explicit no-rule disposal
        // is not counted as a completed neighbor update.
        NeighborDelivery::DiscardedNoRule
    }

    fn mark_chunk_dirty(&mut self, chunk: ChunkPos) -> bool {
        if self.state.world.chunk(chunk).is_none() {
            self.fail(EngineFault::InvariantFault("dirty loaded chunk owner unavailable".into()));
            return false;
        }
        // W2 dispatcher supplies only actual terrain mutation chunks.
        // Coalesce the key now; clone its cumulative overlay at autosave.
        self.persistence.mark_chunk_dirty(chunk);
        true
    }

    fn mark_player_dirty(&mut self, player: PlayerId) -> bool {
        match self.persistence.mark_player_dirty(&mut self.state.players, player) {
            Ok(accepted) => accepted,
            Err(error) => { self.fail(EngineFault::InvariantFault(error.to_string())); false }
        }
    }

    fn publish_current(&mut self, origin: PublicationOrigin, generation: Option<ConnGen>, hint: &PublishHint) -> bool {
        match self.publication(origin, generation, hint) {
            Ok(()) => true,
            Err(error) => { self.fail(error); false }
        }
    }
}

impl ArrowEngine {
    pub(super) fn dispatch_receipts(&mut self) -> Result<usize, EngineFault> {
        let mut sink = ReceiptSink {
            config: &self.config, official: &self.official, state: &mut self.state,
            connections: &mut self.connections, persistence: &mut self.persistence,
            drop_visibility: &mut self.drop_visibility,
            metrics: self.inbox.metrics_mut(), fault: None,
        };
        let report = self.post_commit.dispatch(&mut sink, self.config.runtime.neighbor_dispatch_budget);
        sink.connections.block_corrections.clear();
        if let Some(error) = sink.fault { return Err(error); }
        if !report.uncertain_neighbors.is_empty() { return Err(EngineFault::InvariantFault("neighbor delivery indeterminate".into())); }
        Ok(report.discarded_neighbors)
    }

    pub(super) fn persist_dispatch(&mut self, tick: u64, shutdown: bool) -> Result<(), EngineFault> {
        self.persistence.flush_periodic(&mut self.state, &self.connections.ids, &self.post_commit, tick, shutdown)
            .map_err(|error| EngineFault::InvariantFault(error.to_string()))
    }

    fn publication_flush(&mut self) -> Result<(), EngineFault> {
        let observed = self.connections.flush_publication(self.inbox.metrics_mut());
        if observed.indeterminate_frames > 0 {
            tracing::warn!(frames = observed.indeterminate_frames, "publication retry connection isolated");
        }
        self.connections.flush_mining_acks(self.inbox.metrics_mut(), self.config.network.critical_cap).map_err(|error| EngineFault::InvariantFault(error.to_string()))?;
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
                    self.engine.tick_containers()?;
                    (self.encodes, self.lighting) = self.engine.advance_world_wire()?;
                    self.engine.reconcile_visibility()?;
                    self.neighbors = self.engine.dispatch_receipts()?;
                    tracing::trace!(discarded_no_rule = self.neighbors, "actual neighbor dispositions");
                }
                TickPhase::PersistDispatch => self.engine.persist_dispatch(self.tick, false)?,
                TickPhase::PublishFlush => self.engine.publication_flush()?,
                TickPhase::MetricsFinalize => {
                    self.engine.net.collect_overflow_metrics(self.engine.inbox.metrics_mut());
                }
            }
            self.engine.ensure_reservation_ledger()
        })();
        let cpu_us = cpu_span.elapsed().and_then(|duration| u64::try_from(duration.as_nanos().div_ceil(1_000)).ok());
        result.map_err(|e| TickPhaseError::new(phase, e.to_string()))?;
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
        let interval_elapsed_us = now.checked_duration_since(previous)
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos().div_ceil(1_000).max(1)).ok());
        // Configured non-overlapping lanes: dedicated tick owner, actual
        // alive persistence worker, supplied Tokio runtime and actual
        // dedicated world-wire Rayon pool. Not busy time or process RSS.
        // For legacy/direct callers topology is unproven and remains None.
        let threads = engine.runtime_worker_lanes.and_then(|lanes| {
            let active_threads = lanes.checked_add(1)?
                .checked_add(u32::from(engine.persistence.is_worker_alive()))?
                .checked_add(engine.world_bakes.worker_thread_count())?;
            Some(ThreadTelemetry { active_threads, interval_elapsed_us: interval_elapsed_us? })
        });
        let inbox = engine.inbox.metrics();
        let persist = engine.persistence.metrics();
        let snapshot = engine.sdk.snapshot_metrics();
        let world = engine.state.world.metrics();
        let wait = engine.inbox.wait_us_summary();
        let pending_inputs = engine.inputs.len().checked_add(engine.inbox.pending_packets())
            .and_then(|count| engine.connections.endpoints.values().try_fold(count, |sum, io|
                sum.checked_add(io.pending_packets())))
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
                completed_reservations: (reservations != u64::MAX).then(|| reservations.checked_sub(self.before_completed_reservations)).flatten(),
                spawned_entities: (spawned != u64::MAX).then(|| spawned.checked_sub(self.before_spawned_entities)).flatten(),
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
                pending_saves: persist.pending_saves.checked_add(engine.persistence.pending_save_commands())
                    .and_then(|count| u64::try_from(count).ok()),
                pending_light_jobs: u64::try_from(world.pending_light_jobs).ok(),
                // R506: registered Encode-kind tickets only; the combined
                // Lighting + wire-bake queue is not measured by this gauge.
                pending_chunk_encodes: u64::try_from(world.pending_chunk_encodes).ok(),
                pending_snapshot_jobs: u64::try_from(engine.sdk.pending_snapshots()).ok(),
                unsaved_changes: (dirty != usize::MAX).then(|| engine.post_commit.pending_dirty_players()
                    .checked_add(engine.post_commit.pending_dirty_chunks())?.checked_add(dirty))
                    .flatten().and_then(|count| u64::try_from(count).ok()),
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
                snapshot_bytes: world.snapshot_retained_bytes.checked_add(engine.sdk.retained_snapshot_bytes())
                    .and_then(|bytes| u64::try_from(bytes).ok()),
                stale_arc_bytes: u64::try_from(world.stale_arc_bytes).ok(),
                unsaved_bytes: (unsaved != usize::MAX).then(|| u64::try_from(unsaved).ok()).flatten(),
            },
            traffic: TrafficCounters {
                dropped_inputs: Some((self.dropped as u64).saturating_add(engine.connections.closed_input_packets.saturating_sub(self.before_closed_inputs))),
                deferred_inputs: Some(inbox.deferred_count.saturating_sub(self.before_inbox.deferred_count)),
                rejected_inputs: Some(inbox.rejected_count.saturating_sub(self.before_inbox.rejected_count)),
                dropped_visual_frames: Some(inbox.visual_drops.saturating_sub(self.before_inbox.visual_drops)),
                critical_overflows: Some(inbox.critical_overflows.saturating_sub(self.before_inbox.critical_overflows)),
                snapshot_overflows: Some(snapshot.overflow_failures.saturating_sub(self.before_snapshot.overflow_failures)),
                abnormal_disconnects: Some(engine.connections.abnormal_disconnects.saturating_sub(self.before_abnormal_disconnects)),
            },
            threads,
        }
    }
}
