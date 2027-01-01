//! Network boundary: bounded per-connection packet queues, independent lifecycle
//! delivery, deterministic tick scheduling, and the Minecraft 26.3 wire phases.
mod codec;
mod inbox;
mod listener;
mod phase;

pub use codec::ConfigurationPackets;
pub use inbox::{
    ConnId, ConnectionInbox, EnqueueFailure, InboundPacket, InboxConfig, InboxMetrics,
    InboxScheduler, OverloadAction, WaitUsSummary,
};
pub(crate) use listener::PreparedCriticalBatch;
pub use listener::{
    ConnDeliveryCounter, ConnectionIo, DisconnectReason, LifecycleEvent, ListenerConfig,
    LoginDecision, NetHandle, OutboundError, TcpServerListener,
};
pub use phase::ConnPhase;

#[cfg(test)]
mod tests;
