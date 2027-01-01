//! Rev 5 §9.1.1: one explicit blast radius per action. No automatic
//! conversion from a local fault or arbitrary String into an engine stop.

use arrow_game::types::Footprint;
use thiserror::Error;

use crate::flow::{FlowOutcome, PostCommitDispatcher};
use crate::net::{ConnId, DisconnectReason};

#[derive(Debug)]
pub(super) enum IsolationScope {
    Footprint {
        ticket: u64,
        footprint: Box<Footprint>,
    },
}

#[derive(Debug, Error)]
pub(super) enum ActionFault {
    #[error(transparent)]
    Fatal(#[from] EngineFault),
    #[error("input rejected: {reason}")]
    InputReject { reason: String },
    #[error("connection {conn:?}: {reason:?}")]
    ConnectionFault {
        conn: ConnId,
        reason: DisconnectReason,
    },
    #[error("plugin {plugin}: {reason}")]
    PluginFault { plugin: String, reason: String },
    #[error("isolated {scope:?}: {reason}")]
    EntityOrFootprintIsolation {
        scope: IsolationScope,
        reason: String,
    },
    #[error("engine invariant: {0}")]
    InvariantFault(String),
}

/// Only unrecoverable owner corruption crosses the tick/server boundary.
/// Scoped action faults must be disposed by their actual owner first.
#[derive(Debug, Error)]
pub enum EngineFault {
    #[error("fatal persistence failure: {0}")]
    Persistence(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("engine invariant: {0}")]
    InvariantFault(String),
}

impl ActionFault {
    pub(super) fn protocol(conn: ConnId, reason: impl ToString) -> Self {
        Self::ConnectionFault {
            conn,
            reason: DisconnectReason::Protocol(reason.to_string()),
        }
    }

    pub(super) fn transport(conn: ConnId, reason: impl ToString) -> Self {
        Self::ConnectionFault {
            conn,
            reason: DisconnectReason::Transport(reason.to_string()),
        }
    }

    pub(super) fn input(reason: impl Into<String>) -> Self {
        Self::InputReject {
            reason: reason.into(),
        }
    }

    pub(super) fn plugin(plugin: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::PluginFault {
            plugin: plugin.into(),
            reason: reason.into(),
        }
    }

    /// The true isolated plan is owned by the dispatcher. No fabricated
    /// footprint, global freeze, retry, or claimed committed effect.
    pub(super) fn indeterminate(ticket: u64, dispatcher: &PostCommitDispatcher) -> Self {
        match dispatcher.isolated_plan(ticket) {
            Some(plan) => Self::EntityOrFootprintIsolation {
                scope: IsolationScope::Footprint {
                    ticket,
                    footprint: Box::new(plan.footprint.clone()),
                },
                reason: "indeterminate commit; do not retry".into(),
            },
            None => Self::InvariantFault(format!(
                "indeterminate ticket {ticket} lacks its actual isolated plan"
            )),
        }
    }

    pub(super) fn from_flow(
        outcome: &FlowOutcome,
        dispatcher: &PostCommitDispatcher,
    ) -> Option<Self> {
        match outcome {
            FlowOutcome::Applied(_) | FlowOutcome::Unchanged(_) => None,
            FlowOutcome::Rejected(reject) => Some(Self::input(reject.message.clone())),
            FlowOutcome::Scheduled(ticket) => Some(Self::input(format!(
                "action scheduled as ticket {}; not yet applied",
                ticket.id()
            ))),
            FlowOutcome::Indeterminate(ticket) => {
                Some(Self::indeterminate(ticket.id(), dispatcher))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ActionFault, EngineFault};

    #[test]
    fn action_fault_has_no_implicit_conversion_into_engine_fault() {
        // Inference has one candidate unless the forbidden conversion exists.
        // A future Into<EngineFault> (including a blanket From) makes this
        // line ambiguous at compile time. No external test dependency.
        trait AmbiguousIfFatal<A> {
            fn assert_absent() {}
        }
        impl<T> AmbiguousIfFatal<()> for T {}
        impl<T: Into<EngineFault>> AmbiguousIfFatal<u8> for T {}
        <ActionFault as AmbiguousIfFatal<_>>::assert_absent();

        assert!(matches!(
            ActionFault::input("rejected"),
            ActionFault::InputReject { reason } if reason == "rejected"
        ));
        assert!(matches!(
            ActionFault::plugin("test_plugin", "callback rejected"),
            ActionFault::PluginFault { plugin, reason }
                if plugin == "test_plugin" && reason == "callback rejected"
        ));
        assert!(matches!(
            ActionFault::from(EngineFault::Persistence("actual engine fault".into())),
            ActionFault::Fatal(EngineFault::Persistence(source))
                if source.to_string() == "actual engine fault"
        ));
    }
}
