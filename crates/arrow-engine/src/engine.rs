//! Single-owner server assembly. Internal modules own startup, connection and
//! persistence orchestration; rules remain in the feature and game owners.

mod connections;
mod container_tick;
mod delivery;
#[cfg(test)]
mod derived_data_tests;
mod fault;
mod ingress;
mod packets;
mod persistence;
mod sdk;
#[cfg(test)]
mod session_lease_tests;
mod startup;
#[cfg(test)]
mod tests;
mod tick;
mod world_wire;

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arrow_game::types::BlockRead;
use arrow_sdk::HostCommandBatch;
use arrow_sdk::abi::{EncodeError, WorldRef};
use thiserror::Error;

use crate::config::EngineConfig;
use crate::features::command::CommandMetadata;
use crate::features::mining::MiningTables;
use crate::flow::PostCommitDispatcher;
use crate::net::{ConnId, InboundPacket, InboxScheduler, NetHandle, TcpServerListener};
use crate::official::OfficialData;
use crate::sdk::SdkHost;
use crate::state::entity::EntityStore;
use crate::state::player::PlayerStore;
use crate::state::shared::SharedStore;
use crate::state::world::WorldState;
use crate::tick::TickScheduler;

use connections::{PlayerStateWire, PlayerVisibility};
use delivery::DropVisibility;
pub use fault::EngineFault;
use ingress::ConnectionLifecycle;
pub use persistence::CheckpointStats;
use persistence::PersistenceQueue;
use startup::{PreparedRuntime, RestoredStartupWorld, StartupError};
use world_wire::{InitialChunkFrames, WorldWireQueue};

const PRIMARY_WORLD: &str = "minecraft:overworld";

/// Stable live registry identity, distinct from the protocol's dimension
/// registry and the persistent path key. The primary N2 world has ID zero.
#[derive(Debug)]
pub struct WorldRegistry {
    worlds: BTreeMap<String, (u32, NonZeroU64)>,
}

impl WorldRegistry {
    fn register_primary(world: &WorldState) -> Result<Self, StartupError> {
        let generation = world
            .world_incarnation()
            .ok_or(StartupError::UnregisteredWorld)?;
        let worlds = BTreeMap::from([(PRIMARY_WORLD.to_owned(), (0, generation))]);
        Ok(Self { worlds })
    }

    /// Resolve only an actual registered world. No identity is derived from a
    /// wire dimension index, a name hash or a world mutation revision.
    pub fn world_ref(&self, dimension: &str) -> Result<Option<WorldRef>, EncodeError> {
        self.worlds
            .get(dimension)
            .map(|&(id, generation)| WorldRef::new(id, generation.get()))
            .transpose()
    }
}

/// The actual four single-thread state owners. No competing player, entity,
/// world or shared maps are constructed in the orchestration layer.
struct EngineState {
    world: WorldState,
    players: PlayerStore,
    entities: EntityStore,
    shared: SharedStore,
}

#[derive(Debug, Error)]
#[error("engine startup: {0}")]
pub struct EngineBootError(String);

impl From<StartupError> for EngineBootError {
    fn from(error: StartupError) -> Self {
        Self(error.to_string())
    }
}

/// Actual single-owner server resources. Binding a socket is not wire
/// readiness: the listener is not yet running, and pending startup plugin
/// commands still require the real lifecycle/transaction dispatcher.
pub struct ArrowEngine {
    config: EngineConfig,
    official: Arc<OfficialData>,
    mining_tables: MiningTables,
    command_metadata: CommandMetadata,
    action_sequences: packets::ActionSequences,
    state: EngineState,
    registry: WorldRegistry,
    initial_chunks: InitialChunkFrames,
    persistence: PersistenceQueue,
    sdk: SdkHost,
    startup_sdk_batches: Vec<HostCommandBatch>,
    listener: Option<TcpServerListener>,
    bound_addr: SocketAddr,
    net: NetHandle,
    inbox: InboxScheduler,
    scheduler: Option<TickScheduler>,
    post_commit: PostCommitDispatcher,
    connections: ConnectionLifecycle,
    next_tick: u64,
    inputs: VecDeque<(ConnId, InboundPacket)>,
    world_bakes: WorldWireQueue,
    drop_visibility: DropVisibility,
    player_visibility: PlayerVisibility,
    player_wire: PlayerStateWire,
    sdk_command_overflows: u64,
    sdk_callback_faults: u64,
    unsupported_sdk_commands: u64,
    failed_tick: bool,
    // Known only for the explicit separately spawned OS tick owner. A
    // legacy/direct async caller may itself be a Tokio worker lane.
    runtime_worker_lanes: Option<u32>,
    last_telemetry_boundary: Instant,
}

impl ArrowEngine {
    /// Load official data once, restore the actual durable state and SDK
    /// startup owners, then bind the real transport. This does not publish a
    /// ready event or start admitting sockets/ticks.
    pub async fn boot(config: EngineConfig) -> Result<Self, EngineBootError> {
        let PreparedRuntime {
            config,
            official,
            mining_tables,
            command_metadata,
            restored,
            initial_chunks,
            world_bakes,
            mut persist,
            sdk,
            startup_sdk_batches,
            configuration_packets,
            listener_config,
            inbox_config,
        } = startup::prepare_runtime(config).await?;

        let (listener, net) = match TcpServerListener::bind_with_outbound_budget(
            config.bind_addr,
            listener_config,
            configuration_packets,
            config.network.max_outbound_bytes,
        )
        .await
        {
            Ok(bound) => bound,
            Err(error) => {
                let deadline = Duration::from_millis(config.runtime.stop_timeout_ms);
                return Err(startup::abort_prepared_start(
                    StartupError::Listener(error),
                    Some(sdk),
                    &mut persist,
                    deadline,
                )
                .into());
            }
        };

        let bound_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(error) => {
                return Err(startup::abort_prepared_start(
                    StartupError::Listener(error),
                    Some(sdk),
                    &mut persist,
                    Duration::from_millis(config.runtime.stop_timeout_ms),
                )
                .into());
            }
        };
        let RestoredStartupWorld {
            state,
            registry,
            storage_key,
            chunk_save_generations,
            drop_save_generation,
            admission_ids,
        } = restored;
        let persistence = PersistenceQueue::new(
            persist,
            storage_key,
            chunk_save_generations,
            drop_save_generation,
            config.runtime.persist_cap,
        );
        let inbox = InboxScheduler::new(inbox_config);
        let scheduler = TickScheduler::new(config.runtime.tick_history_capacity);
        let post_commit = PostCommitDispatcher::new(config.runtime.neighbor_cap);
        let mut drop_visibility = DropVisibility::default();
        drop_visibility.sync_live_identities(&state.entities);
        Ok(Self {
            config,
            official,
            mining_tables,
            command_metadata,
            action_sequences: packets::ActionSequences::default(),
            state,
            registry,
            initial_chunks,
            persistence,
            sdk,
            startup_sdk_batches,
            listener: Some(listener),
            bound_addr,
            net,
            inbox,
            scheduler: Some(scheduler),
            post_commit,
            connections: ConnectionLifecycle::new(admission_ids),
            next_tick: 1,
            inputs: VecDeque::new(),
            world_bakes,
            drop_visibility,
            player_visibility: PlayerVisibility::default(),
            player_wire: PlayerStateWire::default(),
            sdk_command_overflows: 0,
            sdk_callback_faults: 0,
            unsupported_sdk_commands: 0,
            failed_tick: false,
            runtime_worker_lanes: None,
            last_telemetry_boundary: Instant::now(),
        })
    }

    /// Real kernel-assigned bound address, not evidence of running admission
    /// or completed protocol configuration. Readiness belongs to the actual
    /// lifecycle runner only.
    pub fn bound_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.bound_addr)
    }

    /// The registered live-world identity is distinct from the wire registry.
    pub fn world_ref(&self, dimension: &str) -> Result<Option<WorldRef>, EncodeError> {
        self.registry.world_ref(dimension)
    }

    pub fn world_be_gen_high_water(&self) -> u64 {
        self.state.world.be_gen_high_water()
    }
    pub fn world_block_state(
        &self,
        pos: arrow_game::types::BlockPos,
    ) -> Option<arrow_game::types::BlockStateId> {
        self.state.world.block_state(pos)
    }
    pub fn world_block_entity(
        &self,
        pos: arrow_game::types::BlockPos,
    ) -> Option<&crate::state::world::BlockEntityData> {
        self.state.world.block_entity(pos)
    }
    pub fn persistence_arw_only(&self) -> bool {
        self.persistence.arw_only()
    }
}

pub type EngineRunError = EngineFault;
/// The dedicated observer API retains the exact existing run-error authority.
pub type EngineError = EngineRunError;

/// Actual drain result, not an asserted or synthetic zero-overflow receipt.
#[derive(Debug)]
pub struct EngineStopReport {
    pub persistence: crate::persist::ShutdownReport,
    pub critical_overflows: u64,
    pub snapshot_overflows: u64,
    pub sdk_command_overflows: u64,
    pub sdk_callback_faults: u64,
    pub closed_unsent_frames: usize,
}

/// Actual observations from the same dedicated tick owner and shutdown.
#[derive(Debug)]
pub struct DedicatedRunReport {
    pub tick_thread_name: String,
    pub summary: Option<crate::tick::TickSummaryReport>,
    pub last_tick: Option<crate::tick::TickReport>,
    /// Saves acknowledged while ticking. Saves completed by the shutdown
    /// drain are not included; those are in `stop.persistence.events`.
    pub checkpoints: CheckpointStats,
    pub stop: EngineStopReport,
}

impl ArrowEngine {
    pub fn step_one_tick(&mut self) -> Result<crate::tick::TickReport, EngineRunError> {
        if self.failed_tick {
            return Err(EngineFault::InvariantFault(
                "prior tick failed; no replay".into(),
            ));
        }
        if let Err(error) = self.execute_startup_batches() {
            self.failed_tick = true;
            return Err(error);
        }
        let tick = self.next_tick;
        let next = tick
            .checked_add(1)
            .ok_or_else(|| EngineFault::InvariantFault("tick index exhausted".into()))?;
        self.state.world.begin_tick();
        let mut scheduler = self
            .scheduler
            .take()
            .ok_or_else(|| EngineFault::InvariantFault("tick scheduler unavailable".into()))?;
        let before_inbox = self.inbox.metrics().clone();
        let before_persist = self.persistence.metrics();
        let before_snapshot = self.sdk.snapshot_metrics();
        let before_closed_inputs = self.connections.closed_input_packets;
        let before_abnormal_disconnects = self.connections.abnormal_disconnects;
        let before_completed_reservations = self.post_commit.completed_reservation_slots();
        let before_spawned_entities = self.state.entities.spawned_entities_total();
        let mut phases = tick::RuntimePhases {
            engine: self,
            tick,
            dropped: 0,
            processed: 0,
            neighbors: 0,
            encodes: 0,
            lighting: 0,
            before_inbox,
            before_persist,
            before_snapshot,
            before_closed_inputs,
            before_abnormal_disconnects,
            before_completed_reservations,
            before_spawned_entities,
            world_substeps: None,
            failure: None,
        };
        let report = scheduler.run_tick(tick, &mut phases);
        let failure = phases.failure.take();
        self.scheduler = Some(scheduler);
        let report = report.map_err(|error| {
            self.failed_tick = true;
            failure.unwrap_or_else(|| EngineFault::InvariantFault(error.to_string()))
        })?;
        self.next_tick = next;
        Ok(report)
    }

    pub fn tick_metrics(&self) -> Option<&crate::tick::TickMetrics> {
        self.scheduler.as_ref().map(TickScheduler::metrics)
    }
}

impl ArrowEngine {
    /// Actual listener task and 20 Hz paced owner. Readiness is printed only
    /// after successful startup and a complete real tick, with the kernel
    /// assigned bind address. A failing phase never emits a successful stop.
    pub async fn run_until_signal(mut self) -> Result<(), EngineRunError> {
        let listener = self
            .listener
            .take()
            .ok_or_else(|| EngineFault::InvariantFault("listener already started".into()))?;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let mut network = tokio::spawn(listener.run(stop_rx));
        let mut cadence = tokio::time::interval(Duration::from_millis(50));
        cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ready = false;
        let mut network_joined = false;
        let signal = shutdown_signal();
        tokio::pin!(signal);
        let result = loop {
            tokio::select! {
                result = &mut signal => break result,
                joined = &mut network => {
                    network_joined = true;
                    break Err(EngineFault::InvariantFault(format!("listener stopped early: {joined:?}")));
                }
                _ = cadence.tick() => {
                    match self.step_one_tick() {
                        Ok(_) if !ready => {
                            if network.is_finished() { break Err(EngineFault::InvariantFault("listener stopped before readiness".into())); }
                            println!("ARROW_READY {}", self.bound_addr);
                            ready = true;
                        }
                        Ok(_) => {}
                        Err(error) => break Err(error),
                    }
                }
            }
        };
        let _ = stop_tx.send(());
        let network_result = if network_joined {
            Ok(())
        } else {
            match tokio::time::timeout(
                Duration::from_millis(self.config.runtime.stop_timeout_ms),
                &mut network,
            )
            .await
            {
                Ok(Ok(Ok(()))) => Ok(()),
                other => Err(EngineFault::InvariantFault(format!(
                    "listener shutdown failed: {other:?}"
                ))),
            }
        };
        // The shutdown routine consumes the engine. Capture the recorded
        // tick summary after the last scheduled tick, before draining owners.
        // The summary excludes pacing and shutdown, and is emitted only on
        // the existing successful shutdown path. Missing scheduler is not
        // an observed zero-tick run.
        let tick_metrics = self.tick_metrics().map(|metrics| {
            (
                metrics.tick_count(),
                metrics.duration_quantiles_us(),
                metrics.overrun_count(),
            )
        });
        let report = self.shutdown().await;
        result?;
        network_result?;
        let report = report?;
        let (tick_count, [p50, p95, p99, max], overruns) = tick_metrics.ok_or_else(|| {
            EngineFault::InvariantFault("tick scheduler unavailable at shutdown".into())
        })?;
        println!(
            "ARROW_TICK_METRICS tick_count={tick_count} tick_p50_us={p50} tick_p95_us={p95} tick_p99_us={p99} tick_max_us={max} overruns={overruns}"
        );
        println!(
            "ARROW_STOP pending_saves={} unresolved_failed_saves={} critical_overflows={} sdk_snapshot_overflows={} sdk_command_overflows={} sdk_callback_faults={} closed_unsent_frames={} written={}",
            report.persistence.metrics.pending_saves,
            report.persistence.metrics.unresolved_failed_saves,
            report.critical_overflows,
            report.snapshot_overflows,
            report.sdk_command_overflows,
            report.sdk_callback_faults,
            report.closed_unsent_frames,
            report.persistence.metrics.written
        );
        Ok(())
    }
}

impl ArrowEngine {
    /// Boot, tick and shut down the owner on one dedicated OS thread.
    pub async fn run_dedicated_until_signal(config: EngineConfig) -> Result<(), EngineRunError> {
        Self::run_dedicated(config, shutdown_signal())
            .await
            .map(|_| ())
    }
    /// Explicit shutdown receiver for embedders; return the observed tick thread name.
    pub async fn run_dedicated_with_shutdown(
        config: EngineConfig,
        shutdown_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<String, EngineRunError> {
        Self::run_dedicated_with_report(config, shutdown_rx)
            .await
            .map(|report| report.tick_thread_name)
    }

    pub async fn run_dedicated_with_report(
        config: EngineConfig,
        shutdown: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<DedicatedRunReport, EngineError> {
        Self::run_dedicated(config, async {
            shutdown.await.map_err(|e| {
                EngineFault::InvariantFault(format!("tick shutdown sender dropped: {e}"))
            })
        })
        .await
    }

    async fn run_dedicated(
        config: EngineConfig,
        shutdown: impl std::future::Future<Output = Result<(), EngineRunError>>,
    ) -> Result<DedicatedRunReport, EngineRunError> {
        let rt = tokio::runtime::Handle::current();
        // R2 boundary: dedicated tick OS thread coordination; no owner crosses this boundary.
        let (tick_stop_tx, tick_stop_rx) = crossbeam_channel::bounded(1);
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        let tick_handle = std::thread::Builder::new()
            .name("arrow-tick".into())
            .spawn(move || {
                let result = Self::dedicated_tick_thread(&rt, config, tick_stop_rx);
                let _ = done_tx.send(());
                result
            })
            .map_err(|e| EngineFault::InvariantFault(format!("tick thread spawn failed: {e}")))?;
        tokio::pin!(shutdown);
        tokio::select! {
            result = &mut shutdown => { let _ = tick_stop_tx.try_send(result); let _ = (&mut done_rx).await; }
            _ = &mut done_rx => {}
        }
        // Wait for owner completion before occupying a blocking-pool thread for the join.
        tokio::task::spawn_blocking(move || tick_handle.join())
            .await
            .map_err(|e| EngineFault::InvariantFault(format!("tick thread join failed: {e}")))?
            .map_err(|_| EngineFault::InvariantFault("tick thread panicked".into()))?
    }
    fn dedicated_tick_thread(
        rt: &tokio::runtime::Handle,
        config: EngineConfig,
        tick_stop_rx: crossbeam_channel::Receiver<Result<(), EngineRunError>>,
    ) -> Result<DedicatedRunReport, EngineRunError> {
        // Native SDK instances are !Send: even boot and final shutdown execute here.
        let mut engine = rt
            .block_on(Self::boot(config))
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        // This owner is a separately spawned OS thread, not a Tokio worker.
        // Its synchronous ticks run outside rt.block_on; retain the actual
        // supplied runtime's worker lanes instead of using try_current().
        engine.runtime_worker_lanes = u32::try_from(rt.metrics().num_workers())
            .ok()
            .filter(|&lanes| lanes != 0);
        let listener = engine
            .listener
            .take()
            .ok_or_else(|| EngineFault::InvariantFault("listener already started".into()))?;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        // R2 boundary: completion (or disconnection on panic) wakes the tick owner promptly.
        let (network_end_tx, network_end_rx) = crossbeam_channel::bounded(1);
        let mut network = rt.spawn(async move {
            let result = listener.run(stop_rx).await;
            let _ = network_end_tx.try_send(());
            result
        });
        let period = Duration::from_millis(50);
        let mut next_tick_at = std::time::Instant::now();
        let mut ready_name = None;
        let mut last_tick = None;
        let mut network_joined = false;
        let result = loop {
            match engine.step_one_tick() {
                Ok(report) => last_tick = Some(report),
                Err(error) => break Err(error),
            }
            if ready_name.is_none() {
                if network.is_finished()
                    || !matches!(
                        network_end_rx.try_recv(),
                        Err(crossbeam_channel::TryRecvError::Empty)
                    )
                {
                    break Err(EngineFault::InvariantFault(
                        "listener stopped before readiness".into(),
                    ));
                }
                ready_name = std::thread::current().name().map(str::to_owned);
                if ready_name.is_none() {
                    break Err(EngineFault::InvariantFault("tick thread unnamed".into()));
                }
                println!("ARROW_READY {}", engine.bound_addr);
            }
            next_tick_at += period;
            let now = std::time::Instant::now();
            if now >= next_tick_at {
                // Advance to the next original cadence boundary without catch-up bursts.
                next_tick_at = now + period
                    - Duration::from_nanos(
                        (now.duration_since(next_tick_at).as_nanos() % period.as_nanos()) as u64,
                    );
            }
            crossbeam_channel::select_biased! {
                recv(network_end_rx) -> _ => {
                    network_joined = true;
                    break Err(EngineFault::InvariantFault(format!("listener stopped early: {:?}", rt.block_on(&mut network))));
                }
                recv(tick_stop_rx) -> stop => break stop.unwrap_or_else(|_| Err(EngineFault::InvariantFault("tick supervisor disconnected".into()))),
                default(next_tick_at.saturating_duration_since(std::time::Instant::now())) => {}
            }
        };
        let _ = stop_tx.send(());
        let network_result = if network_joined {
            Ok(())
        } else {
            match rt.block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(engine.config.runtime.stop_timeout_ms),
                    &mut network,
                )
                .await
            }) {
                Ok(Ok(Ok(()))) => Ok(()),
                other => Err(EngineFault::InvariantFault(format!(
                    "listener shutdown failed: {other:?}"
                ))),
            }
        };
        let tick_metrics = engine.tick_metrics().map(|m| {
            (
                m.tick_count(),
                m.duration_quantiles_us(),
                m.overrun_count(),
                m.export_report(),
            )
        });
        let checkpoints = engine.persistence.checkpoint_stats();
        let report = rt.block_on(engine.shutdown());
        result?;
        network_result?;
        let report = report?;
        let (tick_count, [p50, p95, p99, max], overruns, summary) =
            tick_metrics.ok_or_else(|| {
                EngineFault::InvariantFault("tick scheduler unavailable at shutdown".into())
            })?;
        let name = ready_name
            .ok_or_else(|| EngineFault::InvariantFault("no successful dedicated tick".into()))?;
        println!(
            "ARROW_TICK_METRICS tick_count={tick_count} tick_p50_us={p50} tick_p95_us={p95} tick_p99_us={p99} tick_max_us={max} overruns={overruns}"
        );
        println!(
            "ARROW_STOP pending_saves={} unresolved_failed_saves={} critical_overflows={} sdk_snapshot_overflows={} sdk_command_overflows={} sdk_callback_faults={} closed_unsent_frames={} written={}",
            report.persistence.metrics.pending_saves,
            report.persistence.metrics.unresolved_failed_saves,
            report.critical_overflows,
            report.snapshot_overflows,
            report.sdk_command_overflows,
            report.sdk_callback_faults,
            report.closed_unsent_frames,
            report.persistence.metrics.written
        );
        Ok(DedicatedRunReport {
            tick_thread_name: name,
            summary: Some(summary),
            last_tick,
            checkpoints,
            stop: report,
        })
    }
}
async fn shutdown_signal() -> Result<(), EngineRunError> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.map_err(|e| EngineFault::InvariantFault(e.to_string())),
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c()
        .await
        .map_err(|e| EngineFault::InvariantFault(e.to_string()))
}
