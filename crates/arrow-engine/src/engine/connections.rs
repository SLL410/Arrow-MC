//! Real transport configuration and restricted offline test-role policy.
//! Admission and role install must use the actual connection and state owners.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use arrow_game::types::{BlockPos, ConnGen, ItemId, MobEffectId, PlayerId, Rotation, Vec3d};
use arrow_protocol::offline_player_uuid;
use thiserror::Error;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{InboxConfig, ListenerConfig, LoginDecision};
use crate::official::OfficialData;
use crate::persist::{PersistEvent, PersistKey, PersistRecord, PlayerSaveRecord};
use crate::state::player::PlayerRecord;
use crate::state::shared::StoreError;

use super::EngineState;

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

#[derive(Debug, Error)]
pub(super) enum AdmissionError {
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
pub(super) struct AdmittedSession {
    pub(super) player: PlayerId,
    pub(super) generation: ConnGen,
    pub(super) uuid: Uuid,
    session_id: Uuid,
}

impl AdmittedSession {
    pub(super) fn decision(&self) -> LoginDecision {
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
pub(super) struct OfflineLoginRequest {
    pub(super) peer: SocketAddr,
    pub(super) username: String,
    pub(super) uuid: Uuid,
}

/// Tick-owned admission after a matching real player Load completion.
/// The current transport provides no authenticated login; an offline UUID
/// must not be checked against the authenticated operator allowlist.
/// R314's generation-fenced lifecycle role methods are the approved W1
/// Wave2B contract, not part of the earlier seq204 state artifact.
pub(super) fn admit_loaded_offline(
    config: &EngineConfig,
    official: &OfficialData,
    state: &mut EngineState,
    ids: &mut AdmissionIds,
    request: OfflineLoginRequest,
    event: &PersistEvent,
) -> Result<AdmittedSession, AdmissionError> {
    let OfflineLoginRequest { peer, username, uuid } = request;
    if !config.offline_login || !config.bind_addr.ip().is_loopback() || !peer.ip().is_loopback() {
        return Err(AdmissionError::OfflinePolicy);
    }
    if offline_player_uuid(&username) != uuid {
        return Err(AdmissionError::IdentityMismatch);
    }
    let saved = loaded_player(event, uuid)?;
    if let Some(record) = saved {
        for item in record.slots.values() {
            if official.item_name(item.item).is_none() {
                return Err(AdmissionError::UnknownPersistedItem(item.item));
            }
        }
        for effect in &record.effects {
            if official.effect_name(effect.effect).is_none() {
                return Err(AdmissionError::UnknownPersistedEffect(effect.effect));
            }
        }
    }
    if state.players.len() >= config.max_players
        || state.players.by_name(&username).is_some()
    {
        return Err(AdmissionError::DuplicateOrCapacity);
    }

    // Actual documented arrow-world demo courtyard spawn
    // (map.rs, build_demo_courtyard). A saved pose comes from the disk record.
    let (pos, rot) = saved.map_or(
        (Vec3d::new(0.5, 65.0, 0.5), Rotation { yaw: 0.0, pitch: 0.0 }),
        |record| (record.pos, record.rot),
    );
    if !loaded_pose(state, pos) {
        return Err(AdmissionError::UnloadedPosition);
    }
    let (player, generation) = ids.allocate(uuid)?;
    let entity = state.entities.alloc_entity_id().map_err(AdmissionError::Store)?;
    let record = PlayerRecord::new(uuid, username, entity, pos, rot, generation)
        .map_err(AdmissionError::Store)?;
    if let Some(saved) = saved {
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
    Ok(AdmittedSession {
        player,
        generation,
        uuid,
        session_id: Uuid::new_v4(),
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
pub(super) fn remove_admitted(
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



use arrow_game::types::GameMode;
use arrow_protocol::{Angle, PacketFramer, ProtocolState};
use arrow_protocol::packets::display::{AddEntity, RemoveEntities};
use glam::DVec3;
use crate::net::{ConnId, InboxMetrics};
use crate::publish::{Recipient, RecipientRead};
use super::delivery::{WireError, critical, game_mode_id, wire_pos};
use super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};

impl ConnectionLifecycle {
    /// A wire error for one actual recipient cannot close its replacement
    /// generation or abort the shared tick. The fault owner records it.
    pub(in crate::engine) fn isolate_publication<T, E: std::fmt::Debug>(
        &mut self, recipient: Recipient, result: Result<T, E>,
    ) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                if let Some(&conn) = self.active_by_player.get(&recipient.player)
                    && self.play_recipient(conn) == Some(recipient)
                {
                    self.fault_disconnect(conn, DisconnectReason::Protocol(format!("{error:?}")));
                }
                None
            }
        }
    }
}

/// Real player entity identity and profile visibility, separate from drop
/// UUID allocation. Both UUID and wire ID come from the PlayerRecord.
type SeenPlayer = (ConnGen, arrow_game::types::EntityId, Uuid);

#[derive(Default)]
pub(super) struct PlayerVisibility {
    seen: BTreeMap<(PlayerId, ConnGen), BTreeMap<PlayerId, SeenPlayer>>,
}

impl PlayerVisibility {
    pub(super) fn reconcile(
        &mut self, config: &EngineConfig, official: &OfficialData, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::multiplayer::{AddedPlayer, GameMode as WireMode, PlayerInfoEntry, PlayerInfoUpdate, PlayerInfoRemove};
        use crate::state::world::SpatialId;
        let entity_type = official.entity_by_name("minecraft:player")
            .map(|id| i32::from(id.0)).ok_or(WireError::Unavailable("official player entity type"))?;
        let viewers = state.players.iter().filter_map(|(id, record)|
            connections.read_directory().recipient(id).map(|r| (r, record.position()))).collect::<Vec<_>>();
        self.seen.retain(|&(id, conn_gen), _| connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == conn_gen));
        for (recipient, position) in viewers {
            let query = state.world.spatial().query_radius(position, crate::publish::VISIBILITY_RADIUS);
            let Some(query) = connections.isolate_publication(recipient, query) else { continue; };
            let mut wanted = BTreeMap::new();
            for entry in query.entries {
                let SpatialId::Player(id) = entry.id else { continue; };
                if id == recipient.player || connections.read_directory().recipient(id).is_none() { continue; }
                let record = state.players.get(id).ok_or(WireError::Unavailable("player visibility owner"))?;
                wanted.insert(id, (record.conn_gen(), record.entity_id(), record.uuid()));
            }
            let current = self.seen.entry((recipient.player, recipient.conn_gen)).or_default();
            let built = (|| -> Result<Vec<crate::publish::OutboundFrame>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                for (&id, &identity) in current.iter() {
                    if wanted.get(&id) != Some(&identity) {
                        critical(&framer, &mut frames, &RemoveEntities {
                            entity_ids: vec![i32::try_from(identity.1.0).map_err(|_| WireError::Unavailable("player wire ID"))?],
                        })?;
                        critical(&framer, &mut frames, &PlayerInfoRemove { ids: vec![identity.2] })?;
                    }
                }
                for (&id, &identity) in &wanted {
                    if current.get(&id) == Some(&identity) { continue; }
                    let player = state.players.get(id).ok_or(WireError::Unavailable("new visible player"))?;
                    let entry = PlayerInfoEntry {
                        id: player.uuid(),
                        add_player: Some(AddedPlayer { name: player.name().to_owned(), properties: Vec::new() }),
                        initialize_chat: Some(None),
                        game_mode: Some(match player.mode() {
                            GameMode::Survival => WireMode::Survival, GameMode::Creative => WireMode::Creative,
                            GameMode::Adventure => WireMode::Adventure, GameMode::Spectator => WireMode::Spectator,
                        }),
                        listed: Some(true), latency: None, display_name: None, list_order: None, show_hat: None,
                    };
                    critical(&framer, &mut frames, &PlayerInfoUpdate { actions: entry.actions(), entries: vec![entry] })?;
                    let rot = player.rotation();
                    critical(&framer, &mut frames, &AddEntity {
                        entity_id: i32::try_from(player.entity_id().0).map_err(|_| WireError::Unavailable("player wire ID"))?,
                        entity_uuid: player.uuid(), entity_type, position: wire_pos(player.position()),
                        velocity: DVec3::ZERO, pitch: Angle::from_degrees(rot.pitch),
                        yaw: Angle::from_degrees(rot.yaw), head_yaw: Angle::from_degrees(rot.yaw), data: 0,
                    })?;
                }
                Ok(frames)
            })();
            let frames = match built {
                Ok(frames) => frames,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = connections.isolate_publication::<(), _>(recipient, Err(error));
                    continue;
                }
                Err(error) => return Err(error), // missing authoritative owner / wire ID
            };
            if !frames.is_empty() {
                let observed = connections.publish_critical_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames == 0 && observed.closed_connections == 0 && observed.stale_frames == 0 { *current = wanted; }
            }
        }
        Ok(())
    }
}





/// Last observed effect countdown and accepted wire observations, not a second owner.
/// State changes and expiry are planned/committed by the shared flow.
#[derive(Default)]
pub(super) struct PlayerStateWire {
    by_viewer: BTreeMap<(PlayerId, ConnGen), PlayerWireState>,
}

struct PlayerWireState {
    mode: GameMode,
    effects: BTreeMap<arrow_game::types::MobEffectId, arrow_game::effects::ActiveEffect>,
}

impl PlayerStateWire {
    pub(super) fn reconcile(
        &mut self, config: &EngineConfig, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::play::{GameEvent, GameEventKind};
        use arrow_protocol::packets::play_s2c_combat_effects::{EffectFlags, EffectTail, RemoveMobEffectS2C, UpdateMobEffectS2C};
        self.by_viewer.retain(|&(id, generation), _|
            connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == generation));
        for (id, player) in state.players.iter() {
            let Some(recipient) = connections.read_directory().recipient(id) else { continue; };
            let key = (id, player.conn_gen());
            let current = self.by_viewer.entry(key).or_insert_with(|| PlayerWireState {
                mode: player.mode(), effects: BTreeMap::new(),
            });
            let actual = player.effects().iter().map(|effect| (effect.effect, *effect)).collect::<BTreeMap<_,_>>();
            let built = (|| -> Result<Vec<crate::publish::OutboundFrame>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                if current.mode != player.mode() {
                    critical(&framer, &mut frames, &GameEvent {
                        event: GameEventKind::ChangeGameMode, value: f32::from(game_mode_id(player.mode())),
                    })?;
                }
                let entity_id = i32::try_from(player.entity_id().0).map_err(|_| WireError::Unavailable("effect wire entity ID"))?;
                for effect in current.effects.keys().filter(|effect| !actual.contains_key(effect)) {
                    critical(&framer, &mut frames, &RemoveMobEffectS2C {
                        entity_id, effect_id: i32::from(effect.0),
                    })?;
                }
                for (&id, effect) in &actual {
                    // Compare against the last observed duration, not merely
                    // the last packet: a genuine refresh after a countdown must
                    // be visible even if it is below the original wire duration.
                    if current.effects.get(&id).is_some_and(|previous|
                        previous.amplifier == effect.amplifier
                            && effect.remaining_ticks <= previous.remaining_ticks)
                    {
                        continue;
                    }
                    // N2 /effect supports target, duration, amplifier only.
                    // The default command effect is visible/nonambient with icon;
                    // custom flags/blending are outside the frozen state scope.
                    critical(&framer, &mut frames, &UpdateMobEffectS2C {
                        entity_id, effect_id: i32::from(id.0),
                        effect_amplifier: i32::from(effect.amplifier),
                        effect_duration_ticks: i32::try_from(effect.remaining_ticks)
                            .map_err(|_| WireError::Unavailable("effect duration outside wire i32"))?,
                        tail: EffectTail::new(EffectFlags { ambient: false, visible: true, show_icon: true, blend: false }),
                    })?;
                }
                Ok(frames)
            })();
            let Some(frames) = connections.isolate_publication(recipient, built) else { continue; };
            if !frames.is_empty() {
                let observed = connections.publish_critical_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 { continue; }
            }
            current.mode = player.mode();
            current.effects = actual;
        }
        Ok(())
    }
}

/// Borrow actual lifecycle metadata; no per-event recipient cache.
pub(super) struct ConnectionRead<'a> {
    pub(super) entries: &'a BTreeMap<ConnId, ConnectionEntry>,
    pub(super) active: &'a BTreeMap<PlayerId, ConnId>,
}

impl RecipientRead for ConnectionRead<'_> {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        let entry = self.entries.get(self.active.get(&player)?)?;
        let LifecyclePhase::Ready(session) = &entry.phase else { return None };
        Some(Recipient {
            player,
            conn_gen: session.generation,
            compression_threshold: entry.compression,
            protocol_state: ProtocolState::Play,
        })
    }
}

impl crate::sdk::ConnDeliveryRead for ConnectionRead<'_> {
    fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        let entry = self.entries.get(self.active.get(&player)?)?;
        if entry.phase.session()?.generation != generation { return None; }
        entry.delivery.flushed_system_chat_count(player, generation)
    }
}

// Actual lifecycle admission and persistence completions are connection-owned.
use arrow_protocol::packets::status::StatusPayload;
use crossbeam_channel::TryRecvError;
use crate::net::{DisconnectReason, LifecycleEvent, NetHandle};
use super::fault::{ActionFault, EngineFault};
use super::persistence::PersistenceQueue;

/// Actual observed lifecycle dispositions. Preserve disconnect reasons for
/// the real metrics owner; none is inferred to be normal or abnormal here.
pub(super) struct LifecycleObservations {
    pub(super) events: usize,
    pub(super) status_responses: usize,
    pub(super) disconnected: Vec<(ConnId, DisconnectReason, usize)>,
}

/// Drain the actual transport lifecycle FIFO without waiting on socket or
/// disk. Status reflects completed protocol configuration, not readiness.
pub(super) fn drain_lifecycle(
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
            Err(TryRecvError::Disconnected) => return Err(EngineFault::InvariantFault("network lifecycle channel disconnected".into())),
        };
        observations.events += 1;
        match event {
            LifecycleEvent::Connected { conn, peer, io } => {
                observe_connection_result(connections, &mut observations, conn, |connections| connections.connected(conn, peer, io))?;
            }
            LifecycleEvent::StatusRequested { conn: _, respond } => {
                let online = i32::try_from(connections.configured_connections())
                    .map_err(|_| EngineFault::InvariantFault("player status count exceeds protocol range".into()))?;
                let max = i32::try_from(config.max_players)
                    .map_err(|_| EngineFault::InvariantFault("player status count exceeds protocol range".into()))?;
                let payload = StatusPayload::new(crate::ENGINE_ID, online, max);
                if respond.send(payload).is_ok() {
                    observations.status_responses += 1;
                }
            }
            LifecycleEvent::LoginRequested { conn, username, uuid, respond } => {
                observe_connection_result(connections, &mut observations, conn, |connections| connections.login_requested(config, persistence, conn, username, uuid, respond))?;
            }
            LifecycleEvent::LoginComplete { conn, username, uuid, player_id, conn_gen } => {
                observe_connection_result(connections, &mut observations, conn, |connections| connections.login_complete(state, conn, &username, uuid, player_id, conn_gen))?;
            }
            LifecycleEvent::ConfigComplete { conn, player_id, conn_gen, information } => {
                observe_connection_result(connections, &mut observations, conn, |connections| connections.config_complete(conn, player_id, conn_gen, information))?;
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
    connections: &mut ConnectionLifecycle, observations: &mut LifecycleObservations, _conn: ConnId,
    handle: impl FnOnce(&mut ConnectionLifecycle) -> Result<(), ActionFault>,
) -> Result<(), EngineFault> {
    match handle(connections) {
        Ok(()) => Ok(()),
        Err(ActionFault::ConnectionFault { conn, reason }) => {
            let unsent = connections.disconnected(conn);
            observations.disconnected.push((conn, reason, unsent));
            Ok(())
        }
        Err(ActionFault::InvariantFault(reason)) => Err(EngineFault::InvariantFault(reason)),
        Err(other) => {
            // The action owner already performed its local disposition.
            tracing::warn!(?other, "nonfatal lifecycle action fault");
            Ok(())
        }
    }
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

/// Poll real worker completions once. Player load completions route to the
/// exact pending login; the actual records, saves and failures remain owned
/// by the caller for metrics/error disposition. A fatal error aborts the
/// phase and must not replay an event already handled.
pub(super) fn drain_persistence_completions(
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
                observations.completions.push(ObservedCompletion { event, disposition: CompletionDisposition::SaveHandled });
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                observations.completions.push(ObservedCompletion { event, disposition: CompletionDisposition::FatalDuringDisposition });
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
                observations.completions.push(ObservedCompletion { event, disposition: CompletionDisposition::PlayerLoadHandled });
            }
            Err(ActionFault::InvariantFault(reason)) => {
                observations.completions.push(ObservedCompletion {
                    event, disposition: CompletionDisposition::FatalDuringDisposition,
                });
                observations.fatal = Some(EngineFault::InvariantFault(reason));
                break;
            }
            Err(other) => {
                tracing::warn!(?other, "nonfatal player-load action fault");
                observations.completions.push(ObservedCompletion { event, disposition: CompletionDisposition::PlayerLoadHandled });
            }
        }
    }
    observations
}
