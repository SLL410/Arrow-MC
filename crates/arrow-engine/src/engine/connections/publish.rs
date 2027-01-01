//! Actual recipient directory, per-generation visibility and player-state publication.

use std::collections::{BTreeMap, BTreeSet};

use arrow_game::types::{ConnGen, GameMode, PlayerId, Vec3d};
use arrow_protocol::{Angle, ClientboundPacket, PacketFramer, ProtocolError, ProtocolState, TaggedPacket};
use arrow_protocol::packets::display::{AddEntity, RemoveEntities};
use glam::DVec3;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{ConnId, DisconnectReason, InboxMetrics, OutboundError};
use crate::official::OfficialData;
use crate::publish::{DeliveryStop, OutboundFrame, PendingDelivery, PublishReport, Recipient, RecipientRead};

use super::super::EngineState;
use super::super::delivery::{DeliveryObservations, WireError, game_mode_id, wire_pos};
use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};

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

impl ConnectionLifecycle {
    /// Only immediate accepted frames keep metadata. An earlier retained
    /// suffix, stale recipient or unavailable endpoint uses the established
    /// raw publication owner; a newly blocked suffix returns to that same
    /// owner without changing its byte charges or FIFO order.
    fn publish_critical_tagged_frames(
        &mut self, recipient: Recipient, frames: Vec<TaggedPacket>,
        metrics: &mut InboxMetrics, capacity: usize,
    ) -> DeliveryObservations {
        let direct = self.active_by_player.get(&recipient.player).copied().filter(|conn| {
            recipient.protocol_state == ProtocolState::Play
                && self.entries.get(conn).is_some_and(|entry| {
                    matches!(&entry.phase, LifecyclePhase::Ready(session)
                        if session.player == recipient.player && session.generation == recipient.conn_gen)
                        && entry.compression == recipient.compression_threshold
                })
                && self.pending_frames.get(conn).is_none_or(|pending| pending.is_empty())
                && self.endpoints.get(conn).is_some_and(|io| io.compression_threshold() == recipient.compression_threshold)
        });
        let Some(io) = direct.and_then(|conn| self.endpoints.get_mut(&conn)) else {
            return self.publish_critical_frames(recipient,
                frames.into_iter().map(|frame| OutboundFrame::Critical(frame.into_packet())).collect(),
                metrics, capacity);
        };
        let mut report = PublishReport::default();
        let mut stop = None;
        for frame in &frames {
            match io.try_send_critical_tagged(frame.clone(), metrics) {
                Ok(()) => report.queued_frames += 1,
                Err(OutboundError::CriticalFull(_)) => { stop = Some(DeliveryStop::Backpressure); break; }
                Err(OutboundError::Closed) => { stop = Some(DeliveryStop::Closed); break; }
                Err(_) => { stop = Some(DeliveryStop::InvalidProgress); break; }
            }
        }
        if let Some(reason) = stop {
            report.pending.push(PendingDelivery { recipient, reason,
                frames: frames.into_iter().skip(report.queued_frames)
                    .map(|frame| OutboundFrame::Critical(frame.into_packet())).collect() });
        }
        self.retain_publication(report, capacity)
    }
}

/// Real player entity identity and profile visibility, separate from drop
/// UUID allocation. Both UUID and wire ID come from the PlayerRecord.
type SeenPlayer = (ConnGen, arrow_game::types::EntityId, Uuid);

type VisiblePlayers = BTreeMap<PlayerId, SeenPlayer>;

/// Exact ordered changes to accepted wire membership, not a second state owner.
struct VisibilityDelta {
    removed: Vec<(PlayerId, SeenPlayer)>,
    added: Vec<(PlayerId, SeenPlayer)>,
}

impl VisibilityDelta {
    fn between(current: &VisiblePlayers, wanted: &VisiblePlayers, viewer: Option<PlayerId>) -> Self {
        Self {
            removed: current.iter().filter_map(|(&id, &identity)|
                (viewer == Some(id) || wanted.get(&id) != Some(&identity)).then_some((id, identity))).collect(),
            added: wanted.iter().filter_map(|(&id, &identity)|
                (viewer != Some(id) && current.get(&id) != Some(&identity)).then_some((id, identity))).collect(),
        }
    }
}

/// A single-recipient publication may synchronously remove exactly its own
/// live generation. Later viewers must not announce it from the dense snapshot.
fn prune_dense_target(
    all_live: &mut Option<VisiblePlayers>, shared: &mut Option<VisibilityDelta>,
    recipient: Recipient, connections: &ConnectionLifecycle,
) {
    if let Some(all_live) = all_live
        && connections.read_directory().recipient(recipient.player) != Some(recipient)
    {
        all_live.remove(&recipient.player);
        *shared = None;
    }
}

// Keep the spatial owner's exact checked floor/divide rule: saturating float
// casts would equate invalid positions with real edge cells.
fn visibility_coordinate(value: f64) -> Option<i32> {
    let cell = (value / 16.0).floor();
    if !cell.is_finite() || cell < f64::from(i32::MIN) || cell > f64::from(i32::MAX) {
        return None;
    }
    Some(cell as i32)
}

fn visibility_cell(position: Vec3d) -> Option<(i32, i32)> {
    if !position.is_finite() { return None; }
    Some((visibility_coordinate(position.x)?, visibility_coordinate(position.z)?))
}

/// A conservative exact proof for the dense cluster: every pair's squared
/// distance is bounded by the diagonal of its finite 3D bounding box.
fn cluster_in_radius(viewers: &[(Recipient, Vec3d)]) -> bool {
    let radius = crate::publish::VISIBILITY_RADIUS;
    let Some(&(_, first)) = viewers.first() else { return true; };
    let (mut min, mut max) = (first, first);
    for &(_, pos) in viewers {
        // Match query_radius validation, including its expanded bucket bounds.
        if visibility_cell(pos).is_none()
            || [pos.x - radius, pos.x + radius, pos.z - radius, pos.z + radius]
                .into_iter().any(|value| visibility_coordinate(value).is_none())
        {
            return false;
        }
        min = Vec3d::new(min.x.min(pos.x), min.y.min(pos.y), min.z.min(pos.z));
        max = Vec3d::new(max.x.max(pos.x), max.y.max(pos.y), max.z.max(pos.z));
    }
    max.distance_sq(min) <= radius * radius
}

fn critical_tagged<P: ClientboundPacket>(
    framer: &PacketFramer, frames: &mut Vec<TaggedPacket>, packet: &P,
) -> Result<(), ProtocolError> {
    frames.push(framer.encode_tagged(packet)?);
    Ok(())
}

/// Normal publication is one packet. Only a real protocol size failure may
/// split a batch, retaining contiguous sorted halves and typed validation.
fn critical_batch<T, P: ClientboundPacket>(
    framer: &PacketFramer, frames: &mut Vec<TaggedPacket>, values: Vec<T>,
    pack: impl Fn(Vec<T>) -> P + Copy, unpack: impl Fn(P) -> Vec<T> + Copy,
) -> Result<(), ProtocolError> {
    let count = values.len();
    let packet = pack(values);
    match critical_tagged(framer, frames, &packet) {
        Err(ProtocolError::LengthExceedsLimit { .. } | ProtocolError::FrameTooLarge { .. }) if count > 1 => {
            let mut first = unpack(packet);
            let second = first.split_off(count / 2);
            critical_batch(framer, frames, first, pack, unpack)?;
            critical_batch(framer, frames, second, pack, unpack)
        }
        other => other,
    }
}

/// The two existing per-pass frame caches share immutable same-profile bytes.
/// Encoding never mutates visibility membership or submits a frame.
#[derive(Default)]
struct VisibilityFrameCache {
    info: BTreeMap<(Option<usize>, Vec<PlayerId>), Vec<TaggedPacket>>,
    add: BTreeMap<(PlayerId, Option<usize>), TaggedPacket>,
}

impl VisibilityFrameCache {
    fn encode_delta(
        &mut self, state: &EngineState, recipient: Recipient, delta: &VisibilityDelta,
        entity_type: i32, dense: bool, settled: bool,
    ) -> Result<Vec<TaggedPacket>, WireError> {
        use arrow_protocol::packets::multiplayer::{AddedPlayer, GameMode as WireMode, PlayerInfoEntry, PlayerInfoUpdate, PlayerInfoRemove};
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(recipient.compression_threshold);
        let mut frames = Vec::new();
        let mut removed_entities = Vec::new();
        let mut removed_profiles = Vec::new();
        for &(id, identity) in &delta.removed {
            if id == recipient.player { continue; }
            removed_entities.push(i32::try_from(identity.1.0)
                .map_err(|_| WireError::Unavailable("player wire ID"))?);
            removed_profiles.push(identity.2);
        }
        if !removed_entities.is_empty() {
            critical_batch(&framer, &mut frames, removed_entities,
                |entity_ids| RemoveEntities { entity_ids }, |packet| packet.entity_ids)?;
            critical_batch(&framer, &mut frames, removed_profiles,
                |ids| PlayerInfoRemove { ids }, |packet| packet.ids)?;
        }
        let mut entries = Vec::new();
        let mut additions = Vec::new();
        let ids = delta.added.iter().filter_map(|&(id, _)| (id != recipient.player).then_some(id)).collect::<Vec<_>>();
        // One exact ordered addition batch per compression profile.
        // Do not retain a distinct large full-profile batch for every
        // newly joined viewer; identical settled batches and singletons share.
        let cacheable = dense && (settled || ids.len() == 1);
        let info_key = (recipient.compression_threshold, ids);
        let cached_info = if cacheable { self.info.get(&info_key) } else { None };
        for &id in &info_key.1 {
            let player = state.players.get(id).ok_or(WireError::Unavailable("new visible player"))?;
            if cached_info.is_none() {
                entries.push(PlayerInfoEntry {
                    id: player.uuid(),
                    add_player: Some(AddedPlayer { name: player.name().to_owned(), properties: Vec::new() }),
                    initialize_chat: Some(None),
                    game_mode: Some(match player.mode() {
                        GameMode::Survival => WireMode::Survival, GameMode::Creative => WireMode::Creative,
                        GameMode::Adventure => WireMode::Adventure, GameMode::Spectator => WireMode::Spectator,
                    }),
                    listed: Some(true), latency: None, display_name: None, list_order: None, show_hat: None,
                });
            }
            let cache_key = (id, recipient.compression_threshold);
            let encoded = match self.add.entry(cache_key) {
                std::collections::btree_map::Entry::Occupied(cached) => cached.into_mut(),
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    let rot = player.rotation();
                    vacant.insert(framer.encode_tagged(&AddEntity {
                        entity_id: i32::try_from(player.entity_id().0)
                            .map_err(|_| WireError::Unavailable("player wire ID"))?,
                        entity_uuid: player.uuid(), entity_type, position: wire_pos(player.position()),
                        velocity: DVec3::ZERO, pitch: Angle::from_degrees(rot.pitch),
                        yaw: Angle::from_degrees(rot.yaw), head_yaw: Angle::from_degrees(rot.yaw), data: 0,
                    })?)
                }
            };
            additions.push(encoded.clone());
        }
        if let Some(cached) = cached_info {
            frames.extend(cached.iter().cloned());
        } else if let Some(entry) = entries.first() {
            let actions = entry.actions();
            // The typed encoder validates every entry's action mask
            // and UUID uniqueness before emitting the one profile batch.
            let start = frames.len();
            critical_batch(&framer, &mut frames, entries,
                |entries| PlayerInfoUpdate { actions, entries }, |packet| packet.entries)?;
            if cacheable {
                self.info.insert(info_key, frames[start..].to_vec());
            }
        }
        frames.extend(additions);
        Ok(frames)
    }
}

#[derive(Default)]
pub(in crate::engine) struct PlayerVisibility {
    seen: BTreeMap<(PlayerId, ConnGen), VisiblePlayers>,
    pending_retry: BTreeSet<(PlayerId, ConnGen)>,
    last_cells: BTreeMap<(PlayerId, ConnGen), (i32, i32)>,
    last_positions: Vec<(Recipient, Vec3d)>,
    viewers: Vec<(Recipient, Vec3d)>,
    all_pairs_seen: bool,
}

impl PlayerVisibility {
    /// When the previous pass observed every pair, recover its complete
    /// membership from two existing wire observations, not another cache.
    /// A singleton's own identity is irrelevant to that sole surviving viewer.
    fn previous_complete(&self) -> Option<VisiblePlayers> {
        if !self.all_pairs_seen { return None; }
        let Some(&(first, _)) = self.last_positions.first() else { return Some(BTreeMap::new()); };
        let mut previous = self.seen.get(&(first.player, first.conn_gen))?.clone();
        if let Some(&(second, _)) = self.last_positions.get(1) {
            let own_identity = *self.seen.get(&(second.player, second.conn_gen))?.get(&first.player)?;
            previous.insert(first.player, own_identity);
        }
        Some(previous)
    }

    /// Refresh the real viewer snapshot, then prove whether the previous wire
    /// membership is still exact without entering the per-viewer path.
    fn refresh_and_can_skip(&mut self, state: &EngineState, connections: &ConnectionLifecycle) -> bool {
        self.viewers.clear();
        self.viewers.extend(state.players.iter().filter_map(|(id, record)|
            connections.read_directory().recipient(id).map(|r| (r, record.position()))));
        let same_cells = self.last_cells.len() == self.viewers.len()
            && self.last_cells.iter().zip(&self.viewers).all(|((&key, &cell), &(recipient, position))|
                key == (recipient.player, recipient.conn_gen) && visibility_cell(position) == Some(cell));
        let same_recipients = self.viewers.len() == self.last_positions.len()
            && self.viewers.iter().zip(&self.last_positions).all(|(now, before)| now.0 == before.0);
        // Exact stationary state or a proven complete visible cluster only;
        // arbitrary same-cell movement can cross the 3D radius boundary.
        if self.pending_retry.is_empty() && same_cells && same_recipients
            && (self.viewers == self.last_positions || (self.all_pairs_seen && cluster_in_radius(&self.viewers)))
        {
            self.last_positions.clone_from(&self.viewers);
            return true;
        }
        false
    }

    fn dense_membership(&self, state: &EngineState) -> Result<Option<VisiblePlayers>, WireError> {
        // This is the very same finite 3D radius proof used by the dirty skip.
        // No spatial query is needed for any viewer in a proven complete cluster.
        let all_live = if cluster_in_radius(&self.viewers) {
            Some(self.viewers.iter().map(|(recipient, _)| {
                let id = recipient.player;
                let record = state.players.get(id).ok_or(WireError::Unavailable("player visibility owner"))?;
                Ok((id, (record.conn_gen(), record.entity_id(), record.uuid())))
            }).collect::<Result<VisiblePlayers, WireError>>()?)
        } else { None };
        Ok(all_live)
    }

    fn sparse_membership(
        state: &EngineState, connections: &mut ConnectionLifecycle,
        recipient: Recipient, position: Vec3d,
    ) -> Result<Option<VisiblePlayers>, WireError> {
        use crate::state::world::SpatialId;
        let mut wanted = BTreeMap::new();
        let query = state.world.spatial().query_radius(position, crate::publish::VISIBILITY_RADIUS);
        let Some(query) = connections.isolate_publication(recipient, query) else { return Ok(None); };
        for entry in query.entries {
            let SpatialId::Player(id) = entry.id else { continue; };
            if id == recipient.player || connections.read_directory().recipient(id).is_none() { continue; }
            let record = state.players.get(id).ok_or(WireError::Unavailable("player visibility owner"))?;
            wanted.insert(id, (record.conn_gen(), record.entity_id(), record.uuid()));
        }
        Ok(Some(wanted))
    }

    fn retain_live_viewers(&mut self, connections: &ConnectionLifecycle) {
        self.seen.retain(|&(id, conn_gen), _| connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == conn_gen));
        self.pending_retry.retain(|&(id, conn_gen)| connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == conn_gen));
    }

    fn install_accepted_membership(
        current: &mut VisiblePlayers, wanted: VisiblePlayers, delta: &VisibilityDelta,
        dense: bool, viewer: PlayerId,
    ) {
        // Queued or retained FIFO suffixes belong to the actual delivery
        // owner; retrying such a clean result would duplicate frames.
        // Apply only accepted membership changes, including generation
        // replacements (old removal before new insertion).
        if !dense {
            *current = wanted;
        } else {
            for &(id, _) in &delta.removed {
                if id != viewer { current.remove(&id); }
            }
            for &(id, identity) in &delta.added {
                if id != viewer { current.insert(id, identity); }
            }
        }
    }

    /// Rebuild only the accepted pass observation and the complete-pair proof.
    fn finish_pass(&mut self, connections: &ConnectionLifecycle) {
        self.retain_live_viewers(connections);
        self.last_cells.clear();
        self.last_positions.clear();
        for &(recipient, position) in &self.viewers {
            if connections.read_directory().recipient(recipient.player) != Some(recipient) { continue; }
            let key = (recipient.player, recipient.conn_gen);
            if let Some(cell) = visibility_cell(position) {
                self.last_cells.insert(key, cell);
            }
            self.last_positions.push((recipient, position));
        }
        // Isolation/closure may remove a target after earlier viewers have
        // processed it. Force their next pass instead of hiding that delta
        // behind the freshly pruned active snapshot.
        if self.last_positions.len() != self.viewers.len() {
            self.pending_retry.extend(self.last_positions.iter().map(|(recipient, _)|
                (recipient.player, recipient.conn_gen)));
        }
        let count = self.last_positions.len();
        self.all_pairs_seen = self.pending_retry.is_empty() && count == self.viewers.len()
            && self.seen.len() == count
            && self.seen.values().all(|peers| peers.len() == count.saturating_sub(1));
    }

    pub(in crate::engine) fn reconcile(
        &mut self, config: &EngineConfig, official: &OfficialData, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        let entity_type = official.entity_by_name("minecraft:player")
            .map(|id| i32::from(id.0)).ok_or(WireError::Unavailable("official player entity type"))?;
        if self.refresh_and_can_skip(state, connections) { return Ok(()); }
        let mut all_live = self.dense_membership(state)?;
        // Before retaining live generations, recover one old membership and
        // compute its shared delta once. New/pending or previously incomplete
        // viewers must compare their own exact wire observations instead.
        let mut shared_delta = all_live.as_ref().and_then(|wanted|
            self.previous_complete().map(|previous| VisibilityDelta::between(&previous, wanted, None)));
        self.retain_live_viewers(connections);
        let mut cache = VisibilityFrameCache::default();
        for &(recipient, position) in &self.viewers {
            if connections.read_directory().recipient(recipient.player) != Some(recipient) {
                prune_dense_target(&mut all_live, &mut shared_delta, recipient, connections);
                continue;
            }
            let key = (recipient.player, recipient.conn_gen);
            let wanted = if all_live.is_none() {
                let Some(wanted) = Self::sparse_membership(state, connections, recipient, position)? else {
                    self.pending_retry.insert(key);
                    continue;
                };
                wanted
            } else { BTreeMap::new() };
            let settled = !self.pending_retry.contains(&key) && self.seen.contains_key(&key);
            let current = self.seen.entry(key).or_default();
            // Retain the sparse path's cheap equality check before any delta
            // work, and its original complete-map install after acceptance.
            if all_live.is_none() && *current == wanted {
                self.pending_retry.remove(&key);
                continue;
            }
            let local_delta;
            let delta = if let Some(shared) = shared_delta.as_ref().filter(|_| settled) {
                shared
            } else {
                local_delta = VisibilityDelta::between(current, all_live.as_ref().unwrap_or(&wanted), Some(recipient.player));
                &local_delta
            };
            if delta.removed.iter().chain(&delta.added).all(|(id, _)| *id == recipient.player) {
                self.pending_retry.remove(&key);
                continue;
            }
            let built = cache.encode_delta(state, recipient, delta, entity_type, all_live.is_some(), settled);
            let frames = match built {
                Ok(frames) => frames,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = connections.isolate_publication::<(), _>(recipient, Err(error));
                    prune_dense_target(&mut all_live, &mut shared_delta, recipient, connections);
                    self.pending_retry.insert(key);
                    continue;
                }
                Err(error) => return Err(error), // missing authoritative owner / wire ID
            };
            if !frames.is_empty() {
                let observed = connections.publish_critical_tagged_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 {
                    prune_dense_target(&mut all_live, &mut shared_delta, recipient, connections);
                    self.pending_retry.insert(key);
                    continue;
                }
            }
            Self::install_accepted_membership(current, wanted, delta, all_live.is_some(), recipient.player);
            self.pending_retry.remove(&key);
        }
        self.finish_pass(connections);
        Ok(())
    }
}





/// Last observed effect countdown and accepted wire observations, not a second owner.
/// State changes and expiry are planned/committed by the shared flow.
#[derive(Default)]
pub(in crate::engine) struct PlayerStateWire {
    by_viewer: BTreeMap<(PlayerId, ConnGen), PlayerWireState>,
}

struct PlayerWireState {
    mode: GameMode,
    effects: BTreeMap<arrow_game::types::MobEffectId, arrow_game::effects::ActiveEffect>,
}

impl PlayerStateWire {
    pub(in crate::engine) fn reconcile(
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
            if current.mode == player.mode() && current.effects.is_empty() && player.effects().is_empty() {
                continue;
            }
            let actual = player.effects().iter().map(|effect| (effect.effect, *effect)).collect::<BTreeMap<_,_>>();
            let built = (|| -> Result<Vec<TaggedPacket>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                if current.mode != player.mode() {
                    critical_tagged(&framer, &mut frames, &GameEvent {
                        event: GameEventKind::ChangeGameMode, value: f32::from(game_mode_id(player.mode())),
                    })?;
                }
                let entity_id = i32::try_from(player.entity_id().0).map_err(|_| WireError::Unavailable("effect wire entity ID"))?;
                for effect in current.effects.keys().filter(|effect| !actual.contains_key(effect)) {
                    critical_tagged(&framer, &mut frames, &RemoveMobEffectS2C {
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
                    critical_tagged(&framer, &mut frames, &UpdateMobEffectS2C {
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
                let observed = connections.publish_critical_tagged_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 { continue; }
            }
            current.mode = player.mode();
            current.effects = actual;
        }
        Ok(())
    }
}

/// Borrow actual lifecycle metadata; no per-event recipient cache.
pub(in crate::engine) struct ConnectionRead<'a> {
    pub(in crate::engine) entries: &'a BTreeMap<ConnId, ConnectionEntry>,
    pub(in crate::engine) active: &'a BTreeMap<PlayerId, ConnId>,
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
