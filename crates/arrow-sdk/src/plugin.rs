//! What a plugin implements and what it can do during a callback.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::fmt;

use crate::abi::codec::EncodeError;
use crate::abi::{
    GetPlayer, GetPlayerReply, HostCommand, HostCommandBatch, HostEvent, HostQuery, HostReply,
    SendMessage, Teleport,
};
use crate::types::{ChatText, EventContextState, EventDispatchPolicy, Location, PlayerRef};

/// What the host should do with an event after the plugin has seen it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventAction {
    #[default]
    Continue,
    /// Stops the vanilla effect. The host ignores it for events that are not
    /// [`cancellable`](HostEvent::cancellable).
    Cancel,
}

/// An Arrow plugin. The host calls it from one thread at a time.
///
/// If a method panics, the host drops what that call queued and keeps running.
pub trait PluginEntry: Send {
    /// Stable name: 1 to 64 characters out of `a-z`, `0-9`, `_` and `-`. The host stores state under it.
    fn id(&self) -> &str;

    /// Called once, before the server accepts connections.
    fn on_enable(&mut self, _ctx: &mut PluginContext<'_>) {}

    /// Called once at shutdown, after [`export_state`](Self::export_state).
    fn on_disable(&mut self) {}

    fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction;

    /// Select this static listener's policy for the given event opcode.
    ///
    /// The current native C-ABI does not transport this method: exported native plugins
    /// retain Normal/PreCommit and the original callback until a versioned host ABI carries it.
    fn event_policy(&self, _event_opcode: u16) -> EventDispatchPolicy {
        EventDispatchPolicy::default()
    }

    /// A state-aware callback. Existing plugins keep their original behavior.
    ///
    /// PostCommit and Monitor eligibility requires an owner-settled event and a fresh
    /// snapshot; the host must not relabel a precommit snapshot as either of those phases.
    fn on_event_with_state(
        &mut self,
        event: &HostEvent,
        _state: EventContextState,
        ctx: &mut PluginContext<'_>,
    ) -> EventAction {
        self.on_event(event, ctx)
    }

    /// State to hand to [`import_state`](Self::import_state) the next time the server starts.
    fn export_state(&self) -> Vec<u8> {
        Vec::new()
    }

    /// Restores exported state. It runs before [`on_enable`](Self::on_enable), and not at all when
    /// there is nothing to restore.
    ///
    /// # Errors
    /// Any reason the state is unusable. The server then refuses to start, so the state survives.
    fn import_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        Err(format!(
            "`{}` does not import state, but {} bytes were saved",
            self.id(),
            bytes.len()
        ))
    }
}

/// Answers queries from the snapshot the host took before the callback.
pub trait HostQueryPort {
    /// # Errors
    /// [`ContextFault::Query`] when the host could not be asked.
    fn query(&self, query: &HostQuery) -> Result<HostReply, ContextFault>;
}

/// The boundary to the host failed. The host discards the whole callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFault {
    /// A query got no valid answer. The code is one of `c_abi::ARROW_ERR_*`.
    Query(i32),
    /// A command could not be encoded.
    Encode(EncodeError),
}

impl fmt::Display for ContextFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Query(code) => write!(f, "host query failed with code {code}"),
            Self::Encode(e) => write!(f, "command could not be encoded: {e}"),
        }
    }
}

impl std::error::Error for ContextFault {}

/// One callback's view of the server: reads from a snapshot, and writes that run after it returns.
pub struct PluginContext<'a> {
    host: &'a dyn HostQueryPort,
    batch: HostCommandBatch,
    fault: Cell<Option<ContextFault>>,
    observation_only: bool,
}

impl<'a> PluginContext<'a> {
    /// For the host side of a callback; a plugin receives its context.
    #[must_use]
    pub fn new(host: &'a dyn HostQueryPort) -> Self {
        Self {
            host,
            batch: HostCommandBatch::default(),
            fault: Cell::new(None),
            observation_only: false,
        }
    }

    /// Host-only construction for Monitor observation. The query view never overlays attempted
    /// teleports; queued commands are collected solely for host rejection and diagnostics.
    #[cfg(feature = "host")]
    #[must_use]
    pub fn new_observer(host: &'a dyn HostQueryPort) -> Self {
        Self {
            observation_only: true,
            ..Self::new(host)
        }
    }

    /// The online player with this account UUID, or `None`.
    ///
    /// The answer includes teleports this callback has already queued.
    #[must_use]
    pub fn get_player(&self, uuid: [u8; 16]) -> Option<GetPlayerReply> {
        match self.host.query(&HostQuery::GetPlayer(GetPlayer { uuid })) {
            Ok(HostReply::GetPlayer(found)) => found.map(|mut player| {
                if !self.observation_only
                    && let Some(to) = self.batch.pending_teleport(player.player)
                {
                    player.location = to;
                }
                player
            }),
            Ok(_) => {
                self.fault
                    .set(Some(ContextFault::Query(crate::c_abi::ARROW_ERR_CODEC)));
                None
            }
            Err(fault) => {
                self.fault.set(Some(fault));
                None
            }
        }
    }

    /// Queues a system chat message. Monitor observations cannot apply queued mutations.
    pub fn send_message(&mut self, player: PlayerRef, text: ChatText) {
        if let Err(e) = self
            .batch
            .push(HostCommand::SendMessage(SendMessage { player, text }))
        {
            self.fault.set(Some(ContextFault::Encode(e)));
        }
    }

    /// Sends any typed [`HostQuery`] against the current tick snapshot.
    ///
    /// Returns `None` and records the transport fault if the host call fails.
    #[must_use]
    pub fn query(&self, query: &HostQuery) -> Option<HostReply> {
        match self.host.query(query) {
            Ok(reply) => Some(reply),
            Err(fault) => {
                self.fault.set(Some(fault));
                None
            }
        }
    }

    /// Queues any typed [`HostCommand`] for host execution after the callback returns.
    ///
    /// In Monitor phase, queued commands are collected solely for host rejection and diagnostics.
    ///
    /// # Errors
    /// Returns [`EncodeError`] if the command payload cannot be canonically encoded; nothing is queued then.
    pub fn push_command(&mut self, command: HostCommand) -> Result<(), EncodeError> {
        self.batch.push(command)
    }

    /// Queues a teleport within the player's current world. In Monitor a successful result means
    /// only that the command was encodable: the host rejects all queued mutations.
    ///
    /// # Errors
    /// [`EncodeError::NotFinite`] for a NaN or infinite target; nothing is queued then.
    pub fn teleport(&mut self, player: PlayerRef, to: Location) -> Result<(), EncodeError> {
        self.batch
            .push(HostCommand::Teleport(Teleport { player, to }))
    }

    /// Commands queued so far.
    #[must_use]
    pub fn commands(&self) -> &[HostCommand] {
        self.batch.commands()
    }

    /// Ends the callback and hands over what it queued.
    ///
    /// # Errors
    /// The fault that makes the callback's result unusable.
    pub fn finish(self) -> Result<HostCommandBatch, ContextFault> {
        match self.fault.get() {
            Some(fault) => Err(fault),
            None => Ok(self.batch),
        }
    }
}
