//! Exact current correction and sequence acknowledgement ordering.

use super::super::{
    EngineState,
    ingress::{ConnectionLifecycle, LifecyclePhase},
};
use super::{WireError, position_packet};
use crate::net::{ConnId, InboxMetrics};
use crate::publish::{OutboundFrame, PendingDelivery, PublishReport, PublishSink, Recipient};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::ProtocolState;

impl ConnectionLifecycle {
    pub(in crate::engine) fn correct_player_position(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
        state: &EngineState,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), WireError> {
        let conn = *self
            .active_by_player
            .get(&player)
            .ok_or(WireError::Unavailable("corrected connection"))?;
        let current = state
            .players
            .get(player)
            .filter(|p| p.conn_gen() == generation)
            .ok_or(WireError::Unavailable("corrected player generation"))?;
        let entry = self
            .entries
            .get(&conn)
            .filter(|e| matches!(&e.phase, LifecyclePhase::Ready(s) if s.generation == generation))
            .ok_or(WireError::Unavailable("corrected recipient not ready"))?;
        let recipient = Recipient {
            player,
            conn_gen: generation,
            compression_threshold: entry.compression,
            protocol_state: ProtocolState::Play,
        };
        let io = self
            .endpoints
            .get_mut(&conn)
            .ok_or(WireError::Unavailable("corrected socket"))?;
        let teleport = io
            .next_teleport_id()
            .ok_or(WireError::Unavailable("teleport ID exhausted"))?;
        let frame = OutboundFrame::Critical(io.encode_play(&position_packet(current, teleport))?);
        let progress = {
            let (_, mut sink) = self.publish_owners(metrics);
            sink.enqueue_frames(player, generation, std::slice::from_ref(&frame))
        };
        let mut report = PublishReport {
            queued_frames: progress.consumed,
            ..PublishReport::default()
        };
        if let Some(reason) = progress.stop {
            report.pending.push(PendingDelivery {
                recipient,
                frames: vec![frame],
                reason,
            });
        }
        // The retained publication owner already closes exact indeterminate connections.
        self.retain_publication(report, cap);
        Ok(())
    }
}

pub(in crate::engine) struct MiningCorrection {
    pub(in crate::engine) recipient: Recipient,
    pub(in crate::engine) target: arrow_game::types::BlockPos,
    pub(in crate::engine) state: arrow_game::types::BlockStateId,
    pub(in crate::engine) sequence: i32,
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn publish_sequence_ack_only(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        sequence: i32,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), WireError> {
        if self.play_recipient(conn) != Some(recipient) {
            return Err(WireError::Unavailable("sequence ACK recipient stale"));
        }
        if self.mining_acks.contains_key(&conn) {
            return Err(WireError::Unavailable("previous sequence not disposed"));
        }
        let report = {
            let (_, mut sink) = self.publish_owners(metrics);
            crate::features::mining::publish_sequence_ack(&mut sink, &[recipient], sequence)?
        };
        self.retain_publication(report, cap);
        Ok(())
    }

    /// Current correction then exact ACK. If correction backpressures, retain
    /// the sequence owner but do not attempt the ACK until real acceptance.
    pub(in crate::engine) fn mining_ack(
        &mut self,
        conn: ConnId,
        correction: MiningCorrection,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), WireError> {
        let MiningCorrection {
            recipient,
            target,
            state,
            sequence,
        } = correction;
        if self.play_recipient(conn) != Some(recipient) {
            return Err(WireError::Unavailable("mining ACK recipient stale"));
        }
        use crate::features::mining::{MiningAckOutcome, publish_resync_then_ack};
        if self.mining_acks.contains_key(&conn) {
            return Err(WireError::Unavailable(
                "previous mining sequence not disposed",
            ));
        }
        let report = {
            let (_, mut sink) = self.publish_owners(metrics);
            publish_resync_then_ack(&mut sink, recipient, target, state, sequence)?
        };
        let observed = self.retain_publication(report.resync, cap);
        if observed.indeterminate_frames != 0
            || observed.closed_connections != 0
            || observed.stale_frames != 0
        {
            return Ok(());
        }
        // Exact current block correction has been accepted by the socket
        // or our retained FIFO. Do not duplicate it via the generic receipt
        // hint, but never suppress a different newly committed block state.
        self.block_corrections
            .insert((recipient.player, recipient.conn_gen, target), state);
        match report.ack {
            MiningAckOutcome::NotAttempted {
                recipient,
                sequence,
            } => {
                self.mining_acks.insert(conn, (recipient, sequence));
            }
            MiningAckOutcome::Attempted(report) => {
                self.retain_publication(report?, cap);
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn flush_mining_acks(
        &mut self,
        metrics: &mut InboxMetrics,
        cap: usize,
    ) -> Result<(), WireError> {
        let ids = self.mining_acks.keys().copied().collect::<Vec<_>>();
        for conn in ids {
            if self
                .pending_frames
                .get(&conn)
                .is_some_and(|frames| !frames.is_empty())
            {
                continue;
            }
            let Some((recipient, sequence)) = self.mining_acks.remove(&conn) else {
                continue;
            };
            if self.play_recipient(conn) != Some(recipient) {
                continue;
            }
            let report = {
                let (_, mut sink) = self.publish_owners(metrics);
                crate::features::mining::publish_sequence_ack(&mut sink, &[recipient], sequence)
            };
            match report {
                Ok(report) => {
                    self.retain_publication(report, cap);
                }
                Err(error) => {
                    tracing::warn!(?conn, %error, "deferred mining ACK connection fault");
                    self.disconnected(conn);
                }
            }
        }
        Ok(())
    }
}
