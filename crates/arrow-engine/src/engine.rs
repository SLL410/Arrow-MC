//! Single-owner server assembly. Internal modules own startup, connection and
//! persistence orchestration; rules remain in the feature and game owners.

mod connections;
mod delivery;
mod fault;
mod ingress;
mod packets;
mod persistence;
mod sdk;
mod startup;
mod tick;
#[cfg(test)] mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU64;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use arrow_sdk::abi::{EncodeError, WorldRef};
use arrow_sdk::HostCommandBatch;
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

pub use fault::EngineFault;
use ingress::ConnectionLifecycle;
use persistence::PersistenceQueue;
use startup::{InitialChunkFrames, PreparedRuntime, RestoredStartupWorld, StartupError, WorldWireQueue};
use delivery::DropVisibility;
use connections::{PlayerVisibility, PlayerStateWire};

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
            Err(error) => return Err(startup::abort_prepared_start(StartupError::Listener(error),
                Some(sdk), &mut persist, Duration::from_millis(config.runtime.stop_timeout_ms)).into()),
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
}

pub type EngineRunError = EngineFault;

/// Actual drain result, not an asserted or synthetic zero-overflow receipt.
pub struct EngineStopReport {
    pub persistence: crate::persist::ShutdownReport,
    pub critical_overflows: u64,
    pub snapshot_overflows: u64,
    pub sdk_command_overflows: u64,
    pub sdk_callback_faults: u64,
    pub closed_unsent_frames: usize,
}

impl ArrowEngine {
    pub fn step_one_tick(&mut self) -> Result<crate::tick::TickReport, EngineRunError> {
        if self.failed_tick { return Err(EngineFault::InvariantFault("prior tick failed; no replay".into())); }
        if let Err(error) = self.execute_startup_batches() { self.failed_tick = true; return Err(error); }
        let tick = self.next_tick;
        let next = tick.checked_add(1).ok_or_else(|| EngineFault::InvariantFault("tick index exhausted".into()))?;
        self.state.world.begin_tick();
        let mut scheduler = self.scheduler.take().ok_or_else(|| EngineFault::InvariantFault("tick scheduler unavailable".into()))?;
        let before_inbox = self.inbox.metrics().clone();
        let before_persist = self.persistence.metrics();
        let before_snapshot = self.sdk.snapshot_metrics();
        let before_closed_inputs = self.connections.closed_input_packets;
        let before_abnormal_disconnects = self.connections.abnormal_disconnects;
        let mut phases = tick::RuntimePhases {
            engine: self, tick, dropped: 0, processed: 0, neighbors: 0, encodes: 0, lighting: 0,
            before_inbox, before_persist, before_snapshot, before_closed_inputs, before_abnormal_disconnects,
        };
        let report = scheduler.run_tick(tick, &mut phases);
        self.scheduler = Some(scheduler);
        let report = report.map_err(|e| { self.failed_tick = true; EngineFault::InvariantFault(e.to_string()) })?;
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
        let listener = self.listener.take().ok_or_else(|| EngineFault::InvariantFault("listener already started".into()))?;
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
            match tokio::time::timeout(Duration::from_millis(self.config.runtime.stop_timeout_ms), &mut network).await {
                Ok(Ok(Ok(()))) => Ok(()),
                other => Err(EngineFault::InvariantFault(format!("listener shutdown failed: {other:?}"))),
            }
        };
        // The shutdown routine consumes the engine. Capture the recorded
        // tick summary after the last scheduled tick, before draining owners.
        // The summary excludes pacing and shutdown, and is emitted only on
        // the existing successful shutdown path. Missing scheduler is not
        // an observed zero-tick run.
        let tick_metrics = self.tick_metrics().map(|metrics| {
            (metrics.tick_count(), metrics.duration_quantiles_us(), metrics.overrun_count())
        });
        let report = self.shutdown().await;
        result?;
        network_result?;
        let report = report?;
        let (tick_count, [p50, p95, p99, max], overruns) = tick_metrics
            .ok_or_else(|| EngineFault::InvariantFault("tick scheduler unavailable at shutdown".into()))?;
        println!("ARROW_TICK_METRICS tick_count={tick_count} tick_p50_us={p50} tick_p95_us={p95} tick_p99_us={p99} tick_max_us={max} overruns={overruns}");
        println!("ARROW_STOP pending_saves={} unresolved_failed_saves={} critical_overflows={} sdk_snapshot_overflows={} sdk_command_overflows={} sdk_callback_faults={} closed_unsent_frames={} written={}",
            report.persistence.metrics.pending_saves, report.persistence.metrics.unresolved_failed_saves,
            report.critical_overflows, report.snapshot_overflows, report.sdk_command_overflows, report.sdk_callback_faults, report.closed_unsent_frames,
            report.persistence.metrics.written);
        Ok(())
    }
}

async fn shutdown_signal() -> Result<(), EngineRunError> {
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|e| EngineFault::InvariantFault(e.to_string()))?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.map_err(|e| EngineFault::InvariantFault(e.to_string())),
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await.map_err(|e| EngineFault::InvariantFault(e.to_string()))
}
