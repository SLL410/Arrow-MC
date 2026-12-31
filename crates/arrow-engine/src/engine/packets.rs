//! Packet decoding and feature ingress. Real game/feature owners plan changes.

use arrow_game::change::{PlannedTx, PreEventSpec, PostEventSpec, PreEventDecision};
use arrow_game::types::{DeterministicRng, PlayerId};
use std::collections::BTreeMap;
use arrow_protocol::{ProtocolError, ProtocolState, RawPacket, ServerboundPacket};
use thiserror::Error;

use crate::features::{
    command::{CommandIngress, CommandMetadata, CommandOwners, CommandRun, CommandSource},
    flight::{decode_flight, handle_flight},
    inventory::{InventoryIngress, decode_inventory_packet, run_inventory_ingress, publish_current_inventory_slot, publish_current_held_slot},
    mining::MiningTables,
    movement::{MovementPacket, decode_movement, handle_movement},
};
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowReadView, PostCommitDispatcher, PostEventDelivery, PostEventHook, PreEventHook,
};
use crate::official::OfficialData;
use crate::publish::{PublishSink, Recipient, RecipientRead};
use super::EngineState;

/// The actual movement/flight/inventory/drop/command planners in this N2
/// slice declare no SDK pre/post events. Never silently accept an unexpected
/// event; that would require the real typed SDK dispatch adapter.
#[derive(Default)]
pub(super) struct EventFreeHooks {
    unexpected: Option<String>,
}

impl EventFreeHooks {
    pub(super) fn into_fault(self) -> Option<String> {
        self.unexpected
    }

    fn record_unexpected(&mut self, message: String) {
        if self.unexpected.is_none() {
            self.unexpected = Some(message);
        }
    }
}

impl PreEventHook for EventFreeHooks {
    fn pre_event(
        &mut self,
        event: &PreEventSpec,
        _plan: Option<&PlannedTx>,
        _view: FlowReadView<'_>,
    ) -> PreEventDecision {
        self.record_unexpected(format!("unexpected typed pre-event required: {event:?}"));
        PreEventDecision::Cancel
    }
}

impl PostEventHook for EventFreeHooks {
    fn post_event(&mut self, event: &PostEventSpec, _view: FlowReadView<'_>) -> PostEventDelivery {
        self.record_unexpected(format!("unexpected typed post-event required: {event:?}"));
        PostEventDelivery::NotInvoked
    }
}

/// §9.2 Redline ②: domain-positioned SplitMix64 mixing of the four
/// deterministic action coordinates. No shared mutable RNG stream.
pub(super) fn derive_action_seed(world_seed: i64, tick: u64, actor: u64, seq: u64) -> u64 {
    fn mix(value: u64) -> u64 {
        let value = value.wrapping_add(0x9e3779b97f4a7c15);
        let value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }
    mix(mix(mix(mix(world_seed as u64) ^ tick) ^ actor) ^ seq)
}

/// Tick-local action indices, keyed solely by actual PlayerId. Changing
/// another player's packet count or ordering cannot advance this actor's
/// stream. Each processed action constructs its own short-lived RNG.
#[derive(Default)]
pub(super) struct ActionSequences {
    tick: Option<u64>,
    next_by_player: BTreeMap<PlayerId, u64>,
}

impl ActionSequences {
    pub(super) fn next_seed(&mut self, world_seed: i64, tick: u64, actor: PlayerId) -> Result<u64, EngineFault> {
        if self.tick != Some(tick) {
            self.next_by_player.clear();
            self.tick = Some(tick);
        }
        let seq = self.next_by_player.entry(actor).or_default();
        let seed = derive_action_seed(world_seed, tick, actor.0, *seq);
        *seq = seq.checked_add(1).ok_or_else(|| EngineFault::InvariantFault("player action sequence exhausted".into()))?;
        Ok(seed)
    }
}

/// Short-lived borrows of actual startup metadata and state owners for the
/// feature ingress. No second transaction or recipient authority.
pub(super) struct PacketOwners<'a> {
    pub(super) state: &'a mut EngineState,
    pub(super) dispatcher: &'a mut PostCommitDispatcher,
    pub(super) official: &'a OfficialData,
    pub(super) mining_tables: &'a MiningTables,
    pub(super) command_metadata: &'a CommandMetadata,
    pub(super) action_seed: u64,
    pub(super) offline_login: bool,
}

impl PacketOwners<'_> {
    pub(super) fn executor(&mut self) -> CommitExecutor<'_> {
        CommitExecutor::new(
            &mut self.state.world,
            &mut self.state.players,
            &mut self.state.entities,
            &mut self.state.shared,
            self.dispatcher,
        )
    }
}

#[derive(Debug, Error)]
pub(super) enum PacketRouteError {
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("packet ingress has no current ready player generation")]
    StaleRecipient,
    #[error("recognized Play packet was declined by its feature decoder")]
    FeatureRouteMismatch,
    #[error("recognized command packet failed the command router dispatch")]
    CommandRouteMismatch,
}

pub(super) enum EventFreeRoute {
    Flow { outcome: FlowOutcome, unexpected_event: Option<String> },
    Command { run: CommandRun, unexpected_event: Option<String> },
}

/// The first match classifies exactly the real protocol-777 Play inputs;
/// downstream matches are exhaustive over these owner-specific variants.
enum PlayIngressPacket {
    AcceptTeleportation(AcceptTeleportation),
    ChunkBatchReceived,
    EventFree(EventFreePacket),
    // Chat carries an inline 256-byte signature; keep the hot movement/router enum small.
    Chat(Box<arrow_protocol::packets::chat_commands::ChatMessage>),
    Mining(MiningAction),
    UnsupportedPlayerAction(PlayerAction),
    Unsupported { packet_id: i32 },
}

enum EventFreePacket {
    Movement(MovementPacket),
    Flight(arrow_protocol::packets::vanilla_play::PlayerAbilitiesC2S),
    Inventory(InventoryIngress),
    Command(RawPacket),
}

fn decode_exact<T: ServerboundPacket>(packet: &RawPacket) -> Result<T, ProtocolError> {
    let mut reader = PacketReader::new(&packet.payload);
    let decoded = T::decode(&mut reader)?;
    if !reader.is_empty() { return Err(ProtocolError::TrailingBytes { packet_id: packet.id, remaining: reader.remaining() }); }
    Ok(decoded)
}

impl PlayIngressPacket {
    fn decode(packet: RawPacket) -> Result<Self, PacketRouteError> {
        use arrow_protocol::packets::{
            play::{MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MovePlayerStatusOnly, ChatCommand},
            inventory::{SetCarriedItemC2S, ContainerClickC2S, ItemStack as WireItemStack},
            vanilla_play::{PlayerAbilitiesC2S, SetCreativeModeSlotC2S},
            chat_commands::ChatMessage,
            play_c2s_session_chat::ChatCommandSignedC2S,
        };
        type CreativeSlot = SetCreativeModeSlotC2S<WireItemStack>;
        let route = match packet.id {
            AcceptTeleportation::PACKET_ID => Self::AcceptTeleportation(decode_exact(&packet)?),
            ChunkBatchReceived::PACKET_ID => { let _: ChunkBatchReceived = decode_exact(&packet)?; Self::ChunkBatchReceived }
            PlayerAction::PACKET_ID => match decode_player_action(decode_exact(&packet)?) {
                Ok(dig) => Self::Mining(MiningAction::Dig(dig)),
                Err(action) => Self::UnsupportedPlayerAction(action),
            },
            UseItemOn::PACKET_ID => Self::Mining(MiningAction::Transform(decode_use_item_on(decode_exact(&packet)?))),
            MovePlayerPos::PACKET_ID | MovePlayerPosRot::PACKET_ID | MovePlayerRot::PACKET_ID | MovePlayerStatusOnly::PACKET_ID =>
                Self::EventFree(EventFreePacket::Movement(decode_movement(packet.id, &packet.payload)?.ok_or(PacketRouteError::FeatureRouteMismatch)?)),
            PlayerAbilitiesC2S::PACKET_ID =>
                Self::EventFree(EventFreePacket::Flight(decode_flight(packet.id, &packet.payload)?.ok_or(PacketRouteError::FeatureRouteMismatch)?)),
            SetCarriedItemC2S::PACKET_ID | CreativeSlot::PACKET_ID | ContainerClickC2S::PACKET_ID =>
                Self::EventFree(EventFreePacket::Inventory(decode_inventory_packet(&packet)?.ok_or(PacketRouteError::FeatureRouteMismatch)?)),
            ChatMessage::PACKET_ID =>
                Self::Chat(Box::new(decode_chat(packet.id, &packet.payload)?.ok_or(PacketRouteError::FeatureRouteMismatch)?)),
            ChatCommand::PACKET_ID | ChatCommandSignedC2S::PACKET_ID => Self::EventFree(EventFreePacket::Command(packet)),
            packet_id => Self::Unsupported { packet_id },
        };
        Ok(route)
    }
}

/// Actual vertical feature entrypoints, selected by an exhaustive typed
/// match. No duplicate game rules or invented publication.
fn route_event_free_packet(
    packet: EventFreePacket, recipient: Recipient, owners: &mut PacketOwners<'_>, sink: &mut impl PublishSink,
) -> Result<EventFreeRoute, PacketRouteError> {
    if recipient.protocol_state != ProtocolState::Play
        || owners.state.players.get(recipient.player).is_none_or(|player| player.conn_gen() != recipient.conn_gen)
    {
        return Err(PacketRouteError::StaleRecipient);
    }
    let mut hooks = EventFreeHooks::default();
    let outcome = match packet {
        EventFreePacket::Movement(action) => handle_movement(recipient.player, recipient.conn_gen, action, &mut owners.executor(), &mut hooks),
        EventFreePacket::Flight(action) => handle_flight(recipient.player, recipient.conn_gen, action, &mut owners.executor(), &mut hooks),
        EventFreePacket::Inventory(action) => {
            let official = owners.official;
            run_inventory_ingress(&mut owners.executor(), recipient.player, recipient.conn_gen, &action, official, &mut hooks)
        }
        EventFreePacket::Command(packet) => {
            let command = CommandIngress::new(owners.official, owners.command_metadata, owners.mining_tables, owners.offline_login);
            let mut command_owners = CommandOwners {
                world: &mut owners.state.world, players: &mut owners.state.players,
                entities: &mut owners.state.entities, shared: &mut owners.state.shared, dispatcher: owners.dispatcher,
            };
            let run = command.run_packet(&packet, recipient, owners.action_seed, &mut command_owners, &mut hooks, sink)?
                .ok_or(PacketRouteError::CommandRouteMismatch)?;
            return Ok(EventFreeRoute::Command { run, unexpected_event: hooks.into_fault() });
        }
    };
    Ok(EventFreeRoute::Flow { outcome, unexpected_event: hooks.into_fault() })
}

pub(super) fn route_command_line(
    line: &str, recipient: Recipient, owners: &mut PacketOwners<'_>, sink: &mut impl PublishSink,
) -> (CommandRun, Option<String>) {
    let command = CommandIngress::new(owners.official, owners.command_metadata, owners.mining_tables, owners.offline_login);
    let seed = owners.action_seed;
    let mut hooks = EventFreeHooks::default();
    let mut state = CommandOwners {
        world: &mut owners.state.world, players: &mut owners.state.players,
        entities: &mut owners.state.entities, shared: &mut owners.state.shared,
        dispatcher: owners.dispatcher,
    };
    let run = command.run_line(CommandSource::Player(recipient), line, seed, &mut state, &mut hooks, sink);
    (run, hooks.into_fault())
}

// R332: bounded N2 effective facts, grounded in the current world and
// current inventory. W11 resolves the official tool/effect rules; no second
// effect multiplier or hardcoded numeric registry identities.
use arrow_game::change::{Precondition, Reject, RejectCode, ResyncHint, StateOp};
use arrow_game::types::{BlockPos, BlockRead, GameMode, Vec3d};
use arrow_protocol::packets::play::{PlayerAction, PlayerActionStatus, UseItemOn};
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_protocol::PacketReader;
use arrow_sdk::{HostEvent, PlayerRef, abi::WorldRef};
use crate::features::mining::{
    BlockBreakFacts, DigAction, DigPacket, MiningFlowDispatch, MiningPlanningRead,
    TransformCandidate, block_break_event, decode_player_action,
    decode_use_item_on, derive_n2_mining_dig_facts, derive_n2_mining_transform_facts, n2_mining_reach,
    run_mining_plan, tool_transform_interact_event,
};
use crate::sdk::{ConnDeliveryRead, SdkHost};
use crate::state::shared::GameRuleValue;

fn invalid_facts(target: BlockPos, message: impl Into<String>) -> Reject {
    Reject::new(RejectCode::RuleViolation, message, Some(ResyncHint::Block(target)))
}

pub(super) enum MiningAction {
    Dig(DigPacket),
    Transform(TransformCandidate),
    Tick(BlockPos),
}

impl MiningAction {
    pub(super) fn target(&self) -> BlockPos {
        match self {
            Self::Dig(packet) => packet.target,
            Self::Transform(packet) => packet.target,
            Self::Tick(target) => *target,
        }
    }
    pub(super) fn sequence(&self) -> Option<i32> {
        match self {
            Self::Dig(packet) => Some(packet.sequence),
            Self::Transform(packet) => Some(packet.sequence),
            Self::Tick(_) => None,
        }
    }
}

fn block_break_payload(
    view: FlowReadView<'_>, official: &OfficialData, plan: &PlannedTx,
    recipient: Recipient, target: BlockPos, world: WorldRef,
) -> Result<HostEvent, Reject> {
    let Some(state) = plan.preconditions().iter().find_map(|p| match p {
        Precondition::BlockStateIs { pos, expected } if *pos == target => Some(*expected),
        _ => None,
    }) else { return Err(invalid_facts(target, "mining plan has no authoritative preimage")); };
    if view.world.block_state(target) != Some(state)
        || !plan.operations().iter().any(|op| matches!(op, StateOp::SetBlock { pos, .. } if *pos == target))
    {
        return Err(invalid_facts(target, "mining plan world preimage mismatch"));
    }
    let current = view.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
        .ok_or_else(|| invalid_facts(target, "mining event actor stale"))?;
    let enabled = match view.shared.game_rule("minecraft:block_drops") {
        Some(GameRuleValue::Bool(value)) => value,
        _ => return Err(invalid_facts(target, "missing block_drops gamerule")),
    };
    block_break_event(official, BlockBreakFacts {
        world,
        player: PlayerRef::from_host(*current.uuid().as_bytes(), recipient.conn_gen.0),
        pos: target, state, exp_to_drop: 0,
        drop_items: enabled && current.mode() != GameMode::Creative,
    }).map_err(|e| invalid_facts(target, e.to_string()))
}

/// Actual vertical planning, typed event, sealed transaction and callback
/// batches. The caller must handle resync/sequence and all returned results.
pub(super) fn run_mining_action(
    action: &MiningAction, recipient: Recipient, world: WorldRef, tick: u64,
    owners: &mut PacketOwners<'_>, sdk: &mut SdkHost, delivery: &dyn ConnDeliveryRead,
) -> Option<MiningFlowDispatch> {
    let official = owners.official;
    let tables = owners.mining_tables;
    let data = tables.read(official);
    let action_rng = DeterministicRng::from_seed(owners.action_seed);
    let target = action.target();
    let mut executor = owners.executor();
    let view = executor.read();
    let planning = MiningPlanningRead::new(view, &data, recipient.player, recipient.conn_gen, tick);
    let plan = match action {
        MiningAction::Dig(packet) if packet.action == DigAction::Abort => {
            let facts = view.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
                .ok_or_else(|| invalid_facts(target, "stale abort player"));
            facts.and_then(|record| planning.plan_abort(*packet, n2_mining_reach(record))).map(Some)
        }
        MiningAction::Dig(packet) => view.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| invalid_facts(target, "stale dig player"))
            .and_then(|player| derive_n2_mining_dig_facts(official, view.world, player, target))
            .and_then(|facts| planning.plan_dig(*packet, facts, action_rng)).map(Some),
        MiningAction::Tick(_) => view.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| invalid_facts(target, "stale mining tick player"))
            .and_then(|player| derive_n2_mining_dig_facts(official, view.world, player, target))
            .and_then(|facts| planning.plan_tick(facts, action_rng)),
        MiningAction::Transform(packet) => {
            if packet.world_border_hit || packet.cursor.iter().any(|coordinate| !coordinate.is_finite() || !(0.0..=1.0).contains(coordinate)) {
                Err(invalid_facts(target, "invalid transform hit"))
            } else {
                view.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
                    .ok_or_else(|| invalid_facts(target, "stale transform player"))
                    .and_then(|record| derive_n2_mining_transform_facts(record, target))
                    .and_then(|facts| planning.plan_transform(*packet, facts, action_rng))
            }
        }
    };
    let plan = match plan {
        Ok(Some(plan)) => Ok(plan),
        Ok(None) => return None,
        Err(e) => Err(e),
    };
    let payload = match &plan {
        Ok(plan) if plan.pre_event().is_some() => match action {
            MiningAction::Transform(packet) => tool_transform_interact_event(
                official, view, world, recipient.player, recipient.conn_gen, *packet,
            ).map_err(|e| invalid_facts(target, e.to_string())).map(Some),
            _ => block_break_payload(view, official, plan, recipient, target, world).map(Some),
        },
        _ => Ok(None),
    };
    let (plan, payload) = match payload {
        Ok(payload) => (plan, payload),
        Err(error) => (Err(error), None),
    };
    Some(run_mining_plan(&mut executor, plan, sdk, delivery, payload.as_ref()))
}

use arrow_protocol::packets::play::{AcceptTeleportation, ChunkBatchReceived};
use crate::features::chat::decode_chat;
use crate::net::{ConnId, InboxMetrics};
use super::ingress::ConnectionLifecycle;
use super::sdk::{SdkOwners, execute_dispatch, player_join, rejected_chat, route_chat};
use super::fault::{ActionFault, EngineFault, IsolationScope};
use super::{ArrowEngine, PRIMARY_WORLD};

fn engine_action_fault(EngineFault::InvariantFault(reason): EngineFault) -> ActionFault {
    ActionFault::InvariantFault(reason)
}

fn packet_route_fault(conn: ConnId, error: PacketRouteError) -> ActionFault {
    match error {
        PacketRouteError::Protocol(error) => ActionFault::protocol(conn, error),
        PacketRouteError::StaleRecipient => ActionFault::protocol(conn, "packet ingress stale player generation"),
        error @ (PacketRouteError::CommandRouteMismatch | PacketRouteError::FeatureRouteMismatch) => ActionFault::input(error.to_string()),
    }
}

impl ArrowEngine {
    /// Dispose exactly one scoped fault; only true invariant failure crosses
    /// the scheduler boundary. Indeterminate plans remain owned by flow.
    pub(super) fn dispose_action_fault(&mut self, fault: ActionFault) -> Result<(), EngineFault> {
        match fault {
            ActionFault::InputReject { reason } => {
                self.inbox.metrics_mut().rejected_count += 1;
                tracing::debug!(%reason, "input rejected");
            }
            ActionFault::ConnectionFault { conn, reason } => {
                self.connections.fault_disconnect(conn, reason);
                if let Some(inbox) = self.inbox.remove(conn) {
                    self.inbox.metrics_mut().rejected_count += inbox.len() as u64;
                }
                // Remaining already accepted inputs receive exact closed
                // generation disposition during FIFO processing.
                self.inbox.metrics_mut().rejected_count += 1;
            }
            ActionFault::PluginFault { plugin, reason } => {
                self.sdk_callback_faults = self.sdk_callback_faults.saturating_add(1);
                tracing::warn!(%plugin, %reason, "plugin call isolated");
            }
            ActionFault::EntityOrFootprintIsolation { scope, reason } => {
                match scope {
                    IsolationScope::Footprint { ticket, footprint } =>
                        tracing::warn!(ticket, ?footprint, %reason, "actual commit footprint isolated"),
                }
                self.connections.entity_isolations = self.connections.entity_isolations.saturating_add(1);
            }
            ActionFault::InvariantFault(reason) => return Err(EngineFault::InvariantFault(reason)),
        }
        Ok(())
    }

    fn finish_command(
        &mut self, conn: ConnId, run: CommandRun, fault: Option<String>,
    ) -> Result<(), ActionFault> {
        if let Some(reason) = fault {
            self.dispose_action_fault(ActionFault::plugin("event-free command hook", reason)).map_err(engine_action_fault)?;
        }
        let outcome_fault = match ActionFault::from_flow(&run.outcome, &self.post_commit) {
            Some(fault @ (ActionFault::EntityOrFootprintIsolation { .. } | ActionFault::InvariantFault(_))) => {
                self.dispose_action_fault(fault).map_err(engine_action_fault)?;
                None
            }
            other => other,
        };
        // The actual command feedback must be delivered even on rejection.
        if let Some(report) = run.feedback {
            let report = report.map_err(|e| ActionFault::transport(conn, e))?;
            let observed = self.connections.retain_publication(report, self.config.network.critical_cap);
            if observed.indeterminate_frames != 0 { return Err(ActionFault::transport(conn, "command feedback delivery indeterminate")); }
        }
        if run.emits_teleport { self.publish_command_teleport(&run.outcome)?; }
        self.publish_player_wire().map_err(engine_action_fault)?;
        if let Some(fault) = outcome_fault { return Err(fault); }
        Ok(())
    }

    fn run_command_line(&mut self, conn: ConnId, recipient: Recipient, command: &str, action_seed: u64) -> Result<(), ActionFault> {
        let (run, fault) = {
            let mut owners = PacketOwners { state: &mut self.state, dispatcher: &mut self.post_commit,
                official: &self.official, mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata, action_seed, offline_login: self.config.offline_login };
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            route_command_line(command, recipient, &mut owners, &mut sink)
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
            let Some(conn) = self.connections.active_by_player.get(&player).copied() else { continue };
            let Some(record) = self.state.players.get(player) else {
                self.dispose_action_fault(ActionFault::protocol(conn, "committed teleport target owner unavailable"))
                    .map_err(engine_action_fault)?;
                continue;
            };
            if self.connections.read_directory().recipient(player).is_some()
                && let Err(error) = self.connections.correct_player_position(player, record.conn_gen(), &self.state,
                    self.inbox.metrics_mut(), self.config.network.critical_cap)
            {
                self.dispose_action_fault(ActionFault::transport(conn, error)).map_err(engine_action_fault)?;
            }
        }
        Ok(())
    }

    /// A sequence ACK says the input was disposed, NOT that a game
    /// mutation committed. Unloaded blocks never acquire invented air.
    fn acknowledge_target(&mut self, conn: ConnId, recipient: Recipient, target: BlockPos, sequence: i32) -> Result<(), ActionFault> {
        match self.state.world.block_state(target) {
            Some(state) => self.connections.mining_ack(conn, super::delivery::MiningCorrection { recipient, target, state, sequence },
                self.inbox.metrics_mut(), self.config.network.critical_cap),
            None => self.connections.publish_sequence_ack_only(conn, recipient, sequence,
                self.inbox.metrics_mut(), self.config.network.critical_cap),
        }.map_err(|e| ActionFault::transport(conn, e))
    }

    fn acknowledge_action(&mut self, conn: ConnId, recipient: Recipient, action: &MiningAction) -> Result<(), ActionFault> {
        let Some(sequence) = action.sequence() else { return Ok(()); };
        self.acknowledge_target(conn, recipient, action.target(), sequence)
    }

    fn play_recipient(&self, conn: ConnId) -> Result<Recipient, ActionFault> {
        self.connections.play_recipient(conn).ok_or_else(|| ActionFault::protocol(conn, "stale or non-Play ingress connection"))
    }

    fn pending_teleport(&self, conn: ConnId) -> bool {
        self.connections.ready_recipient(conn).is_none()
            || self.connections.endpoints.get(&conn).is_some_and(|io| io.pending_teleport_id().is_some())
    }

    fn retain_inventory_correction(&mut self, conn: ConnId, report: crate::publish::PublishReport) -> Result<(), ActionFault> {
        let observed = self.connections.retain_publication(report, self.config.network.critical_cap);
        if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 {
            return Err(ActionFault::transport(conn, "inventory correction could not be retained for current Play generation"));
        }
        Ok(())
    }

    /// A predicted drop changes the selected inventory stack and a hand
    /// swap changes both held/offhand; send the actual current slot(s) and
    /// selected index, retaining each critical FIFO suffix before the ACK.
    fn resync_unsupported_inventory_action(&mut self, conn: ConnId, recipient: Recipient, swap: bool) -> Result<(), ActionFault> {
        let current = self.state.players.get(recipient.player).filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| ActionFault::protocol(conn, "inventory correction recipient stale"))?;
        let held = current.inventory().held_slot();
        // Actual InventoryBox coordinates (0..8 hotbar, 40 offhand).
        let slots = [Some(held), swap.then_some(SlotIndex(40))];
        for slot in slots.into_iter().flatten() {
            let report = {
                let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
                publish_current_inventory_slot(&self.state.players, recipient.player, recipient.conn_gen, recipient, slot, &self.official, &mut sink)
                    .map_err(|e| ActionFault::transport(conn, e))?
            };
            self.retain_inventory_correction(conn, report)?;
        }
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            publish_current_held_slot(&self.state.players, recipient.player, recipient.conn_gen, recipient, &mut sink)
                .map_err(|e| ActionFault::transport(conn, e))?
        };
        self.retain_inventory_correction(conn, report)
    }

    fn reject_player_action(&mut self, conn: ConnId, recipient: Recipient, action: PlayerAction) -> Result<(), ActionFault> {
        match action.status {
            PlayerActionStatus::DropAllItems | PlayerActionStatus::DropItem | PlayerActionStatus::SwapItemWithOffhand => {
                self.resync_unsupported_inventory_action(conn, recipient, action.status == PlayerActionStatus::SwapItemWithOffhand)?;
                self.connections.publish_sequence_ack_only(conn, recipient, action.sequence, self.inbox.metrics_mut(), self.config.network.critical_cap)
                    .map_err(|e| ActionFault::transport(conn, e))?;
            }
            PlayerActionStatus::StartDestroyBlock | PlayerActionStatus::ChangeDestroyDirection |
            PlayerActionStatus::AbortDestroyBlock | PlayerActionStatus::StopDestroyBlock |
            PlayerActionStatus::ReleaseUseItem | PlayerActionStatus::Stab => {
                let target = BlockPos::new(action.location.x, action.location.y, action.location.z);
                self.acknowledge_target(conn, recipient, target, action.sequence)?;
            }
        }
        Err(ActionFault::input("unsupported PlayerAction status"))
    }

    fn next_action_seed(&mut self, player: PlayerId, tick: u64) -> Result<u64, ActionFault> {
        self.action_sequences.next_seed(self.config.world_seed, tick, player).map_err(engine_action_fault)
    }

    fn sdk_chat_input(&mut self, conn: ConnId, recipient: Recipient, message: arrow_protocol::packets::chat_commands::ChatMessage, tick: u64) -> Result<(), ActionFault> {
        if self.pending_teleport(conn) {
            rejected_chat(conn, recipient, "waiting for teleport acknowledgement", &mut self.sdk_owners())?;
            return Err(ActionFault::input("waiting for teleport acknowledgement"));
        }
        let action_seed = self.next_action_seed(recipient.player, tick)?;
        let mut owners = SdkOwners { config: &self.config, state: &mut self.state,
            connections: &mut self.connections, dispatcher: &mut self.post_commit,
            metrics: self.inbox.metrics_mut(), command_overflows: &mut self.sdk_command_overflows,
            callback_faults: &mut self.sdk_callback_faults, unsupported_sdk_commands: &mut self.unsupported_sdk_commands };
        if let Some(command) = route_chat(&mut self.sdk, conn, recipient, message, &mut owners)? {
            self.run_command_line(conn, recipient, &command, action_seed)?;
        }
        Ok(())
    }

    fn event_free_input(&mut self, conn: ConnId, recipient: Recipient, packet: EventFreePacket, tick: u64) -> Result<(), ActionFault> {
        if self.pending_teleport(conn) {
            if matches!(&packet, EventFreePacket::Command(_)) {
                rejected_chat(conn, recipient, "waiting for teleport acknowledgement", &mut self.sdk_owners())?;
            }
            return Err(ActionFault::input("waiting for teleport acknowledgement"));
        }
        let action_seed = self.next_action_seed(recipient.player, tick)?;
        let route = {
            let mut owners = PacketOwners { state: &mut self.state, dispatcher: &mut self.post_commit,
                official: &self.official, mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata, action_seed, offline_login: self.config.offline_login };
            let (_, mut sink) = self.connections.publish_owners(self.inbox.metrics_mut());
            route_event_free_packet(packet, recipient, &mut owners, &mut sink).map_err(|error| packet_route_fault(conn, error))?
        };
        match route {
            EventFreeRoute::Flow { outcome, unexpected_event } => {
                if let Some(reason) = unexpected_event {
                    self.dispose_action_fault(ActionFault::plugin("event-free action hook", reason)).map_err(engine_action_fault)?;
                }
                if let Some(fault) = ActionFault::from_flow(&outcome, &self.post_commit) { return Err(fault); }
            }
            EventFreeRoute::Command { run, unexpected_event } => self.finish_command(conn, run, unexpected_event)?,
        }
        Ok(())
    }

    pub(super) fn run_action(&mut self, conn: ConnId, raw: RawPacket, tick: u64) -> Result<(), ActionFault> {
        let packet = PlayIngressPacket::decode(raw).map_err(|error| packet_route_fault(conn, error))?;
        match packet {
            PlayIngressPacket::AcceptTeleportation(ack) => {
                if let Some((player, generation)) = self.connections.confirm_teleport(conn, ack.teleport_id) {
                    let mut owners = SdkOwners { config: &self.config, state: &mut self.state,
                        connections: &mut self.connections, dispatcher: &mut self.post_commit,
                        metrics: self.inbox.metrics_mut(), command_overflows: &mut self.sdk_command_overflows,
                        callback_faults: &mut self.sdk_callback_faults, unsupported_sdk_commands: &mut self.unsupported_sdk_commands };
                    player_join(&mut self.sdk, conn, player, generation, &mut owners)?;
                    self.reconcile_visibility().map_err(engine_action_fault)?;
                    self.publish_player_wire().map_err(engine_action_fault)?;
                }
                Ok(())
            }
            PlayIngressPacket::ChunkBatchReceived => Ok(()),
            PlayIngressPacket::Mining(action) => {
                let recipient = self.play_recipient(conn)?;
                let outcome = if self.pending_teleport(conn) {
                    Err(ActionFault::input("waiting for teleport acknowledgement"))
                } else if self.state.world.block_state(action.target()).is_none() {
                    Err(ActionFault::input("mining/use target is unloaded or outside world height"))
                } else {
                    let action_seed = self.next_action_seed(recipient.player, tick)?;
                    self.mining_action(conn, recipient, &action, tick, action_seed)
                };
                // Reject, isolated footprint and plugin failure still require
                // real disposition, including during initial Play teleport.
                if !matches!(&outcome, Err(ActionFault::ConnectionFault { .. } | ActionFault::InvariantFault(_))) {
                    self.acknowledge_action(conn, recipient, &action)?;
                }
                outcome
            }
            PlayIngressPacket::UnsupportedPlayerAction(action) => self.reject_player_action(conn, self.play_recipient(conn)?, action),
            PlayIngressPacket::Chat(message) => self.sdk_chat_input(conn, self.play_recipient(conn)?, *message, tick),
            PlayIngressPacket::EventFree(packet) => self.event_free_input(conn, self.play_recipient(conn)?, packet, tick),
            PlayIngressPacket::Unsupported { packet_id } => {
                self.play_recipient(conn)?;
                Err(ActionFault::input(format!("packet {packet_id} outside N2 ingress")))
            }
        }
    }

    fn mining_action(&mut self, conn: ConnId, recipient: Recipient, action: &MiningAction, tick: u64, action_seed: u64) -> Result<(), ActionFault> {
        let world = self.registry.world_ref(PRIMARY_WORLD).map_err(|e| ActionFault::InvariantFault(e.to_string()))?
            .ok_or_else(|| ActionFault::InvariantFault("registered overworld missing".into()))?;
        let (breaker, before) = {
            let player = self.state.players.get(recipient.player)
                .filter(|p| p.conn_gen() == recipient.conn_gen)
                .ok_or_else(|| ActionFault::protocol(conn, "mining actor unavailable/stale"))?;
            (player.entity_id(), mining_crack_state(player.mining_session().state))
        };
        let dispatch = {
            let mut owners = PacketOwners { state: &mut self.state, dispatcher: &mut self.post_commit,
                official: &self.official, mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata, action_seed, offline_login: self.config.offline_login };
            let read = self.connections.read_directory();
            run_mining_action(action, recipient, world, tick, &mut owners, &mut self.sdk, &read)
        };
        let Some(dispatch) = dispatch else {
            return if action.sequence().is_some() { Err(ActionFault::input("no supported transform/action plan")) } else { Ok(()) };
        };
        let outcome_fault = match ActionFault::from_flow(&dispatch.outcome, &self.post_commit) {
            Some(fault @ (ActionFault::EntityOrFootprintIsolation { .. } | ActionFault::InvariantFault(_))) => {
                self.dispose_action_fault(fault).map_err(engine_action_fault)?;
                None
            }
            other => other,
        };
        // Callbacks may reject or fail independently, even after actual
        // commit. Dispose their faults and continue sequence acknowledgement.
        if let Some(pre) = dispatch.pre {
            match pre {
                Ok(pre) => execute_dispatch(pre.dispatch, &mut self.sdk_owners()).map_err(engine_action_fault)?,
                Err(error) => self.dispose_action_fault(ActionFault::plugin("mining pre-event SDK", error.to_string())).map_err(engine_action_fault)?,
            }
        }
        if let Some(post) = dispatch.post {
            match post {
                Ok(post) => execute_dispatch(post.dispatch, &mut self.sdk_owners()).map_err(engine_action_fault)?,
                Err(error) => self.dispose_action_fault(ActionFault::plugin("mining post-event SDK", error.to_string())).map_err(engine_action_fault)?,
            }
        }
        let after = self.state.players.get(recipient.player)
            .and_then(|player| mining_crack_state(player.mining_session().state));
        if let Err(error) = self.connections.publish_crack_change(CrackChange { breaker, before, after },
            &self.state, self.inbox.metrics_mut(), self.config.network.critical_cap)
        {
            // No frame was created by this failed crack projection. The
            // authoritative action outcome and ACK are still disposed;
            // do not invent a generation or close an unrelated observer.
            tracing::warn!(?breaker,%error,"mining crack visual projection rejected");
        }
        if let Some(fault) = outcome_fault { return Err(fault); }
        Ok(())
    }

    pub(super) fn player_actions(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let mut processed = 0;
        for _ in 0..self.inputs.len() {
            let Some((conn, input)) = self.inputs.pop_front() else { break };
            if self.connections.has_pending_action_correction(conn) || self.connections.awaiting_initial_play(conn) {
                self.inputs.push_back((conn, input));
                self.inbox.metrics_mut().deferred_count += 1;
                continue;
            }
            if !self.connections.entries.contains_key(&conn) {
                self.inbox.metrics_mut().rejected_count += 1;
                continue;
            }
            if let Err(fault) = self.run_action(conn, input.packet, tick) {
                self.dispose_action_fault(fault)?;
            }
            processed += 1;
        }
        let active = self.state.players.iter().filter_map(|(id, player)| {
            let target = player.mining_session().state.target()?;
            let recipient = self.connections.read_directory().recipient(id)?;
            let conn = *self.connections.active_by_player.get(&id)?;
            Some((conn, recipient, target))
        }).collect::<Vec<_>>();
        for (conn, recipient, target) in active {
            let action_seed = self.action_sequences.next_seed(self.config.world_seed, tick, recipient.player)?;
            if let Err(fault) = self.mining_action(conn, recipient, &MiningAction::Tick(target), tick, action_seed) {
                self.dispose_action_fault(fault)?;
            }
        }
        Ok(processed)
    }
}

pub(super) fn mining_crack_state(
    state: arrow_game::mining::MiningState,
) -> Option<(arrow_game::types::BlockPos, u8)> {
    use arrow_game::mining::MiningState;
    match state {
        MiningState::Mining { target, progress, .. } | MiningState::DelayedDestroy { target, progress, .. }
            if progress.is_finite() && progress >= 0.0 => Some((target, (progress * 10.0).floor().clamp(0.0, 9.0) as u8)),
        _ => None,
    }
}

impl ConnectionLifecycle {
    pub(super) fn publish_crack_change(
        &mut self, transition: CrackChange, state: &EngineState,
        metrics: &mut InboxMetrics, cap: usize,
    ) -> Result<(), CrackPublicationError> {
        use crate::features::mining::{CrackStage, publish_crack};
        use crate::state::world::SpatialId;
        let CrackChange { breaker, before, after } = transition;
        let clearing = before.filter(|(target, _)| after.is_none_or(|(new, _)| *target != new));
        let visible = after.filter(|new| Some(*new) != before);
        for (target, stage) in clearing.map(|(pos, _)| (pos, CrackStage::Clear)).into_iter()
            .chain(visible.map(|(pos, level)| (pos, CrackStage::Visible(level))))
        {
            let center = Vec3d::new(f64::from(target.x) + 0.5, f64::from(target.y) + 0.5, f64::from(target.z) + 0.5);
            let query = state.world.spatial().query_radius(center, crate::publish::VISIBILITY_RADIUS)
                .map_err(|e| CrackPublicationError(format!("{e:?}")))?;
            let recipients = query.entries.iter().filter_map(|entry| match entry.id {
                SpatialId::Player(player) => self.read_directory().recipient(player),
                SpatialId::Entity(_) => None,
            }).collect::<Vec<_>>();
            let report = {
                let (_, mut sink) = self.publish_owners(metrics);
                publish_crack(&mut sink, &recipients, breaker, target, stage).map_err(|e| CrackPublicationError(e.to_string()))?
            };
            let observed = self.retain_publication(report, cap);
            if observed.indeterminate_frames != 0 {
                tracing::warn!(frames=observed.indeterminate_frames, "crack publication closed affected connection(s)");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
#[error("mining crack publication: {0}")]
pub(super) struct CrackPublicationError(String);

pub(super) struct CrackChange {
    pub(super) breaker: arrow_game::types::EntityId,
    pub(super) before: Option<(arrow_game::types::BlockPos, u8)>,
    pub(super) after: Option<(arrow_game::types::BlockPos, u8)>,
}
