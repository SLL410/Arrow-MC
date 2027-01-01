//! Packet decoding and feature ingress. Real game/feature owners plan changes.

mod actions;
mod container;
mod inventory;
mod movement;

pub(super) use actions::{ActionSequences, derive_action_seed, run_mining_action};
pub(super) use movement::{mining_crack_state, route_command_line};

use arrow_game::change::{PlannedTx, PostEventSpec, PreEventDecision, PreEventSpec};
use arrow_game::types::BlockPos;
use arrow_protocol::{ProtocolError, RawPacket};
use thiserror::Error;

use super::EngineState;
use crate::features::{
    command::{CommandMetadata, CommandRun},
    inventory::InventoryIngress,
    mining::{DigPacket, MiningTables, TransformCandidate},
    movement::MovementPacket,
};
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowReadView, PostCommitDispatcher, PostEventDelivery,
    PostEventHook, PreEventHook,
};
use crate::official::OfficialData;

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
        CommitExecutor::new_with_official(
            &mut self.state.world,
            &mut self.state.players,
            &mut self.state.entities,
            &mut self.state.shared,
            self.dispatcher,
            self.official,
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
    Flow {
        outcome: FlowOutcome,
        unexpected_event: Option<String>,
    },
    Command {
        run: CommandRun,
        unexpected_event: Option<String>,
    },
}

enum EventFreePacket {
    Movement(MovementPacket),
    Flight(arrow_protocol::packets::vanilla_play::PlayerAbilitiesC2S),
    Inventory(InventoryIngress),
    Command(RawPacket),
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

#[derive(Debug, Error)]
#[error("mining crack publication: {0}")]
pub(super) struct CrackPublicationError(String);

pub(super) struct CrackChange {
    pub(super) breaker: arrow_game::types::EntityId,
    pub(super) before: Option<(arrow_game::types::BlockPos, u8)>,
    pub(super) after: Option<(arrow_game::types::BlockPos, u8)>,
}
