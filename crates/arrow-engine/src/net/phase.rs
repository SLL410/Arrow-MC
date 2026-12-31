use arrow_game::types::{ConnGen, PlayerId};
use uuid::Uuid;

/// Wire phase only. Player identity and generation are assigned by the tick owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnPhase {
    Handshake,
    Status,
    Login { username: Option<String> },
    Config { username: String, uuid: Uuid },
    Play { player_id: PlayerId, conn_gen: ConnGen },
    Closed,
}
