//! Engine command vertical slice; pure game registry, authoritative reads,
//! transaction flow and actual publication are separate responsibilities.
mod ingress;
mod resolver;

pub use ingress::{
    CommandIngress, CommandOutcome, CommandOwners, CommandPacket, CommandRun, CommandSource,
    decode_command_packet,
};
pub use resolver::{CommandMetadata, EngineCommandResolver};

#[cfg(test)]
mod tests;
