//! Actual recipient directory, per-generation visibility and player-state publication.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use arrow_game::types::{ConnGen, GameMode, PlayerId, Vec3d};
use arrow_protocol::packets::display::{AddEntity, RemoveEntities};
use arrow_protocol::packets::multiplayer::{
    AddedPlayer, GameMode as WireMode, PlayerInfoEntry, PlayerInfoRemove, PlayerInfoUpdate,
};
use arrow_protocol::{
    Angle, ClientboundPacket, PacketFramer, ProtocolError, ProtocolState, TaggedPacket,
};
use glam::DVec3;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{ConnId, DisconnectReason, InboxMetrics, OutboundError, PreparedCriticalBatch};
use crate::official::OfficialData;
use crate::publish::{
    DeliveryStop, OutboundFrame, PendingDelivery, PublishReport, Recipient, RecipientRead,
};
use crate::state::player::{PlayerRecord, player_cell as visibility_cell};

use super::super::EngineState;
use super::super::delivery::{DeliveryObservations, WireError, game_mode_id, wire_pos};
use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};

impl ConnectionLifecycle {
    /// A wire error for one actual recipient cannot close its replacement
    /// generation or abort the shared tick. The fault owner records it.
    pub(in crate::engine) fn isolate_publication<T, E: std::fmt::Debug>(
        &mut self,
        recipient: Recipient,
        result: Result<T, E>,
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

struct SharedAdditions {
    packets: Arc<PreparedCriticalBatch>,
    skip: usize,
    bytes: usize,
}
impl SharedAdditions {
    fn len(&self) -> usize {
        self.packets.frames().len() - 1
    }
    fn iter(&self) -> impl Iterator<Item = &TaggedPacket> {
        self.packets.frames()[..self.skip]
            .iter()
            .chain(&self.packets.frames()[self.skip + 1..])
    }

    // Preflight all segments; contradictions prove only preceding segments.
    fn send(
        &self,
        io: &mut crate::net::ConnectionIo,
        prefix: &[TaggedPacket],
        metrics: &mut InboxMetrics,
    ) -> (usize, Option<OutboundError>) {
        let mut total = 0;
        for (part, count) in [prefix.len(), self.skip, self.len() - self.skip]
            .into_iter()
            .enumerate()
        {
            if count == 0 {
                continue;
            }
            let (accepted, error) = match part {
                0 => io.try_send_critical_batch(prefix, metrics),
                1 => io.try_send_critical_shared_batch(&self.packets, 0..self.skip, metrics),
                _ => io.try_send_critical_shared_batch(
                    &self.packets,
                    self.skip + 1..self.packets.frames().len(),
                    metrics,
                ),
            };
            if accepted > count || error.is_none() != (accepted == count) {
                return (total, Some(OutboundError::VisualDropped));
            }
            total += accepted;
            if error.is_some() {
                return (total, error);
            }
        }
        (total, None)
    }
}

impl ConnectionLifecycle {
    // Retain exact unaccepted suffix; pending bytes use original combined path.
    fn publish_critical_tagged_frames(
        &mut self,
        recipient: Recipient,
        frames: &mut Vec<TaggedPacket>,
        mut shared: Option<SharedAdditions>,
        metrics: &mut InboxMetrics,
        capacity: usize,
    ) -> DeliveryObservations {
        let count = frames.len() + shared.as_ref().map_or(0, SharedAdditions::len);
        if count == 0 {
            return DeliveryObservations::default();
        }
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
            return self.publish_critical_frames(
                recipient,
                frames
                    .iter()
                    .chain(shared.iter().flat_map(|s| s.iter()))
                    .map(|frame| OutboundFrame::Critical(frame.packet().clone()))
                    .collect(),
                metrics,
                capacity,
            );
        };
        let (accepted, error) = if let Some(adds) = shared.as_ref().filter(|adds| {
            frames
                .iter()
                .try_fold(adds.bytes, |sum, f| sum.checked_add(f.len()))
                .is_some_and(|bytes| io.can_send_critical_batch(count, bytes))
        }) {
            adds.send(io, frames, metrics)
        } else {
            if let Some(adds) = shared.take() {
                frames.reserve_exact(adds.len());
                frames.extend(adds.iter().cloned());
            }
            io.try_send_critical_batch(frames, metrics)
        };
        let (accepted, reason) = if accepted > count || error.is_none() != (accepted == count) {
            (0, DeliveryStop::InvalidProgress)
        } else if let Some(error) = error {
            (
                accepted,
                match error {
                    OutboundError::CriticalFull(_) => DeliveryStop::Backpressure,
                    OutboundError::Closed => DeliveryStop::Closed,
                    OutboundError::VisualDropped => DeliveryStop::InvalidProgress,
                },
            )
        } else {
            return DeliveryObservations {
                queued_frames: accepted,
                ..DeliveryObservations::default()
            };
        };
        let report = PublishReport {
            queued_frames: accepted,
            pending: vec![PendingDelivery {
                recipient,
                reason,
                frames: frames
                    .iter()
                    .chain(shared.iter().flat_map(|s| s.iter()))
                    .skip(accepted)
                    .map(|frame| OutboundFrame::Critical(frame.packet().clone()))
                    .collect(),
            }],
            ..PublishReport::default()
        };
        self.retain_publication(report, capacity)
    }
    pub(in crate::engine) fn publish_critical_tagged_slice(
        &mut self,
        recipient: Recipient,
        frames: &mut Vec<TaggedPacket>,
        metrics: &mut InboxMetrics,
        capacity: usize,
    ) -> DeliveryObservations {
        self.publish_critical_tagged_frames(recipient, frames, None, metrics, capacity)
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
    fn between(
        current: &VisiblePlayers,
        wanted: &VisiblePlayers,
        viewer: Option<PlayerId>,
    ) -> Self {
        Self {
            removed: current
                .iter()
                .filter_map(|(&id, &identity)| {
                    (viewer == Some(id) || wanted.get(&id) != Some(&identity))
                        .then_some((id, identity))
                })
                .collect(),
            added: wanted
                .iter()
                .filter_map(|(&id, &identity)| {
                    (viewer != Some(id) && current.get(&id) != Some(&identity))
                        .then_some((id, identity))
                })
                .collect(),
        }
    }

    fn accept(self, current: &mut Arc<VisiblePlayers>) {
        let peers = Arc::make_mut(current);
        for (id, _) in self.removed {
            peers.remove(&id);
        }
        for (id, identity) in self.added {
            peers.insert(id, identity);
        }
    }
}

/// A single-recipient publication may synchronously remove exactly its own
/// live generation. Later viewers must not announce it from the dense snapshot.
fn prune_dense_target(
    all_live: &mut Option<Arc<VisiblePlayers>>,
    shared: &mut Option<VisibilityDelta>,
    all_live_ids: &mut Vec<PlayerId>,
    cache: &mut VisibilityFrameCache,
    recipient: Recipient,
    connections: &ConnectionLifecycle,
) {
    if let Some(all_live) = all_live
        && connections.read_directory().recipient(recipient.player) != Some(recipient)
    {
        if all_live.contains_key(&recipient.player) {
            Arc::make_mut(all_live).remove(&recipient.player);
            // A removed ID changes the positional block keys for every
            // later viewer. The per-ID singleton/AddEntity keys remain exact
            // because authoritative state is immutable during this pass.
            all_live_ids.clear();
            all_live_ids.extend(all_live.keys().copied());
            cache.block_info.clear();
            cache.dense_add.clear();
        }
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

/// Bound all possible points in the occupied 3D cells, not just the
/// sampled poses. i64 differences are exact for every pair of i32 cells.
fn all_cells_within_radius(mut cells: impl Iterator<Item = (i32, i32, i32)>) -> bool {
    let Some(first) = cells.next() else {
        return false;
    };
    let (min, max) = cells.fold((first, first), |(min, max), cell| {
        (
            (min.0.min(cell.0), min.1.min(cell.1), min.2.min(cell.2)),
            (max.0.max(cell.0), max.1.max(cell.1), max.2.max(cell.2)),
        )
    });
    let radius = crate::publish::VISIBILITY_RADIUS;
    // Outer boundaries also have to satisfy the radius-expanded query's
    // checked horizontal coordinates for every point in the cells.
    if [
        f64::from(min.0) * 16.0 - radius,
        (f64::from(max.0) + 1.0) * 16.0 + radius,
        f64::from(min.2) * 16.0 - radius,
        (f64::from(max.2) + 1.0) * 16.0 + radius,
    ]
    .into_iter()
    .any(|value| visibility_coordinate(value).is_none())
    {
        return false;
    }
    let [Some(dx), Some(dy), Some(dz)] =
        [(min.0, max.0), (min.1, max.1), (min.2, max.2)].map(|(lo, hi)| {
            i64::from(hi)
                .checked_sub(i64::from(lo))?
                .checked_add(1)?
                .checked_mul(16)
        })
    else {
        return false;
    };
    // i32 cell bounds keep each i64 width exactly representable in f64.
    // Check each against the small radius before squaring.
    let widths = [dx, dy, dz].map(|width| width as f64);
    widths.iter().all(|&width| width <= radius)
        && widths.into_iter().map(|width| width * width).sum::<f64>() <= radius * radius
}

/// A conservative exact proof for the dense cluster: every pair's squared
/// distance is bounded by the diagonal of its finite 3D bounding box.
fn cluster_in_radius(viewers: &[(Recipient, Vec3d)]) -> bool {
    let mut positions = viewers.iter().map(|(_, pos)| *pos);
    let Some(first) = positions.next() else {
        return true;
    };
    super::dense_cluster(first, positions)
}

// Bounds include BOTH accepted-baseline and current poses. If an entire
// pair of groups is inside/outside at both instants, no pair can change.
#[derive(Clone, Copy)]
struct MotionBounds {
    min: Vec3d,
    max: Vec3d,
}

impl MotionBounds {
    fn new(pos: Vec3d) -> Self {
        Self { min: pos, max: pos }
    }

    fn include(&mut self, pos: Vec3d) {
        self.min = Vec3d::new(
            self.min.x.min(pos.x),
            self.min.y.min(pos.y),
            self.min.z.min(pos.z),
        );
        self.max = Vec3d::new(
            self.max.x.max(pos.x),
            self.max.y.max(pos.y),
            self.max.z.max(pos.z),
        );
    }

    fn stable_against(self, other: Self, radius_sq: f64) -> bool {
        let far = |a0: f64, a1: f64, b0: f64, b1: f64| (a0 - b1).abs().max((a1 - b0).abs());
        let near = |a0: f64, a1: f64, b0: f64, b1: f64| (a0 - b1).max(b0 - a1).max(0.0);
        let delta = |axis: fn(f64, f64, f64, f64) -> f64| {
            Vec3d::new(
                axis(self.min.x, self.max.x, other.min.x, other.max.x),
                axis(self.min.y, self.max.y, other.min.y, other.max.y),
                axis(self.min.z, self.max.z, other.min.z, other.max.z),
            )
        };
        let zero = Vec3d::new(0.0, 0.0, 0.0);
        // Same squared-distance rule as the spatial owner; equality remains
        // inside, never outside. Finite component extrema bound each axis.
        delta(far).distance_sq(zero) <= radius_sq || delta(near).distance_sq(zero) > radius_sq
    }
}

struct MotionCell {
    bounds: MotionBounds,
    members: Vec<usize>,
}

type SparseDeltaPlan = (u64, BTreeMap<PlayerId, VisibilityDelta>);

fn critical_tagged<P: ClientboundPacket>(
    framer: &PacketFramer,
    frames: &mut Vec<TaggedPacket>,
    packet: &P,
) -> Result<(), ProtocolError> {
    frames.push(framer.encode_tagged(packet)?);
    Ok(())
}

/// Normal publication is one packet. Only a real protocol size failure may
/// split a batch, retaining contiguous sorted halves and typed validation.
fn critical_batch<T, P: ClientboundPacket>(
    framer: &PacketFramer,
    frames: &mut Vec<TaggedPacket>,
    values: Vec<T>,
    pack: impl Fn(Vec<T>) -> P + Copy,
    unpack: impl Fn(P) -> Vec<T> + Copy,
) -> Result<(), ProtocolError> {
    let count = values.len();
    let packet = pack(values);
    match critical_tagged(framer, frames, &packet) {
        Err(ProtocolError::LengthExceedsLimit { .. } | ProtocolError::FrameTooLarge { .. })
            if count > 1 =>
        {
            let mut first = unpack(packet);
            let second = first.split_off(count / 2);
            critical_batch(framer, frames, first, pack, unpack)?;
            critical_batch(framer, frames, second, pack, unpack)
        }
        other => other,
    }
}

const INFO_BLOCK_SIZE: usize = 16;

fn player_info_entry(player: &PlayerRecord) -> PlayerInfoEntry {
    PlayerInfoEntry {
        id: player.uuid(),
        add_player: Some(AddedPlayer {
            name: player.name().to_owned(),
            properties: Vec::new(),
        }),
        initialize_chat: Some(None),
        game_mode: Some(match player.mode() {
            GameMode::Survival => WireMode::Survival,
            GameMode::Creative => WireMode::Creative,
            GameMode::Adventure => WireMode::Adventure,
            GameMode::Spectator => WireMode::Spectator,
        }),
        listed: Some(true),
        latency: None,
        display_name: None,
        list_order: None,
        show_hat: None,
    }
}

fn critical_player_info(
    framer: &PacketFramer,
    frames: &mut Vec<TaggedPacket>,
    entries: Vec<PlayerInfoEntry>,
) -> Result<(), ProtocolError> {
    let Some(entry) = entries.first() else {
        return Ok(());
    };
    let actions = entry.actions();
    // Retain the typed action-mask/UUID verification and ordered size split.
    critical_batch(
        framer,
        frames,
        entries,
        |entries| PlayerInfoUpdate { actions, entries },
        |packet| packet.entries,
    )
}

fn profile_entries(
    state: &EngineState,
    ids: &[PlayerId],
) -> Result<Vec<PlayerInfoEntry>, WireError> {
    ids.iter()
        .map(|&id| {
            state
                .players
                .get(id)
                .map(player_info_entry)
                .ok_or(WireError::Unavailable("new visible player"))
        })
        .collect()
}

fn encode_info_ids(
    framer: &PacketFramer,
    state: &EngineState,
    ids: &[PlayerId],
) -> Result<Vec<TaggedPacket>, WireError> {
    let mut frames = Vec::new();
    critical_player_info(framer, &mut frames, profile_entries(state, ids)?)?;
    Ok(frames)
}

/// Immutable same-profile bytes, scoped to one visibility pass only.
type AddFrames = BTreeMap<(PlayerId, Option<usize>), TaggedPacket>;
#[derive(Default)]
struct VisibilityFrameCache {
    info: BTreeMap<(Option<usize>, Vec<PlayerId>), Vec<TaggedPacket>>,
    add: AddFrames,
    dense_add: BTreeMap<Option<usize>, Arc<PreparedCriticalBatch>>,
    block_info: BTreeMap<(Option<usize>, usize), Vec<TaggedPacket>>,
    single_info: BTreeMap<(PlayerId, Option<usize>), Vec<TaggedPacket>>,
}

#[derive(Clone, Copy)]
struct VisibilityEncodeScope<'a> {
    all_live: Option<&'a VisiblePlayers>,
    all_live_ids: &'a [PlayerId],
    settled: bool,
    block_limits: Option<(usize, usize)>,
}

impl VisibilityEncodeScope<'_> {
    fn fits(self, frames: &[TaggedPacket], extra_count: usize, extra_bytes: usize) -> bool {
        self.block_limits.is_some_and(|(frame_cap, byte_cap)| {
            frames
                .len()
                .checked_add(extra_count)
                .is_some_and(|n| n <= frame_cap)
                && frames
                    .iter()
                    .try_fold(extra_bytes, |sum, frame| sum.checked_add(frame.len()))
                    .is_some_and(|n| n <= byte_cap)
        })
    }
}

fn cached_add<'a>(
    cache: &'a mut AddFrames,
    framer: &PacketFramer,
    player: &PlayerRecord,
    id: PlayerId,
    profile: Option<usize>,
    entity_type: i32,
) -> Result<&'a TaggedPacket, WireError> {
    Ok(match cache.entry((id, profile)) {
        std::collections::btree_map::Entry::Occupied(cached) => cached.into_mut(),
        std::collections::btree_map::Entry::Vacant(vacant) => {
            let rot = player.rotation();
            vacant.insert(
                framer.encode_tagged(&AddEntity {
                    entity_id: i32::try_from(player.entity_id().0)
                        .map_err(|_| WireError::Unavailable("player wire ID"))?,
                    entity_uuid: player.uuid(),
                    entity_type,
                    position: wire_pos(player.position()),
                    velocity: DVec3::ZERO,
                    pitch: Angle::from_degrees(rot.pitch),
                    yaw: Angle::from_degrees(rot.yaw),
                    head_yaw: Angle::from_degrees(rot.yaw),
                    data: 0,
                })?,
            )
        }
    })
}

struct VisibilityChange<'a> {
    current: &'a VisiblePlayers,
    wanted: &'a VisiblePlayers,
    delta: Option<&'a VisibilityDelta>,
}

impl VisibilityFrameCache {
    fn encode_change(
        &mut self,
        state: &EngineState,
        recipient: Recipient,
        entity_type: i32,
        scope: VisibilityEncodeScope<'_>,
        change: VisibilityChange<'_>,
        frames: &mut Vec<TaggedPacket>,
    ) -> Result<Option<SharedAdditions>, WireError> {
        // A failed shared candidate submitted nothing. The exact delta can still fit.
        if change.current.is_empty()
            && scope.all_live_ids.len() > 2
            && scope.block_limits.is_some()
            && let Ok(shared) = self.encode_full_dense(state, recipient, entity_type, scope, frames)
        {
            return Ok(Some(shared));
        }
        let local;
        let delta = match change.delta {
            Some(delta) => delta,
            None => {
                local =
                    VisibilityDelta::between(change.current, change.wanted, Some(recipient.player));
                &local
            }
        };
        if delta
            .removed
            .iter()
            .chain(&delta.added)
            .all(|(id, _)| *id == recipient.player)
        {
            frames.clear();
        } else {
            self.encode_delta(state, recipient, delta, entity_type, scope, frames)?;
        }
        Ok(None)
    }

    // New empty dense viewer only; one ordered source per profile.
    fn encode_full_dense(
        &mut self,
        state: &EngineState,
        recipient: Recipient,
        entity_type: i32,
        scope: VisibilityEncodeScope<'_>,
        frames: &mut Vec<TaggedPacket>,
    ) -> Result<SharedAdditions, WireError> {
        frames.clear();
        let all = scope
            .all_live
            .ok_or(WireError::Unavailable("dense visibility proof"))?;
        let ids = scope.all_live_ids;
        let skip = ids
            .binary_search(&recipient.player)
            .map_err(|_| WireError::Unavailable("dense viewer missing"))?;
        let profile = recipient.compression_threshold;
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(profile);
        let packets = match self.dense_add.entry(profile) {
            std::collections::btree_map::Entry::Occupied(cached) => cached.into_mut(),
            std::collections::btree_map::Entry::Vacant(vacant) => {
                let mut encoded = Vec::with_capacity(all.len());
                for (&id, &identity) in all {
                    let player = state
                        .players
                        .get(id)
                        .ok_or(WireError::Unavailable("new visible player"))?;
                    if (player.conn_gen(), player.entity_id(), player.uuid()) != identity {
                        return Err(WireError::Unavailable(
                            "dense visible player identity changed",
                        ));
                    }
                    encoded.push(
                        cached_add(&mut self.add, &framer, player, id, profile, entity_type)?
                            .clone(),
                    );
                }
                let prepared = PreparedCriticalBatch::new(Arc::from(encoded))
                    .ok_or(WireError::Unavailable("dense addition batch proof"))?;
                vacant.insert(Arc::new(prepared))
            }
        };
        if packets.frames().len() != ids.len() {
            return Err(WireError::Unavailable("dense addition membership"));
        }
        let shared = SharedAdditions {
            packets: Arc::clone(packets),
            skip,
            bytes: packets
                .total_bytes()
                .checked_sub(
                    packets
                        .frames()
                        .get(skip)
                        .ok_or(WireError::Unavailable("dense viewer index"))?
                        .len(),
                )
                .ok_or(WireError::Unavailable("dense addition byte count"))?,
        };
        // Preserve existing block/singleton framing and complete caps.
        match self.append_dense_info(
            &framer,
            state,
            recipient,
            ids,
            skip / INFO_BLOCK_SIZE,
            frames,
        ) {
            Ok(()) if scope.fits(frames, shared.len(), shared.bytes) => {}
            Ok(()) | Err(WireError::Protocol(_)) => {
                frames.clear();
                critical_player_info(
                    &framer,
                    frames,
                    profile_entries(
                        state,
                        &ids.iter()
                            .copied()
                            .filter(|&id| id != recipient.player)
                            .collect::<Vec<_>>(),
                    )?,
                )?;
            }
            Err(error) => return Err(error),
        }
        Ok(shared)
    }

    fn encode_delta(
        &mut self,
        state: &EngineState,
        recipient: Recipient,
        delta: &VisibilityDelta,
        entity_type: i32,
        scope: VisibilityEncodeScope<'_>,
        frames: &mut Vec<TaggedPacket>,
    ) -> Result<(), WireError> {
        frames.clear();
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(recipient.compression_threshold);
        let mut removed_entities = Vec::new();
        let mut removed_profiles = Vec::new();
        for &(id, identity) in &delta.removed {
            if id == recipient.player {
                continue;
            }
            removed_entities.push(
                i32::try_from(identity.1.0)
                    .map_err(|_| WireError::Unavailable("player wire ID"))?,
            );
            removed_profiles.push(identity.2);
        }
        if !removed_entities.is_empty() {
            critical_batch(
                &framer,
                frames,
                removed_entities,
                |entity_ids| RemoveEntities { entity_ids },
                |p| p.entity_ids,
            )?;
            critical_batch(
                &framer,
                frames,
                removed_profiles,
                |ids| PlayerInfoRemove { ids },
                |p| p.ids,
            )?;
        }
        let info_key = (
            recipient.compression_threshold,
            delta
                .added
                .iter()
                .filter_map(|&(id, _)| (id != recipient.player).then_some(id))
                .collect::<Vec<_>>(),
        );
        let cacheable = scope.all_live.is_some() && (scope.settled || info_key.1.len() == 1);
        let cached_info = if cacheable {
            self.info.get(&info_key)
        } else {
            None
        };
        let full_dense = scope.all_live.filter(|all| {
            !scope.settled
                && scope.block_limits.is_some()
                && info_key.1.len() > 1
                && all.len().checked_sub(1) == Some(info_key.1.len())
                && info_key.1.iter().copied().eq(scope
                    .all_live_ids
                    .iter()
                    .copied()
                    .filter(|&id| id != recipient.player))
        });
        let mut entries = Vec::new();
        let start = frames.len();
        frames.reserve_exact(info_key.1.len());
        for &(id, identity) in &delta.added {
            if id == recipient.player {
                continue;
            }
            let player = state
                .players
                .get(id)
                .ok_or(WireError::Unavailable("new visible player"))?;
            if full_dense.is_some()
                && (player.conn_gen(), player.entity_id(), player.uuid()) != identity
            {
                return Err(WireError::Unavailable(
                    "dense visible player identity changed",
                ));
            }
            if cached_info.is_none() && full_dense.is_none() {
                entries.push(player_info_entry(player));
            }
            frames.push(
                cached_add(
                    &mut self.add,
                    &framer,
                    player,
                    id,
                    recipient.compression_threshold,
                    entity_type,
                )?
                .clone(),
            );
        }
        let add_end = frames.len();
        if let Some(cached) = cached_info {
            frames.extend(cached.iter().cloned());
        } else {
            let mut emitted_blocks = false;
            if full_dense.is_some() {
                let own = scope
                    .all_live_ids
                    .binary_search(&recipient.player)
                    .map_err(|_| WireError::Unavailable("dense viewer missing"))?;
                match self.append_dense_info(
                    &framer,
                    state,
                    recipient,
                    scope.all_live_ids,
                    own / INFO_BLOCK_SIZE,
                    frames,
                ) {
                    Ok(()) if scope.fits(frames, 0, 0) => emitted_blocks = true,
                    Ok(()) | Err(WireError::Protocol(_)) => frames.truncate(add_end),
                    Err(error) => return Err(error),
                }
                if !emitted_blocks {
                    entries = profile_entries(state, &info_key.1)?;
                }
            }
            if !emitted_blocks && !entries.is_empty() {
                critical_player_info(&framer, frames, entries)?;
                if cacheable {
                    self.info.insert(info_key, frames[add_end..].to_vec());
                }
            }
        }
        // Remove first, then profiles, then additions; move tags in place.
        let profile_count = frames.len() - add_end;
        frames[start..].rotate_right(profile_count);
        Ok(())
    }

    fn append_dense_info(
        &mut self,
        framer: &PacketFramer,
        state: &EngineState,
        recipient: Recipient,
        all_live_ids: &[PlayerId],
        own_block: usize,
        frames: &mut Vec<TaggedPacket>,
    ) -> Result<(), WireError> {
        for (block_idx, block) in all_live_ids.chunks(INFO_BLOCK_SIZE).enumerate() {
            if block_idx == own_block {
                for &peer_id in block {
                    if peer_id == recipient.player {
                        continue;
                    }
                    let cached = match self
                        .single_info
                        .entry((peer_id, recipient.compression_threshold))
                    {
                        std::collections::btree_map::Entry::Occupied(cached) => cached.into_mut(),
                        std::collections::btree_map::Entry::Vacant(vacant) => vacant.insert(
                            encode_info_ids(framer, state, std::slice::from_ref(&peer_id))?,
                        ),
                    };
                    frames.extend(cached.iter().cloned());
                }
            } else {
                let cached = match self
                    .block_info
                    .entry((recipient.compression_threshold, block_idx))
                {
                    std::collections::btree_map::Entry::Occupied(cached) => cached.into_mut(),
                    std::collections::btree_map::Entry::Vacant(vacant) => {
                        vacant.insert(encode_info_ids(framer, state, block)?)
                    }
                };
                frames.extend(cached.iter().cloned());
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in crate::engine) struct PlayerVisibility {
    // Shared accepted dense image; own ID excluded logically.
    seen: BTreeMap<(PlayerId, ConnGen), Arc<VisiblePlayers>>,
    pending_retry: BTreeSet<(PlayerId, ConnGen)>,
    last_cells: BTreeMap<(PlayerId, ConnGen), (i32, i32, i32)>,
    dense_cell_proof: Option<(u64, u64, usize)>,
    last_positions: Vec<(Recipient, Vec3d)>,
    // Immutable identity witness aligned with the last complete accepted
    // pass. Cleared before a new pass; never used as a live identity owner.
    last_identities: Vec<SeenPlayer>,
    viewers: Vec<(Recipient, Vec3d)>,
    all_pairs_seen: bool,
}

impl PlayerVisibility {
    /// When the previous pass observed every pair, recover its complete
    /// membership from two existing wire observations, not another cache.
    /// A singleton's own identity is irrelevant to that sole surviving viewer.
    fn previous_complete(&self) -> Option<Arc<VisiblePlayers>> {
        if !self.all_pairs_seen {
            return None;
        }
        let Some(&(first, _)) = self.last_positions.first() else {
            return Some(Arc::default());
        };
        let observed = self.seen.get(&(first.player, first.conn_gen))?;
        if observed.contains_key(&first.player) {
            return Some(Arc::clone(observed));
        }
        let mut previous = Arc::clone(observed);
        if let Some(&(second, _)) = self.last_positions.get(1) {
            let own = *self
                .seen
                .get(&(second.player, second.conn_gen))?
                .get(&first.player)?;
            Arc::make_mut(&mut previous).insert(first.player, own);
        }
        Some(previous)
    }

    /// Refresh the real viewer snapshot, then prove whether the previous wire
    /// membership is still exact without entering the per-viewer path.
    fn refresh_and_can_skip(
        &mut self,
        state: &EngineState,
        connections: &ConnectionLifecycle,
    ) -> bool {
        self.viewers.clear();
        self.viewers
            .extend(state.players.iter().filter_map(|(id, record)| {
                connections
                    .read_directory()
                    .recipient(id)
                    .map(|r| (r, record.position()))
            }));
        let same_cells = self.last_cells.len() == self.viewers.len()
            && self.last_cells.iter().zip(&self.viewers).all(
                |((&key, &cell), &(recipient, position))| {
                    key == (recipient.player, recipient.conn_gen)
                        && visibility_cell(position) == Some(cell)
                },
            );
        let same_recipients = self.viewers.len() == self.last_positions.len()
            && self
                .viewers
                .iter()
                .zip(&self.last_positions)
                .all(|(now, before)| now.0 == before.0);
        // Exact stationary state or a proven complete visible cluster only;
        // when all pairs are seen and stay in radius, cell crossings still emit an empty delta.
        if self.pending_retry.is_empty() && same_recipients {
            if same_cells && self.viewers == self.last_positions {
                return true;
            }
            if self.all_pairs_seen && cluster_in_radius(&self.viewers) {
                if !same_cells {
                    self.last_cells.clear();
                    for &(recipient, pos) in &self.viewers {
                        if let Some(cell) = visibility_cell(pos) {
                            self.last_cells
                                .insert((recipient.player, recipient.conn_gen), cell);
                        }
                    }
                }
                self.last_positions.clone_from(&self.viewers);
                return true;
            }
        }
        false
    }

    fn dense_membership(
        &self,
        state: &EngineState,
    ) -> Result<Option<Arc<VisiblePlayers>>, WireError> {
        // This is the very same finite 3D radius proof used by the dirty skip.
        // No spatial query is needed for any viewer in a proven complete cluster.
        let all_live = if cluster_in_radius(&self.viewers) {
            Some(Arc::new(
                self.viewers
                    .iter()
                    .map(|(recipient, _)| {
                        let id = recipient.player;
                        let record = state
                            .players
                            .get(id)
                            .ok_or(WireError::Unavailable("player visibility owner"))?;
                        Ok((id, (record.conn_gen(), record.entity_id(), record.uuid())))
                    })
                    .collect::<Result<VisiblePlayers, WireError>>()?,
            ))
        } else {
            None
        };
        Ok(all_live)
    }

    // Try a bounded exact delta plan against the last complete accepted
    // visibility pass. The stage/index owner guarantees live player poses
    // and indexed poses agree (the existing dense proof relies on it too).
    // Only ambiguous pairs need exact distance + accepted membership reads.
    fn sparse_delta_plan(
        &self,
        state: &EngineState,
        connections: &ConnectionLifecycle,
    ) -> Option<SparseDeltaPlan> {
        let count = self.viewers.len();
        if count == 0
            || !self.pending_retry.is_empty()
            || !connections.ready_topology_valid()
            || !state.players.owner_revisions_valid()
            || count != self.last_positions.len()
            || count != self.last_identities.len()
            || count != self.seen.len()
        {
            return None;
        }
        for (index, (recipient, _)) in self.viewers.iter().enumerate() {
            let record = state.players.get(recipient.player)?;
            let identity = (record.conn_gen(), record.entity_id(), record.uuid());
            if record.conn_gen() != recipient.conn_gen || identity != self.last_identities[index] {
                return None;
            }
        }
        Some((
            connections.ready_topology_rev(),
            self.sparse_motion_deltas()?,
        ))
    }

    // Pure part of the actual production plan. Uses prior accepted wire
    // observations, never an independently mutable pose/identity authority.
    fn sparse_motion_deltas(&self) -> Option<BTreeMap<PlayerId, VisibilityDelta>> {
        let count = self.viewers.len();
        if count == 0
            || !self.pending_retry.is_empty()
            || count != self.last_positions.len()
            || count != self.last_identities.len()
            || count != self.seen.len()
        {
            return None;
        }
        let radius = crate::publish::VISIBILITY_RADIUS;
        let radius_sq = radius * radius;
        if !radius_sq.is_finite() || radius < 0.0 {
            return None;
        }
        let mut cells = BTreeMap::<(i32, i32, i32), MotionCell>::new();
        let mut observed = Vec::with_capacity(count);
        for (index, (&(recipient, pos), &(previous, old))) in
            self.viewers.iter().zip(&self.last_positions).enumerate()
        {
            if recipient != previous {
                return None;
            }
            observed.push(
                self.seen
                    .get(&(recipient.player, recipient.conn_gen))?
                    .as_ref(),
            );
            for p in [old, pos] {
                if visibility_cell(p).is_none()
                    || [p.x - radius, p.x + radius, p.z - radius, p.z + radius]
                        .into_iter()
                        .any(|v| visibility_coordinate(v).is_none())
                {
                    return None;
                }
            }
            let cell = cells
                .entry(visibility_cell(pos)?)
                .or_insert_with(|| MotionCell {
                    bounds: MotionBounds::new(pos),
                    members: Vec::new(),
                });
            cell.bounds.include(old);
            cell.bounds.include(pos);
            cell.members.push(index);
        }
        let cells: Vec<_> = cells.values().collect();
        let mut deltas = BTreeMap::<PlayerId, VisibilityDelta>::new();
        // Limit proof work for many spread-out groups / ambiguous pairs.
        // Exhaustion changes only optimization selection, not visibility.
        let mut work_left = count.checked_mul(16)?;
        for (i, &left) in cells.iter().enumerate() {
            for (j, &right) in cells.iter().enumerate().skip(i) {
                work_left = work_left.checked_sub(1)?;
                if left.bounds.stable_against(right.bounds, radius_sq) {
                    continue;
                }
                for (offset, &a) in left.members.iter().enumerate() {
                    let skip = if i == j { offset + 1 } else { 0 };
                    for &b in right.members.iter().skip(skip) {
                        work_left = work_left.checked_sub(1)?;
                        let old_in = self.last_positions[a]
                            .1
                            .distance_sq(self.last_positions[b].1)
                            <= radius_sq;
                        let now_in = self.viewers[a].1.distance_sq(self.viewers[b].1) <= radius_sq;
                        for (viewer, peer) in [(a, b), (b, a)] {
                            let viewer_id = self.viewers[viewer].0.player;
                            let peer_id = self.viewers[peer].0.player;
                            let identity = self.last_identities[peer];
                            if observed[viewer].get(&peer_id).copied() != old_in.then_some(identity)
                            {
                                return None;
                            }
                            if old_in == now_in {
                                continue;
                            }
                            let delta =
                                deltas.entry(viewer_id).or_insert_with(|| VisibilityDelta {
                                    removed: Vec::new(),
                                    added: Vec::new(),
                                });
                            if now_in {
                                delta.added.push((peer_id, identity));
                            } else {
                                delta.removed.push((peer_id, identity));
                            }
                        }
                    }
                }
            }
        }
        for delta in deltas.values_mut() {
            delta.removed.sort_unstable_by_key(|(id, _)| *id);
            delta.added.sort_unstable_by_key(|(id, _)| *id);
        }
        Some(deltas)
    }

    fn sparse_membership(
        state: &EngineState,
        connections: &mut ConnectionLifecycle,
        recipient: Recipient,
        position: Vec3d,
    ) -> Result<Option<VisiblePlayers>, WireError> {
        use crate::state::world::SpatialId;
        let mut wanted = BTreeMap::new();
        let query = state
            .world
            .spatial()
            .query_radius(position, crate::publish::VISIBILITY_RADIUS);
        let Some(query) = connections.isolate_publication(recipient, query) else {
            return Ok(None);
        };
        for entry in query.entries {
            let SpatialId::Player(id) = entry.id else {
                continue;
            };
            if id == recipient.player || connections.read_directory().recipient(id).is_none() {
                continue;
            }
            let record = state
                .players
                .get(id)
                .ok_or(WireError::Unavailable("player visibility owner"))?;
            wanted.insert(id, (record.conn_gen(), record.entity_id(), record.uuid()));
        }
        Ok(Some(wanted))
    }

    fn retain_live_viewers(&mut self, connections: &ConnectionLifecycle) {
        self.seen.retain(|&(id, conn_gen), _| {
            connections
                .read_directory()
                .recipient(id)
                .is_some_and(|r| r.conn_gen == conn_gen)
        });
        self.pending_retry.retain(|&(id, conn_gen)| {
            connections
                .read_directory()
                .recipient(id)
                .is_some_and(|r| r.conn_gen == conn_gen)
        });
    }

    /// Rebuild only the accepted pass observation and the complete-pair proof.
    fn finish_pass(&mut self, state: &EngineState, connections: &ConnectionLifecycle) {
        self.retain_live_viewers(connections);
        self.last_cells.clear();
        self.last_positions.clear();
        for &(recipient, position) in &self.viewers {
            if connections.read_directory().recipient(recipient.player) != Some(recipient) {
                continue;
            }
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
            self.pending_retry.extend(
                self.last_positions
                    .iter()
                    .map(|(recipient, _)| (recipient.player, recipient.conn_gen)),
            );
        }
        let count = self.last_positions.len();
        self.all_pairs_seen = self.pending_retry.is_empty()
            && count == self.viewers.len()
            && self.seen.len() == count
            && self.seen.iter().all(|(&(viewer, _), peers)| {
                peers.len() - usize::from(peers.contains_key(&viewer)) == count.saturating_sub(1)
            });
        self.last_identities.clear();
        if self.pending_retry.is_empty() && count == self.viewers.len() && self.seen.len() == count
        {
            self.last_identities
                .extend(self.last_positions.iter().filter_map(|(recipient, _)| {
                    let record = state.players.get(recipient.player)?;
                    (record.conn_gen() == recipient.conn_gen).then_some((
                        record.conn_gen(),
                        record.entity_id(),
                        record.uuid(),
                    ))
                }));
        }
        self.install_dense_cell_proof(state, connections);
    }

    fn install_dense_cell_proof(&mut self, state: &EngineState, connections: &ConnectionLifecycle) {
        let count = self.last_positions.len();
        self.dense_cell_proof = (self.all_pairs_seen
            && self.pending_retry.is_empty()
            && count != 0
            && self.last_cells.len() == count
            && count == state.players.len()
            && connections.ready_topology_valid()
            && state.players.owner_revisions_valid()
            && self.last_positions.iter().all(|(recipient, _)| {
                state
                    .players
                    .get(recipient.player)
                    .is_some_and(|record| record.conn_gen() == recipient.conn_gen)
            })
            && all_cells_within_radius(self.last_cells.values().copied()))
        .then_some((
            connections.ready_topology_rev(),
            state.players.cell_rev(),
            state.players.len(),
        ));
    }

    fn shared_limits(
        config: &EngineConfig,
        connections: &ConnectionLifecycle,
        recipient: Recipient,
        settled: bool,
        retrying: bool,
    ) -> Option<(usize, usize)> {
        (!settled
            && !retrying
            && connections
                .active_by_player
                .get(&recipient.player)
                .is_some_and(|conn| {
                    connections
                        .pending_frames
                        .get(conn)
                        .is_none_or(|pending| pending.is_empty())
                }))
        .then_some((
            config.network.critical_cap,
            config.network.max_outbound_bytes,
        ))
    }

    fn dense_proof_current(&self, state: &EngineState, connections: &ConnectionLifecycle) -> bool {
        self.pending_retry.is_empty()
            && connections.ready_topology_valid()
            && state.players.owner_revisions_valid()
            && self.dense_cell_proof
                == Some((
                    connections.ready_topology_rev(),
                    state.players.cell_rev(),
                    state.players.len(),
                ))
    }

    pub(in crate::engine) fn reconcile(
        &mut self,
        config: &EngineConfig,
        official: &OfficialData,
        state: &EngineState,
        connections: &mut ConnectionLifecycle,
        metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        let entity_type = official
            .entity_by_name("minecraft:player")
            .map(|id| i32::from(id.0))
            .ok_or(WireError::Unavailable("official player entity type"))?;
        if self.dense_proof_current(state, connections) {
            return Ok(());
        }
        self.dense_cell_proof = None;
        if self.refresh_and_can_skip(state, connections) {
            // The old exact scan can re-establish a proof after an unrelated
            // topology/owner revision changes without changing live peers.
            self.install_dense_cell_proof(state, connections);
            return Ok(());
        }
        // Prefer the exact incremental plan for stable accepted membership,
        // even if it now becomes fully dense. This avoids replacing unique
        // sparse maps with a shared Arc on every outlier boundary crossing.
        let mut sparse_plan = self.sparse_delta_plan(state, connections);
        let mut all_live = if sparse_plan.is_some() {
            None
        } else {
            self.dense_membership(state)?
        };
        self.last_identities.clear();
        // Before retaining live generations, recover one old membership and
        // compute its shared delta once. New/pending or previously incomplete
        // viewers must compare their own exact wire observations instead.
        let mut shared_delta = all_live.as_ref().and_then(|wanted| {
            self.previous_complete()
                .map(|previous| VisibilityDelta::between(&previous, wanted, None))
        });
        self.retain_live_viewers(connections);
        let mut cache = VisibilityFrameCache::default();
        let mut all_live_ids = all_live
            .as_ref()
            .map_or_else(Vec::new, |live| live.keys().copied().collect());
        let mut frames = Vec::with_capacity(all_live_ids.len().saturating_sub(1).saturating_mul(2));
        let empty = Arc::default();
        for &(recipient, position) in &self.viewers {
            if connections.read_directory().recipient(recipient.player) != Some(recipient) {
                sparse_plan = None;
                prune_dense_target(
                    &mut all_live,
                    &mut shared_delta,
                    &mut all_live_ids,
                    &mut cache,
                    recipient,
                    connections,
                );
                continue;
            }
            let key = (recipient.player, recipient.conn_gen);
            // A mid-pass closure/identity change invalidates precomputed
            // recipients for every later viewer. Re-enter the unchanged
            // exact spatial query path with already accepted seen state.
            if sparse_plan.as_ref().is_some_and(|(revision, _)| {
                !connections.ready_topology_valid() || connections.ready_topology_rev() != *revision
            }) {
                sparse_plan = None;
            }
            let planned_delta = if let Some((_, planned)) = sparse_plan.as_mut() {
                let Some(delta) = planned.remove(&recipient.player) else {
                    continue;
                };
                Some(delta)
            } else {
                None
            };
            let wanted = if planned_delta.is_none() && all_live.is_none() {
                let Some(wanted) =
                    Self::sparse_membership(state, connections, recipient, position)?
                else {
                    self.pending_retry.insert(key);
                    continue;
                };
                wanted
            } else {
                BTreeMap::new()
            };
            let retrying = self.pending_retry.contains(&key);
            let settled = !retrying && self.seen.contains_key(&key);
            let current = self.seen.entry(key).or_insert_with(|| Arc::clone(&empty));
            if planned_delta.is_none() && all_live.is_none() && current.as_ref() == &wanted {
                self.pending_retry.remove(&key);
                continue;
            }
            let block_limits =
                Self::shared_limits(config, connections, recipient, settled, retrying);
            let scope = VisibilityEncodeScope {
                all_live: all_live.as_deref(),
                all_live_ids: &all_live_ids,
                settled,
                block_limits,
            };
            let change = VisibilityChange {
                current,
                wanted: all_live.as_deref().unwrap_or(&wanted),
                delta: planned_delta
                    .as_ref()
                    .or_else(|| shared_delta.as_ref().filter(|_| settled)),
            };
            let built =
                cache.encode_change(state, recipient, entity_type, scope, change, &mut frames);
            let shared = match built {
                Ok(shared) => shared,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = connections.isolate_publication::<(), _>(recipient, Err(error));
                    prune_dense_target(
                        &mut all_live,
                        &mut shared_delta,
                        &mut all_live_ids,
                        &mut cache,
                        recipient,
                        connections,
                    );
                    self.pending_retry.insert(key);
                    sparse_plan = None;
                    continue;
                }
                Err(error) => return Err(error), // missing authoritative owner / wire ID
            };
            if !frames.is_empty() || shared.is_some() {
                let observed = connections.publish_critical_tagged_frames(
                    recipient,
                    &mut frames,
                    shared,
                    metrics,
                    config.network.critical_cap,
                );
                if observed.indeterminate_frames != 0
                    || observed.closed_connections != 0
                    || observed.stale_frames != 0
                {
                    prune_dense_target(
                        &mut all_live,
                        &mut shared_delta,
                        &mut all_live_ids,
                        &mut cache,
                        recipient,
                        connections,
                    );
                    self.pending_retry.insert(key);
                    sparse_plan = None;
                    continue;
                }
            }
            if let Some(delta) = planned_delta {
                // The shared delivery path has now accepted or retained the entire delta.
                delta.accept(current);
            } else {
                *current = all_live
                    .as_ref()
                    .map_or_else(|| Arc::new(wanted), Arc::clone);
            }
            self.pending_retry.remove(&key);
            if connections.read_directory().recipient(recipient.player) != Some(recipient) {
                sparse_plan = None;
            }
        }
        self.finish_pass(state, connections);
        Ok(())
    }
}

/// Last observed effect countdown and accepted wire observations, not a second owner.
/// State changes and expiry are planned/committed by the shared flow.
#[derive(Default)]
pub(in crate::engine) struct PlayerStateWire {
    by_viewer: BTreeMap<(PlayerId, ConnGen), PlayerWireState>,
    idle_proof: Option<(u64, u64, usize)>,
}

struct PlayerWireState {
    mode: GameMode,
    effects: BTreeMap<arrow_game::types::MobEffectId, arrow_game::effects::ActiveEffect>,
}

impl PlayerStateWire {
    pub(in crate::engine) fn reconcile(
        &mut self,
        config: &EngineConfig,
        state: &EngineState,
        connections: &mut ConnectionLifecycle,
        metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::play::{GameEvent, GameEventKind};
        use arrow_protocol::packets::play_s2c_combat_effects::{
            EffectFlags, EffectTail, RemoveMobEffectS2C, UpdateMobEffectS2C,
        };
        if !state.players.has_active_effects()
            && connections.ready_topology_valid()
            && state.players.owner_revisions_valid()
            && self.idle_proof
                == Some((
                    connections.ready_topology_rev(),
                    state.players.wire_state_rev(),
                    state.players.len(),
                ))
        {
            return Ok(());
        }
        self.idle_proof = None;
        let mut clean = true;
        self.by_viewer.retain(|&(id, generation), _| {
            connections
                .read_directory()
                .recipient(id)
                .is_some_and(|r| r.conn_gen == generation)
        });
        for (id, player) in state.players.iter() {
            let Some(recipient) = connections.read_directory().recipient(id) else {
                clean = false;
                continue;
            };
            clean &= recipient.conn_gen == player.conn_gen() && player.effects().is_empty();
            let key = (id, player.conn_gen());
            let current = self
                .by_viewer
                .entry(key)
                .or_insert_with(|| PlayerWireState {
                    mode: player.mode(),
                    effects: BTreeMap::new(),
                });
            if current.mode == player.mode()
                && current.effects.is_empty()
                && player.effects().is_empty()
            {
                continue;
            }
            let actual = player
                .effects()
                .iter()
                .map(|effect| (effect.effect, *effect))
                .collect::<BTreeMap<_, _>>();
            let built = (|| -> Result<Vec<TaggedPacket>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                if current.mode != player.mode() {
                    critical_tagged(
                        &framer,
                        &mut frames,
                        &GameEvent {
                            event: GameEventKind::ChangeGameMode,
                            value: f32::from(game_mode_id(player.mode())),
                        },
                    )?;
                }
                let entity_id = i32::try_from(player.entity_id().0)
                    .map_err(|_| WireError::Unavailable("effect wire entity ID"))?;
                for effect in current
                    .effects
                    .keys()
                    .filter(|effect| !actual.contains_key(effect))
                {
                    critical_tagged(
                        &framer,
                        &mut frames,
                        &RemoveMobEffectS2C {
                            entity_id,
                            effect_id: i32::from(effect.0),
                        },
                    )?;
                }
                for (&id, effect) in &actual {
                    // Compare against the last observed duration, not merely
                    // the last packet: a genuine refresh after a countdown must
                    // be visible even if it is below the original wire duration.
                    if current.effects.get(&id).is_some_and(|previous| {
                        previous.amplifier == effect.amplifier
                            && effect.remaining_ticks <= previous.remaining_ticks
                    }) {
                        continue;
                    }
                    // N2 /effect supports target, duration, amplifier only.
                    // The default command effect is visible/nonambient with icon;
                    // custom flags/blending are outside the frozen state scope.
                    critical_tagged(
                        &framer,
                        &mut frames,
                        &UpdateMobEffectS2C {
                            entity_id,
                            effect_id: i32::from(id.0),
                            effect_amplifier: i32::from(effect.amplifier),
                            effect_duration_ticks: i32::try_from(effect.remaining_ticks).map_err(
                                |_| WireError::Unavailable("effect duration outside wire i32"),
                            )?,
                            tail: EffectTail::new(EffectFlags {
                                ambient: false,
                                visible: true,
                                show_icon: true,
                                blend: false,
                            }),
                        },
                    )?;
                }
                Ok(frames)
            })();
            let Some(mut frames) = connections.isolate_publication(recipient, built) else {
                clean = false;
                continue;
            };
            if !frames.is_empty() {
                let observed = connections.publish_critical_tagged_frames(
                    recipient,
                    &mut frames,
                    None,
                    metrics,
                    config.network.critical_cap,
                );
                if observed.indeterminate_frames != 0
                    || observed.closed_connections != 0
                    || observed.stale_frames != 0
                {
                    clean = false;
                    continue;
                }
            }
            current.mode = player.mode();
            current.effects = actual;
        }
        if clean
            && !state.players.has_active_effects()
            && self.by_viewer.len() == state.players.len()
            && connections.ready_topology_valid()
            && state.players.owner_revisions_valid()
        {
            self.idle_proof = Some((
                connections.ready_topology_rev(),
                state.players.wire_state_rev(),
                state.players.len(),
            ));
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
        let LifecyclePhase::Ready(session) = &entry.phase else {
            return None;
        };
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
        if entry.phase.session()?.generation != generation {
            return None;
        }
        entry.delivery.flushed_system_chat_count(player, generation)
    }
}

#[cfg(test)]
mod visibility_radius_regression {
    use super::*;

    #[test]
    fn same_cells_do_not_prove_membership_across_radius_boundary() {
        let radius = crate::publish::VISIBILITY_RADIUS;
        let recipient = |id| Recipient {
            player: PlayerId(id),
            conn_gen: ConnGen(1),
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        };
        // Place the far viewer's radius boundary halfway inside its cell.
        // Small movement crosses the true radius, not the cell boundary.
        let x = (8.0 - radius.rem_euclid(16.0)).rem_euclid(16.0);
        let base = Vec3d::new(x, 64.5, 0.5);
        let inside = Vec3d::new(x + radius - 0.25, 64.5, 0.5);
        let outside = Vec3d::new(x + radius + 0.25, 64.5, 0.5);
        let first = visibility_cell(base).unwrap();
        let second = visibility_cell(inside).unwrap();
        assert_eq!(visibility_cell(outside), Some(second));
        assert!(cluster_in_radius(&[
            (recipient(1), base),
            (recipient(2), inside)
        ]));
        assert!(!cluster_in_radius(&[
            (recipient(1), base),
            (recipient(2), outside)
        ]));
        assert!(!all_cells_within_radius([first, second].into_iter()));
        assert!(!all_cells_within_radius([(i32::MAX, 4, 0)].into_iter()));
        assert!(!all_cells_within_radius([(i32::MIN, 4, 0)].into_iter()));
        assert!(!cluster_in_radius(&[
            (recipient(1), base),
            (recipient(2), Vec3d::new(x, 64.5 + radius + 0.25, 0.5))
        ]));
    }

    #[test]
    fn sparse_motion_changes_only_uncertain_peer_edges() {
        use crate::state::world::{SpatialCellGrid, SpatialEntry, SpatialId};

        let radius = crate::publish::VISIBILITY_RADIUS;
        let step = radius.min(1.0) / 4.0;
        let x = (8.0 - radius.rem_euclid(16.0)).rem_euclid(16.0);
        let pose = |x| Vec3d::new(x, 64.5, 0.5);
        let recipient = |id| Recipient {
            player: PlayerId(id),
            conn_gen: ConnGen(1),
            compression_threshold: None,
            protocol_state: ProtocolState::Play,
        };
        let a = PlayerId(1);
        let b = PlayerId(2);
        let c = PlayerId(3);
        let q = PlayerId(4);
        let boundary = pose(x + radius);
        let inside = pose(x + radius - step);
        let outside = pose(x + radius + step);
        assert_eq!(visibility_cell(inside), visibility_cell(outside));
        assert!(visibility_cell(inside).is_some());
        assert_eq!(pose(x).distance_sq(boundary), radius * radius);

        // A and Q cross; B-Q stays inside, C-Q stays outside. All three
        // cluster members stay mutually visible. Actual spatial owner is
        // the independent membership oracle, not a hand-filled seen map.
        let baseline = vec![
            (recipient(1), pose(x)),
            (recipient(2), pose(x + 2.0 * step)),
            (recipient(3), pose(x - 2.0 * step)),
            (recipient(4), inside),
        ];
        let identities: BTreeMap<PlayerId, SeenPlayer> = (1_u64..=4)
            .map(|id| {
                (
                    PlayerId(id),
                    (
                        ConnGen(1),
                        arrow_game::types::EntityId(id),
                        Uuid::from_u128(u128::from(id)),
                    ),
                )
            })
            .collect();
        let mut grid = SpatialCellGrid::new();
        for &(r, position) in &baseline {
            grid.insert(SpatialEntry {
                id: SpatialId::Player(r.player),
                position,
            })
            .unwrap();
        }
        let snapshot = |grid: &SpatialCellGrid, viewers: &[(Recipient, Vec3d)]| {
            viewers
                .iter()
                .map(|&(r, position)| {
                    let wanted: VisiblePlayers = grid
                        .query_radius(position, radius)
                        .unwrap()
                        .entries
                        .into_iter()
                        .filter_map(|entry| {
                            let SpatialId::Player(id) = entry.id else {
                                return None;
                            };
                            (id != r.player).then(|| (id, identities[&id]))
                        })
                        .collect();
                    ((r.player, r.conn_gen), Arc::new(wanted))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let mut visibility = PlayerVisibility {
            seen: snapshot(&grid, &baseline),
            last_positions: baseline.clone(),
            last_identities: baseline
                .iter()
                .map(|(r, _)| identities[&r.player])
                .collect(),
            viewers: baseline,
            ..PlayerVisibility::default()
        };
        assert!(visibility.seen[&(a, ConnGen(1))].contains_key(&q));
        assert!(visibility.seen[&(b, ConnGen(1))].contains_key(&q));
        assert!(!visibility.seen[&(c, ConnGen(1))].contains_key(&q));

        // Entering the exact inclusive boundary is not a remove; crossing
        // outside removes precisely the reciprocal edge, returning adds it.
        for (next, transition) in [(boundary, 0), (outside, -1), (inside, 1)] {
            let previous = visibility.viewers[3].1;
            grid.relocate(
                SpatialEntry {
                    id: SpatialId::Player(q),
                    position: previous,
                },
                next,
            )
            .unwrap();
            visibility.viewers[3].1 = next;
            let deltas = visibility
                .sparse_motion_deltas()
                .expect("incremental proof must not fall back");
            if transition == 0 {
                assert!(deltas.is_empty());
            } else {
                assert_eq!(deltas.keys().copied().collect::<Vec<_>>(), vec![a, q]);
                for (viewer, peer) in [(a, q), (q, a)] {
                    let delta = &deltas[&viewer];
                    let edge = vec![(peer, identities[&peer])];
                    if transition < 0 {
                        assert_eq!(delta.removed, edge);
                        assert!(delta.added.is_empty());
                    } else {
                        assert_eq!(delta.added, edge);
                        assert!(delta.removed.is_empty());
                    }
                }
            }
            // Apply the same production acceptance operation to the test
            // observation, then compare every viewer to the actual index.
            for (viewer, delta) in deltas {
                delta.accept(visibility.seen.get_mut(&(viewer, ConnGen(1))).unwrap());
            }
            assert_eq!(visibility.seen, snapshot(&grid, &visibility.viewers));
            visibility.last_positions.clone_from(&visibility.viewers);
        }
    }
}
