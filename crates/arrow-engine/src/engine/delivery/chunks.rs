//! Per-connection current chunk view, membership and updated-only delivery.

use std::collections::BTreeSet;
use arrow_game::types::{ChunkPos, Vec3d};
use arrow_protocol::PacketFramer;
use arrow_protocol::packets::play::{ChunkBatchFinished, ChunkBatchStart, SetChunkCacheCenter};
use crate::config::EngineConfig;
use crate::net::InboxMetrics;
use crate::state::world::WorldState;
use crate::publish::{OutboundFrame, RecipientRead};
use super::{WireError, critical};
use super::super::{EngineState, startup::InitialChunkFrames, ingress::ConnectionLifecycle};

pub(in crate::engine) fn chunk_of(pos: Vec3d) -> Result<ChunkPos, WireError> {
    let x = pos.x.floor();
    let z = pos.z.floor();
    if !pos.is_finite() || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&x)
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&z)
    {
        return Err(WireError::Unavailable("invalid live position"));
    }
    Ok(ChunkPos { x: (x as i32).div_euclid(16), z: (z as i32).div_euclid(16) })
}

pub(in crate::engine) fn within_view(center: ChunkPos, pos: ChunkPos, distance: u8) -> bool {
    center.x.abs_diff(pos.x) <= u32::from(distance)
        && center.z.abs_diff(pos.z) <= u32::from(distance)
}

fn view_area(distance: u8) -> usize {
    let side = usize::from(distance) * 2 + 1;
    side * side
}

/// Bound per-viewer work by the smaller of the loaded catalog and the view
/// square. Both branches retain the owner's deterministic (x, z) order.
fn desired_positions<'a>(
    world: &'a WorldState, loaded: &'a [ChunkPos], center: ChunkPos, distance: u8,
) -> impl Iterator<Item = ChunkPos> + 'a {
    let use_catalog = loaded.len() <= view_area(distance);
    let sparse = if use_catalog { loaded } else { &[] };
    let square = (!use_catalog).then(|| {
        let d = i32::from(distance);
        (center.x.saturating_sub(d)..=center.x.saturating_add(d)).flat_map(move |x| {
            (center.z.saturating_sub(d)..=center.z.saturating_add(d))
                .map(move |z| ChunkPos { x, z })
        })
    });
    sparse.iter().copied().filter(move |pos| within_view(center, *pos, distance))
        .chain(square.into_iter().flatten().filter(move |pos| world.chunk(*pos).is_some()))
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn publish_current_chunks(
        &mut self, config: &EngineConfig, state: &EngineState, cache: &InitialChunkFrames,
        metrics: &mut InboxMetrics, updated: &[ChunkPos],
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::play::ForgetLevelChunk;
        let viewers = state.players.iter().filter_map(|(id, record)|
            self.read_directory().recipient(id).map(|r| (r, record.position()))).collect::<Vec<_>>();
        let updated = updated.iter().copied().collect::<BTreeSet<_>>();
        // A full unchanged view can be proved from direct owner lookups.
        // Otherwise share a single lazy catalog, not one scan per viewer.
        let mut loaded = None;
        for (recipient, pos) in viewers {
            let key = (recipient.player, recipient.conn_gen);
            let center = match chunk_of(pos) {
                Ok(center) => center,
                Err(error) => {
                    if let Some(&conn) = self.active_by_player.get(&recipient.player) {
                        tracing::warn!(?conn, %error, "current chunk viewer connection fault");
                        self.disconnected(conn);
                    }
                    continue;
                }
            };
            let Some(previous) = self.chunk_views.get(&key) else {
                if let Some(&conn) = self.active_by_player.get(&recipient.player) {
                    tracing::warn!(?conn, "ready connection has no actual initial chunk view");
                    self.disconnected(conn);
                }
                continue;
            };
            let unchanged_center = previous.center == center && updated.is_empty();
            if unchanged_center && previous.visible.len() == view_area(config.view_distance)
                && previous.visible.iter().all(|&pos| within_view(center, pos, config.view_distance)
                    && state.world.chunk(pos).is_some())
            {
                // Every coordinate in the square is already visible and still
                // loaded; there cannot be any unseen loaded coordinate here.
                continue;
            }
            let loaded = loaded.get_or_insert_with(|| state.world.loaded_chunk_positions());
            if unchanged_center {
                // Count actual retained members, not just catalog cardinality.
                // An unseen loaded chunk without a current bake is not yet an
                // addition, but a newly available frame must take the slow path.
                let mut retained = 0;
                let no_additions = desired_positions(&state.world, loaded, center, config.view_distance)
                    .all(|pos| {
                        if previous.visible.contains(&pos) {
                            retained += 1;
                            true
                        } else {
                            cache.frame_if_current(&state.world, pos, recipient.compression_threshold).is_none()
                        }
                    });
                if no_additions && retained == previous.visible.len() { continue; }
            }
            let desired = desired_positions(&state.world, loaded, center, config.view_distance)
                .collect::<BTreeSet<_>>();
            let mut visible = previous.visible.intersection(&desired).copied().collect::<BTreeSet<_>>();
            let additions = desired.iter().filter(|&&pos| {
                (!previous.visible.contains(&pos) || updated.contains(&pos))
                    && cache.frame_if_current(&state.world, pos, recipient.compression_threshold).is_some()
            }).copied().collect::<Vec<_>>();
            if previous.center == center && previous.visible == visible && additions.is_empty() { continue; }
            let built = (|| -> Result<Vec<OutboundFrame>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                if previous.center != center {
                    critical(&framer, &mut frames, &SetChunkCacheCenter { chunk_x: center.x, chunk_z: center.z })?;
                }
                for removed in previous.visible.difference(&desired) {
                    critical(&framer, &mut frames, &ForgetLevelChunk { chunk_x: removed.x, chunk_z: removed.z })?;
                }
                if !additions.is_empty() {
                    critical(&framer, &mut frames, &ChunkBatchStart)?;
                    for pos in &additions {
                        frames.push(OutboundFrame::Critical(cache.frame_if_current(&state.world, *pos, recipient.compression_threshold)
                            .ok_or(WireError::Unavailable("current view chunk"))?.clone()));
                        visible.insert(*pos);
                    }
                    critical(&framer, &mut frames, &ChunkBatchFinished {
                        batch_size: i32::try_from(additions.len()).map_err(|_| WireError::Unavailable("chunk batch count outside i32"))?,
                    })?;
                }
                Ok(frames)
            })();
            let frames = match built {
                Ok(frames) => frames,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = self.isolate_publication::<(), _>(recipient, Err(error));
                    continue;
                }
                // Cache lookup or actual owner count inconsistency is not
                // a transport issue; it still fails closed.
                Err(error) => return Err(error),
            };
            let observed = self.publish_critical_frames(recipient, frames, metrics, config.network.critical_cap);
            // retain_publication already closed the exact affected connection.
            if observed.closed_connections == 0 && observed.stale_frames == 0 && observed.indeterminate_frames == 0 {
                self.chunk_views.insert(key, ChunkView { center, visible });
            }
        }
        Ok(())
    }
}

pub(in crate::engine) struct ChunkView {
    pub(in crate::engine) center: ChunkPos,
    pub(in crate::engine) visible: BTreeSet<ChunkPos>,
}
