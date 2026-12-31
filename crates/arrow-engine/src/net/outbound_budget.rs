//! Charged outbound frames and exact retained-to-socket ownership transfer.
//! Private to the listener; the atomic limit owner stays in listener.rs.

use super::{ConnectionIo, DisconnectReason, FrameClass, OutboundBudget, OutboundError, SocketQueues};
use crate::net::InboxMetrics;
use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, PacketMeta, TaggedPacket};
use arrow_protocol::packets::play::PlayKeepAliveS2C;
use crossbeam_channel::TrySendError;
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::watch;

/// A charged frame or batch releases on successful flush, error, cancellation
/// or queue destruction. Transfer from retained bytes never reserves again.
pub(super) struct BudgetCharge {
    pub(super) budget: Arc<OutboundBudget>,
    pub(super) bytes: usize,
}
impl BudgetCharge {
    pub(super) fn absorb(&mut self, mut other: Self) {
        assert!(Arc::ptr_eq(&self.budget, &other.budget), "foreign outbound byte charge");
        self.bytes = self.bytes.checked_add(other.bytes).expect("outbound batch byte overflow");
        other.bytes = 0;
    }
}
impl Drop for BudgetCharge {
    fn drop(&mut self) { self.budget.release(self.bytes); }
}

pub(super) struct ChargedFrame {
    frame: EncodedPacket,
    verified_meta: Option<PacketMeta>,
    charge: BudgetCharge,
}

impl ConnectionIo {
    /// Caller must retry a full critical frame before submitting later frames.
    pub fn try_send_critical(&mut self, frame: EncodedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        self.offer_frame(frame, None, FrameClass::Critical, false, metrics)
    }

    pub fn try_send_visual(&mut self, frame: EncodedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        self.offer_frame(frame, None, FrameClass::Visual, false, metrics)
    }

    pub fn try_send_critical_tagged(&mut self, frame: TaggedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        let meta = frame.verified_meta();
        self.offer_frame(frame.into_packet(), meta, FrameClass::Critical, false, metrics)
    }

    pub fn try_send_visual_tagged(&mut self, frame: TaggedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        let meta = frame.verified_meta();
        self.offer_frame(frame.into_packet(), meta, FrameClass::Visual, false, metrics)
    }

    /// Called exactly once before the engine retains an ordered suffix entry.
    /// The existing transport metric collector observes these drops even if the
    /// endpoint disconnects before the next tick.
    pub(crate) fn reserve_retained_frame(&mut self, bytes: usize, visual: bool) -> bool {
        if let Some(next) = self.retained_bytes.checked_add(bytes).filter(|_| self.budget.reserve(bytes)) {
            self.retained_bytes = next;
            return true;
        }
        if visual {
            self.counters.retained_visual_drops.fetch_add(1, Ordering::Relaxed);
        } else {
            self.counters.retained_critical_overflows.fetch_add(1, Ordering::Relaxed);
            self.budget_closed.send_replace(true);
        }
        false
    }

    pub(crate) fn try_send_retained(&mut self, frame: EncodedPacket, visual: bool, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        let class = if visual { FrameClass::Visual } else { FrameClass::Critical };
        self.offer_frame(frame, None, class, true, metrics)
    }

    fn offer_frame(
        &mut self, frame: EncodedPacket, verified_meta: Option<PacketMeta>, class: FrameClass, retained: bool, metrics: &mut InboxMetrics,
    ) -> Result<(), OutboundError> {
        let Some(order) = self.order.as_ref() else { return Err(OutboundError::Closed); };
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
        let charged = ChargedFrame { frame, verified_meta, charge: BudgetCharge { budget: Arc::clone(&self.budget), bytes } };
        let queue = match class { FrameClass::Critical => &self.critical, FrameClass::Visual => &self.visual };
        match queue.try_send(charged) {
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
            Err(TrySendError::Full(mut charged)) => match class {
                FrameClass::Critical => {
                    if retained {
                        self.retained_bytes = self.retained_bytes.checked_add(bytes).expect("restore retained charge");
                        charged.charge.bytes = 0;
                    }
                    metrics.critical_overflows += 1;
                    Err(OutboundError::CriticalFull(charged.frame))
                }
                FrameClass::Visual => {
                    metrics.visual_drops += 1;
                    Err(OutboundError::VisualDropped)
                }
            },
            Err(TrySendError::Disconnected(mut charged)) => {
                if retained {
                    self.retained_bytes = self.retained_bytes.checked_add(bytes).expect("restore retained charge");
                    charged.charge.bytes = 0;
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
pub(super) struct WriterFrame {
    pub(super) frame: EncodedPacket,
    pub(super) packet_id: i32,
    pub(super) keepalive: bool,
    pub(super) charge: Option<BudgetCharge>,
}

impl WriterFrame {
    pub(super) fn keepalive(framer: &PacketFramer, id: i64) -> Result<Self, DisconnectReason> {
        let frame = framer.encode_to_encoded(&PlayKeepAliveS2C { id })
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        Ok(Self { frame, packet_id: PlayKeepAliveS2C::PACKET_ID, keepalive: true, charge: None })
    }
}

impl SocketQueues {
    pub(super) fn ordered_writer_frame(&self, framer: &PacketFramer, class: FrameClass) -> Result<WriterFrame, DisconnectReason> {
        let ChargedFrame { frame, verified_meta, charge } = match class {
            FrameClass::Critical => self.critical.try_recv(),
            FrameClass::Visual => self.visual.try_recv(),
        }.map_err(|error| DisconnectReason::Transport(format!("outbound ordering invariant: {error}")))?;
        // Only matching immutable encoder provenance can skip the wire check.
        let packet_id = match verified_meta {
            Some(meta) if meta.matches_profile(framer) => meta.packet_id(),
            _ => framer.peek_packet_id(frame.as_bytes())
                .map_err(|error| DisconnectReason::Protocol(error.to_string()))?,
        };
        Ok(WriterFrame { frame, packet_id, keepalive: false, charge: Some(charge) })
    }
}

pub(super) async fn wait_outbound_budget_close(closed: &mut watch::Receiver<bool>) {
    let channel_closed = closed.wait_for(|closed| *closed).await.is_err();
    if channel_closed {
        // Ordinary endpoint drop retains the existing order-channel shutdown.
        std::future::pending::<()>().await;
    }
}
