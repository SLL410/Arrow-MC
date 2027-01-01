//! Play socket I/O: bounded transport KeepAlive, FIFO writer batching and flush receipts.

use super::super::codec::{PacketCodec, transport_error, write_frame};
use super::super::{ConnId, InboundPacket};
use super::outbound_budget::{
    BudgetCharge, PendingBatch, WriterFrame, next_pending_batch, wait_outbound_budget_close,
};
use super::{BoundaryCounters, DisconnectReason, SocketQueues};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::packets::play::{PlayKeepAliveC2S, SystemChat};
use arrow_protocol::{ClientboundPacket, PacketFramer, PacketReader, ServerboundPacket};
use bytes::BytesMut;
use crossbeam_channel::{Sender, TrySendError};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::time::Instant;

impl SocketQueues {
    pub(in crate::net) fn begin_play(
        &self,
        conn: ConnId,
        player: PlayerId,
        generation: ConnGen,
    ) -> bool {
        self.delivery.begin_play(conn, player, generation)
    }

    pub(in crate::net) async fn play(
        &mut self,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        codec: &mut PacketCodec,
        counters: &BoundaryCounters,
        compression: Option<usize>,
        timing: KeepAliveConfig,
    ) -> DisconnectReason {
        let packets = self.packets.clone();
        // R2 boundary: one bounded transport-only control lane; neither
        // heartbeats nor timers consume a tick-owned ingress/egress slot.
        let (requests, mut keepalives) = mpsc::channel(1);
        let mut budget_closed = self.budget_closed.clone();
        tokio::select! {
            _ = wait_outbound_budget_close(&mut budget_closed) => DisconnectReason::Transport("outbound byte budget exceeded".into()),
            reason = read_play(reader, codec, &packets, counters, &requests, timing) => reason,
            reason = self.write_play_with_keepalive(writer, compression, &mut keepalives, timing.write_timeout) => reason,
        }
    }

    #[cfg(test)]
    pub(in crate::net) async fn write_play(
        &mut self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        compression: Option<usize>,
    ) -> DisconnectReason {
        let (_requests, mut keepalives) = mpsc::channel(1);
        let mut budget_closed = self.budget_closed.clone();
        tokio::select! {
            _ = wait_outbound_budget_close(&mut budget_closed) => DisconnectReason::Transport("outbound byte budget exceeded".into()),
            reason = self.write_play_with_keepalive(writer, compression, &mut keepalives, KeepAliveConfig::default().write_timeout) => reason,
        }
    }

    async fn write_play_with_keepalive(
        &mut self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        compression: Option<usize>,
        keepalives: &mut mpsc::Receiver<i64>,
        write_timeout: Duration,
    ) -> DisconnectReason {
        const BATCH_BYTES: usize = 64 * 1024;
        const BATCH_PACKETS: u64 = 256;
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let mut write_buf = BytesMut::with_capacity(BATCH_BYTES);
        let mut pending: Option<WriterFrame> = None;
        let mut pending_batch: Option<PendingBatch> = None;
        loop {
            let first = if let Some(staged) = pending.take() {
                if staged.keepalive {
                    Ok(staged)
                } else {
                    match keepalives.try_recv() {
                        Ok(id) => {
                            pending = Some(staged);
                            WriterFrame::keepalive(&framer, id)
                        }
                        Err(mpsc::error::TryRecvError::Empty) => Ok(staged),
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            Err(DisconnectReason::OwnerClosed)
                        }
                    }
                }
            } else if pending_batch.is_some() {
                // The unstaged continuation owns the current order token.
                // Transport control can preempt it, but no later gameplay can.
                match keepalives.try_recv() {
                    Ok(id) => WriterFrame::keepalive(&framer, id),
                    Err(mpsc::error::TryRecvError::Empty) => {
                        next_pending_batch(&mut pending_batch, &framer)
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        Err(DisconnectReason::OwnerClosed)
                    }
                }
            } else {
                tokio::select! {
                    // A congested gameplay queue must not starve transport control.
                    // Normal critical/visual frames retain their original FIFO order.
                    biased;
                    id = keepalives.recv() => {
                        match id {
                            Some(id) => WriterFrame::keepalive(&framer, id),
                            None => Err(DisconnectReason::OwnerClosed),
                        }
                    }
                    class = self.order.recv() => {
                        match class {
                            Some(class) => self.ordered_writer_frame(&framer, class, &mut pending_batch),
                            None => Err(DisconnectReason::OwnerClosed),
                        }
                    }
                }
            };
            let mut first = match first {
                Ok(frame) => frame,
                Err(reason) => return reason,
            };
            let mut batch_charge = BudgetCharge {
                budget: Arc::clone(&self.budget),
                bytes: 0,
            };
            if let Some(charge) = first.charge.take() {
                batch_charge.absorb(charge);
            }
            let mut batch_packets = 1;
            let mut batch_system_chat = u64::from(first.packet_id == SystemChat::PACKET_ID);
            let mut terminal = None;
            // A single valid large frame is sent directly, never growing the
            // reusable coalescing buffer beyond its fixed byte budget.
            let direct = first.packet().len() > BATCH_BYTES;
            if !direct {
                write_buf.extend_from_slice(first.packet().as_bytes());
                // If a ready KeepAlive preempted an already staged gameplay
                // frame, flush it before resuming that frame. No second stage.
                while pending.is_none()
                    && write_buf.len() < BATCH_BYTES
                    && batch_packets < BATCH_PACKETS
                {
                    let next = match keepalives.try_recv() {
                        Ok(id) => WriterFrame::keepalive(&framer, id),
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            Err(DisconnectReason::OwnerClosed)
                        }
                        Err(mpsc::error::TryRecvError::Empty) if pending_batch.is_some() => {
                            next_pending_batch(&mut pending_batch, &framer)
                        }
                        Err(mpsc::error::TryRecvError::Empty) => match self.order.try_recv() {
                            Ok(class) => {
                                self.ordered_writer_frame(&framer, class, &mut pending_batch)
                            }
                            Err(mpsc::error::TryRecvError::Disconnected) => {
                                Err(DisconnectReason::OwnerClosed)
                            }
                            Err(mpsc::error::TryRecvError::Empty) => break,
                        },
                    };
                    let mut next = match next {
                        Ok(frame) => frame,
                        Err(reason) => {
                            // Earlier valid frames must retain their flush and
                            // receipt before the later fault closes this socket.
                            terminal = Some(reason);
                            break;
                        }
                    };
                    if next.packet().len() > BATCH_BYTES - write_buf.len() {
                        pending = Some(next);
                        break;
                    }
                    write_buf.extend_from_slice(next.packet().as_bytes());
                    if let Some(charge) = next.charge.take() {
                        batch_charge.absorb(charge);
                    }
                    batch_packets += 1;
                    batch_system_chat += u64::from(next.packet_id == SystemChat::PACKET_ID);
                }
            }
            // R2 boundary: bound the entire write_all + flush. A timeout can
            // leave a partial frame, so terminate this socket, never replay it.
            match tokio::time::timeout(write_timeout, async {
                if direct {
                    write_frame(writer, first.packet()).await?;
                } else {
                    writer
                        .write_all(&write_buf)
                        .await
                        .map_err(transport_error)?;
                }
                writer.flush().await.map_err(transport_error)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return reason,
                Err(_) => return DisconnectReason::Timeout("write timeout".into()),
            }
            write_buf.clear();
            drop(batch_charge);
            if let Err(reason) = self
                .delivery
                .record_flushed_batch(batch_packets, batch_system_chat)
            {
                return reason;
            }
            if let Some(reason) = terminal {
                return reason;
            }
        }
    }
}

/// Transport-only defaults; all deadlines are private to this socket boundary.
#[derive(Clone, Copy)]
pub(in crate::net) struct KeepAliveConfig {
    pub(in crate::net) interval: Duration,
    pub(in crate::net) response_timeout: Duration,
    pub(in crate::net) write_timeout: Duration,
}

impl Default for KeepAliveConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            response_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
        }
    }
}

async fn read_play(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    codec: &mut PacketCodec,
    packets: &Sender<InboundPacket>,
    counters: &BoundaryCounters,
    requests: &mpsc::Sender<i64>,
    timing: KeepAliveConfig,
) -> DisconnectReason {
    // R2 boundary: one pending challenge per live socket. The response
    // deadline starts when dispatching to the bounded writer lane, not when
    // a stalled transport eventually becomes writable.
    let mut pending: Option<i64> = None;
    let mut last_id = 0_i64;
    let mut deadline = Instant::now() + timing.interval;
    loop {
        let packet = tokio::select! {
            // The clock is checked even during sustained inbound activity or
            // a partial frame. PacketCodec retains bytes across cancelled reads.
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                if pending.is_some() {
                    return DisconnectReason::Timeout("keepalive timeout".into());
                }
                let Some(id) = last_id.checked_add(1) else {
                    return DisconnectReason::Protocol("keepalive id exhausted".into());
                };
                last_id = id;
                if requests.try_send(id).is_err() {
                    return DisconnectReason::Transport("keepalive writer unavailable".into());
                }
                pending = Some(id);
                deadline = Instant::now() + timing.response_timeout;
                continue;
            }
            result = codec.read_raw(reader) => match result {
                Ok(packet) => packet,
                Err(reason) => return reason,
            }
        };
        if packet.id == PlayKeepAliveC2S::PACKET_ID {
            let mut body = PacketReader::new(&packet.payload);
            let response = match PlayKeepAliveC2S::decode(&mut body) {
                Ok(response) if body.is_empty() => response,
                Ok(_) => return DisconnectReason::Protocol("trailing keepalive data".into()),
                Err(error) => return DisconnectReason::Protocol(error.to_string()),
            };
            if pending != Some(response.id) {
                return DisconnectReason::Protocol("mismatched keepalive id".into());
            }
            pending = None;
            deadline = Instant::now() + timing.interval;
            continue;
        }
        let packet = InboundPacket {
            arrival_tick: counters.tick.load(Ordering::Relaxed),
            packet,
        };
        match packets.try_send(packet) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // The offending input is explicitly rejected by terminating that
                // connection, never silently skipped in a live connection.
                counters.packet_floods.fetch_add(1, Ordering::Relaxed);
                return DisconnectReason::PacketFlood;
            }
            Err(TrySendError::Disconnected(_)) => return DisconnectReason::OwnerClosed,
        }
    }
}
