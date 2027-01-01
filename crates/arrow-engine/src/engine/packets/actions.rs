//! Play packet classification, action sequencing, mining planning and disposal.

use std::collections::BTreeMap;

use arrow_game::change::{PlannedTx, Precondition, Reject, RejectCode, ResyncHint, StateOp};
use arrow_game::types::{BlockPos, BlockRead, DeterministicRng, GameMode, PlayerId};
use arrow_protocol::packets::inventory::{ContainerClickC2S, ContainerCloseC2S};
use arrow_protocol::packets::play::{
    AcceptTeleportation, ChunkBatchReceived, PlayerAction, PlayerLoaded, UseItemOn,
};
use arrow_protocol::{PacketReader, ProtocolError, RawPacket, ServerboundPacket};
use arrow_sdk::{HostEvent, PlayerRef, abi::WorldRef};

use super::{
    CrackChange, EventFreePacket, MiningAction, PacketOwners, PacketRouteError, mining_crack_state,
};
use crate::engine::{
    ArrowEngine, PRIMARY_WORLD,
    fault::{ActionFault, EngineFault, IsolationScope},
    sdk::{SdkOwners, execute_dispatch, player_join},
};
use crate::features::{
    chat::decode_chat,
    flight::decode_flight,
    inventory::decode_inventory_packet,
    mining::{
        BlockBreakFacts, DigAction, MiningFlowDispatch, MiningPlanningRead, block_break_event,
        decode_player_action, decode_use_item_on, derive_n2_mining_dig_facts,
        derive_n2_mining_transform_facts, n2_mining_reach, run_mining_plan,
        tool_transform_interact_event,
    },
    movement::decode_movement,
};
use crate::flow::FlowReadView;
use crate::net::ConnId;
use crate::official::OfficialData;
use crate::publish::{Recipient, RecipientRead};
use crate::sdk::{ConnDeliveryRead, SdkHost};
use crate::state::shared::GameRuleValue;

/// §9.2 Redline ②: domain-positioned SplitMix64 mixing of the four
/// deterministic action coordinates. No shared mutable RNG stream.
pub(in crate::engine) fn derive_action_seed(
    world_seed: i64,
    tick: u64,
    actor: u64,
    seq: u64,
) -> u64 {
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
pub(in crate::engine) struct ActionSequences {
    tick: Option<u64>,
    next_by_player: BTreeMap<PlayerId, u64>,
}

impl ActionSequences {
    pub(in crate::engine) fn next_seed(
        &mut self,
        world_seed: i64,
        tick: u64,
        actor: PlayerId,
    ) -> Result<u64, EngineFault> {
        if self.tick != Some(tick) {
            self.next_by_player.clear();
            self.tick = Some(tick);
        }
        let seq = self.next_by_player.entry(actor).or_default();
        let seed = super::derive_action_seed(world_seed, tick, actor.0, *seq);
        *seq = seq.checked_add(1).ok_or_else(|| {
            EngineFault::InvariantFault("player action sequence exhausted".into())
        })?;
        Ok(seed)
    }
}
/// The first match classifies exactly the real protocol-777 Play inputs;
/// downstream matches are exhaustive over these owner-specific variants.
enum PlayIngressPacket {
    AcceptTeleportation(AcceptTeleportation),
    ChunkBatchReceived(ChunkBatchReceived),
    PlayerLoaded(PlayerLoaded),
    EventFree(EventFreePacket),
    ContainerClick(ContainerClickC2S),
    ContainerClose(ContainerCloseC2S),
    // Chat carries an inline 256-byte signature; keep the hot movement/router enum small.
    Chat(Box<arrow_protocol::packets::chat_commands::ChatMessage>),
    Mining(MiningAction),
    UnsupportedPlayerAction(PlayerAction),
    Unsupported { packet_id: i32 },
}
fn decode_exact<T: ServerboundPacket>(packet: &RawPacket) -> Result<T, ProtocolError> {
    let mut reader = PacketReader::new(&packet.payload);
    let decoded = T::decode(&mut reader)?;
    if !reader.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id: packet.id,
            remaining: reader.remaining(),
        });
    }
    Ok(decoded)
}

impl PlayIngressPacket {
    fn decode(packet: RawPacket) -> Result<Self, PacketRouteError> {
        use arrow_protocol::packets::{
            chat_commands::ChatMessage,
            inventory::{ItemStack as WireItemStack, SetCarriedItemC2S},
            play::{
                ChatCommand, MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MovePlayerStatusOnly,
            },
            play_c2s_session_chat::ChatCommandSignedC2S,
            vanilla_play::{PlayerAbilitiesC2S, SetCreativeModeSlotC2S},
        };
        type CreativeSlot = SetCreativeModeSlotC2S<WireItemStack>;
        let route = match packet.id {
            AcceptTeleportation::PACKET_ID => Self::AcceptTeleportation(decode_exact(&packet)?),
            ChunkBatchReceived::PACKET_ID => Self::ChunkBatchReceived(decode_exact(&packet)?),
            PlayerLoaded::PACKET_ID => match decode_exact(&packet) {
                Ok(loaded) => Self::PlayerLoaded(loaded),
                // Preserve the prior Unsupported rejection and its connection
                // identity check for malformed advisory bodies.
                Err(_) => Self::Unsupported {
                    packet_id: packet.id,
                },
            },
            PlayerAction::PACKET_ID => match decode_player_action(decode_exact(&packet)?) {
                Ok(dig) => Self::Mining(MiningAction::Dig(dig)),
                Err(action) => Self::UnsupportedPlayerAction(action),
            },
            UseItemOn::PACKET_ID => Self::Mining(MiningAction::Transform(decode_use_item_on(
                decode_exact(&packet)?,
            ))),
            MovePlayerPos::PACKET_ID
            | MovePlayerPosRot::PACKET_ID
            | MovePlayerRot::PACKET_ID
            | MovePlayerStatusOnly::PACKET_ID => Self::EventFree(EventFreePacket::Movement(
                decode_movement(packet.id, &packet.payload)?
                    .ok_or(PacketRouteError::FeatureRouteMismatch)?,
            )),
            PlayerAbilitiesC2S::PACKET_ID => Self::EventFree(EventFreePacket::Flight(
                decode_flight(packet.id, &packet.payload)?
                    .ok_or(PacketRouteError::FeatureRouteMismatch)?,
            )),
            ContainerClickC2S::PACKET_ID => Self::ContainerClick(decode_exact(&packet)?),
            ContainerCloseC2S::PACKET_ID => Self::ContainerClose(decode_exact(&packet)?),
            SetCarriedItemC2S::PACKET_ID | CreativeSlot::PACKET_ID => {
                Self::EventFree(EventFreePacket::Inventory(
                    decode_inventory_packet(&packet)?
                        .ok_or(PacketRouteError::FeatureRouteMismatch)?,
                ))
            }
            ChatMessage::PACKET_ID => Self::Chat(Box::new(
                decode_chat(packet.id, &packet.payload)?
                    .ok_or(PacketRouteError::FeatureRouteMismatch)?,
            )),
            ChatCommand::PACKET_ID | ChatCommandSignedC2S::PACKET_ID => {
                Self::EventFree(EventFreePacket::Command(packet))
            }
            packet_id => Self::Unsupported { packet_id },
        };
        Ok(route)
    }
}
// R332: bounded N2 effective facts, grounded in the current world and
// current inventory. W11 resolves the official tool/effect rules; no second
// effect multiplier or hardcoded numeric registry identities.
fn invalid_facts(target: BlockPos, message: impl Into<String>) -> Reject {
    Reject::new(
        RejectCode::RuleViolation,
        message,
        Some(ResyncHint::Block(target)),
    )
}
fn block_break_payload(
    view: FlowReadView<'_>,
    official: &OfficialData,
    plan: &PlannedTx,
    recipient: Recipient,
    target: BlockPos,
    world: WorldRef,
) -> Result<HostEvent, Reject> {
    let Some(state) = plan.preconditions().iter().find_map(|p| match p {
        Precondition::BlockStateIs { pos, expected } if *pos == target => Some(*expected),
        _ => None,
    }) else {
        return Err(invalid_facts(
            target,
            "mining plan has no authoritative preimage",
        ));
    };
    if view.world.block_state(target) != Some(state)
        || !plan
            .operations()
            .iter()
            .any(|op| matches!(op,
                StateOp::SetBlock { pos, state } | StateOp::RemoveBlockEntity { pos, new_state: state }
                    if *pos == target && *state == arrow_game::types::BlockStateId::AIR))
    {
        return Err(invalid_facts(target, "mining plan world preimage mismatch"));
    }
    let current = view
        .players
        .get(recipient.player)
        .filter(|p| p.conn_gen() == recipient.conn_gen)
        .ok_or_else(|| invalid_facts(target, "mining event actor stale"))?;
    let enabled = match view.shared.game_rule("minecraft:block_drops") {
        Some(GameRuleValue::Bool(value)) => value,
        _ => return Err(invalid_facts(target, "missing block_drops gamerule")),
    };
    block_break_event(
        official,
        BlockBreakFacts {
            world,
            player: PlayerRef::from_host(*current.uuid().as_bytes(), recipient.conn_gen.0),
            pos: target,
            state,
            exp_to_drop: 0,
            drop_items: enabled && current.mode() != GameMode::Creative,
        },
    )
    .map_err(|e| invalid_facts(target, e.to_string()))
}

/// Actual vertical planning, typed event, sealed transaction and callback
/// batches. The caller must handle resync/sequence and all returned results.
pub(in crate::engine) fn run_mining_action(
    action: &MiningAction,
    recipient: Recipient,
    world: WorldRef,
    tick: u64,
    owners: &mut PacketOwners<'_>,
    sdk: &mut SdkHost,
    delivery: &dyn ConnDeliveryRead,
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
            let facts = view
                .players
                .get(recipient.player)
                .filter(|p| p.conn_gen() == recipient.conn_gen)
                .ok_or_else(|| invalid_facts(target, "stale abort player"));
            facts
                .and_then(|record| planning.plan_abort(*packet, n2_mining_reach(record)))
                .map(Some)
        }
        MiningAction::Dig(packet) => view
            .players
            .get(recipient.player)
            .filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| invalid_facts(target, "stale dig player"))
            .and_then(|player| derive_n2_mining_dig_facts(official, view.world, player, target))
            .and_then(|facts| planning.plan_dig(*packet, facts, action_rng))
            .map(Some),
        MiningAction::Tick(_) => view
            .players
            .get(recipient.player)
            .filter(|p| p.conn_gen() == recipient.conn_gen)
            .ok_or_else(|| invalid_facts(target, "stale mining tick player"))
            .and_then(|player| derive_n2_mining_dig_facts(official, view.world, player, target))
            .and_then(|facts| planning.plan_tick(facts, action_rng)),
        MiningAction::Transform(packet) => {
            if packet.world_border_hit
                || packet
                    .cursor
                    .iter()
                    .any(|coordinate| !coordinate.is_finite() || !(0.0..=1.0).contains(coordinate))
            {
                Err(invalid_facts(target, "invalid transform hit"))
            } else {
                view.players
                    .get(recipient.player)
                    .filter(|p| p.conn_gen() == recipient.conn_gen)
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
                official,
                view,
                world,
                recipient.player,
                recipient.conn_gen,
                *packet,
            )
            .map_err(|e| invalid_facts(target, e.to_string()))
            .map(Some),
            _ => block_break_payload(view, official, plan, recipient, target, world).map(Some),
        },
        _ => Ok(None),
    };
    let (plan, payload) = match payload {
        Ok(payload) => (plan, payload),
        Err(error) => (Err(error), None),
    };
    Some(run_mining_plan(
        &mut executor,
        plan,
        sdk,
        delivery,
        payload.as_ref(),
    ))
}
pub(super) fn engine_action_fault(error: EngineFault) -> ActionFault {
    ActionFault::from(error)
}

pub(super) fn packet_route_fault(conn: ConnId, error: PacketRouteError) -> ActionFault {
    match error {
        PacketRouteError::Protocol(error) => ActionFault::protocol(conn, error),
        PacketRouteError::StaleRecipient => {
            ActionFault::protocol(conn, "packet ingress stale player generation")
        }
        error @ (PacketRouteError::CommandRouteMismatch
        | PacketRouteError::FeatureRouteMismatch) => ActionFault::input(error.to_string()),
    }
}
impl ArrowEngine {
    /// Dispose exactly one scoped fault; only true invariant failure crosses
    /// the scheduler boundary. Indeterminate plans remain owned by flow.
    pub(in crate::engine) fn dispose_action_fault(
        &mut self,
        fault: ActionFault,
    ) -> Result<(), EngineFault> {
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
                    IsolationScope::Footprint { ticket, footprint } => {
                        tracing::warn!(ticket, ?footprint, %reason, "actual commit footprint isolated")
                    }
                }
                self.connections.entity_isolations =
                    self.connections.entity_isolations.saturating_add(1);
            }
            ActionFault::Fatal(error) => return Err(error),
            ActionFault::InvariantFault(reason) => return Err(EngineFault::InvariantFault(reason)),
        }
        Ok(())
    }
    /// A sequence ACK says the input was disposed, NOT that a game
    /// mutation committed. Unloaded blocks never acquire invented air.
    pub(super) fn acknowledge_target(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        target: BlockPos,
        sequence: i32,
    ) -> Result<(), ActionFault> {
        match self.state.world.block_state(target) {
            Some(state) => self.connections.mining_ack(
                conn,
                crate::engine::delivery::MiningCorrection {
                    recipient,
                    target,
                    state,
                    sequence,
                },
                self.inbox.metrics_mut(),
                self.config.network.critical_cap,
            ),
            None => self.connections.publish_sequence_ack_only(
                conn,
                recipient,
                sequence,
                self.inbox.metrics_mut(),
                self.config.network.critical_cap,
            ),
        }
        .map_err(|e| ActionFault::transport(conn, e))
    }

    fn acknowledge_action(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        action: &MiningAction,
    ) -> Result<(), ActionFault> {
        let Some(sequence) = action.sequence() else {
            return Ok(());
        };
        self.acknowledge_target(conn, recipient, action.target(), sequence)
    }
    pub(super) fn next_action_seed(
        &mut self,
        player: PlayerId,
        tick: u64,
    ) -> Result<u64, ActionFault> {
        self.action_sequences
            .next_seed(self.config.world_seed, tick, player)
            .map_err(engine_action_fault)
    }
    pub(in crate::engine) fn run_action(
        &mut self,
        conn: ConnId,
        raw: RawPacket,
        tick: u64,
    ) -> Result<(), ActionFault> {
        self.connections
            .mark_unrouted_inventory_prediction(conn, &raw, &self.state.players);
        let packet =
            PlayIngressPacket::decode(raw).map_err(|error| packet_route_fault(conn, error))?;
        match packet {
            PlayIngressPacket::AcceptTeleportation(ack) => {
                if let Some((player, generation)) =
                    self.connections.confirm_teleport(conn, ack.teleport_id)
                {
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
                    player_join(&mut self.sdk, conn, player, generation, &mut owners)?;
                }
                Ok(())
            }
            PlayIngressPacket::ChunkBatchReceived(ack) => {
                // The initial batch precedes PlayerPosition on the wire, so
                // feedback can precede the teleport ACK. It affects only this
                // generation's delivery pacing, never gameplay readiness.
                if let Some(recipient) = self.connections.play_recipient(conn)
                    && self
                        .state
                        .players
                        .get(recipient.player)
                        .is_some_and(|record| record.conn_gen() == recipient.conn_gen)
                {
                    self.connections
                        .receive_chunk_batch(recipient, ack.chunks_per_tick);
                }
                Ok(())
            }
            PlayIngressPacket::PlayerLoaded(PlayerLoaded) => {
                let recipient = self.play_recipient(conn)?;
                if self.pending_teleport(conn)
                    || self
                        .state
                        .players
                        .get(recipient.player)
                        .is_none_or(|record| record.conn_gen() != recipient.conn_gen)
                {
                    return Err(ActionFault::input(format!(
                        "packet {} outside N2 ingress",
                        PlayerLoaded::PACKET_ID
                    )));
                }
                // Advisory only: the teleport ACK owns readiness and SDK join.
                Ok(())
            }
            PlayIngressPacket::Mining(action) => {
                let recipient = self.play_recipient(conn)?;
                if let MiningAction::Transform(candidate) = &action {
                    self.connections.mark_hand_inventory_prediction(
                        recipient,
                        candidate.hand,
                        &self.state.players,
                    );
                }
                let outcome = if self.pending_teleport(conn) {
                    Err(ActionFault::input("waiting for teleport acknowledgement"))
                } else if self.state.world.block_state(action.target()).is_none() {
                    Err(ActionFault::input(
                        "mining/use target is unloaded or outside world height",
                    ))
                } else if let MiningAction::Transform(candidate) = &action
                    && crate::engine::delivery::container::supported_container(
                        &self.state.world,
                        &self.official,
                        candidate.target,
                    )
                {
                    self.open_container_menu(conn, recipient, *candidate, tick)
                } else {
                    let action_seed = self.next_action_seed(recipient.player, tick)?;
                    self.mining_action(conn, recipient, &action, tick, action_seed)
                };
                // Reject, isolated footprint and plugin failure still require
                // real disposition, including during initial Play teleport.
                if !matches!(
                    &outcome,
                    Err(ActionFault::ConnectionFault { .. }
                        | ActionFault::InvariantFault(_)
                        | ActionFault::Fatal(_))
                ) {
                    self.acknowledge_action(conn, recipient, &action)?;
                }
                outcome
            }
            PlayIngressPacket::ContainerClick(packet) => {
                let recipient = self.play_recipient(conn)?;
                self.connections
                    .mark_inventory_click_prediction(recipient, &packet);
                if self
                    .connections
                    .menus()
                    .active(recipient.player, recipient.conn_gen)
                    .is_none()
                {
                    self.event_free_input(
                        conn,
                        recipient,
                        EventFreePacket::Inventory(
                            crate::features::inventory::InventoryIngress::ContainerClick(packet),
                        ),
                        tick,
                    )
                } else {
                    self.container_click(conn, recipient, &packet, tick)
                }
            }
            PlayIngressPacket::ContainerClose(packet) => {
                let recipient = self.play_recipient(conn)?;
                self.connections.mark_inventory_close_prediction(recipient);
                self.container_close(conn, recipient, packet, tick)
            }
            PlayIngressPacket::UnsupportedPlayerAction(action) => {
                let recipient = self.play_recipient(conn)?;
                self.connections.mark_inventory_player_action_prediction(
                    recipient,
                    action.status,
                    &self.state.players,
                );
                self.reject_player_action(conn, recipient, action)
            }
            PlayIngressPacket::Chat(message) => {
                self.sdk_chat_input(conn, self.play_recipient(conn)?, *message, tick)
            }
            PlayIngressPacket::EventFree(packet) => {
                let recipient = self.play_recipient(conn)?;
                if let EventFreePacket::Inventory(action) = &packet {
                    self.connections
                        .mark_inventory_ingress_prediction(recipient, action);
                }
                self.event_free_input(conn, recipient, packet, tick)
            }
            PlayIngressPacket::Unsupported { packet_id } => {
                self.play_recipient(conn)?;
                Err(ActionFault::input(format!(
                    "packet {packet_id} outside N2 ingress"
                )))
            }
        }
    }
    fn mining_action(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        action: &MiningAction,
        tick: u64,
        action_seed: u64,
    ) -> Result<(), ActionFault> {
        let world = self
            .registry
            .world_ref(PRIMARY_WORLD)
            .map_err(|e| ActionFault::InvariantFault(e.to_string()))?
            .ok_or_else(|| ActionFault::InvariantFault("registered overworld missing".into()))?;
        let (breaker, before) = {
            let player = self
                .state
                .players
                .get(recipient.player)
                .filter(|p| p.conn_gen() == recipient.conn_gen)
                .ok_or_else(|| ActionFault::protocol(conn, "mining actor unavailable/stale"))?;
            (
                player.entity_id(),
                mining_crack_state(player.mining_session().state),
            )
        };
        let had_container = self
            .state
            .world
            .block_entity(action.target())
            .is_some_and(|be| be.container().is_some());
        let dispatch = {
            let mut owners = PacketOwners {
                state: &mut self.state,
                dispatcher: &mut self.post_commit,
                official: &self.official,
                mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata,
                action_seed,
                offline_login: self.config.offline_login,
            };
            let read = self.connections.read_directory();
            super::run_mining_action(
                action,
                recipient,
                world,
                tick,
                &mut owners,
                &mut self.sdk,
                &read,
            )
        };
        let Some(dispatch) = dispatch else {
            return if action.sequence().is_some() {
                Err(ActionFault::input("no supported transform/action plan"))
            } else {
                Ok(())
            };
        };
        if had_container
            && matches!(&dispatch.outcome, crate::flow::FlowOutcome::Applied(_))
            && self.state.world.block_entity(action.target()).is_none()
        {
            // Only a sealed removal invalidates live bindings. The existing
            // menu owner returns cursors and closes all stale halves before
            // another gameplay action; failure is disposed, never replayed.
            self.sweep_active_menus(tick).map_err(engine_action_fault)?;
        }
        let outcome_fault = match ActionFault::from_flow(&dispatch.outcome, &self.post_commit) {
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
        // Callbacks may reject or fail independently, even after actual
        // commit. Dispose their faults and continue sequence acknowledgement.
        if let Some(pre) = dispatch.pre {
            match pre {
                Ok(pre) => execute_dispatch(pre.dispatch, &mut self.sdk_owners())
                    .map_err(engine_action_fault)?,
                Err(error) => self
                    .dispose_action_fault(ActionFault::plugin(
                        "mining pre-event SDK",
                        error.to_string(),
                    ))
                    .map_err(engine_action_fault)?,
            }
        }
        if let Some(post) = dispatch.post {
            match post {
                Ok(post) => execute_dispatch(post.dispatch, &mut self.sdk_owners())
                    .map_err(engine_action_fault)?,
                Err(error) => self
                    .dispose_action_fault(ActionFault::plugin(
                        "mining post-event SDK",
                        error.to_string(),
                    ))
                    .map_err(engine_action_fault)?,
            }
        }
        let after = self
            .state
            .players
            .get(recipient.player)
            .and_then(|player| mining_crack_state(player.mining_session().state));
        if let Err(error) = self.connections.publish_crack_change(
            CrackChange {
                breaker,
                before,
                after,
            },
            &self.state,
            self.inbox.metrics_mut(),
            self.config.network.critical_cap,
        ) {
            // No frame was created by this failed crack projection. The
            // authoritative action outcome and ACK are still disposed;
            // do not invent a generation or close an unrelated observer.
            tracing::warn!(?breaker,%error,"mining crack visual projection rejected");
        }
        if let Some(fault) = outcome_fault {
            return Err(fault);
        }
        Ok(())
    }
    pub(in crate::engine) fn player_actions(&mut self, tick: u64) -> Result<usize, EngineFault> {
        let mut processed = 0;
        for _ in 0..self.inputs.len() {
            let Some((conn, input)) = self.inputs.pop_front() else {
                break;
            };
            if self.connections.has_pending_action_correction(conn)
                || self.connections.awaiting_initial_play(conn)
            {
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
        let mut active = Vec::new();
        for id in self.state.players.active_miners() {
            let target = self
                .state
                .players
                .get(id)
                .and_then(|player| player.mining_session().state.target())
                .ok_or_else(|| {
                    EngineFault::InvariantFault("active miner index has no committed target".into())
                })?;
            if let (Some(recipient), Some(&conn)) = (
                self.connections.read_directory().recipient(id),
                self.connections.active_by_player.get(&id),
            ) {
                active.push((conn, recipient, target));
            }
        }
        for (conn, recipient, target) in active {
            let action_seed =
                self.action_sequences
                    .next_seed(self.config.world_seed, tick, recipient.player)?;
            if let Err(fault) = self.mining_action(
                conn,
                recipient,
                &MiningAction::Tick(target),
                tick,
                action_seed,
            ) {
                self.dispose_action_fault(fault)?;
            }
        }
        self.sweep_active_menus(tick)?;
        Ok(processed)
    }
}
