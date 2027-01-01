//! Shared deterministic framing, enqueue accounting and pending delivery retry.

use std::borrow::Cow;
use std::collections::BTreeMap;

use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, ProtocolState};

use super::{
    DeliveryStop, OutboundFrame, PendingDelivery, PublishError, PublishReport, PublishSink,
    Recipient,
};

#[derive(Clone, Copy)]
pub(super) enum FrameClass {
    Critical,
    Visual,
}

impl FrameClass {
    fn wrap(self, packet: EncodedPacket) -> OutboundFrame {
        match self {
            Self::Critical => OutboundFrame::Critical(packet),
            Self::Visual => OutboundFrame::Visual(packet),
        }
    }
}

pub(super) fn publish_packet<P: ClientboundPacket>(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    packet: &P,
    class: FrameClass,
) -> Result<PublishReport, PublishError> {
    if P::STATE != ProtocolState::Play {
        return Err(PublishError::WrongPhase);
    }
    publish_grouped(sink, recipients, |framer| {
        Ok(vec![class.wrap(framer.encode_to_encoded(packet)?)])
    })
}

/// Pre-encode every profile before any enqueue, so an encoding error cannot
/// leave a partially sent batch. All members of a profile borrow the same
/// fully framed Bytes, rather than re-encoding or copying their payloads.
pub(super) fn publish_grouped(
    sink: &mut impl PublishSink,
    recipients: &[Recipient],
    mut encode: impl FnMut(&PacketFramer) -> Result<Vec<OutboundFrame>, PublishError>,
) -> Result<PublishReport, PublishError> {
    let ordered: Cow<'_, [Recipient]> = if recipients
        .windows(2)
        .all(|pair| pair[0].player < pair[1].player)
    {
        Cow::Borrowed(recipients)
    } else {
        let mut sorted = recipients.to_vec();
        sorted.sort_unstable_by_key(|recipient| recipient.player);
        for pair in sorted.windows(2) {
            if pair[0].player == pair[1].player {
                return Err(PublishError::DuplicateRecipient(pair[0].player));
            }
        }
        Cow::Owned(sorted)
    };
    let ordered = ordered.as_ref();
    let Some(first) = ordered.first() else {
        return Ok(PublishReport::default());
    };
    if ordered
        .iter()
        .all(|recipient| recipient.compression_threshold == first.compression_threshold)
    {
        if first.protocol_state != ProtocolState::Play {
            return Err(PublishError::WrongPhase);
        }
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(first.compression_threshold);
        let frames = encode(&framer)?;
        // Preserve the old error precedence: the first profile is encoded
        // before later phase checks, but no recipient is enqueued until all
        // recipients have passed validation.
        if ordered[1..]
            .iter()
            .any(|recipient| recipient.protocol_state != ProtocolState::Play)
        {
            return Err(PublishError::WrongPhase);
        }
        let mut report = PublishReport::default();
        for &recipient in ordered {
            enqueue(sink, recipient, &frames, &mut report);
        }
        return Ok(report);
    }
    let mut encoded = BTreeMap::new();
    for recipient in ordered {
        if recipient.protocol_state != ProtocolState::Play {
            return Err(PublishError::WrongPhase);
        }
        let key = (
            recipient.compression_threshold,
            recipient.protocol_state.as_report_key(),
        );
        if let std::collections::btree_map::Entry::Vacant(entry) = encoded.entry(key) {
            let mut framer = PacketFramer::new();
            framer.set_compression_threshold(recipient.compression_threshold);
            entry.insert(encode(&framer)?);
        }
    }
    let mut report = PublishReport::default();
    for &recipient in ordered {
        let key = (
            recipient.compression_threshold,
            recipient.protocol_state.as_report_key(),
        );
        let frames = &encoded[&key];
        enqueue(sink, recipient, frames, &mut report);
    }
    Ok(report)
}

fn enqueue(
    sink: &mut impl PublishSink,
    recipient: Recipient,
    frames: &[OutboundFrame],
    report: &mut PublishReport,
) {
    let progress = sink.enqueue_frames(recipient.player, recipient.conn_gen, frames);
    let valid = progress.consumed <= frames.len()
        && progress.visual_dropped
            <= frames[..progress.consumed]
                .iter()
                .filter(|frame| matches!(frame, OutboundFrame::Visual(_)))
                .count()
        && progress.stop.is_none() == (progress.consumed == frames.len())
        && progress.stop != Some(DeliveryStop::InvalidProgress);
    if !valid {
        // Do not guess what the broken sink accepted or blindly replay it.
        report.pending.push(PendingDelivery {
            recipient,
            frames: frames.to_vec(),
            reason: DeliveryStop::InvalidProgress,
        });
        return;
    }
    report.queued_frames += progress.consumed - progress.visual_dropped;
    report.dropped_visual_frames += progress.visual_dropped;
    if let Some(reason) = progress.stop {
        report.pending.push(PendingDelivery {
            recipient,
            frames: frames[progress.consumed..].to_vec(),
            reason,
        });
    }
}

/// Retry only the previously unconsumed suffix of a backpressured generation.
/// A stale/closed/indeterminate delivery must be reconciled by the caller,
/// never replayed at a replacement connection. Call before newer frames.
pub fn retry_pending(sink: &mut impl PublishSink, pending: PendingDelivery) -> PublishReport {
    let mut report = PublishReport::default();
    if pending.reason == DeliveryStop::Backpressure {
        enqueue(sink, pending.recipient, &pending.frames, &mut report);
    } else {
        report.pending.push(pending);
    }
    report
}
