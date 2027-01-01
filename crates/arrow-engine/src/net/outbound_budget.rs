//! Charged outbound frames and exact retained-to-socket ownership transfer.
//! Private to the listener; the atomic limit owner stays in listener.rs.

use super::{
    ConnectionIo, DisconnectReason, FrameClass, FrameCredits, OutboundBudget, OutboundError,
    SocketQueues,
};
use crate::net::InboxMetrics;
use arrow_protocol::packets::play::PlayKeepAliveS2C;
use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, PacketMeta, TaggedPacket};
use std::{
    ops::Range,
    sync::{Arc, atomic::Ordering},
};
use tokio::sync::{mpsc::error::TrySendError, watch};

/// A charged frame or batch releases on successful flush, error, cancellation
/// or queue destruction. Transfer from retained bytes never reserves again.
pub(super) struct BudgetCharge {
    pub(super) budget: Arc<OutboundBudget>,
    pub(super) bytes: usize,
}
impl BudgetCharge {
    pub(super) fn absorb(&mut self, mut other: Self) {
        assert!(
            Arc::ptr_eq(&self.budget, &other.budget),
            "foreign outbound byte charge"
        );
        self.bytes = self
            .bytes
            .checked_add(other.bytes)
            .expect("outbound batch byte overflow");
        other.bytes = 0;
    }

    fn split(&mut self, bytes: usize) -> Result<Self, DisconnectReason> {
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .ok_or_else(|| outbound_invariant("batch byte charge"))?;
        Ok(Self {
            budget: Arc::clone(&self.budget),
            bytes,
        })
    }
}
impl Drop for BudgetCharge {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

// R2 boundary: one credit per logical packet, released on dequeue/staging
// or destruction, independently of bytes retained through the socket flush.
pub(super) struct SlotCharge {
    credits: Arc<FrameCredits>,
    count: usize,
}
impl SlotCharge {
    fn release_one(&mut self) -> Result<(), DisconnectReason> {
        self.count = self
            .count
            .checked_sub(1)
            .ok_or_else(|| outbound_invariant("batch packet credit"))?;
        self.credits.release(1);
        Ok(())
    }
}
impl Drop for SlotCharge {
    fn drop(&mut self) {
        self.credits.release(self.count);
    }
}

pub(super) enum ChargedFrame {
    Single {
        frame: EncodedPacket,
        verified_meta: Option<PacketMeta>,
        charge: BudgetCharge,
        slots: SlotCharge,
    },
    Batch {
        packets: Arc<[TaggedPacket]>,
        cursor: usize,
        end: usize,
        shared_meta: Option<PacketMeta>,
        charge: BudgetCharge,
        slots: SlotCharge,
    },
}

fn outbound_invariant(reason: &str) -> DisconnectReason {
    DisconnectReason::Transport(format!("outbound ownership invariant: {reason}"))
}

/// Immutable dense-batch ownership and proofs, prepared once before fanout.
pub(crate) struct PreparedCriticalBatch {
    frames: Arc<[TaggedPacket]>,
    prefix_bytes: Box<[usize]>,
    uniform_meta: Option<PacketMeta>,
}

fn uniform_meta(frames: &[TaggedPacket]) -> Option<PacketMeta> {
    frames
        .first()
        .and_then(TaggedPacket::verified_meta)
        .filter(|meta| {
            frames
                .iter()
                .all(|frame| frame.verified_meta() == Some(*meta))
        })
}

impl PreparedCriticalBatch {
    pub(crate) fn new(frames: Arc<[TaggedPacket]>) -> Option<Self> {
        let mut prefix_bytes = Vec::with_capacity(frames.len().checked_add(1)?);
        prefix_bytes.push(0);
        let mut total = 0usize;
        for frame in frames.iter() {
            total = total.checked_add(frame.len())?;
            prefix_bytes.push(total);
        }
        let uniform_meta = uniform_meta(&frames);
        Some(Self {
            frames,
            prefix_bytes: prefix_bytes.into_boxed_slice(),
            uniform_meta,
        })
    }

    pub(crate) fn range_bytes(&self, range: &Range<usize>) -> Option<usize> {
        if range.start > range.end || range.end > self.frames.len() {
            return None;
        }
        Some(self.prefix_bytes[range.end] - self.prefix_bytes[range.start])
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.prefix_bytes[self.frames.len()]
    }

    pub(crate) fn frames(&self) -> &[TaggedPacket] {
        &self.frames
    }
}

impl ConnectionIo {
    /// Caller must retry a full critical frame before submitting later frames.
    pub fn try_send_critical(
        &mut self,
        frame: EncodedPacket,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        self.offer_frame(frame, None, FrameClass::Critical, false, metrics)
    }

    pub fn try_send_visual(
        &mut self,
        frame: EncodedPacket,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        self.offer_frame(frame, None, FrameClass::Visual, false, metrics)
    }

    pub fn try_send_critical_tagged(
        &mut self,
        frame: TaggedPacket,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        let meta = frame.verified_meta();
        self.offer_frame(
            frame.into_packet(),
            meta,
            FrameClass::Critical,
            false,
            metrics,
        )
    }

    pub fn try_send_visual_tagged(
        &mut self,
        frame: TaggedPacket,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        let meta = frame.verified_meta();
        self.offer_frame(
            frame.into_packet(),
            meta,
            FrameClass::Visual,
            false,
            metrics,
        )
    }

    /// Tick-only readiness hint. The sole producer is this endpoint; the
    /// socket can only release credits/bytes between this check and submit.
    pub(crate) fn can_send_critical_batch(&self, count: usize, bytes: usize) -> bool {
        self.order.as_ref().is_some_and(|order| !order.is_closed())
            && self.critical_credits.can_reserve(count)
            && self.budget.can_reserve(bytes)
    }

    /// Return the exact consecutive accepted prefix. The untouched input
    /// suffix remains caller-owned on Full/Closed; no critical drop policy.
    /// Allocate immutable ownership for a legacy slice only on the batch path.
    pub(crate) fn try_send_critical_batch(
        &mut self,
        frames: &[TaggedPacket],
        metrics: &mut InboxMetrics,
    ) -> (usize, Option<OutboundError>) {
        self.try_send_critical_batch_from(
            frames,
            || {
                frames
                    .iter()
                    .try_fold(0usize, |total, frame| total.checked_add(frame.len()))
            },
            || uniform_meta(frames),
            || (Arc::from(frames), 0..frames.len()),
            metrics,
        )
    }

    /// Borrow a validated contiguous range of the actual immutable packets.
    /// Accepted count is relative to range.start, not an absolute array index.
    pub(crate) fn try_send_critical_shared_batch(
        &mut self,
        batch: &PreparedCriticalBatch,
        range: Range<usize>,
        metrics: &mut InboxMetrics,
    ) -> (usize, Option<OutboundError>) {
        let Some(slice) = batch.frames.get(range.clone()) else {
            // Structural InvalidProgress sentinel used by the critical
            // publication owner. No visual send/drop metric or wire effect.
            return (0, Some(OutboundError::VisualDropped));
        };
        self.try_send_critical_batch_from(
            slice,
            || batch.range_bytes(&range),
            || batch.uniform_meta,
            || (Arc::clone(&batch.frames), range.clone()),
            metrics,
        )
    }

    fn try_send_critical_batch_from(
        &mut self,
        frames: &[TaggedPacket],
        bytes: impl FnOnce() -> Option<usize>,
        meta: impl FnOnce() -> Option<PacketMeta>,
        share: impl FnOnce() -> (Arc<[TaggedPacket]>, Range<usize>),
        metrics: &mut InboxMetrics,
    ) -> (usize, Option<OutboundError>) {
        if frames.is_empty() {
            return (0, None);
        }
        if self.order.is_none() {
            return (0, Some(OutboundError::Closed));
        }
        if frames.len() > 1
            && let Some(bytes) = bytes()
            && let Some(result) = self.offer_critical_batch(frames, bytes, meta, share, metrics)
        {
            return result;
        }

        // The whole batch did not fit. Use the exact old single-frame
        // reserve, Full/Closed and byte-overflow policy, in input order.
        for (index, frame) in frames.iter().enumerate() {
            if let Err(error) = self.try_send_critical_tagged(frame.clone(), metrics) {
                return (index, Some(error));
            }
        }
        (frames.len(), None)
    }

    fn offer_critical_batch(
        &mut self,
        frames: &[TaggedPacket],
        bytes: usize,
        meta: impl FnOnce() -> Option<PacketMeta>,
        share: impl FnOnce() -> (Arc<[TaggedPacket]>, Range<usize>),
        metrics: &mut InboxMetrics,
    ) -> Option<(usize, Option<OutboundError>)> {
        let Some(order) = self.order.as_ref() else {
            return Some((0, Some(OutboundError::Closed)));
        };
        if !self.budget.reserve(bytes) {
            return None;
        }
        let charge = BudgetCharge {
            budget: Arc::clone(&self.budget),
            bytes,
        };
        if !self.critical_credits.reserve(frames.len()) {
            return None;
        }
        let slots = SlotCharge {
            credits: Arc::clone(&self.critical_credits),
            count: frames.len(),
        };
        // For a prepared batch the proof is already O(1); the legacy slice
        // still evaluates its own range only after both full reservations.
        let shared_meta = meta();
        // The source creates ownership only after BOTH full reservations.
        // Dense fanout clones just the existing Arc, never individual tags.
        let (packets, range) = share();
        debug_assert!(
            packets
                .get(range.clone())
                .is_some_and(|slice| slice.len() == frames.len())
        );
        let charged = ChargedFrame::Batch {
            packets,
            cursor: range.start,
            end: range.end,
            shared_meta,
            charge,
            slots,
        };
        let result = match self.critical.try_send(charged) {
            Ok(()) => {
                if order.try_send(FrameClass::Critical).is_err() {
                    // The unnotified entry owns its charges until socket
                    // destruction, but no order token accepted any packet.
                    drop(self.order.take());
                    (0, Some(OutboundError::Closed))
                } else {
                    (frames.len(), None)
                }
            }
            Err(TrySendError::Full(_)) => {
                // A correctly reserved packet-credit batch cannot fill the
                // physical entry channel. Fail as the first unaccepted frame.
                metrics.critical_overflows += 1;
                (
                    0,
                    Some(frames.first().map_or(OutboundError::Closed, |frame| {
                        OutboundError::CriticalFull(frame.packet().clone())
                    })),
                )
            }
            Err(TrySendError::Closed(_)) => (0, Some(OutboundError::Closed)),
        };
        Some(result)
    }

    /// Called exactly once before the engine retains an ordered suffix entry.
    /// The existing transport metric collector observes these drops even if the
    /// endpoint disconnects before the next tick.
    pub(crate) fn reserve_retained_frame(&mut self, bytes: usize, visual: bool) -> bool {
        if let Some(next) = self
            .retained_bytes
            .checked_add(bytes)
            .filter(|_| self.budget.reserve(bytes))
        {
            self.retained_bytes = next;
            return true;
        }
        if visual {
            self.counters
                .retained_visual_drops
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.counters
                .retained_critical_overflows
                .fetch_add(1, Ordering::Relaxed);
            self.budget_closed.send_replace(true);
        }
        false
    }

    pub(crate) fn try_send_retained(
        &mut self,
        frame: EncodedPacket,
        visual: bool,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        let class = if visual {
            FrameClass::Visual
        } else {
            FrameClass::Critical
        };
        self.offer_frame(frame, None, class, true, metrics)
    }

    fn offer_frame(
        &mut self,
        frame: EncodedPacket,
        verified_meta: Option<PacketMeta>,
        class: FrameClass,
        retained: bool,
        metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        let Some(order) = self.order.as_ref() else {
            return Err(OutboundError::Closed);
        };
        let bytes = frame.len();
        if retained {
            let Some(remaining) = self.retained_bytes.checked_sub(bytes) else {
                self.budget_closed.send_replace(true);
                return Err(OutboundError::Closed);
            };
            self.retained_bytes = remaining;
        } else if !self.budget.reserve(bytes) {
            return match class {
                FrameClass::Critical => {
                    metrics.critical_overflows += 1;
                    self.budget_closed.send_replace(true);
                    Err(OutboundError::Closed)
                }
                FrameClass::Visual => {
                    metrics.visual_drops += 1;
                    Err(OutboundError::VisualDropped)
                }
            };
        }
        let credits = match class {
            FrameClass::Critical => &self.critical_credits,
            FrameClass::Visual => &self.visual_credits,
        };
        let reserved = credits.reserve(1);
        let charged = ChargedFrame::Single {
            frame,
            verified_meta,
            charge: BudgetCharge {
                budget: Arc::clone(&self.budget),
                bytes,
            },
            slots: SlotCharge {
                credits: Arc::clone(credits),
                count: usize::from(reserved),
            },
        };
        let queue = match class {
            FrameClass::Critical => &self.critical,
            FrameClass::Visual => &self.visual,
        };
        // Logical packet capacity is authoritative even if an earlier batch
        // occupies just one physical outbound entry.
        let sent = if reserved {
            queue.try_send(charged)
        } else if queue.is_closed() || order.is_closed() {
            Err(TrySendError::Closed(charged))
        } else {
            Err(TrySendError::Full(charged))
        };
        match sent {
            Ok(()) => {
                if order.try_send(class).is_err() {
                    // The frame now owns its charge in the bounded queue.
                    // Close the sole order producer: prior valid tokens drain
                    // FIFO, no later frame can enqueue, and the socket drops
                    // any unnotified frame when its queues are destroyed.
                    drop(self.order.take());
                    Err(OutboundError::Closed)
                } else {
                    Ok(())
                }
            }
            Err(TrySendError::Full(charged)) => match class {
                FrameClass::Critical => {
                    let ChargedFrame::Single {
                        frame, mut charge, ..
                    } = charged
                    else {
                        drop(self.order.take());
                        return Err(OutboundError::Closed);
                    };
                    if retained {
                        self.retained_bytes = self
                            .retained_bytes
                            .checked_add(bytes)
                            .expect("restore retained charge");
                        charge.bytes = 0;
                    }
                    metrics.critical_overflows += 1;
                    Err(OutboundError::CriticalFull(frame))
                }
                FrameClass::Visual => {
                    metrics.visual_drops += 1;
                    Err(OutboundError::VisualDropped)
                }
            },
            Err(TrySendError::Closed(charged)) => {
                let ChargedFrame::Single { mut charge, .. } = charged else {
                    return Err(OutboundError::Closed);
                };
                if retained {
                    self.retained_bytes = self
                        .retained_bytes
                        .checked_add(bytes)
                        .expect("restore retained charge");
                    charge.bytes = 0;
                }
                Err(OutboundError::Closed)
            }
        }
    }
}

impl Drop for ConnectionIo {
    fn drop(&mut self) {
        // All still-retained suffix bytes belong to this exact endpoint;
        // queued/in-flight charges are independently released by their owners.
        self.budget.release(self.retained_bytes);
    }
}

// A staged frame has already been dequeued and checked. Keep its transport
// origin so a later gameplay frame cannot overtake it and a ready KeepAlive
// still takes priority over a staged gameplay frame at the next batch.
enum WriterPayload {
    Single(EncodedPacket),
    Shared {
        packets: Arc<[TaggedPacket]>,
        index: usize,
    },
}
pub(super) struct WriterFrame {
    payload: WriterPayload,
    pub(super) packet_id: i32,
    pub(super) keepalive: bool,
    pub(super) charge: Option<BudgetCharge>,
}

impl WriterFrame {
    pub(super) fn packet(&self) -> &EncodedPacket {
        match &self.payload {
            WriterPayload::Single(frame) => frame,
            WriterPayload::Shared { packets, index } => packets[*index].packet(),
        }
    }

    pub(super) fn keepalive(framer: &PacketFramer, id: i64) -> Result<Self, DisconnectReason> {
        let frame = framer
            .encode_to_encoded(&PlayKeepAliveS2C { id })
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        Ok(Self {
            payload: WriterPayload::Single(frame),
            packet_id: PlayKeepAliveS2C::PACKET_ID,
            keepalive: true,
            charge: None,
        })
    }
}

/// Unstaged packets behind the current order notification. Their physical
/// packet credits and unflushed bytes stay owned until each packet is staged
/// or this exact socket is destroyed. A later order token cannot pass them.
pub(super) struct PendingBatch {
    packets: Arc<[TaggedPacket]>,
    cursor: usize,
    end: usize,
    packet_id: Option<i32>,
    charge: BudgetCharge,
    slots: SlotCharge,
}

impl PendingBatch {
    fn next(&mut self, framer: &PacketFramer) -> Result<WriterFrame, DisconnectReason> {
        let index = self.cursor;
        if index >= self.end || self.end > self.packets.len() {
            return Err(outbound_invariant("invalid pending packet range"));
        }
        let frame = self.packets[index].packet();
        self.slots.release_one()?;
        let charge = self.charge.split(frame.len())?;
        self.cursor += 1;
        if self.cursor == self.end && (self.slots.count != 0 || self.charge.bytes != 0) {
            return Err(outbound_invariant("batch charge remainder"));
        }
        // Use the homogeneous batch ID first, otherwise this packet's own
        // immutable tag only if it matches the socket profile. Untagged or
        // profile-mismatched packets still require their own wire inspection.
        let packet_id = match self.packet_id.or_else(|| {
            self.packets[index]
                .verified_meta()
                .filter(|meta| meta.matches_profile(framer))
                .map(|meta| meta.packet_id())
        }) {
            Some(packet_id) => packet_id,
            None => framer
                .peek_packet_id(frame.as_bytes())
                .map_err(|error| DisconnectReason::Protocol(error.to_string()))?,
        };
        // The staged writer handle borrows the exact immutable packet
        // through its own Arc; no per-frame Bytes or tag clone is needed.
        Ok(WriterFrame {
            payload: WriterPayload::Shared {
                packets: Arc::clone(&self.packets),
                index,
            },
            packet_id,
            keepalive: false,
            charge: Some(charge),
        })
    }
}

pub(super) fn next_pending_batch(
    pending: &mut Option<PendingBatch>,
    framer: &PacketFramer,
) -> Result<WriterFrame, DisconnectReason> {
    let batch = pending
        .as_mut()
        .ok_or_else(|| outbound_invariant("missing packet batch"))?;
    let frame = batch.next(framer)?;
    if batch.cursor == batch.end {
        *pending = None;
    }
    Ok(frame)
}

impl SocketQueues {
    pub(super) fn ordered_writer_frame(
        &mut self,
        framer: &PacketFramer,
        class: FrameClass,
        pending: &mut Option<PendingBatch>,
    ) -> Result<WriterFrame, DisconnectReason> {
        if pending.is_some() {
            return Err(outbound_invariant("order token overtook packet batch"));
        }
        // The sole producer sends the data entry fully BEFORE its order
        // token. A received token therefore names one ready Tokio entry.
        let charged = match class {
            FrameClass::Critical => self.critical.try_recv(),
            FrameClass::Visual => self.visual.try_recv(),
        }
        .map_err(|error| {
            DisconnectReason::Transport(format!("outbound ordering invariant: {error}"))
        })?;
        match charged {
            ChargedFrame::Single {
                frame,
                verified_meta,
                charge,
                mut slots,
            } => {
                slots.release_one()?;
                if slots.count != 0 || charge.bytes != frame.len() {
                    return Err(outbound_invariant("single frame charge"));
                }
                // Only matching immutable encoder provenance can skip the wire check.
                let packet_id = match verified_meta {
                    Some(meta) if meta.matches_profile(framer) => meta.packet_id(),
                    _ => framer
                        .peek_packet_id(frame.as_bytes())
                        .map_err(|error| DisconnectReason::Protocol(error.to_string()))?,
                };
                Ok(WriterFrame {
                    payload: WriterPayload::Single(frame),
                    packet_id,
                    keepalive: false,
                    charge: Some(charge),
                })
            }
            ChargedFrame::Batch {
                packets,
                cursor,
                end,
                shared_meta,
                charge,
                slots,
            } => {
                let packet_id = shared_meta
                    .filter(|meta| meta.matches_profile(framer))
                    .map(|meta| meta.packet_id());
                *pending = Some(PendingBatch {
                    packets,
                    cursor,
                    end,
                    packet_id,
                    charge,
                    slots,
                });
                next_pending_batch(pending, framer)
            }
        }
    }
}

pub(super) async fn wait_outbound_budget_close(closed: &mut watch::Receiver<bool>) {
    let channel_closed = closed.wait_for(|closed| *closed).await.is_err();
    if channel_closed {
        // Ordinary endpoint drop retains the existing order-channel shutdown.
        std::future::pending::<()>().await;
    }
}
