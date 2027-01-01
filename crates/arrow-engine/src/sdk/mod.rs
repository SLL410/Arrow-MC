//! N2 SDK callback host: immutable event snapshots and ordered command collection.
//!
//! Only the engine's state owner captures live snapshots and executes queued
//! commands. This module never changes world or player state itself.

#[cfg(test)]
mod dispatch_order_tests;
mod events;
mod host;
mod snapshot;

pub use events::{
    CallbackFault, EventSubscriptions, INTERACT_ACTION_LEFT_CLICK_AIR,
    INTERACT_ACTION_LEFT_CLICK_BLOCK, INTERACT_ACTION_RIGHT_CLICK_AIR,
    INTERACT_ACTION_RIGHT_CLICK_BLOCK, PluginCommands, SdkDispatch, project_item_stack_spec,
};
pub use host::{PluginShutdown, SdkHost, SdkHostError, TrustedNativePlugin};
pub use snapshot::{
    ConnDeliveryRead, PlayerSnapshotSource, SdkSnapshot, SnapshotBuilder, SnapshotError,
    SnapshotMetrics, SnapshotPlayer, SnapshotSource,
};

#[cfg(test)]
mod tests;
