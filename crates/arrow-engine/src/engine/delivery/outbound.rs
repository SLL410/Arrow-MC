//! Real socket publication and retained ordered suffix ownership.

use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};
use super::super::{EngineState, connections::ConnectionRead};
use crate::net::{ConnId, ConnectionIo, InboxMetrics, OutboundError, PreparedCriticalBatch};
use crate::publish::{
    DeliveryStop, EnqueueProgress, OutboundFrame, PendingDelivery, PublishReport, PublishSink,
    Recipient, RecipientRead, VISIBILITY_RADIUS,
};
use crate::state::world::SpatialId;
use arrow_game::types::{ConnGen, PlayerId, Vec3d};
use arrow_protocol::packets::{display::TeleportEntity, play::PlayerPositionFlags};
use arrow_protocol::{ClientboundPacket, PacketFramer, ProtocolError, ProtocolState};
use glam::DVec3;
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
    sync::Arc,
};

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
            consumed: 0,
            visual_dropped: 0,
            stop: Some(reason),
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
        if session.player != player
            || session.generation != conn_gen
            || !matches!(
                entry.phase,
                LifecyclePhase::Ready(_) | LifecyclePhase::ConfigComplete { .. }
            )
        {
            return stopped(DeliveryStop::StaleConnection);
        }
        if self
            .pending
            .get(conn)
            .is_some_and(|pending| !pending.is_empty())
        {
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
    io: &mut ConnectionIo,
    metrics: &mut InboxMetrics,
    frames: &[OutboundFrame],
    retained: bool,
) -> EnqueueProgress {
    let mut progress = EnqueueProgress {
        consumed: 0,
        visual_dropped: 0,
        stop: None,
    };
    for frame in frames {
        let result = if retained {
            io.try_send_retained(
                frame.packet().clone(),
                matches!(frame, OutboundFrame::Visual(_)),
                metrics,
            )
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
        ConnectionRead {
            entries: &self.entries,
            active: &self.active_by_player,
        }
    }

    pub(in crate::engine) fn publish_owners<'a>(
        &'a mut self,
        metrics: &'a mut InboxMetrics,
    ) -> (ConnectionRead<'a>, ConnectionWrite<'a>) {
        let read = ConnectionRead {
            entries: &self.entries,
            active: &self.active_by_player,
        };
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
enum MovementRanges {
    Dense([Range<usize>; 2]),
    Sparse(Vec<Range<usize>>),
}
impl MovementRanges {
    fn as_slice(&self) -> &[Range<usize>] {
        match self {
            Self::Dense(ranges) => ranges,
            Self::Sparse(ranges) => ranges,
        }
    }
}
struct DenseObserver {
    conn: ConnId,
    recipient: Recipient,
    position: Vec3d,
    // Exact ordered mover-index ranges. Own ID is never included.
    ranges: MovementRanges,
    batch_ready: bool,
}
struct DenseMovementBatch {
    observers: Vec<DenseObserver>,
    frames: PreparedCriticalBatch,
}
struct DenseFailure {
    first: usize,
    stop: DeliveryStop,
    ambiguous_end: Option<usize>,
}
struct DeferredMovement<'a> {
    observer: &'a DenseObserver,
    // None = original per-frame admission; Some = known failed fast suffix.
    failure: Option<DenseFailure>,
    next_range: usize,
}

use super::super::connections::{dense_cluster, valid_radius_position};

impl ConnectionLifecycle {
    /// Prove all observer/mover identities and encode before submission.
    /// Pressure is classified per recipient; malformed owner data or mixed
    /// framing profiles still use the exact original publisher.
    fn plan_movement_ranges(
        state: &EngineState,
        movers: &[(PlayerId, &crate::state::player::PlayerRecord)],
        observers: &mut [DenseObserver],
    ) -> Option<()> {
        // Keep the original O(M+V) proof for a complete cluster, including
        // valid movers which do not themselves have a Ready recipient.
        let center = movers.first()?.1.position();
        if dense_cluster(
            center,
            movers
                .iter()
                .map(|(_, record)| record.position())
                .chain(observers.iter().map(|observer| observer.position)),
        ) {
            let query = state
                .world
                .spatial()
                .query_radius(center, VISIBILITY_RADIUS)
                .ok()?;
            let mut remaining = observers.iter();
            let mut next = remaining.next();
            for entry in query.entries {
                if let SpatialId::Player(id) = entry.id
                    && next.is_some_and(|observer| observer.recipient.player == id)
                {
                    if next?.position != entry.position {
                        return None;
                    }
                    next = remaining.next();
                }
            }
            if next.is_some() {
                return None;
            }
            let count = movers.len();
            let mut next_mover = 0;
            for observer in observers {
                let player = observer.recipient.player;
                while movers.get(next_mover).is_some_and(|(id, _)| *id < player) {
                    next_mover += 1;
                }
                observer.ranges = MovementRanges::Dense(
                    if movers.get(next_mover).is_some_and(|(id, _)| *id == player) {
                        [0..next_mover, next_mover + 1..count]
                    } else {
                        [0..count, count..count]
                    },
                );
            }
        } else {
            // Non-complete cluster: use the authoritative original forward
            // radius query for each mover. No assumption that querying in
            // reverse across an outlier is equivalent. Accumulate exact
            // contiguous eligible ranges; still encode each mover once.
            if movers
                .iter()
                .any(|(_, record)| !valid_radius_position(record.position()))
                || observers
                    .iter()
                    .any(|observer| !valid_radius_position(observer.position))
            {
                return None;
            }
            // Consecutive identical query centers share one real immutable
            // spatial result. Keep original mover order and exact own skip;
            // distinct centers still require their own forward query.
            let mut start = 0;
            while start < movers.len() {
                let center = movers[start].1.position();
                let mut end = start + 1;
                while end < movers.len() && movers[end].1.position() == center {
                    end += 1;
                }
                let query = state
                    .world
                    .spatial()
                    .query_radius(center, VISIBILITY_RADIUS)
                    .ok()?;
                for entry in query.entries {
                    let SpatialId::Player(id) = entry.id else {
                        continue;
                    };
                    let own = movers[start..end]
                        .binary_search_by_key(&id, |(player, _)| *player)
                        .ok()
                        .map(|offset| start + offset);
                    if own.is_some() && end == start + 1 {
                        continue;
                    }
                    let Ok(viewer) = observers.binary_search_by_key(&id, |o| o.recipient.player)
                    else {
                        continue;
                    };
                    let observer = &mut observers[viewer];
                    if observer.position != entry.position {
                        return None;
                    }
                    let MovementRanges::Sparse(ranges) = &mut observer.ranges else {
                        return None;
                    };
                    let eligible = match own {
                        Some(own) => [start..own, own + 1..end],
                        None => [start..end, end..end],
                    };
                    for range in eligible {
                        if range.is_empty() {
                            continue;
                        }
                        if let Some(last) = ranges.last_mut() {
                            if last.end > range.start {
                                return None;
                            }
                            if last.end == range.start {
                                last.end = range.end;
                                continue;
                            }
                        }
                        ranges.push(range);
                    }
                }
                start = end;
            }
        }

        Some(())
    }

    fn prepare_dense_movement(
        &self,
        state: &EngineState,
        positions: &[(PlayerId, Option<ConnGen>)],
    ) -> Option<DenseMovementBatch> {
        if !positions.windows(2).all(|pair| pair[0].0 < pair[1].0) {
            return None;
        }
        let movers: Vec<_> = positions
            .iter()
            .filter_map(|&(player, generation)| {
                let record = state.players.get(player)?;
                (generation == Some(record.conn_gen())).then_some((player, record))
            })
            .collect();
        if movers.len() < 2 {
            return None;
        }

        let mut observers = Vec::new();
        for (&player, &conn) in &self.active_by_player {
            let entry = self.entries.get(&conn)?;
            let LifecyclePhase::Ready(session) = &entry.phase else {
                continue;
            };
            let record = state.players.get(player)?;
            let io = self.endpoints.get(&conn)?;
            if session.player != player
                || session.generation != record.conn_gen()
                || io.compression_threshold() != entry.compression
            {
                return None;
            }
            observers.push(DenseObserver {
                conn,
                recipient: Recipient {
                    player,
                    conn_gen: session.generation,
                    compression_threshold: entry.compression,
                    protocol_state: ProtocolState::Play,
                },
                position: record.position(),
                ranges: MovementRanges::Sparse(Vec::new()),
                batch_ready: false,
            });
        }
        let compression = observers.first()?.recipient.compression_threshold;
        if !observers
            .iter()
            .all(|observer| observer.recipient.compression_threshold == compression)
        {
            return None;
        }

        Self::plan_movement_ranges(state, &movers, &mut observers)?;
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let mut frames = Vec::with_capacity(movers.len());
        for (_, record) in movers {
            let entity_id = i32::try_from(record.entity_id().0).ok()?;
            let pos = record.position();
            let rot = record.rotation();
            // Same authoritative absolute pose and velocity-preserving flags.
            if entity_id < 0 || !pos.is_finite() || !rot.yaw.is_finite() || !rot.pitch.is_finite() {
                return None;
            }
            let frame = framer
                .encode_tagged(&TeleportEntity {
                    entity_id,
                    position: DVec3::new(pos.x, pos.y, pos.z),
                    delta_movement: DVec3::ZERO,
                    yaw: rot.yaw,
                    pitch: rot.pitch,
                    flags: PlayerPositionFlags::DELTA_X
                        | PlayerPositionFlags::DELTA_Y
                        | PlayerPositionFlags::DELTA_Z,
                    on_ground: record.on_ground(),
                })
                .ok()?;
            frames.push(frame);
        }

        let frames = PreparedCriticalBatch::new(Arc::from(frames))?;
        for observer in &mut observers {
            let mut count = 0usize;
            let mut bytes = 0usize;
            for range in observer.ranges.as_slice() {
                count = count.checked_add(range.len())?;
                bytes = bytes.checked_add(frames.range_bytes(range)?)?;
            }
            // Credit/byte readiness is only a hint; the socket can release
            // credits, but this sole tick producer owns all new admissions.
            observer.batch_ready = self
                .pending_frames
                .get(&observer.conn)
                .is_none_or(VecDeque::is_empty)
                && self
                    .endpoints
                    .get(&observer.conn)?
                    .can_send_critical_batch(count, bytes);
        }
        Some(DenseMovementBatch { observers, frames })
    }

    /// None is permitted only before publication. Each fast recipient
    /// receives exact shared ranges; slow peers use cached per-frame sends.
    pub(in crate::engine) fn try_publish_dense_movement(
        &mut self,
        state: &EngineState,
        positions: &[(PlayerId, Option<ConnGen>)],
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Option<DeliveryObservations> {
        self.movement_dispatch.attempts += 1;
        self.movement_dispatch.position_hints += positions.len();
        let Some(batch) = self.prepare_dense_movement(state, positions) else {
            self.movement_dispatch.fallback_runs += 1;
            return None;
        };
        if batch
            .observers
            .first()
            .is_some_and(|o| matches!(o.ranges, MovementRanges::Sparse(_)))
        {
            self.movement_dispatch.sparse_runs += 1;
        }
        let mut observed = DeliveryObservations::default();
        let mut deferred = Vec::new();
        for observer in &batch.observers {
            let Some(first) = observer
                .ranges
                .as_slice()
                .iter()
                .find(|range| !range.is_empty())
                .map(|range| range.start)
            else {
                continue;
            };
            if !observer.batch_ready {
                if self
                    .pending_frames
                    .get(&observer.conn)
                    .is_some_and(|q| !q.is_empty())
                {
                    self.movement_dispatch.pending_viewers += 1;
                } else {
                    self.movement_dispatch.capacity_limited_viewers += 1;
                }
                deferred.push(DeferredMovement {
                    observer,
                    failure: None,
                    next_range: 0,
                });
                continue;
            }
            self.movement_dispatch.batch_viewers += 1;
            let Some(io) = self.endpoints.get_mut(&observer.conn) else {
                deferred.push(DeferredMovement {
                    observer,
                    next_range: 0,
                    failure: Some(DenseFailure {
                        first,
                        stop: DeliveryStop::Closed,
                        ambiguous_end: None,
                    }),
                });
                continue;
            };
            let mut failure = None;
            for range in observer.ranges.as_slice() {
                if range.is_empty() {
                    continue;
                }
                let start = range.start;
                let count = range.len();
                let (accepted, error) =
                    io.try_send_critical_shared_batch(&batch.frames, range.clone(), metrics);
                if accepted > count || error.is_none() != (accepted == count) {
                    failure = Some(DenseFailure {
                        first: start,
                        stop: DeliveryStop::InvalidProgress,
                        ambiguous_end: Some(range.end),
                    });
                    break;
                }
                observed.queued_frames += accepted;
                if let Some(error) = error {
                    let stop = match error {
                        OutboundError::CriticalFull(_) => DeliveryStop::Backpressure,
                        OutboundError::Closed => DeliveryStop::Closed,
                        OutboundError::VisualDropped => DeliveryStop::InvalidProgress,
                    };
                    failure = Some(DenseFailure {
                        first: start + accepted,
                        stop,
                        ambiguous_end: None,
                    });
                    break;
                }
            }
            if let Some(failure) = failure {
                deferred.push(DeferredMovement {
                    observer,
                    failure: Some(failure),
                    next_range: 0,
                });
            }
        }
        if !deferred.is_empty() {
            self.flush_deferred_movement(&batch.frames, &mut deferred, &mut observed, metrics, cap);
        }
        Some(observed)
    }

    fn flush_deferred_movement(
        &mut self,
        frames: &PreparedCriticalBatch,
        deferred: &mut [DeferredMovement<'_>],
        observed: &mut DeliveryObservations,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) {
        // Original mover-major order for slow recipients and fast failures.
        // A slow peer with an earlier pending suffix cannot overtake it:
        // use the same per-frame admission policy and exact bounded retention.
        // Insufficient total batch credit
        // without pending is not a reason to bypass individual admissions.
        for (index, frame) in frames.frames().iter().enumerate() {
            for lane in deferred.iter_mut() {
                let recipient = lane.observer.recipient;
                let ranges = lane.observer.ranges.as_slice();
                while ranges
                    .get(lane.next_range)
                    .is_some_and(|range| range.end <= index)
                {
                    lane.next_range += 1;
                }
                if !ranges
                    .get(lane.next_range)
                    .is_some_and(|range| range.contains(&index))
                    || self.active_by_player.get(&recipient.player) != Some(&lane.observer.conn)
                    || self.read_directory().recipient(recipient.player) != Some(recipient)
                {
                    continue;
                }
                if let Some(failure) = &lane.failure {
                    if index < failure.first
                        || (index > failure.first && failure.stop != DeliveryStop::Backpressure)
                    {
                        continue;
                    }
                    let reason = if index == failure.first {
                        failure.stop
                    } else {
                        DeliveryStop::Backpressure
                    };
                    let unaccepted = if let Some(end) = failure.ambiguous_end {
                        // Only the attempted contiguous slice is uncertain;
                        // never replay it or a previously accepted range.
                        frames.frames()[index..end]
                            .iter()
                            .map(|frame| OutboundFrame::Critical(frame.packet().clone()))
                            .collect()
                    } else {
                        vec![OutboundFrame::Critical(frame.packet().clone())]
                    };
                    let report = PublishReport {
                        pending: vec![PendingDelivery {
                            recipient,
                            frames: unaccepted,
                            reason,
                        }],
                        ..PublishReport::default()
                    };
                    observed.merge(self.retain_publication(report, cap));
                } else {
                    // The exact Ready directory and connection were fenced
                    // above; preserve ConnectionWrite's pending-first rule.
                    // Successful singles need no Vec/Report/packet re-peek.
                    let conn = lane.observer.conn;
                    let reason = if self
                        .pending_frames
                        .get(&conn)
                        .is_some_and(|q| !q.is_empty())
                    {
                        DeliveryStop::Backpressure
                    } else {
                        match self.endpoints.get_mut(&conn) {
                            None => DeliveryStop::Closed,
                            Some(io)
                                if io.compression_threshold()
                                    != recipient.compression_threshold =>
                            {
                                DeliveryStop::InvalidProgress
                            }
                            Some(io) => match io.try_send_critical_tagged(frame.clone(), metrics) {
                                Ok(()) => {
                                    observed.queued_frames += 1;
                                    continue;
                                }
                                Err(OutboundError::CriticalFull(_)) => DeliveryStop::Backpressure,
                                Err(OutboundError::Closed) => DeliveryStop::Closed,
                                Err(OutboundError::VisualDropped) => DeliveryStop::InvalidProgress,
                            },
                        }
                    };
                    observed.merge(self.retain_publication(
                        PublishReport {
                            pending: vec![PendingDelivery {
                                recipient,
                                reason,
                                frames: vec![OutboundFrame::Critical(frame.packet().clone())],
                            }],
                            ..PublishReport::default()
                        },
                        cap,
                    ));
                }
            }
        }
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
                    if existing
                        .checked_add(count)
                        .is_none_or(|total| total > capacity)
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
                        let io = self
                            .endpoints
                            .get_mut(&conn)
                            .expect("actual checked endpoint");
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
                        self.closed_unsent_frames =
                            self.closed_unsent_frames.saturating_add(unretained);
                        observed.closed_frames += unretained + self.disconnected(conn);
                        observed.closed_connections += 1;
                    } else {
                        observed.retained_frames += retained;
                        if self
                            .pending_frames
                            .get(&conn)
                            .is_some_and(VecDeque::is_empty)
                        {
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
    pub(in crate::engine) fn flush_publication(
        &mut self,
        metrics: &mut InboxMetrics,
    ) -> DeliveryObservations {
        let mut observed = DeliveryObservations::default();
        let connections = self.pending_frames.keys().copied().collect::<Vec<_>>();
        for conn in connections {
            let Some(mut pending) = self.pending_frames.remove(&conn) else {
                continue;
            };
            let Some(io) = self.endpoints.get_mut(&conn) else {
                self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(pending.len());
                observed.closed_frames += pending.len() + self.disconnected(conn);
                observed.closed_connections += 1;
                continue;
            };
            // A wrapped FIFO need not move every retained packet to retry
            // its head. Never offer the second segment after a first stop.
            let progress = {
                let (head, tail) = pending.as_slices();
                let mut progress = enqueue_frames_transferring(io, metrics, head, true);
                if progress.stop.is_none() && !tail.is_empty() {
                    let next = enqueue_frames_transferring(io, metrics, tail, true);
                    progress.consumed += next.consumed;
                    progress.visual_dropped += next.visual_dropped;
                    progress.stop = next.stop;
                }
                progress
            };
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
                    self.closed_unsent_frames =
                        self.closed_unsent_frames.saturating_add(pending.len());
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
    framer: &PacketFramer,
    frames: &mut Vec<OutboundFrame>,
    packet: &P,
) -> Result<(), ProtocolError> {
    frames.push(OutboundFrame::Critical(framer.encode_to_encoded(packet)?));
    Ok(())
}
impl ConnectionLifecycle {
    pub(in crate::engine) fn publish_critical_frames(
        &mut self,
        recipient: Recipient,
        frames: Vec<OutboundFrame>,
        metrics: &mut InboxMetrics,
        cap: usize,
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
            report.pending.push(PendingDelivery {
                recipient,
                frames: frames[progress.consumed..].to_vec(),
                reason,
            });
        }
        self.retain_publication(report, cap)
    }
}
