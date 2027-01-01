use arrow_game::types::{ConnGen, PlayerId};
use uuid::Uuid;

/// Wire phase only. Player identity and generation are assigned by the tick owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnPhase {
    Handshake,
    Status,
    Login {
        username: Option<String>,
    },
    Config {
        username: String,
        uuid: Uuid,
    },
    Play {
        player_id: PlayerId,
        conn_gen: ConnGen,
    },
    Closed,
}

/// Tick-owned teleport sequence local to one socket. A newer correction replaces
/// the pending ID. IDs are never reused or wrapped within that connection.
#[derive(Debug, Default)]
pub(super) struct TeleportIds {
    last_allocated: i32,
    pending: Option<i32>,
}

impl TeleportIds {
    pub(super) fn next(&mut self) -> Option<i32> {
        let id = self.last_allocated.checked_add(1)?;
        self.last_allocated = id;
        self.pending = Some(id);
        Some(id)
    }

    pub(super) fn pending(&self) -> Option<i32> {
        self.pending
    }

    pub(super) fn confirm(&mut self, id: i32) -> bool {
        if self.pending != Some(id) {
            return false;
        }
        self.pending = None;
        true
    }
}
