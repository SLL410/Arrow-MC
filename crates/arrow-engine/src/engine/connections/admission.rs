//! Generation-fenced admission, recovery and lifecycle persistence routing.

use std::net::SocketAddr;

use arrow_game::types::{BlockPos, ConnGen, ItemId, MobEffectId, PlayerId, Rotation, Vec3d};
use arrow_protocol::offline_player_uuid;
use arrow_protocol::packets::status::StatusPayload;
use crossbeam_channel::TryRecvError;
use thiserror::Error;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{ConnId, LifecycleEvent, LoginDecision, NetHandle};
use crate::official::OfficialData;
use crate::persist::{PersistEvent, PersistKey, PersistRecord, PlayerSaveRecord};
use crate::state::player::PlayerRecord;
use crate::state::shared::StoreError;

use super::super::EngineState;
use super::super::fault::{ActionFault, EngineFault};
use super::super::ingress::ConnectionLifecycle;
use super::super::persistence::PersistenceQueue;
use super::{
    AdmissionIds, CompletionDisposition, LifecycleObservations, ObservedCompletion,
    PersistenceObservations, loopback_offline_operator,
};

#[derive(Debug, Error)]
pub(in crate::engine) enum AdmissionError {
    #[error("only explicit loopback offline admission is available")]
    OfflinePolicy,
    #[error("offline UUID does not match the transport's derived identity")]
    IdentityMismatch,
    #[error("player load did not complete for this exact UUID")]
    UnexpectedLoad,
    #[error("persisted inventory contains unknown official item {0:?}")]
    UnknownPersistedItem(ItemId),
    #[error("persisted player contains unknown official effect {0:?}")]
    UnknownPersistedEffect(MobEffectId),
    #[error("player capacity reached or identity already admitted")]
    DuplicateOrCapacity,
    #[error("player pose does not refer to an actual loaded chunk")]
    UnloadedPosition,
    #[error("connection identity allocator exhausted")]
    Exhausted,
    #[error("state owner admission failed: {0:?}")]
    Store(StoreError),
    #[error("restored player identity differs from the actual admitted player")]
    RestoreIdentityMismatch,
    #[error("admission failed: {cause}; rollback failed: {rollback}")]
    Rollback { cause: String, rollback: String },
}

/// An admitted session, not yet wire-ready. The lifecycle router still must
/// match LoginComplete/ConfigComplete and publish the actual initial state.
pub(in crate::engine) struct AdmittedSession {
    pub(in crate::engine) player: PlayerId,
    pub(in crate::engine) generation: ConnGen,
    pub(in crate::engine) uuid: Uuid,
    session_id: Uuid,
    relocated_from_unloaded: bool,
}

impl AdmittedSession {
    pub(in crate::engine) fn relocated_from_unloaded(&self) -> bool {
        self.relocated_from_unloaded
    }

    pub(in crate::engine) fn decision(&self) -> LoginDecision {
        LoginDecision::Accept {
            player_id: self.player,
            conn_gen: self.generation,
            session_id: self.session_id,
        }
    }
}

/// Real persistence completion only. A missing record is new-player admission,
/// not a fallback for an error, mismatched record or uncompleted disk load.
fn loaded_player(
    event: &PersistEvent,
    uuid: Uuid,
) -> Result<Option<&PlayerSaveRecord>, AdmissionError> {
    match event {
        PersistEvent::Loaded {
            key: PersistKey::Player(key),
            record: Some(PersistRecord::Player(record)),
        } if *key == uuid && record.uuid == uuid => Ok(Some(record)),
        PersistEvent::Loaded {
            key: PersistKey::Player(key),
            record: None,
        } if *key == uuid => Ok(None),
        _ => Err(AdmissionError::UnexpectedLoad),
    }
}

fn loaded_pose(state: &EngineState, pos: Vec3d) -> bool {
    let x = pos.x.floor();
    let z = pos.z.floor();
    pos.is_finite()
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&x)
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&z)
        && state
            .world
            .chunk(BlockPos::new(x as i32, 0, z as i32).chunk_pos())
            .is_some()
}

/// Data from the actual transport LoginRequested event and connected peer.
/// This is deliberately an offline identity, not proof of authentication.
pub(in crate::engine) struct OfflineLoginRequest {
    pub(in crate::engine) peer: SocketAddr,
    pub(in crate::engine) username: String,
    pub(in crate::engine) uuid: Uuid,
}

/// Tick-owned admission after a matching real player Load completion.
/// The current transport provides no authenticated login; an offline UUID
/// must not be checked against the authenticated operator allowlist.
/// R314's generation-fenced lifecycle role methods are the approved W1
/// Wave2B contract, not part of the earlier seq204 state artifact.
pub(in crate::engine) fn admit_loaded_offline(
    config: &EngineConfig,
    official: &OfficialData,
    state: &mut EngineState,
    ids: &mut AdmissionIds,
    request: OfflineLoginRequest,
    event: &PersistEvent,
) -> Result<AdmittedSession, AdmissionError> {
    let OfflineLoginRequest {
        peer,
        username,
        uuid,
    } = request;
    if !config.offline_login || !config.bind_addr.ip().is_loopback() || !peer.ip().is_loopback() {
        return Err(AdmissionError::OfflinePolicy);
    }
    if offline_player_uuid(&username) != uuid {
        return Err(AdmissionError::IdentityMismatch);
    }
    let saved = loaded_player(event, uuid)?;
    if let Some(record) = saved {
        if !record.valid_cursor_schema() {
            return Err(AdmissionError::Store(StoreError::InvalidPersistRecord));
        }
        for item in record.slots.values().chain(record.cursor_item.as_deref()) {
            if official.item_name(item.item).is_none() {
                return Err(AdmissionError::UnknownPersistedItem(item.item));
            }
        }
        if let Some(cursor) = record.cursor_item.as_deref() {
            let max_stack = crate::features::inventory::effective_max_stack(cursor, official)
                .map_err(|_| AdmissionError::Store(StoreError::InvalidPersistRecord))?;
            if max_stack == 0 || cursor.count > max_stack {
                return Err(AdmissionError::Store(StoreError::InvalidPersistRecord));
            }
        }
        for effect in &record.effects {
            if official.effect_name(effect.effect).is_none() {
                return Err(AdmissionError::UnknownPersistedEffect(effect.effect));
            }
        }
    }
    if state.players.len() >= config.max_players || state.players.by_name(&username).is_some() {
        return Err(AdmissionError::DuplicateOrCapacity);
    }

    // Actual documented arrow-world demo courtyard spawn
    // (map.rs, build_demo_courtyard). A saved pose comes from the disk record.
    let courtyard = (
        Vec3d::new(0.5, 65.0, 0.5),
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
    );
    let (saved_pos, saved_rot) = saved.map_or(courtyard, |record| (record.pos, record.rot));
    let relocated_from_unloaded = !loaded_pose(state, saved_pos);
    if relocated_from_unloaded && (saved.is_none() || !loaded_pose(state, courtyard.0)) {
        return Err(AdmissionError::UnloadedPosition);
    }
    let (player, generation) = ids.allocate(uuid)?;
    let entity = state
        .entities
        .alloc_entity_id()
        .map_err(AdmissionError::Store)?;
    // Validate the original saved pose through the actual state owner before
    // recovery. A corrupt/out-of-range pose or rotation must not be masked by
    // a valid fallback; only a valid but unloaded position is recoverable.
    let record = PlayerRecord::new(uuid, username, entity, saved_pos, saved_rot, generation)
        .map_err(AdmissionError::Store)?;
    let (record, relocated_save) = if relocated_from_unloaded {
        let record = PlayerRecord::new(
            uuid,
            record.name().to_owned(),
            entity,
            courtyard.0,
            courtyard.1,
            generation,
        )
        .map_err(AdmissionError::Store)?;
        let saved = saved.ok_or(AdmissionError::UnloadedPosition)?;
        let mut relocated = (*saved).clone();
        relocated.pos = courtyard.0;
        relocated.rot = courtyard.1;
        (record, Some(relocated))
    } else {
        (record, None)
    };
    // admit_for_restore indexes the supplied record's position. The original
    // restore API checks the indexed position against the persisted record and
    // restores rotation, inventory, abilities, effects and SaveGen. Passing
    // the same corrected clone keeps both authoritative owners consistent.
    if let Some(saved) = relocated_save.as_ref().or(saved) {
        state
            .players
            .admit_for_restore(player, record, state.world.spatial_mut())
            .map_err(AdmissionError::Store)?;
        match state.players.restore_from_record(saved, generation) {
            Ok(restored) if restored == player => {}
            Ok(_) => {
                return Err(rollback_admission(
                    state,
                    player,
                    generation,
                    AdmissionError::RestoreIdentityMismatch,
                ));
            }
            Err(error) => {
                return Err(rollback_admission(
                    state,
                    player,
                    generation,
                    AdmissionError::Store(error),
                ));
            }
        }
    } else {
        state
            .players
            .admit(player, record, state.world.spatial_mut())
            .map_err(AdmissionError::Store)?;
    }

    // Restricted opt-in test role only, never an authenticated role claim.
    if loopback_offline_operator(config, peer, uuid) {
        let active = matching_generation(state, player, generation)
            .map_err(|error| rollback_admission(state, player, generation, error))?;
        if let Err(error) = state
            .shared
            .grant_operator_on_admission(player, generation, active)
        {
            return Err(rollback_admission(
                state,
                player,
                generation,
                AdmissionError::Store(error),
            ));
        }
    }
    if relocated_from_unloaded {
        tracing::warn!(%uuid, ?saved_pos, "relocated returning player from unloaded saved position to loaded courtyard spawn");
    }
    Ok(AdmittedSession {
        player,
        generation,
        uuid,
        session_id: Uuid::new_v4(),
        relocated_from_unloaded,
    })
}

fn matching_generation(
    state: &EngineState,
    player: PlayerId,
    generation: ConnGen,
) -> Result<ConnGen, AdmissionError> {
    let active = state
        .players
        .get(player)
        .ok_or(AdmissionError::Store(StoreError::MissingPlayer))?
        .conn_gen();
    if active != generation {
        return Err(AdmissionError::Store(StoreError::StaleConnection));
    }
    Ok(active)
}

/// Must be called by the actual lifecycle router after retaining the current
/// persistence snapshot and evicting generation-bound pending publications.
/// A stale disconnect cannot clear a newer session's privileges or player.
pub(in crate::engine) fn remove_admitted(
    state: &mut EngineState,
    player: PlayerId,
    generation: ConnGen,
) -> Result<PlayerRecord, AdmissionError> {
    let active = matching_generation(state, player, generation)?;
    state
        .shared
        .clear_operator_on_disconnect(player, generation, active)
        .map_err(AdmissionError::Store)?;
    state
        .players
        .remove(player, generation, state.world.spatial_mut())
        .map_err(AdmissionError::Store)
}

fn rollback_admission(
    state: &mut EngineState,
    player: PlayerId,
    generation: ConnGen,
    cause: AdmissionError,
) -> AdmissionError {
    match remove_admitted(state, player, generation) {
        Ok(_) => cause,
        Err(rollback) => AdmissionError::Rollback {
            cause: cause.to_string(),
            rollback: rollback.to_string(),
        },
    }
}

/// Drain the actual transport lifecycle FIFO without waiting on socket or
/// disk. Status reflects completed protocol configuration, not readiness.
pub(in crate::engine) fn drain_lifecycle(
    tick: u64,
    config: &EngineConfig,
    state: &EngineState,
    net: &NetHandle,
    connections: &mut ConnectionLifecycle,
    persistence: &mut PersistenceQueue,
) -> Result<LifecycleObservations, EngineFault> {
    net.publish_tick(tick);
    let mut observations = LifecycleObservations {
        events: 0,
        status_responses: 0,
        disconnected: Vec::new(),
    };
    loop {
        let event = match net.try_recv_lifecycle() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                return Err(EngineFault::InvariantFault(
                    "network lifecycle channel disconnected".into(),
                ));
            }
        };
        observations.events += 1;
        match event {
            LifecycleEvent::Connected { conn, peer, io } => {
                observe_connection_result(connections, &mut observations, conn, |connections| {
                    connections.connected(conn, peer, io)
                })?;
            }
            LifecycleEvent::StatusRequested { conn: _, respond } => {
                let online = i32::try_from(connections.configured_connections()).map_err(|_| {
                    EngineFault::InvariantFault("player status count exceeds protocol range".into())
                })?;
                let max = i32::try_from(config.max_players).map_err(|_| {
                    EngineFault::InvariantFault("player status count exceeds protocol range".into())
                })?;
                let payload = StatusPayload::new(crate::ENGINE_ID, online, max);
                if respond.send(payload).is_ok() {
                    observations.status_responses += 1;
                }
            }
            LifecycleEvent::LoginRequested {
                conn,
                username,
                uuid,
                respond,
            } => {
                observe_connection_result(connections, &mut observations, conn, |connections| {
                    connections.login_requested(
                        config,
                        state,
                        persistence,
                        conn,
                        (username, uuid),
                        respond,
                    )
                })?;
            }
            LifecycleEvent::LoginComplete {
                conn,
                username,
                uuid,
                player_id,
                conn_gen,
            } => {
                observe_connection_result(connections, &mut observations, conn, |connections| {
                    connections.login_complete(state, conn, &username, uuid, player_id, conn_gen)
                })?;
            }
            LifecycleEvent::ConfigComplete {
                conn,
                player_id,
                conn_gen,
                information,
            } => {
                observe_connection_result(connections, &mut observations, conn, |connections| {
                    connections.config_complete(conn, player_id, conn_gen, information)
                })?;
            }
            LifecycleEvent::Disconnected { conn, reason } => {
                let unsent = connections.disconnected(conn);
                observations.disconnected.push((conn, reason, unsent));
            }
        }
    }
    Ok(observations)
}

fn observe_connection_result(
    connections: &mut ConnectionLifecycle,
    observations: &mut LifecycleObservations,
    _conn: ConnId,
    handle: impl FnOnce(&mut ConnectionLifecycle) -> Result<(), ActionFault>,
) -> Result<(), EngineFault> {
    match handle(connections) {
        Ok(()) => Ok(()),
        Err(ActionFault::ConnectionFault { conn, reason }) => {
            let unsent = connections.disconnected(conn);
            observations.disconnected.push((conn, reason, unsent));
            Ok(())
        }
        Err(ActionFault::Fatal(error)) => Err(error),
        Err(ActionFault::InvariantFault(reason)) => Err(EngineFault::InvariantFault(reason)),
        Err(other) => {
            // The action owner already performed its local disposition.
            tracing::warn!(?other, "nonfatal lifecycle action fault");
            Ok(())
        }
    }
}

/// Poll real worker completions once. Player load completions route to the
/// exact pending login; the actual records, saves and failures remain owned
/// by the caller for metrics/error disposition. A fatal error aborts the
/// phase and must not replay an event already handled.
pub(in crate::engine) fn drain_persistence_completions(
    config: &EngineConfig,
    official: &OfficialData,
    state: &mut EngineState,
    connections: &mut ConnectionLifecycle,
    persistence: &mut PersistenceQueue,
) -> PersistenceObservations {
    let mut observations = PersistenceObservations {
        completions: Vec::new(),
        fatal: None,
        disconnected: Vec::new(),
    };
    loop {
        let event = match persistence.poll_event() {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(error) => {
                observations.fatal = Some(EngineFault::InvariantFault(error.to_string()));
                break;
            }
        };
        match persistence.observe_save_completion(&event) {
            Ok(true) => {
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::SaveHandled,
                });
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::FatalDuringDisposition,
                });
                observations.fatal = Some(EngineFault::InvariantFault(error.to_string()));
                break;
            }
        }
        match connections.player_load_completed(config, official, state, persistence, &event) {
            Ok(routed) => observations.completions.push(ObservedCompletion {
                event,
                disposition: if routed {
                    CompletionDisposition::PlayerLoadHandled
                } else {
                    CompletionDisposition::Unrouted
                },
            }),
            Err(ActionFault::ConnectionFault { conn, reason }) => {
                let unsent = connections.disconnected(conn);
                observations.disconnected.push((conn, reason, unsent));
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::PlayerLoadHandled,
                });
            }
            Err(ActionFault::Fatal(error)) => {
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::FatalDuringDisposition,
                });
                observations.fatal = Some(error);
                break;
            }
            Err(ActionFault::InvariantFault(reason)) => {
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::FatalDuringDisposition,
                });
                observations.fatal = Some(EngineFault::InvariantFault(reason));
                break;
            }
            Err(other) => {
                tracing::warn!(?other, "nonfatal player-load action fault");
                observations.completions.push(ObservedCompletion {
                    event,
                    disposition: CompletionDisposition::PlayerLoadHandled,
                });
            }
        }
    }
    observations
}
