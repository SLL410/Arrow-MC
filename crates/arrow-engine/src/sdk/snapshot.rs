use std::collections::BTreeMap;

use crate::state::player::PlayerStore;
use arrow_game::types::{ConnGen, PlayerId};
use arrow_sdk::c_abi::ARROW_ERR_REFUSED;
use arrow_sdk::{
    ContextFault, GetPlayerReply, HostQuery, HostQueryPort, HostReply, Location, PlayerName,
    PlayerRef,
};

/// Cumulative event-capture counters. Any nonzero overflow failure fails the
/// load-test criterion; it never becomes a truncated successful snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotMetrics {
    pub capture_attempts: u64,
    pub capture_successes: u64,
    pub overflow_failures: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotError {
    #[error("snapshot player capacity {capacity} exceeded")]
    CapacityExceeded { capacity: usize },
    #[error("snapshot contains duplicate player UUID {0:?}")]
    DuplicatePlayer([u8; 16]),
    #[error("invalid player location in snapshot")]
    InvalidLocation,
    #[error("authoritative snapshot source failed: {0}")]
    Source(String),
}

/// Implemented by an adapter reading the actual tick-owned player state.
/// Capture must be synchronous, read-only and free of disk/network I/O.
/// The host does not invoke this at all for unsubscribed events.
pub trait SnapshotSource {
    fn capture(&self, builder: &mut SnapshotBuilder) -> Result<(), SnapshotError>;
}

impl<F> SnapshotSource for F
where
    F: Fn(&mut SnapshotBuilder) -> Result<(), SnapshotError>,
{
    fn capture(&self, builder: &mut SnapshotBuilder) -> Result<(), SnapshotError> {
        self(builder)
    }
}

/// Real socket-flushed system-chat delivery count, scoped to the exact active
/// connection generation. The net owner supplies it; an absent or stale counter
/// is None, never a guessed zero or an accepted queue length.
pub trait ConnDeliveryRead {
    fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64>;
}

impl<F> ConnDeliveryRead for F
where
    F: Fn(PlayerId, ConnGen) -> Option<u64>,
{
    fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        self(player, generation)
    }
}

/// Actual live player-store adapter. In a D-006 FlowReadView hook, construct it
/// from view.players and the net owner's read-only delivery-counter provider.
/// No pre-copied owner state is retained across a commit.
pub struct PlayerSnapshotSource<'a> {
    players: &'a PlayerStore,
    delivery: &'a dyn ConnDeliveryRead,
}

impl<'a> PlayerSnapshotSource<'a> {
    pub fn new(players: &'a PlayerStore, delivery: &'a dyn ConnDeliveryRead) -> Self {
        Self { players, delivery }
    }
}

impl SnapshotSource for PlayerSnapshotSource<'_> {
    fn capture(&self, builder: &mut SnapshotBuilder) -> Result<(), SnapshotError> {
        for (id, record) in self.players.iter() {
            let position = record.position();
            let rotation = record.rotation();
            let generation = record.conn_gen();
            builder.push_player_snapshot(SnapshotPlayer {
                player: PlayerRef::from_host(*record.uuid().as_bytes(), generation.0),
                name: PlayerName::new(record.name())
                    .map_err(|error| SnapshotError::Source(error.to_string()))?,
                location: Location::new(
                    position.x,
                    position.y,
                    position.z,
                    rotation.yaw,
                    rotation.pitch,
                ),
                on_ground: record.on_ground(),
                messages_delivered: self.delivery.flushed_system_chat_count(id, generation),
            })?;
        }
        Ok(())
    }
}

/// A real online player remains present in the snapshot even if the net
/// owner has not yet supplied its verified delivery counter.
#[derive(Debug)]
pub struct SnapshotPlayer {
    pub player: PlayerRef,
    pub name: PlayerName,
    pub location: Location,
    pub on_ground: bool,
    pub messages_delivered: Option<u64>,
}

/// Bounded transient copy of actual SDK-visible player rows. The first error
/// is sticky so a source cannot accidentally report truncated success.
pub struct SnapshotBuilder {
    capacity: usize,
    players: BTreeMap<[u8; 16], SnapshotPlayer>,
    failure: Option<SnapshotError>,
}

impl SnapshotBuilder {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            players: BTreeMap::new(),
            failure: None,
        }
    }

    /// Complete row with a verified delivery counter, including actual zero.
    pub fn push_player(&mut self, player: GetPlayerReply) -> Result<(), SnapshotError> {
        self.push_player_snapshot(SnapshotPlayer {
            player: player.player,
            name: player.name,
            location: player.location,
            on_ground: player.on_ground,
            messages_delivered: Some(player.messages_delivered),
        })
    }

    pub fn push_player_snapshot(&mut self, player: SnapshotPlayer) -> Result<(), SnapshotError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let uuid = player.player.uuid();
        let error = if !player.location.is_finite() {
            Some(SnapshotError::InvalidLocation)
        } else if self.players.contains_key(&uuid) {
            Some(SnapshotError::DuplicatePlayer(uuid))
        } else if self.players.len() >= self.capacity {
            Some(SnapshotError::CapacityExceeded {
                capacity: self.capacity,
            })
        } else {
            None
        };
        if let Some(error) = error {
            self.failure = Some(error.clone());
            return Err(error);
        }
        self.players.insert(uuid, player);
        Ok(())
    }
}

/// A callback-local immutable view. It is not an authoritative state cache and
/// is dropped after dispatch. Only the implemented N2 query is answered.
#[derive(Debug)]
pub struct SdkSnapshot {
    players: BTreeMap<[u8; 16], SnapshotPlayer>,
}

impl SdkSnapshot {
    /// For lifecycle startup when the actual player store is empty.
    pub fn empty() -> Self {
        Self {
            players: BTreeMap::new(),
        }
    }

    /// Logical retained row payload, including actual keys, row storage and
    /// UTF-8 name lengths. Excludes allocator slack and BTreeMap node headers;
    /// this is not heap allocation telemetry or process RSS.
    pub(super) fn retained_payload_bytes(&self) -> usize {
        self.players
            .values()
            .map(|player| {
                std::mem::size_of::<[u8; 16]>()
                    + std::mem::size_of::<SnapshotPlayer>()
                    + player.name.as_str().len()
            })
            .sum()
    }

    /// Lifecycle utility; event capture is controlled by SdkHost subscription
    /// filtering and metrics, never by eagerly capturing a snapshot here.
    pub fn capture(source: &dyn SnapshotSource, capacity: usize) -> Result<Self, SnapshotError> {
        let mut builder = SnapshotBuilder::new(capacity);
        let result = source.capture(&mut builder);
        if let Some(error) = builder.failure {
            return Err(error);
        }
        result?;
        Ok(Self {
            players: builder.players,
        })
    }
}

impl HostQueryPort for SdkSnapshot {
    fn query(&self, query: &HostQuery) -> Result<HostReply, ContextFault> {
        match query {
            HostQuery::GetPlayer(query) => {
                let Some(player) = self.players.get(&query.uuid) else {
                    return Ok(HostReply::GetPlayer(None));
                };
                let messages_delivered = player
                    .messages_delivered
                    .ok_or(ContextFault::Query(ARROW_ERR_REFUSED))?;
                Ok(HostReply::GetPlayer(Some(GetPlayerReply {
                    player: player.player,
                    name: player.name.clone(),
                    location: player.location,
                    on_ground: player.on_ground,
                    messages_delivered,
                })))
            }
            // N2 does not claim unimplemented N3 query coverage. This is an
            // explicit ABI refusal, not a fabricated absent or zero reply.
            _ => Err(ContextFault::Query(ARROW_ERR_REFUSED)),
        }
    }
}
