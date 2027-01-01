//! Tick-side endpoint operations and the socket's immutable delivery identity/receipts.

use super::super::{ConnId, InboundPacket};
use super::{ConnDeliveryCounter, ConnectionIo, DeliveryIdentity, DisconnectReason};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, ProtocolResult};
use crossbeam_channel::TryRecvError;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

impl ConnDeliveryCounter {
    pub(super) fn new() -> Self {
        Self {
            identity: OnceLock::new(),
            active: AtomicBool::new(false),
            packets: AtomicU64::new(0),
            system_chat: AtomicU64::new(0),
        }
    }

    pub(super) fn begin_play(&self, conn: ConnId, player: PlayerId, generation: ConnGen) -> bool {
        if self
            .identity
            .set(DeliveryIdentity {
                conn,
                player,
                generation,
            })
            .is_err()
        {
            return false;
        }
        self.active.store(true, Ordering::Release);
        true
    }

    pub(super) fn close(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub(super) fn active_identity(&self) -> Option<DeliveryIdentity> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        self.identity.get().copied()
    }

    /// All flushed Play frames, including both critical and visual frames.
    pub fn flushed_packet_count(&self, conn: ConnId, generation: ConnGen) -> Option<u64> {
        let identity = self.active_identity()?;
        (identity.conn == conn && identity.generation == generation)
            .then(|| self.packets.load(Ordering::Acquire))
    }

    /// Exact SdkHost ConnDeliveryRead signature: the count is available only
    /// for the live PlayerId/ConnGen bound to this actual socket.
    pub fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        let identity = self.active_identity()?;
        (identity.player == player && identity.generation == generation)
            .then(|| self.system_chat.load(Ordering::Acquire))
    }

    /// Private single-writer receipt. Called only after successful write_all
    /// and flush, never on enqueue, visual drop, or failure.
    pub(super) fn record_flushed_batch(
        &self,
        packets: u64,
        system_chat: u64,
    ) -> Result<(), DisconnectReason> {
        let increment = |counter: &AtomicU64, delta| {
            counter
                .try_update(Ordering::Release, Ordering::Relaxed, |count| {
                    count.checked_add(delta)
                })
                .map(|_| ())
                .map_err(|_| DisconnectReason::Transport("delivery counter exhausted".into()))
        };
        increment(&self.packets, packets)?;
        if system_chat != 0 {
            increment(&self.system_chat, system_chat)?;
        }
        Ok(())
    }
}

impl ConnectionIo {
    /// Allocate the latest pending correction ID. None means i32 exhaustion;
    /// the owner must disconnect rather than reuse an ID.
    pub fn next_teleport_id(&mut self) -> Option<i32> {
        self.teleports.next()
    }

    pub fn pending_teleport_id(&self) -> Option<i32> {
        self.teleports.pending()
    }

    /// Consume precisely the current pending ACK from this live socket.
    /// Older, duplicate, foreign or closed-connection ACKs cannot clear it.
    pub fn confirm_teleport_ack(&mut self, conn: ConnId, id: i32) -> bool {
        self.delivery
            .active_identity()
            .is_some_and(|identity| identity.conn == conn)
            && self.teleports.confirm(id)
    }

    pub fn delivery_counter(&self) -> &ConnDeliveryCounter {
        &self.delivery
    }
    pub fn delivery_counter_handle(&self) -> Arc<ConnDeliveryCounter> {
        Arc::clone(&self.delivery)
    }

    /// Drain only when the scheduler has room. A full socket input channel
    /// explicitly disconnects the flooder; accepted earlier packets remain here.
    pub fn try_recv_packet(&self) -> Result<InboundPacket, TryRecvError> {
        self.packets.try_recv()
    }

    pub fn pending_packets(&self) -> usize {
        self.packets.len()
    }

    pub fn compression_threshold(&self) -> Option<usize> {
        self.compression
    }

    pub fn encode_play<P: ClientboundPacket>(&self, packet: &P) -> ProtocolResult<EncodedPacket> {
        if P::STATE != arrow_protocol::ProtocolState::Play {
            return Err(arrow_protocol::ProtocolError::WrongState { state: P::STATE });
        }
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(self.compression);
        framer.encode_to_encoded(packet)
    }
}
