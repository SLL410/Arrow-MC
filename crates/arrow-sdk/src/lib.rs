//! The single dependency of an Arrow plugin.
//!
//! Implement [`PluginEntry`] once. [`export_native_plugin!`] turns it into a `cdylib` the server
//! loads at startup, and the same type can be linked statically as a `Box<dyn PluginEntry>`; both
//! paths see the same legacy calls, limits and results. Static plugins can opt into event
//! priority and state-aware callbacks; the existing native ABI retains its default policy.
//!
//! ```
//! use arrow_sdk::{ChatText, EventAction, HostEvent, PluginContext, PluginEntry};
//!
//! #[derive(Default)]
//! struct Greeter;
//!
//! impl PluginEntry for Greeter {
//!     fn id(&self) -> &str {
//!         "greeter"
//!     }
//!
//!     fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
//!         if let HostEvent::PlayerJoin(join) = event
//!             && let Ok(text) = ChatText::new(format!("Welcome, {}!", join.name))
//!         {
//!             ctx.send_message(join.player, text);
//!         }
//!         EventAction::Continue
//!     }
//! }
//!
//! arrow_sdk::export_native_plugin!(Greeter);
//! # fn main() {}
//! ```
//!
//! A callback reads an immutable snapshot of the server and queues commands. The host runs them in
//! order after the callback has returned.

pub mod abi;
pub mod c_abi;
pub mod compat;
pub mod data_components;
pub mod helpers;
mod plugin;
mod types;

pub use abi::{
    GetPlayer, GetPlayerReply, HostCommand, HostCommandBatch, HostEvent, HostQuery, HostReply,
    PlayerChat, PlayerJoin, SendMessage, SendMessageReject, Teleport, TeleportReject,
};
pub use compat::{JavaRng, OrderedMap};
pub use helpers::{
    BlockPos, ChatPaginator, ClickKind, ConfigError, ConfigValue, CooldownError, CooldownMap,
    DeclarativeMenu, HelpError, HelpRegistry, HelpTopic, LegacyTextParser, MathError,
    MenuClickDecision, MenuEvent, MenuSlot, NamespacedKey, PaginatedMenu, PlayerScoped, PlayerUuid,
    PromptChannel, PromptError, PromptInput, PromptOutcome, PromptRequest, PromptRule, PromptToken,
    PromptValue, Region3, ScopedError, SessionKey, SimpleConfig, TextComponent, UtilError,
    UtilMisc, Vec3, ZoneBounds, ZoneChange, ZoneError, ZoneRegion, ZoneTracker, ZoneWorld,
    parse_legacy_text, parse_legacy_text_checked,
};

pub use data_components::{
    ComponentValue, ComponentValueKind, DATA_COMPONENT_COUNT, DataComponentId, DataComponentPatch,
};
pub use plugin::{ContextFault, EventAction, HostQueryPort, PluginContext, PluginEntry};
pub use types::constants;
pub use types::{
    ChatText, EventContextState, EventDispatchPolicy, EventPhase, EventPriority, Location,
    PlayerName, PlayerRef, TextTooLong,
};
