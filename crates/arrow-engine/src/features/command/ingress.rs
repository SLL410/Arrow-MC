use arrow_protocol::RawPacket;
use arrow_protocol::packets::{
    ServerboundPacket, play::ChatCommand, play_c2s_session_chat::ChatCommandSignedC2S,
};
use arrow_protocol::types::{PacketReader, ProtocolError, ProtocolResult};

/// A decoded wire command: a signed envelope is not authentication proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandPacket {
    Unsigned(ChatCommand),
    Signed(ChatCommandSignedC2S),
}

/// Decode exactly one command body without misrouting another play packet or
/// accepting trailing bytes as another command. D-008 execution policy is
/// enforced separately at the session/flow boundary.
pub fn decode_command_packet(packet: &RawPacket) -> ProtocolResult<Option<CommandPacket>> {
    let mut reader = PacketReader::new(packet.payload.as_ref());
    let decoded = match packet.id {
        ChatCommand::PACKET_ID => CommandPacket::Unsigned(ChatCommand::decode(&mut reader)?),
        ChatCommandSignedC2S::PACKET_ID => {
            CommandPacket::Signed(ChatCommandSignedC2S::decode(&mut reader)?)
        }
        _ => return Ok(None),
    };
    if !reader.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id: packet.id,
            remaining: reader.remaining(),
        });
    }
    Ok(Some(decoded))
}

use super::resolver::{CommandMetadata, EngineCommandResolver};
use crate::features::mining::MiningTables;
use crate::flow::{
    CommitExecutor, FlowOutcome, FlowRunner, PostCommitDispatcher, PostEventHook, PreEventHook,
};
use crate::official::OfficialData;
use crate::publish::{PublishError, PublishReport, PublishSink, Recipient, publish_system_chat};
use crate::state::{
    entity::EntityStore, player::PlayerStore, shared::SharedStore, world::WorldState,
};
use arrow_game::change::{PlannedTx, Reject, RejectCode, StateOp};
use arrow_game::command::{CommandFeedback, CommandPlan, dispatch_with_feedback};
use arrow_game::types::BlockPos;
use arrow_protocol::state::ProtocolState;
use arrow_protocol::{NbtTag, packets::play::SystemChat};

/// Feedback reflects the actual flow result, not a successful parse. Retain
/// the publication report: critical frames may still be pending delivery.
fn publish_feedback(
    sink: &mut impl PublishSink,
    recipient: &Recipient,
    outcome: &FlowOutcome,
    feedback: CommandFeedback,
) -> Result<PublishReport, PublishError> {
    let message = match outcome {
        FlowOutcome::Applied(_) => feedback
            .success_message
            .unwrap_or_else(|| "Command completed".to_owned()),
        FlowOutcome::Unchanged(_) => feedback
            .unchanged_message
            .unwrap_or_else(|| "No state changed".to_owned()),
        FlowOutcome::Scheduled(_) => "Command scheduled; not yet applied".to_owned(),
        FlowOutcome::Rejected(reject) => format!("Command rejected: {}", reject.message),
        FlowOutcome::Indeterminate(_) => "Command outcome indeterminate; not retrying".to_owned(),
    };
    publish_system_chat(
        sink,
        std::slice::from_ref(recipient),
        &SystemChat {
            content: NbtTag::String(message),
            overlay: false,
        },
    )
}

/// Explicit unique owner borrows for the generic flow. Planning must finish
/// against narrow shared views before this exclusive commit boundary.
pub struct CommandOwners<'a> {
    pub world: &'a mut WorldState,
    pub players: &'a mut PlayerStore,
    pub entities: &'a mut EntityStore,
    pub shared: &'a mut SharedStore,
    pub dispatcher: &'a mut PostCommitDispatcher,
}

impl CommandOwners<'_> {
    fn run<H: PreEventHook + PostEventHook>(
        &mut self,
        plan: Result<PlannedTx, Reject>,
        hooks: &mut H,
        official: &OfficialData,
    ) -> FlowOutcome {
        let mut executor = CommitExecutor::new_with_official(
            &mut *self.world,
            &mut *self.players,
            &mut *self.entities,
            &mut *self.shared,
            &mut *self.dispatcher,
            official,
        );
        FlowRunner::run(&mut executor, plan, hooks)
    }
}

/// The network route can only construct Player; Console is a separate trusted
/// server-side source, never a flag parsed from a client packet.
pub enum CommandSource {
    Console,
    Player(Recipient),
}

/// A real flow outcome plus the actual direct feedback publication result.
/// State hints are consumed by the common dispatcher with PublicationOrigin
/// and generation fencing. Feedback errors do not undo committed state.
#[must_use]
pub struct CommandOutcome {
    pub outcome: FlowOutcome,
    pub feedback: Option<Result<PublishReport, PublishError>>,
    /// A successful authoritative teleport plan requests position
    /// publication, including an accepted unchanged destination. Other
    /// commands and rejected, scheduled or indeterminate plans do not.
    pub emits_teleport: bool,
}

/// Compatibility alias for the existing command-route consumers.
pub type CommandRun = CommandOutcome;

/// Narrow immutable startup dependencies; the caller supplies actual mutable
/// owners for each execution and the deterministic command context seed.
pub struct CommandIngress<'a> {
    official: &'a OfficialData,
    metadata: &'a CommandMetadata,
    loot: &'a MiningTables,
    offline_unsigned: bool,
}

impl<'a> CommandIngress<'a> {
    pub fn new(
        official: &'a OfficialData,
        metadata: &'a CommandMetadata,
        loot: &'a MiningTables,
        offline_unsigned: bool,
    ) -> Self {
        Self {
            official,
            metadata,
            loot,
            offline_unsigned,
        }
    }

    /// For a real network play packet, use the actual recipient and current
    /// connection generation supplied by lifecycle admission. An unsupported
    /// signed envelope is explicitly rejected, never silently made unsigned.
    pub fn run_packet<H: PreEventHook + PostEventHook, S: PublishSink>(
        &self,
        packet: &RawPacket,
        recipient: Recipient,
        command_seed: u64,
        owners: &mut CommandOwners<'_>,
        hooks: &mut H,
        sink: &mut S,
    ) -> ProtocolResult<Option<CommandOutcome>> {
        let Some(decoded) = decode_command_packet(packet)? else {
            return Ok(None);
        };
        let line = match &decoded {
            CommandPacket::Unsigned(command) => Ok(command.command.as_str()),
            CommandPacket::Signed(_) => Err(Reject::new(
                RejectCode::PermissionDenied,
                "Signed command authentication is unavailable in N2 offline mode",
                None,
            )),
        };
        Ok(Some(self.execute(
            CommandSource::Player(recipient),
            line,
            command_seed,
            owners,
            hooks,
            sink,
        )))
    }

    /// Trusted local console or an already routed unsigned offline chat command.
    /// The network route still requires validation of actual player generation.
    pub fn run_line<H: PreEventHook + PostEventHook, S: PublishSink>(
        &self,
        source: CommandSource,
        line: &str,
        command_seed: u64,
        owners: &mut CommandOwners<'_>,
        hooks: &mut H,
        sink: &mut S,
    ) -> CommandOutcome {
        self.execute(source, Ok(line), command_seed, owners, hooks, sink)
    }

    fn execute<H: PreEventHook + PostEventHook, S: PublishSink>(
        &self,
        source: CommandSource,
        line: Result<&str, Reject>,
        command_seed: u64,
        owners: &mut CommandOwners<'_>,
        hooks: &mut H,
        sink: &mut S,
    ) -> CommandOutcome {
        let (issuer, recipient, current) = match source {
            CommandSource::Console => (None, None, true),
            CommandSource::Player(recipient) => {
                let current = recipient.protocol_state == ProtocolState::Play
                    && owners
                        .players
                        .get(recipient.player)
                        .is_some_and(|record| record.conn_gen() == recipient.conn_gen);
                (Some(recipient.player), Some(recipient), current)
            }
        };
        let plan = if !current {
            Err(Reject::new(
                RejectCode::StalePrecondition,
                "Stale command connection",
                None,
            ))
        } else if issuer.is_some() && !self.offline_unsigned {
            Err(Reject::new(
                RejectCode::PermissionDenied,
                "Unsigned offline commands are disabled",
                None,
            ))
        } else {
            let resolver = EngineCommandResolver::new(
                self.official,
                &*owners.world,
                &*owners.players,
                &*owners.shared,
                self.metadata,
                self.loot,
                command_seed,
            );
            // The immutable resolver borrow ends before the exclusive flow.
            line.and_then(|line| dispatch_with_feedback(issuer, line, &resolver))
        };
        // N2 has no block-entity owner or unloaded destination authority.
        // Validate the typed plan before pre-events, reservations or writes.
        let plan = plan.and_then(|plan| {
            for op in plan.tx.operations() {
                match op {
                    StateOp::SetBlock { state, .. }
                        if self.official.block_requires_block_entity(*state) =>
                    {
                        return Err(Reject::new(
                            RejectCode::InvalidInput,
                            "unsupported block entity block state in N2",
                            None,
                        ));
                    }
                    StateOp::SetPlayerPosition { position, .. } => {
                        let x = position.x.floor();
                        let z = position.z.floor();
                        if !position.is_finite()
                            || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&x)
                            || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&z)
                            || owners
                                .world
                                .chunk(BlockPos::new(x as i32, 0, z as i32).chunk_pos())
                                .is_none()
                        {
                            return Err(Reject::new(
                                RejectCode::InvalidInput,
                                "teleport destination chunk is not loaded",
                                None,
                            ));
                        }
                    }
                    _ => {}
                }
            }
            Ok(plan)
        });
        // Classify the real pure command plan, not the command's spelling
        // or issuer. Among the six N2 commands only teleport plans a
        // SetPlayerPosition; aliases follow the same typed operation.
        let plans_teleport = plan.as_ref().is_ok_and(|plan| {
            plan.tx
                .operations()
                .iter()
                .any(|op| matches!(op, StateOp::SetPlayerPosition { .. }))
        });
        let (plan, proposed_feedback) = match plan {
            Ok(CommandPlan { tx, feedback }) => (Ok(tx), feedback),
            Err(reject) => (Err(reject), CommandFeedback::default()),
        };
        let outcome = owners.run(plan, hooks, self.official);
        let emits_teleport = plans_teleport
            && matches!(
                &outcome,
                FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_)
            );
        let feedback = recipient
            .as_ref()
            .filter(|_| current)
            .map(|recipient| publish_feedback(sink, recipient, &outcome, proposed_feedback));
        CommandOutcome {
            outcome,
            feedback,
            emits_teleport,
        }
    }
}
