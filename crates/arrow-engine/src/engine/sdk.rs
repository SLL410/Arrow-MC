//! SDK event snapshots and ordered plugin commands with Rev 5 call-local
//! fault disposition. No plugin sees a competing player owner.

use super::EngineState;
use super::fault::{ActionFault, EngineFault, IsolationScope};
use super::ingress::ConnectionLifecycle;
use super::packets::EventFreeHooks;
use crate::config::EngineConfig;
use crate::features::chat::{ChatInput, ChatOutcome, handle_chat};
use crate::flow::{CommitExecutor, FlowOutcome, FlowRunner, PostCommitDispatcher};
use crate::net::{ConnId, InboxMetrics};
use crate::official::OfficialData;
use crate::publish::{Recipient, RecipientRead, publish_system_chat};
use crate::sdk::{PlayerSnapshotSource, SdkDispatch, SdkHost};
use arrow_game::change::{MutationCause, PlannedTxBuilder, Precondition, ResyncHint, StateOp};
use arrow_game::types::{ConnGen, PlayerId, Rotation, Vec3d};
use arrow_protocol::{NbtTag, packets::play::SystemChat};
use arrow_sdk::{HostCommand, HostCommandBatch, Location, PlayerJoin, PlayerName, PlayerRef};

pub(super) struct SdkOwners<'a> {
    pub(super) config: &'a EngineConfig,
    pub(super) official: &'a OfficialData,
    pub(super) state: &'a mut EngineState,
    pub(super) connections: &'a mut ConnectionLifecycle,
    pub(super) dispatcher: &'a mut PostCommitDispatcher,
    pub(super) metrics: &'a mut InboxMetrics,
    pub(super) command_overflows: &'a mut u64,
    pub(super) callback_faults: &'a mut u64,
    pub(super) unsupported_sdk_commands: &'a mut u64,
}

fn player_for(state: &EngineState, player: PlayerRef) -> Option<(PlayerId, ConnGen)> {
    let (id, record) = state
        .players
        .by_uuid(uuid::Uuid::from_bytes(player.uuid()))?;
    (record.conn_gen().0 == player.generation()).then_some((id, record.conn_gen()))
}

impl SdkOwners<'_> {
    fn dispose(&mut self, fault: ActionFault) -> Result<(), EngineFault> {
        match fault {
            ActionFault::PluginFault { plugin, reason } => {
                *self.callback_faults = self.callback_faults.saturating_add(1);
                tracing::warn!(%plugin, %reason, "SDK call isolated");
            }
            ActionFault::ConnectionFault { conn, reason } => {
                self.connections.fault_disconnect(conn, reason);
            }
            ActionFault::EntityOrFootprintIsolation { scope, reason } => {
                match scope {
                    IsolationScope::Footprint { ticket, footprint } => {
                        tracing::warn!(ticket, ?footprint, %reason, "SDK overlapping footprint isolated")
                    }
                }
                self.connections.entity_isolations =
                    self.connections.entity_isolations.saturating_add(1);
            }
            ActionFault::InputReject { reason } => {
                self.metrics.rejected_count = self.metrics.rejected_count.saturating_add(1);
                tracing::warn!(%reason, "SDK input rejected");
            }
            ActionFault::Fatal(error) => return Err(error),
            ActionFault::InvariantFault(reason) => return Err(EngineFault::InvariantFault(reason)),
        }
        Ok(())
    }

    fn plugin_fault(&mut self, plugin: &str, reason: impl Into<String>) {
        *self.callback_faults = self.callback_faults.saturating_add(1);
        let fault = ActionFault::plugin(plugin, reason);
        tracing::warn!(%fault, "SDK call isolated");
    }

    fn ready_target(&self, player: PlayerRef) -> Option<(PlayerId, ConnGen, ConnId)> {
        let (id, generation) = player_for(self.state, player)?;
        let recipient = self.connections.read_directory().recipient(id)?;
        if recipient.conn_gen != generation {
            return None;
        }
        Some((id, generation, *self.connections.active_by_player.get(&id)?))
    }
}

/// The entire over-budget batch is rejected before the first command.
/// Ordinary failed commands are disposed individually and later valid
/// commands/plugin batches keep their actual order.
pub(super) fn execute_batch(
    plugin: &str,
    batch: HostCommandBatch,
    owners: &mut SdkOwners<'_>,
) -> Result<(), EngineFault> {
    let dropped = batch.dropped();
    if dropped != 0 {
        *owners.command_overflows = owners.command_overflows.saturating_add(u64::from(dropped));
        owners.plugin_fault(
            plugin,
            format!("command batch overflow: {dropped} dropped; entire batch refused"),
        );
        return Ok(());
    }
    for command in batch.into_commands() {
        match command {
            HostCommand::SendMessage(message) => {
                let Some((id, generation, conn)) = owners.ready_target(message.player) else {
                    owners.plugin_fault(plugin, "SendMessage refused missing/stale/unready player");
                    continue;
                };
                let Some(recipient) = owners
                    .connections
                    .read_directory()
                    .recipient(id)
                    .filter(|r| r.conn_gen == generation)
                else {
                    owners.plugin_fault(plugin, "SendMessage target no longer ready");
                    continue;
                };
                let publication = {
                    let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                    publish_system_chat(
                        &mut sink,
                        &[recipient],
                        &SystemChat {
                            content: NbtTag::text_literal(message.text.as_str()),
                            overlay: false,
                        },
                    )
                };
                match publication {
                    Ok(report) => {
                        let observed = owners
                            .connections
                            .retain_publication(report, owners.config.network.critical_cap);
                        if observed.indeterminate_frames != 0 {
                            owners.dispose(ActionFault::transport(
                                conn,
                                "SDK SendMessage delivery indeterminate",
                            ))?;
                        }
                    }
                    Err(error) => owners
                        .plugin_fault(plugin, format!("SendMessage encoding rejected: {error}")),
                }
            }
            HostCommand::Teleport(teleport) => {
                let Some((id, generation, conn)) = owners.ready_target(teleport.player) else {
                    owners.plugin_fault(plugin, "Teleport refused missing/stale/unready player");
                    continue;
                };
                if !teleport.to.is_finite() {
                    owners.plugin_fault(plugin, "Teleport refused non-finite location");
                    continue;
                }
                let target = Vec3d::new(teleport.to.x, teleport.to.y, teleport.to.z);
                if !super::delivery::chunk_of(target)
                    .ok()
                    .is_some_and(|chunk| owners.state.world.chunk(chunk).is_some())
                {
                    owners.plugin_fault(plugin, "Teleport refused unloaded N2 destination");
                    continue;
                }
                let mut plan = PlannedTxBuilder::new(MutationCause::Sdk);
                plan.require(Precondition::ConnGenIs {
                    player: id,
                    expected: generation,
                });
                plan.resync(ResyncHint::PlayerPosition(id));
                if let Err(error) = plan.push(StateOp::SetPlayerPosition {
                    player: id,
                    position: target,
                    rotation: Rotation {
                        yaw: teleport.to.yaw,
                        pitch: teleport.to.pitch,
                    },
                    on_ground: None,
                }) {
                    owners.plugin_fault(plugin, format!("Teleport rejected plan: {error:?}"));
                    continue;
                }
                let mut hooks = EventFreeHooks::default();
                let outcome = {
                    let mut executor = CommitExecutor::new_with_official(
                        &mut owners.state.world,
                        &mut owners.state.players,
                        &mut owners.state.entities,
                        &mut owners.state.shared,
                        owners.dispatcher,
                        owners.official,
                    );
                    FlowRunner::run(&mut executor, Ok(plan.build()), &mut hooks)
                };
                if let Some(reason) = hooks.into_fault() {
                    owners.plugin_fault(plugin, reason);
                }
                match outcome {
                    FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_) => {
                        if let Err(error) = owners.connections.correct_player_position(
                            id,
                            generation,
                            owners.state,
                            owners.metrics,
                            owners.config.network.critical_cap,
                        ) {
                            owners.dispose(ActionFault::transport(conn, error))?;
                        }
                    }
                    FlowOutcome::Rejected(reject) => owners.plugin_fault(plugin, reject.message),
                    FlowOutcome::Scheduled(ticket) => owners.plugin_fault(
                        plugin,
                        format!(
                            "Teleport scheduled as ticket {}; no immediate effect",
                            ticket.id()
                        ),
                    ),
                    FlowOutcome::Indeterminate(ticket) => {
                        owners
                            .dispose(ActionFault::indeterminate(ticket.id(), owners.dispatcher))?;
                    }
                }
            }
            other => {
                *owners.unsupported_sdk_commands =
                    owners.unsupported_sdk_commands.saturating_add(1);
                owners.plugin_fault(
                    plugin,
                    format!("unsupported N2 command opcode {}", other.opcode()),
                );
            }
        }
    }
    Ok(())
}

pub(super) fn execute_dispatch(
    dispatch: SdkDispatch,
    owners: &mut SdkOwners<'_>,
) -> Result<(), EngineFault> {
    for fault in dispatch.faults {
        owners.plugin_fault(&fault.plugin_id, fault.reason);
    }
    for plugin in dispatch.batches {
        execute_batch(&plugin.plugin_id, plugin.batch, owners)?;
    }
    Ok(())
}

pub(super) fn player_join(
    host: &mut SdkHost,
    conn: ConnId,
    player: PlayerId,
    generation: ConnGen,
    owners: &mut SdkOwners<'_>,
) -> Result<(), ActionFault> {
    if owners.connections.active_by_player.get(&player) != Some(&conn) {
        return Err(ActionFault::protocol(
            conn,
            "SDK join has no matching current connection",
        ));
    }
    let record = owners
        .state
        .players
        .get(player)
        .filter(|p| p.conn_gen() == generation)
        .ok_or_else(|| ActionFault::protocol(conn, "SDK join stale player"))?;
    let pos = record.position();
    let rot = record.rotation();
    let event = PlayerJoin {
        player: PlayerRef::from_host(*record.uuid().as_bytes(), generation.0),
        name: PlayerName::new(record.name()).map_err(|e| ActionFault::protocol(conn, e))?,
        location: Location::new(pos.x, pos.y, pos.z, rot.yaw, rot.pitch),
    };
    let dispatch = {
        let (read, _) = owners.connections.publish_owners(owners.metrics);
        let source = PlayerSnapshotSource::new(&owners.state.players, &read);
        host.dispatch_player_join(event, &source)
    };
    match dispatch {
        Ok(dispatch) => execute_dispatch(dispatch, owners).map_err(ActionFault::from),
        Err(error) => {
            owners.plugin_fault("PlayerJoin host dispatch", error.to_string());
            Ok(())
        }
    }
}

pub(super) fn rejected_chat(
    conn: ConnId,
    recipient: Recipient,
    reason: &str,
    owners: &mut SdkOwners<'_>,
) -> Result<(), ActionFault> {
    let report = {
        let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
        publish_system_chat(
            &mut sink,
            &[recipient],
            &SystemChat {
                content: NbtTag::text_literal(format!("Chat rejected: {reason}")),
                overlay: false,
            },
        )
        .map_err(|e| ActionFault::transport(conn, e))?
    };
    let observed = owners
        .connections
        .retain_publication(report, owners.config.network.critical_cap);
    if observed.indeterminate_frames != 0 {
        return Err(ActionFault::transport(
            conn,
            "chat rejection feedback delivery indeterminate",
        ));
    }
    Ok(())
}

pub(super) fn route_chat(
    host: &mut SdkHost,
    conn: ConnId,
    recipient: Recipient,
    message: arrow_protocol::packets::chat_commands::ChatMessage,
    owners: &mut SdkOwners<'_>,
) -> Result<Option<String>, ActionFault> {
    let outcome = {
        let current = owners
            .state
            .players
            .get(recipient.player)
            .ok_or_else(|| ActionFault::protocol(conn, "chat player unavailable"))?;
        let (read, mut sink) = owners.connections.publish_owners(owners.metrics);
        let recipients = owners
            .state
            .players
            .iter()
            .filter_map(|(player, _)| read.recipient(player))
            .collect::<Vec<_>>();
        let source = PlayerSnapshotSource::new(&owners.state.players, &read);
        handle_chat(
            ChatInput {
                sender: current,
                conn_gen: recipient.conn_gen,
                offline_login: owners.config.offline_login,
                message,
            },
            host,
            &source,
            &recipients,
            &mut sink,
        )
    };
    match outcome {
        ChatOutcome::RouteCommand(command) => Ok(Some(command)),
        ChatOutcome::Cancelled(sdk) => {
            execute_dispatch(sdk, owners).map_err(ActionFault::from)?;
            rejected_chat(conn, recipient, "cancelled by plugin", owners)?;
            Err(ActionFault::input("chat cancelled by plugin"))
        }
        ChatOutcome::Broadcast { sdk, publication } => {
            let failure = match publication {
                Ok(report) => {
                    let observed = owners
                        .connections
                        .retain_publication(report, owners.config.network.critical_cap);
                    // The delivery owner already closes every exact uncertain
                    // recipient. Never escalate a multi-recipient queue error.
                    if observed.indeterminate_frames != 0 {
                        tracing::warn!(
                            frames = observed.indeterminate_frames,
                            "chat delivery closed affected connection(s)"
                        );
                    }
                    None
                }
                Err(error) => Some(format!("chat publication rejected: {error}")),
            };
            // Preserve earlier critical suffixes before executing real
            // callback commands, even when original publication failed.
            execute_dispatch(sdk, owners).map_err(ActionFault::from)?;
            if let Some(reason) = failure {
                rejected_chat(conn, recipient, &reason, owners)?;
                Err(ActionFault::input(reason))
            } else {
                Ok(None)
            }
        }
        ChatOutcome::Rejected(crate::features::chat::ChatReject::StaleConnection) => {
            Err(ActionFault::protocol(conn, "stale chat connection"))
        }
        ChatOutcome::Rejected(reason) => {
            let message = format!("{reason:?}");
            if matches!(reason, crate::features::chat::ChatReject::Sdk(_)) {
                owners.plugin_fault("PlayerChat host dispatch", message.clone());
            }
            rejected_chat(conn, recipient, &message, owners)?;
            Err(ActionFault::input(message))
        }
    }
}

impl super::ArrowEngine {
    pub fn unsupported_sdk_commands(&self) -> u64 {
        self.unsupported_sdk_commands
    }

    pub(super) fn sdk_owners(&mut self) -> SdkOwners<'_> {
        SdkOwners {
            config: &self.config,
            official: &self.official,
            state: &mut self.state,
            connections: &mut self.connections,
            dispatcher: &mut self.post_commit,
            metrics: self.inbox.metrics_mut(),
            command_overflows: &mut self.sdk_command_overflows,
            callback_faults: &mut self.sdk_callback_faults,
            unsupported_sdk_commands: &mut self.unsupported_sdk_commands,
        }
    }

    pub(super) fn execute_startup_batches(&mut self) -> Result<(), EngineFault> {
        for (index, batch) in std::mem::take(&mut self.startup_sdk_batches)
            .into_iter()
            .enumerate()
        {
            // Startup loader provides the actual manifest order but not an
            // event plugin ID. Report the real manifest path, not a guessed ID.
            let plugin = self.config.trusted_plugins.get(index).map_or_else(
                || format!("startup callback batch {index}"),
                |spec| format!("startup manifest {}", spec.absolute_path.display()),
            );
            execute_batch(&plugin, batch, &mut self.sdk_owners())?;
        }
        Ok(())
    }
}
