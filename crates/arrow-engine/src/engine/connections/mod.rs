//! Connection configuration, admission IDs and shared lifecycle observations.

mod admission;
mod inventory;
mod publish;

pub(super) use inventory::InventoryBaseline;

pub(super) use admission::{
    AdmissionError, AdmittedSession, OfflineLoginRequest, admit_loaded_offline, drain_lifecycle,
    drain_persistence_completions, remove_admitted,
};
pub(super) use publish::{ConnectionRead, PlayerStateWire, PlayerVisibility};

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use crate::publish::VISIBILITY_RADIUS;
use arrow_game::types::{ConnGen, PlayerId, Vec3d};
use uuid::Uuid;

use super::fault::EngineFault;
use crate::config::EngineConfig;
use crate::net::{ConnId, DisconnectReason, InboxConfig, ListenerConfig};
use crate::persist::PersistEvent;

pub(super) fn listener_config(config: &EngineConfig) -> ListenerConfig {
    ListenerConfig {
        max_connections: config.network.max_connections,
        packet_capacity: config.network.per_conn_inbox,
        critical_capacity: config.network.critical_cap,
        visual_capacity: config.network.visual_cap,
        negotiation_timeout: Duration::from_millis(config.network.negotiation_timeout_ms),
        compression_threshold: config.network.compression_threshold,
        offline_login: config.offline_login,
    }
}

pub(super) fn inbox_config(config: &EngineConfig) -> InboxConfig {
    InboxConfig {
        capacity_per_connection: config.network.per_conn_inbox,
        max_per_conn_per_tick: config.network.max_per_conn_tick,
        max_global_per_tick: config.network.max_global_tick,
    }
}

/// The current N2 transport only supplies unverified, name-derived offline
/// UUIDs. Never consult the authenticated operator allowlist on this path.
/// The explicit restricted test policy requires both configured loopback
/// binding and the actual loopback peer, as well as offline mode.
pub(super) fn loopback_offline_operator(
    config: &EngineConfig,
    peer: SocketAddr,
    uuid: Uuid,
) -> bool {
    let matched = config.offline_login
        && config.bind_addr.ip().is_loopback()
        && peer.ip().is_loopback()
        && config.loopback_offline_operator_uuids.contains(&uuid);
    if matched {
        tracing::warn!(
            %peer,
            "restricted loopback offline test operator policy matched (not authenticated)"
        );
    }
    matched
}

/// The connection owner allocates logical player identities and generation
/// fences separately from the actual shared player/drop wire-ID allocator.
/// Neither logical ID is cast from a wire ID or a client-provided value.
pub(super) struct AdmissionIds {
    // Stable logical IDs within this engine lifetime, so reconnects consume
    // a new generation rather than creating an unbounded retired-ID chain.
    by_uuid: BTreeMap<Uuid, PlayerId>,
    by_player: BTreeMap<PlayerId, Uuid>,
    next_player: Option<u64>,
    next_generation: Option<u64>,
}

impl AdmissionIds {
    pub(super) fn new() -> Self {
        Self {
            by_uuid: BTreeMap::new(),
            by_player: BTreeMap::new(),
            next_player: Some(1),
            next_generation: Some(1),
        }
    }

    pub(super) fn reserve(&mut self, uuid: Uuid) -> Result<PlayerId, AdmissionError> {
        if let Some(&player) = self.by_uuid.get(&uuid) {
            return Ok(player);
        }
        let next = self.next_player.ok_or(AdmissionError::Exhausted)?;
        let player = PlayerId(next);
        self.next_player = next.checked_add(1);
        self.by_uuid.insert(uuid, player);
        self.by_player.insert(player, uuid);
        Ok(player)
    }

    pub(super) fn owner_ids(&self) -> &BTreeMap<Uuid, PlayerId> {
        &self.by_uuid
    }

    pub(super) fn uuid_of(&self, player: PlayerId) -> Option<Uuid> {
        self.by_player.get(&player).copied()
    }

    fn allocate(&mut self, uuid: Uuid) -> Result<(PlayerId, ConnGen), AdmissionError> {
        let generation = self.next_generation.ok_or(AdmissionError::Exhausted)?;
        let player = self.reserve(uuid)?;
        self.next_generation = generation.checked_add(1);
        Ok((player, ConnGen(generation)))
    }
}

/// Actual observed lifecycle dispositions. Preserve disconnect reasons for
/// the real metrics owner; none is inferred to be normal or abnormal here.
pub(super) struct LifecycleObservations {
    pub(super) events: usize,
    pub(super) status_responses: usize,
    pub(super) disconnected: Vec<(ConnId, DisconnectReason, usize)>,
}

/// Actual completion evidence, including already-routed loads. A fatal
/// disposition preserves all observed commands rather than silently losing
/// earlier save results or the event that raised the error.
pub(super) enum CompletionDisposition {
    Unrouted,
    PlayerLoadHandled,
    SaveHandled,
    FatalDuringDisposition,
}

pub(super) struct ObservedCompletion {
    pub(super) event: PersistEvent,
    pub(super) disposition: CompletionDisposition,
}

pub(super) struct PersistenceObservations {
    pub(super) completions: Vec<ObservedCompletion>,
    pub(super) fatal: Option<EngineFault>,
    pub(super) disconnected: Vec<(ConnId, DisconnectReason, usize)>,
}

// Match the spatial owner's checked floor/divide including radius-expanded
// bounds, and the existing visibility pass's finite 3D diagonal proof.
pub(super) fn valid_radius_position(pos: Vec3d) -> bool {
    let radius = VISIBILITY_RADIUS;
    pos.is_finite()
        && [
            pos.x,
            pos.z,
            pos.x - radius,
            pos.x + radius,
            pos.z - radius,
            pos.z + radius,
        ]
        .into_iter()
        .all(|value| {
            let cell = (value / 16.0).floor();
            cell.is_finite() && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&cell)
        })
}
pub(super) fn dense_cluster(first: Vec3d, positions: impl Iterator<Item = Vec3d>) -> bool {
    if !valid_radius_position(first) {
        return false;
    }
    let (mut min, mut max) = (first, first);
    for pos in positions {
        if !valid_radius_position(pos) {
            return false;
        }
        min = Vec3d::new(min.x.min(pos.x), min.y.min(pos.y), min.z.min(pos.z));
        max = Vec3d::new(max.x.max(pos.x), max.y.max(pos.y), max.z.max(pos.z));
    }
    max.distance_sq(min) <= VISIBILITY_RADIUS * VISIBILITY_RADIUS
}
