//! Event-free movement, flight, command/chat input and visual corrections.

use arrow_game::types::Vec3d;
use arrow_protocol::ProtocolState;

use super::{
    CrackChange, CrackPublicationError, EventFreeHooks, EventFreePacket, EventFreeRoute,
    PacketOwners, PacketRouteError,
    actions::{engine_action_fault, packet_route_fault},
};
use crate::engine::{
    ArrowEngine, EngineState,
    fault::ActionFault,
    ingress::ConnectionLifecycle,
    sdk::{SdkOwners, rejected_chat, route_chat},
};
use crate::features::{
    command::{CommandIngress, CommandOwners, CommandRun, CommandSource},
    flight::handle_flight,
    inventory::run_inventory_ingress,
    movement::handle_movement,
};
use crate::flow::FlowOutcome;
use crate::net::{ConnId, InboxMetrics};
use crate::publish::{PublishSink, Recipient, RecipientRead};

/// Actual vertical feature entrypoints, selected by an exhaustive typed
/// match. No duplicate game rules or invented publication.
fn route_event_free_packet(
    packet: EventFreePacket,
    recipient: Recipient,
    owners: &mut PacketOwners<'_>,
    sink: &mut impl PublishSink,
) -> Result<EventFreeRoute, PacketRouteError> {
    if recipient.protocol_state != ProtocolState::Play
        || owners
            .state
            .players
            .get(recipient.player)
            .is_none_or(|player| player.conn_gen() != recipient.conn_gen)
    {
        return Err(PacketRouteError::StaleRecipient);
    }
    let mut hooks = EventFreeHooks::default();
    let outcome = match packet {
        EventFreePacket::Movement(action) => handle_movement(
            recipient.player,
            recipient.conn_gen,
            action,
            &mut owners.executor(),
            &mut hooks,
        ),
        EventFreePacket::Flight(action) => handle_flight(
            recipient.player,
            recipient.conn_gen,
            action,
            &mut owners.executor(),
            &mut hooks,
        ),
        EventFreePacket::Inventory(action) => {
            let official = owners.official;
            run_inventory_ingress(
                &mut owners.executor(),
                recipient.player,
                recipient.conn_gen,
                &action,
                official,
                &mut hooks,
            )
        }
        EventFreePacket::Command(packet) => {
            let command = CommandIngress::new(
                owners.official,
                owners.command_metadata,
                owners.mining_tables,
                owners.offline_login,
            );
            let mut command_owners = CommandOwners {
                world: &mut owners.state.world,
                players: &mut owners.state.players,
                entities: &mut owners.state.entities,
                shared: &mut owners.state.shared,
                dispatcher: owners.dispatcher,
            };
            let run = command
                .run_packet(
                    &packet,
                    recipient,
                    owners.action_seed,
                    &mut command_owners,
                    &mut hooks,
                    sink,
                )?
                .ok_or(PacketRouteError::CommandRouteMismatch)?;
            return Ok(EventFreeRoute::Command {
                run,
                unexpected_event: hooks.into_fault(),
            });
        }
    };
    Ok(EventFreeRoute::Flow {
        outcome,
        unexpected_event: hooks.into_fault(),
    })
}

pub(in crate::engine) fn route_command_line(
    line: &str,
    recipient: Recipient,
    owners: &mut PacketOwners<'_>,
    sink: &mut impl PublishSink,
) -> (CommandRun, Option<String>) {
    let command = CommandIngress::new(
        owners.official,
        owners.command_metadata,
        owners.mining_tables,
        owners.offline_login,
    );
    let seed = owners.action_seed;
    let mut hooks = EventFreeHooks::default();
    let mut state = CommandOwners {
        world: &mut owners.state.world,
        players: &mut owners.state.players,
        entities: &mut owners.state.entities,
        shared: &mut owners.state.shared,
        dispatcher: owners.dispatcher,
    };
    let run = command.run_line(
        CommandSource::Player(recipient),
        line,
        seed,
        &mut state,
        &mut hooks,
        sink,
    );
    (run, hooks.into_fault())
}

impl ArrowEngine {
    fn finish_command(
        &mut self,
        conn: ConnId,
        run: CommandRun,
        fault: Option<String>,
    ) -> Result<(), ActionFault> {
        if let Some(reason) = fault {
            self.dispose_action_fault(ActionFault::plugin("event-free command hook", reason))
                .map_err(engine_action_fault)?;
        }
        let outcome_fault = match ActionFault::from_flow(&run.outcome, &self.post_commit) {
            Some(
                fault @ (ActionFault::EntityOrFootprintIsolation { .. }
                | ActionFault::InvariantFault(_)
                | ActionFault::Fatal(_)),
            ) => {
                self.dispose_action_fault(fault)
                    .map_err(engine_action_fault)?;
                None
            }
            other => other,
        };
        // The actual command feedback must be delivered even on rejection.
        if let Some(report) = run.feedback {
            let report = report.map_err(|e| ActionFault::transport(conn, e))?;
            let observed = self
                .connections
                .retain_publication(report, self.config.network.critical_cap);
            if observed.indeterminate_frames != 0 {
                return Err(ActionFault::transport(
                    conn,
                    "command feedback delivery indeterminate",
                ));
            }
        }
        if run.emits_teleport {
            self.publish_command_teleport(&run.outcome)?;
        }
        self.publish_player_wire().map_err(engine_action_fault)?;
        if let Some(fault) = outcome_fault {
            return Err(fault);
        }
        Ok(())
    }

    fn run_command_line(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        command: &str,
        action_seed: u64,
    ) -> Result<(), ActionFault> {
        let (run, fault) = {
            let mut owners = PacketOwners {
                state: &mut self.state,
                dispatcher: &mut self.post_commit,
                official: &self.official,
                mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata,
                action_seed,
                offline_login: self.config.offline_login,
            };
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            super::route_command_line(command, recipient, &mut owners, &mut sink)
        };
        self.finish_command(conn, run, fault)
    }

    /// Actual W7 CommandOutcome tells whether an applied/unchanged plan
    /// emits a self teleport. Its receipt footprint supplies the target.
    fn publish_command_teleport(&mut self, outcome: &FlowOutcome) -> Result<(), ActionFault> {
        let footprint = match outcome {
            FlowOutcome::Applied(applied) => applied.footprint(),
            FlowOutcome::Unchanged(evidence) => evidence.footprint(),
            _ => return Ok(()),
        };
        for &player in footprint.players() {
            let Some(conn) = self.connections.active_by_player.get(&player).copied() else {
                continue;
            };
            let Some(record) = self.state.players.get(player) else {
                self.dispose_action_fault(ActionFault::protocol(
                    conn,
                    "committed teleport target owner unavailable",
                ))
                .map_err(engine_action_fault)?;
                continue;
            };
            if self
                .connections
                .read_directory()
                .recipient(player)
                .is_some()
                && let Err(error) = self.connections.correct_player_position(
                    player,
                    record.conn_gen(),
                    &self.state,
                    self.inbox.metrics_mut(),
                    self.config.network.critical_cap,
                )
            {
                self.dispose_action_fault(ActionFault::transport(conn, error))
                    .map_err(engine_action_fault)?;
            }
        }
        Ok(())
    }
    pub(super) fn play_recipient(&self, conn: ConnId) -> Result<Recipient, ActionFault> {
        self.connections
            .play_recipient(conn)
            .ok_or_else(|| ActionFault::protocol(conn, "stale or non-Play ingress connection"))
    }

    pub(super) fn pending_teleport(&self, conn: ConnId) -> bool {
        self.connections.ready_recipient(conn).is_none()
            || self
                .connections
                .endpoints
                .get(&conn)
                .is_some_and(|io| io.pending_teleport_id().is_some())
    }
    pub(super) fn sdk_chat_input(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        message: arrow_protocol::packets::chat_commands::ChatMessage,
        tick: u64,
    ) -> Result<(), ActionFault> {
        if self.pending_teleport(conn) {
            rejected_chat(
                conn,
                recipient,
                "waiting for teleport acknowledgement",
                &mut self.sdk_owners(),
            )?;
            return Err(ActionFault::input("waiting for teleport acknowledgement"));
        }
        let action_seed = self.next_action_seed(recipient.player, tick)?;
        let mut owners = SdkOwners {
            config: &self.config,
            official: &self.official,
            state: &mut self.state,
            connections: &mut self.connections,
            dispatcher: &mut self.post_commit,
            metrics: self.inbox.metrics_mut(),
            command_overflows: &mut self.sdk_command_overflows,
            callback_faults: &mut self.sdk_callback_faults,
            unsupported_sdk_commands: &mut self.unsupported_sdk_commands,
        };
        if let Some(command) = route_chat(&mut self.sdk, conn, recipient, message, &mut owners)? {
            self.run_command_line(conn, recipient, &command, action_seed)?;
        }
        Ok(())
    }

    pub(super) fn event_free_input(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        packet: EventFreePacket,
        tick: u64,
    ) -> Result<(), ActionFault> {
        if self.pending_teleport(conn) {
            if matches!(&packet, EventFreePacket::Command(_)) {
                rejected_chat(
                    conn,
                    recipient,
                    "waiting for teleport acknowledgement",
                    &mut self.sdk_owners(),
                )?;
            }
            return Err(ActionFault::input("waiting for teleport acknowledgement"));
        }
        let action_seed = self.next_action_seed(recipient.player, tick)?;
        let route = {
            let mut owners = PacketOwners {
                state: &mut self.state,
                dispatcher: &mut self.post_commit,
                official: &self.official,
                mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata,
                action_seed,
                offline_login: self.config.offline_login,
            };
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            route_event_free_packet(packet, recipient, &mut owners, &mut sink)
                .map_err(|error| packet_route_fault(conn, error))?
        };
        match route {
            EventFreeRoute::Flow {
                outcome,
                unexpected_event,
            } => {
                if let Some(reason) = unexpected_event {
                    self.dispose_action_fault(ActionFault::plugin(
                        "event-free action hook",
                        reason,
                    ))
                    .map_err(engine_action_fault)?;
                }
                if let Some(fault) = ActionFault::from_flow(&outcome, &self.post_commit) {
                    return Err(fault);
                }
            }
            EventFreeRoute::Command {
                run,
                unexpected_event,
            } => self.finish_command(conn, run, unexpected_event)?,
        }
        Ok(())
    }
}

pub(in crate::engine) fn mining_crack_state(
    state: arrow_game::mining::MiningState,
) -> Option<(arrow_game::types::BlockPos, u8)> {
    use arrow_game::mining::MiningState;
    match state {
        MiningState::Mining {
            target, progress, ..
        }
        | MiningState::DelayedDestroy {
            target, progress, ..
        } if progress.is_finite() && progress >= 0.0 => {
            Some((target, (progress * 10.0).floor().clamp(0.0, 9.0) as u8))
        }
        _ => None,
    }
}
impl ConnectionLifecycle {
    pub(in crate::engine) fn publish_crack_change(
        &mut self,
        transition: CrackChange,
        state: &EngineState,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), CrackPublicationError> {
        use crate::features::mining::{CrackStage, publish_crack};
        use crate::state::world::SpatialId;
        let CrackChange {
            breaker,
            before,
            after,
        } = transition;
        let clearing = before.filter(|(target, _)| after.is_none_or(|(new, _)| *target != new));
        let visible = after.filter(|new| Some(*new) != before);
        for (target, stage) in clearing
            .map(|(pos, _)| (pos, CrackStage::Clear))
            .into_iter()
            .chain(visible.map(|(pos, level)| (pos, CrackStage::Visible(level))))
        {
            let center = Vec3d::new(
                f64::from(target.x) + 0.5,
                f64::from(target.y) + 0.5,
                f64::from(target.z) + 0.5,
            );
            let query = state
                .world
                .spatial()
                .query_radius(center, crate::publish::VISIBILITY_RADIUS)
                .map_err(|e| CrackPublicationError(format!("{e:?}")))?;
            let recipients = query
                .entries
                .iter()
                .filter_map(|entry| match entry.id {
                    SpatialId::Player(player) => self.read_directory().recipient(player),
                    SpatialId::Entity(_) => None,
                })
                .collect::<Vec<_>>();
            let report = {
                let (_, mut sink) = self.publish_owners(metrics);
                publish_crack(&mut sink, &recipients, breaker, target, stage)
                    .map_err(|e| CrackPublicationError(e.to_string()))?
            };
            let observed = self.retain_publication(report, cap);
            if observed.indeterminate_frames != 0 {
                tracing::warn!(
                    frames = observed.indeterminate_frames,
                    "crack publication closed affected connection(s)"
                );
            }
        }
        Ok(())
    }
}
