//! Real socket publication and retained ordered suffix ownership.

use std::{collections::{BTreeMap, VecDeque}, ops::Range, sync::Arc};
use arrow_game::types::{ConnGen, PlayerId, Vec3d};
use arrow_protocol::{ClientboundPacket, PacketFramer, ProtocolError, ProtocolState};
use arrow_protocol::packets::{display::TeleportEntity, play::PlayerPositionFlags};
use glam::DVec3;
use crate::net::{ConnId, ConnectionIo, InboxMetrics, OutboundError, PreparedCriticalBatch};
use crate::publish::{DeliveryStop, EnqueueProgress, OutboundFrame, PublishReport, PublishSink, Recipient, RecipientRead, PendingDelivery, VISIBILITY_RADIUS};
use crate::state::world::SpatialId;
use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};
use super::super::{EngineState, connections::ConnectionRead};

/// Real ordered enqueue owner. Pending suffixes for an older generation
/// never target a replacement connection.
pub(in crate::engine) struct ConnectionWrite<'a> {
    entries: &'a BTreeMap<ConnId, ConnectionEntry>,
    active: &'a BTreeMap<PlayerId, ConnId>,
    endpoints: &'a mut BTreeMap<ConnId, ConnectionIo>,
    pending: &'a BTreeMap<ConnId, VecDeque<OutboundFrame>>,
    metrics: &'a mut InboxMetrics,
}

impl PublishSink for ConnectionWrite<'_> {
    fn enqueue_frames(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        frames: &[OutboundFrame],
    ) -> EnqueueProgress {
        let stopped = |reason| EnqueueProgress {
            consumed: 0, visual_dropped: 0, stop: Some(reason),
        };
        let Some(conn) = self.active.get(&player) else {
            return stopped(DeliveryStop::Closed);
        };
        let Some(entry) = self.entries.get(conn) else {
            return stopped(DeliveryStop::Closed);
        };
        let Some(session) = entry.phase.session() else {
            return stopped(DeliveryStop::StaleConnection);
        };
        if session.player != player || session.generation != conn_gen
            || !matches!(entry.phase, LifecyclePhase::Ready(_) | LifecyclePhase::ConfigComplete { .. })
        {
            return stopped(DeliveryStop::StaleConnection);
        }
        if self.pending.get(conn).is_some_and(|pending| !pending.is_empty()) {
            // This is an actual retained earlier suffix, not a guessed queue
            // overflow count. Stop before any new frame is accepted.
            return stopped(DeliveryStop::Backpressure);
        }
        let Some(io) = self.endpoints.get_mut(conn) else {
            return stopped(DeliveryStop::Closed);
        };
        if io.compression_threshold() != entry.compression {
            return stopped(DeliveryStop::InvalidProgress);
        }
        enqueue_actual_frames(io, self.metrics, frames)
    }
}

pub(in crate::engine) fn enqueue_actual_frames(
    io: &mut ConnectionIo,
    metrics: &mut InboxMetrics,
    frames: &[OutboundFrame],
) -> EnqueueProgress {
    enqueue_frames_transferring(io, metrics, frames, false)
}

/// A retained suffix already owns the full byte charge; its queue transfer
/// moves the charge rather than reserving the same encoded bytes again.
fn enqueue_frames_transferring(
    io: &mut ConnectionIo, metrics: &mut InboxMetrics, frames: &[OutboundFrame], retained: bool,
) -> EnqueueProgress {
    let mut progress = EnqueueProgress { consumed: 0, visual_dropped: 0, stop: None };
    for frame in frames {
        let result = if retained {
            io.try_send_retained(frame.packet().clone(), matches!(frame, OutboundFrame::Visual(_)), metrics)
        } else {
            match frame {
                OutboundFrame::Critical(packet) => io.try_send_critical(packet.clone(), metrics),
                OutboundFrame::Visual(packet) => io.try_send_visual(packet.clone(), metrics),
            }
        };
        match result {
            Ok(()) => progress.consumed += 1,
            Err(OutboundError::VisualDropped) if matches!(frame, OutboundFrame::Visual(_)) => {
                progress.consumed += 1;
                progress.visual_dropped += 1;
            }
            Err(OutboundError::CriticalFull(_)) if matches!(frame, OutboundFrame::Critical(_)) => {
                progress.stop = Some(DeliveryStop::Backpressure);
                break;
            }
            Err(OutboundError::Closed) => {
                progress.stop = Some(DeliveryStop::Closed);
                break;
            }
            Err(_) => {
                progress.stop = Some(DeliveryStop::InvalidProgress);
                break;
            }
        }
    }
    progress
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn read_directory(&self) -> ConnectionRead<'_> {
        ConnectionRead { entries: &self.entries, active: &self.active_by_player }
    }

    pub(in crate::engine) fn publish_owners<'a>(
        &'a mut self,
        metrics: &'a mut InboxMetrics,
    ) -> (ConnectionRead<'a>, ConnectionWrite<'a>) {
        let read = ConnectionRead { entries: &self.entries, active: &self.active_by_player };
        let write = ConnectionWrite {
            entries: &self.entries,
            active: &self.active_by_player,
            endpoints: &mut self.endpoints,
            pending: &self.pending_frames,
            metrics,
        };
        (read, write)
    }
}

/// Actual disposition of publication suffixes. Critical closure is counted
/// as closed/stale/indeterminate, never mislabelled a visual drop or success.
#[derive(Default)]
pub(in crate::engine) struct DeliveryObservations {
    pub(in crate::engine) queued_frames: usize,
    pub(in crate::engine) visual_drops: usize,
    pub(in crate::engine) retained_frames: usize,
    pub(in crate::engine) closed_frames: usize,
    pub(in crate::engine) stale_frames: usize,
    pub(in crate::engine) indeterminate_frames: usize,
    pub(in crate::engine) closed_connections: usize,
}

impl DeliveryObservations {
    fn merge(&mut self, other: Self) {
        self.queued_frames += other.queued_frames;
        self.visual_drops += other.visual_drops;
        self.retained_frames += other.retained_frames;
        self.closed_frames += other.closed_frames;
        self.stale_frames += other.stale_frames;
        self.indeterminate_frames += other.indeterminate_frames;
        self.closed_connections += other.closed_connections;
    }
}

// Only this contiguous receipt invocation owns these immutable observations.
// The live state and lifecycle remain the authoritative sources.
struct DenseObserver {
    conn: ConnId,
    recipient: Recipient,
    position: Vec3d,
}
struct DenseMovementBatch {
    observers: Vec<DenseObserver>,
    movers: Vec<PlayerId>,
    frames: PreparedCriticalBatch,
}
impl DenseMovementBatch {
    fn ranges(&self, player: PlayerId) -> [Range<usize>; 2] {
        let count = self.frames.frames().len();
        match self.movers.binary_search(&player) {
            Ok(index) => [0..index, index + 1..count],
            Err(_) => [0..count, count..count],
        }
    }
}
struct DenseFailure {
    recipient: Recipient,
    first: usize,
    stop: DeliveryStop,
    ambiguous_end: Option<usize>,
}

// Match the spatial owner's checked floor/divide including radius-expanded
// bounds, and the existing visibility pass's finite 3D diagonal proof.
fn valid_radius_position(pos: Vec3d) -> bool {
    let radius = VISIBILITY_RADIUS;
    pos.is_finite() && [pos.x, pos.z, pos.x - radius, pos.x + radius, pos.z - radius, pos.z + radius]
        .into_iter().all(|value| {
            let cell = (value / 16.0).floor();
            cell.is_finite() && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&cell)
        })
}
fn dense_cluster(first: Vec3d, positions: impl Iterator<Item = Vec3d>) -> bool {
    if !valid_radius_position(first) { return false; }
    let (mut min, mut max) = (first, first);
    for pos in positions {
        if !valid_radius_position(pos) { return false; }
        min = Vec3d::new(min.x.min(pos.x), min.y.min(pos.y), min.z.min(pos.z));
        max = Vec3d::new(max.x.max(pos.x), max.y.max(pos.y), max.z.max(pos.z));
    }
    max.distance_sq(min) <= VISIBILITY_RADIUS * VISIBILITY_RADIUS
}

impl ConnectionLifecycle {
    /// Proof/encoding happens entirely before any submission. Backpressure,
    /// mixed profile, stale/inconsistent observer, or spatial uncertainty
    /// takes the existing mover-major publisher, preserving its exact policy.
    fn prepare_dense_movement(&self, state: &EngineState, positions: &[(PlayerId, Option<ConnGen>)])
        -> Option<DenseMovementBatch> {
        if !positions.windows(2).all(|pair| pair[0].0 < pair[1].0) { return None; }
        let movers: Vec<_> = positions.iter().filter_map(|&(player, generation)| {
            let record = state.players.get(player)?;
            (generation == Some(record.conn_gen())).then_some((player, record))
        }).collect();
        if movers.len() < 2 { return None; }

        let mut observers = Vec::new();
        for (&player, &conn) in &self.active_by_player {
            let entry = self.entries.get(&conn)?;
            let LifecyclePhase::Ready(session) = &entry.phase else { continue; };
            let record = state.players.get(player)?;
            let io = self.endpoints.get(&conn)?;
            if session.player != player || session.generation != record.conn_gen()
                || io.compression_threshold() != entry.compression
                || self.pending_frames.get(&conn).is_some_and(|pending| !pending.is_empty())
            { return None; }
            observers.push(DenseObserver { conn, recipient: Recipient { player,
                conn_gen: session.generation, compression_threshold: entry.compression,
                protocol_state: ProtocolState::Play }, position: record.position() });
        }
        let compression = observers.first()?.recipient.compression_threshold;
        if !observers.iter().all(|observer| observer.recipient.compression_threshold == compression) { return None; }

        // Valid mover records need not themselves have a Ready recipient.
        // Include ALL of them in the proof before assuming all-pairs fanout.
        let center = movers.first()?.1.position();
        if !dense_cluster(center, movers.iter().map(|(_, record)| record.position())
            .chain(observers.iter().map(|observer| observer.position))) { return None; }

        // One actual spatial-owner query suffices inside the proven bbox.
        // Both query and active directory have sorted PlayerId order.
        let query = state.world.spatial().query_radius(center, VISIBILITY_RADIUS).ok()?;
        let mut remaining = observers.iter();
        let mut next = remaining.next();
        for entry in query.entries {
            if let SpatialId::Player(id) = entry.id
                && next.is_some_and(|observer| observer.recipient.player == id)
            {
                if next?.position != entry.position { return None; }
                next = remaining.next();
            }
        }
        if next.is_some() { return None; }

        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let mut mover_ids = Vec::with_capacity(movers.len());
        let mut frames = Vec::with_capacity(movers.len());
        for (player, record) in movers {
            let entity_id = i32::try_from(record.entity_id().0).ok()?;
            let pos = record.position();
            let rot = record.rotation();
            // The same authoritative pose and validation as the existing
            // publish_committed_movement -> publish_entity_move Critical path.
            if entity_id < 0 || !pos.is_finite() || !rot.yaw.is_finite() || !rot.pitch.is_finite() { return None; }
            let frame = framer.encode_tagged(&TeleportEntity {
                entity_id, position: DVec3::new(pos.x, pos.y, pos.z), delta_movement: DVec3::ZERO,
                yaw: rot.yaw, pitch: rot.pitch,
                flags: PlayerPositionFlags::DELTA_X | PlayerPositionFlags::DELTA_Y | PlayerPositionFlags::DELTA_Z,
                on_ground: record.on_ground(),
            }).ok()?;
            mover_ids.push(player);
            frames.push(frame);
        }

        // Preserve the original mover-major pressure behavior instead of
        // changing which connection first overflows or retains a suffix.
        // At this point only the sole tick producer can reserve more; the
        // socket can only free credits and bytes. A closure can still race.
        let frames = PreparedCriticalBatch::new(Arc::from(frames))?;
        let total = frames.total_bytes();
        for observer in &observers {
            let skip = mover_ids.binary_search(&observer.recipient.player).ok();
            let count = frames.frames().len() - usize::from(skip.is_some());
            let bytes = total.checked_sub(skip.map_or(0, |index| frames.frames()[index].len()))?;
            if !self.endpoints.get(&observer.conn)?.can_send_critical_batch(count, bytes) { return None; }
        }
        Some(DenseMovementBatch { observers, movers: mover_ids, frames })
    }

    /// All valid moves in this contiguous receipt run are independently
    /// framed Critical packets. Per-observer batches share queue admission,
    /// not wire identity. None means no effects and exact original fallback.
    pub(in crate::engine) fn try_publish_dense_movement(&mut self, state: &EngineState,
        positions: &[(PlayerId, Option<ConnGen>)], metrics: &mut InboxMetrics, cap: usize)
        -> Option<DeliveryObservations> {
        let batch = self.prepare_dense_movement(state, positions)?;
        let mut observed = DeliveryObservations::default();
        let mut failures = Vec::new();
        for observer in &batch.observers {
            let ranges = batch.ranges(observer.recipient.player);
            let Some(io) = self.endpoints.get_mut(&observer.conn) else {
                if let Some(range) = ranges.iter().find(|range| !range.is_empty()) {
                    failures.push(DenseFailure { recipient: observer.recipient, first: range.start,
                        stop: DeliveryStop::Closed, ambiguous_end: None });
                }
                continue;
            };
            for range in ranges {
                if range.is_empty() { continue; }
                let start = range.start;
                let count = range.len();
                let (accepted, error) = io.try_send_critical_shared_batch(&batch.frames, range, metrics);
                if accepted > count || error.is_none() != (accepted == count) {
                    failures.push(DenseFailure { recipient: observer.recipient, first: start,
                        stop: DeliveryStop::InvalidProgress, ambiguous_end: Some(start + count) });
                    break;
                }
                observed.queued_frames += accepted;
                if let Some(error) = error {
                    let stop = match error {
                        OutboundError::CriticalFull(_) => DeliveryStop::Backpressure,
                        OutboundError::Closed => DeliveryStop::Closed,
                        OutboundError::VisualDropped => DeliveryStop::InvalidProgress,
                    };
                    failures.push(DenseFailure { recipient: observer.recipient, first: start + accepted,
                        stop, ambiguous_end: None });
                    break;
                }
            }
        }
        if failures.is_empty() { return Some(observed); }

        // Only unexpected Full/closure races reach here after preflight.
        // Resolve first unaccepted and any retained suffix one original mover
        // at a time, then in original observer order. This preserves the
        // existing per-frame cap/byte overflow and exact lifecycle close order.
        // Do not replay an accepted prefix or count later moves for a peer
        // the earlier disposition already removed from the live directory.
        for (index, frame) in batch.frames.frames().iter().enumerate() {
            for failure in &failures {
                if index < failure.first || batch.movers[index] == failure.recipient.player
                    || (index > failure.first && failure.stop != DeliveryStop::Backpressure)
                    || self.read_directory().recipient(failure.recipient.player) != Some(failure.recipient)
                { continue; }
                let reason = if index == failure.first { failure.stop } else { DeliveryStop::Backpressure };
                let unaccepted = if let Some(end) = failure.ambiguous_end {
                    // Invalid progress makes the attempted slice indeterminate;
                    // isolate it via the existing owner instead of replaying.
                    batch.frames.frames()[index..end].iter().map(|frame| OutboundFrame::Critical(frame.packet().clone())).collect()
                } else { vec![OutboundFrame::Critical(frame.packet().clone())] };
                let report = PublishReport { pending: vec![PendingDelivery { recipient: failure.recipient,
                    frames: unaccepted, reason }], ..PublishReport::default() };
                observed.merge(self.retain_publication(report, cap));
            }
        }
        Some(observed)
    }
}

impl ConnectionLifecycle {
    /// Retain every actual publisher Backpressure suffix in FIFO order.
    /// If the bounded external backlog cannot retain it, explicitly close
    /// that exact generation rather than silently losing critical frames.
    pub(in crate::engine) fn retain_publication(
        &mut self,
        report: PublishReport,
        capacity: usize,
    ) -> DeliveryObservations {
        let mut observed = DeliveryObservations {
            queued_frames: report.queued_frames,
            visual_drops: report.dropped_visual_frames,
            ..DeliveryObservations::default()
        };
        for delivery in report.pending {
            let count = delivery.frames.len();
            let Some(&conn) = self.active_by_player.get(&delivery.recipient.player) else {
                observed.stale_frames += count;
                continue;
            };
            let current = self.entries.get(&conn).is_some_and(|entry| {
                entry.phase.session().is_some_and(|session| {
                    session.generation == delivery.recipient.conn_gen
                        && session.player == delivery.recipient.player
                }) && entry.compression == delivery.recipient.compression_threshold
            });
            if !current {
                observed.stale_frames += count;
                continue;
            }
            match delivery.reason {
                DeliveryStop::Backpressure => {
                    let existing = self.pending_frames.get(&conn).map_or(0, VecDeque::len);
                    if existing.checked_add(count).is_none_or(|total| total > capacity)
                        || !self.endpoints.contains_key(&conn)
                    {
                        self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(count);
                        observed.closed_frames += count + self.disconnected(conn);
                        observed.closed_connections += 1;
                        continue;
                    }
                    let mut retained = 0;
                    let mut dropped = 0;
                    let mut overflow = false;
                    {
                        let io = self.endpoints.get_mut(&conn).expect("actual checked endpoint");
                        let pending = self.pending_frames.entry(conn).or_default();
                        for frame in delivery.frames {
                            let visual = matches!(&frame, OutboundFrame::Visual(_));
                            if io.reserve_retained_frame(frame.packet().len(), visual) {
                                pending.push_back(frame);
                                retained += 1;
                            } else if visual {
                                // Actual byte-policy drop, accounted once by
                                // the transport boundary metric collector.
                                dropped += 1;
                            } else {
                                overflow = true;
                                break;
                            }
                        }
                    }
                    observed.visual_drops += dropped;
                    if overflow {
                        // The unretained suffix closes explicitly. The
                        // endpoint owns the charge for prior retained entries;
                        // disconnect drops the queue and releases that charge.
                        let unretained = count - retained - dropped;
                        self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(unretained);
                        observed.closed_frames += unretained + self.disconnected(conn);
                        observed.closed_connections += 1;
                    } else {
                        observed.retained_frames += retained;
                        if self.pending_frames.get(&conn).is_some_and(VecDeque::is_empty) {
                            self.pending_frames.remove(&conn);
                        }
                    }
                }
                DeliveryStop::Closed | DeliveryStop::StaleConnection => {
                    self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(count);
                    observed.closed_frames += count + self.disconnected(conn);
                    observed.closed_connections += 1;
                }
                DeliveryStop::InvalidProgress => {
                    observed.indeterminate_frames += count + self.disconnected(conn);
                    observed.closed_connections += 1;
                }
            }
        }
        observed
    }

    /// Retry the exact previous suffix before any later publication. Actual
    /// queue results preserve critical order; only explicitly dropped visual
    /// frames are counted as visual losses.
    pub(in crate::engine) fn flush_publication(&mut self, metrics: &mut InboxMetrics) -> DeliveryObservations {
        let mut observed = DeliveryObservations::default();
        let connections = self.pending_frames.keys().copied().collect::<Vec<_>>();
        for conn in connections {
            let Some(mut pending) = self.pending_frames.remove(&conn) else { continue };
            let Some(io) = self.endpoints.get_mut(&conn) else {
                self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(pending.len());
                observed.closed_frames += pending.len() + self.disconnected(conn);
                observed.closed_connections += 1;
                continue;
            };
            let progress = enqueue_frames_transferring(io, metrics, pending.make_contiguous(), true);
            observed.queued_frames += progress.consumed - progress.visual_dropped;
            observed.visual_drops += progress.visual_dropped;
            pending.drain(..progress.consumed);
            match progress.stop {
                None => debug_assert!(pending.is_empty()),
                Some(DeliveryStop::Backpressure) => {
                    observed.retained_frames += pending.len();
                    self.pending_frames.insert(conn, pending);
                }
                Some(DeliveryStop::Closed | DeliveryStop::StaleConnection) => {
                    self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(pending.len());
                    observed.closed_frames += pending.len() + self.disconnected(conn);
                    observed.closed_connections += 1;
                }
                Some(DeliveryStop::InvalidProgress) => {
                    observed.indeterminate_frames += pending.len() + self.disconnected(conn);
                    observed.closed_connections += 1;
                }
            }
        }
        observed
    }
}
pub(in crate::engine) fn critical<P: ClientboundPacket>(
    framer: &PacketFramer, frames: &mut Vec<OutboundFrame>, packet: &P,
) -> Result<(), ProtocolError> {
    frames.push(OutboundFrame::Critical(framer.encode_to_encoded(packet)?));
    Ok(())
}
impl ConnectionLifecycle {
    pub(in crate::engine) fn publish_critical_frames(
        &mut self, recipient: Recipient, frames: Vec<OutboundFrame>,
        metrics: &mut InboxMetrics, cap: usize,
    ) -> DeliveryObservations {
        let progress = {
            let (_, mut sink) = self.publish_owners(metrics);
            sink.enqueue_frames(recipient.player, recipient.conn_gen, &frames)
        };
        let mut report = PublishReport {
            queued_frames: progress.consumed.saturating_sub(progress.visual_dropped),
            dropped_visual_frames: progress.visual_dropped,
            ..PublishReport::default()
        };
        if let Some(reason) = progress.stop {
            report.pending.push(PendingDelivery { recipient, frames: frames[progress.consumed..].to_vec(), reason });
        }
        self.retain_publication(report, cap)
    }
}
