//! Real socket publication and retained ordered suffix ownership.

use std::collections::{BTreeMap, VecDeque};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::{ClientboundPacket, PacketFramer, ProtocolError};
use crate::net::{ConnId, ConnectionIo, InboxMetrics, OutboundError};
use crate::publish::{DeliveryStop, EnqueueProgress, OutboundFrame, PublishReport, PublishSink, Recipient, PendingDelivery};
use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};
use super::super::connections::ConnectionRead;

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
    let mut progress = EnqueueProgress { consumed: 0, visual_dropped: 0, stop: None };
    for frame in frames {
        let result = match frame {
            OutboundFrame::Critical(packet) => io.try_send_critical(packet.clone(), metrics),
            OutboundFrame::Visual(packet) => io.try_send_visual(packet.clone(), metrics),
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
                    let pending = self.pending_frames.entry(conn).or_default();
                    if pending.len().checked_add(count).is_some_and(|total| total <= capacity) {
                        observed.retained_frames += count;
                        pending.extend(delivery.frames);
                    } else {
                        // Existing and new unsent frames cannot be retained.
                        // Explicit socket close triggers the real final-save
                        // lifecycle; no retry into a newer connection.
                        self.closed_unsent_frames = self.closed_unsent_frames.saturating_add(count);
                        observed.closed_frames += count + self.disconnected(conn);
                        observed.closed_connections += 1;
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
            let progress = enqueue_actual_frames(io, metrics, pending.make_contiguous());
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
