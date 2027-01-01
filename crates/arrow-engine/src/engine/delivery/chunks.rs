//! Per-connection current chunk view, membership and updated-only delivery.

use super::super::{EngineState, ingress::ConnectionLifecycle, world_wire::InitialChunkFrames};
use super::WireError;
use crate::config::EngineConfig;
use crate::net::InboxMetrics;
use crate::publish::{Recipient, RecipientRead};
use crate::state::world::WorldState;
use arrow_game::types::{ChunkPos, Vec3d, WorldRev};
use arrow_protocol::packets::play::{ChunkBatchFinished, ChunkBatchStart, SetChunkCacheCenter};
use arrow_protocol::{PacketFramer, TaggedPacket};
use std::{collections::BTreeSet, num::NonZeroU64};

pub(in crate::engine) fn chunk_of(pos: Vec3d) -> Result<ChunkPos, WireError> {
    let x = pos.x.floor();
    let z = pos.z.floor();
    if !pos.is_finite()
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&x)
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&z)
    {
        return Err(WireError::Unavailable("invalid live position"));
    }
    Ok(ChunkPos {
        x: (x as i32).div_euclid(16),
        z: (z as i32).div_euclid(16),
    })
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
    world: &'a WorldState,
    loaded: &'a [ChunkPos],
    center: ChunkPos,
    distance: u8,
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
    sparse
        .iter()
        .copied()
        .filter(move |pos| within_view(center, *pos, distance))
        .chain(
            square
                .into_iter()
                .flatten()
                .filter(move |pos| world.chunk(*pos).is_some()),
        )
}

const DEFAULT_CHUNKS_PER_TICK: f32 = 2.0;
const MAX_CHUNKS_PER_TICK: f32 = 64.0;
/// One delivery pass per world tick. After 20 without feedback fall back
/// to at most two outer chunks per pass, not a fabricated acknowledgement.
const ACK_FALLBACK_TICKS: u8 = 20;

fn spiral_key(center: ChunkPos, pos: ChunkPos) -> (u32, u128, i32, i32) {
    let dx = center.x.abs_diff(pos.x);
    let dz = center.z.abs_diff(pos.z);
    let squared = u128::from(dx).pow(2) + u128::from(dz).pow(2);
    (dx.max(dz), squared, pos.x, pos.z)
}

/// Immutable owner context shared by one current-chunk pass. The dirty set
/// is constructed only for an actual updated slice; the loaded catalog is
/// still acquired lazily after the per-view fast proofs.
struct CurrentChunkPass<'a> {
    world: &'a WorldState,
    cache: &'a InitialChunkFrames,
    distance: u8,
    world_incarnation: Option<NonZeroU64>,
    world_revision: WorldRev,
    updated_slice: &'a [ChunkPos],
    updated: Option<&'a BTreeSet<ChunkPos>>,
}

struct PreparedChunkView {
    center: ChunkPos,
    compression: Option<usize>,
    outer_cap: usize,
    proof: Option<IdleViewProof>,
    unchanged_center: bool,
}

struct CurrentChunkPlan {
    center: ChunkPos,
    compression: Option<usize>,
    desired: BTreeSet<ChunkPos>,
    visible: BTreeSet<ChunkPos>,
    additions: Vec<ChunkPos>,
}

impl ChunkView {
    /// Advance real feedback wait before testing either per-view idle proof.
    /// None means no catalog lookup or publication is required this pass.
    fn prepare_current_pass(
        &mut self,
        pass: &CurrentChunkPass<'_>,
        center: ChunkPos,
        compression: Option<usize>,
    ) -> Option<PreparedChunkView> {
        self.advance_wait();
        let outer_cap = self.outer_batch_cap();
        // WorldRev is the existing conservative topology fence: actual
        // loads/unloads advance it as do committed terrain changes.
        // Cache adoption supplies every newly current frame in updated;
        // removal/isolation alone cannot make another frame eligible.
        let has_visible_update = pass.updated_slice.iter().any(|&pos| {
            within_view(center, pos, pass.distance)
                && (!self.visible.contains(&pos) || pass.cache.resend_visible(pos))
        });
        let proof = if !has_visible_update {
            pass.world_incarnation.map(|incarnation| IdleViewProof {
                incarnation,
                world_revision: pass.world_revision,
                center,
                distance: pass.distance,
                compression,
                outer_cap,
            })
        } else {
            None
        };
        if proof.is_some() && self.idle_proof == proof {
            return None;
        }
        self.idle_proof = None;
        let unchanged_center = self.center == center && !has_visible_update;
        if unchanged_center
            && self.visible.len() == view_area(pass.distance)
            && self.visible.iter().all(|&pos| {
                within_view(center, pos, pass.distance) && pass.world.chunk(pos).is_some()
            })
        {
            // Every coordinate in the square is already visible and still
            // loaded; there cannot be any unseen loaded coordinate here.
            self.idle_proof = proof;
            return None;
        }
        Some(PreparedChunkView {
            center,
            compression,
            outer_cap,
            proof,
            unchanged_center,
        })
    }

    /// Only plan actual membership and current, eligible cached additions.
    /// The old accepted image stays unchanged until publication disposition.
    fn plan_current_publication(
        &mut self,
        pass: &CurrentChunkPass<'_>,
        loaded: &[ChunkPos],
        prepared: PreparedChunkView,
    ) -> Option<CurrentChunkPlan> {
        let PreparedChunkView {
            center,
            compression,
            outer_cap,
            proof,
            unchanged_center,
        } = prepared;
        if unchanged_center {
            // Count actual retained members, not just catalog cardinality.
            // An unseen loaded chunk without a current bake is not yet an
            // addition, but a newly available frame must take the slow path.
            let mut retained = 0;
            let no_additions =
                desired_positions(pass.world, loaded, center, pass.distance).all(|pos| {
                    if self.visible.contains(&pos) {
                        retained += 1;
                        true
                    } else if outer_cap == 0 && !within_view(center, pos, 1) {
                        // Intentionally deferred outer member; keep it
                        // eligible when real feedback or fallback permits.
                        true
                    } else {
                        pass.cache
                            .frame_if_current(pass.world, pos, compression)
                            .is_none()
                    }
                });
            if no_additions && retained == self.visible.len() {
                self.idle_proof = proof;
                return None;
            }
        }
        let desired =
            desired_positions(pass.world, loaded, center, pass.distance).collect::<BTreeSet<_>>();
        let visible = self
            .visible
            .intersection(&desired)
            .copied()
            .collect::<BTreeSet<_>>();
        let mut additions = desired
            .iter()
            .filter(|&&pos| {
                let eligible = if self.visible.contains(&pos) {
                    pass.updated.is_some_and(|dirty| dirty.contains(&pos))
                        && pass.cache.resend_visible(pos)
                } else {
                    within_view(center, pos, 1) || outer_cap != 0
                };
                eligible
                    && pass
                        .cache
                        .frame_if_current(pass.world, pos, compression)
                        .is_some()
            })
            .copied()
            .collect::<Vec<_>>();
        if pass.distance > 1 {
            // Preserve existing updated-only (x,z) order, then stream
            // new members by the exact center-out ring/distance order.
            additions.sort_unstable_by_key(|&pos| {
                if self.visible.contains(&pos) {
                    (0, 0, 0, pos.x, pos.z)
                } else {
                    let (ring, squared, x, z) = spiral_key(center, pos);
                    (1, ring, squared, x, z)
                }
            });
            let mut remaining = outer_cap;
            additions.retain(|pos| {
                if self.visible.contains(pos) || within_view(center, *pos, 1) {
                    true
                } else if remaining != 0 {
                    remaining -= 1;
                    true
                } else {
                    false
                }
            });
        }
        if self.center == center && self.visible == visible && additions.is_empty() {
            self.idle_proof = proof;
            return None;
        }
        Some(CurrentChunkPlan {
            center,
            compression,
            desired,
            visible,
            additions,
        })
    }
}

impl CurrentChunkPlan {
    /// Build the complete tagged batch before queue admission. An encoding
    /// failure only discards this local postimage, never the accepted view.
    fn encode(
        &mut self,
        previous: &ChunkView,
        pass: &CurrentChunkPass<'_>,
    ) -> Result<Vec<TaggedPacket>, WireError> {
        use arrow_protocol::packets::play::ForgetLevelChunk;
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(self.compression);
        let mut frames = Vec::with_capacity(self.additions.len() + 3);
        if previous.center != self.center {
            frames.push(framer.encode_tagged(&SetChunkCacheCenter {
                chunk_x: self.center.x,
                chunk_z: self.center.z,
            })?);
        }
        for removed in previous.visible.difference(&self.desired) {
            frames.push(framer.encode_tagged(&ForgetLevelChunk {
                chunk_x: removed.x,
                chunk_z: removed.z,
            })?);
        }
        if !self.additions.is_empty() {
            frames.push(framer.encode_tagged(&ChunkBatchStart)?);
            for pos in &self.additions {
                frames.push(
                    pass.cache
                        .tagged_frame_if_current(pass.world, *pos, self.compression)
                        .ok_or(WireError::Unavailable("current view chunk"))?
                        .clone(),
                );
                self.visible.insert(*pos);
            }
            frames.push(
                framer.encode_tagged(&ChunkBatchFinished {
                    batch_size: i32::try_from(self.additions.len())
                        .map_err(|_| WireError::Unavailable("chunk batch count outside i32"))?,
                })?,
            );
        }
        Ok(frames)
    }
}

impl ConnectionLifecycle {
    /// Transport feedback for the exact current generation; the caller
    /// also checks the live player owner. A malformed request grants no credit.
    pub(in crate::engine) fn receive_chunk_batch(
        &mut self,
        recipient: Recipient,
        chunks_per_tick: f32,
    ) {
        if !chunks_per_tick.is_finite() || chunks_per_tick <= 0.0 {
            return;
        }
        if let Some(view) = self
            .chunk_views
            .get_mut(&(recipient.player, recipient.conn_gen))
        {
            view.chunks_per_tick = chunks_per_tick.clamp(1.0, MAX_CHUNKS_PER_TICK);
            view.awaiting_batch_ack = false;
            view.waiting_ticks = 0;
            self.bump_chunk_feedback();
        }
    }

    pub(in crate::engine) fn publish_current_chunks(
        &mut self,
        config: &EngineConfig,
        state: &EngineState,
        cache: &InitialChunkFrames,
        metrics: &mut InboxMetrics,
        updated: &[ChunkPos],
    ) -> Result<(), WireError> {
        let world_incarnation = state.world.world_incarnation();
        let world_revision = state.world.revision();
        let global_proof = world_incarnation
            .filter(|_| self.chunk_fences_valid() && state.players.owner_revisions_valid())
            .map(|incarnation| {
                (
                    incarnation,
                    world_revision,
                    self.ready_topology_rev(),
                    state.players.chunk_rev(),
                    self.chunk_batch_feedback_rev,
                    config.view_distance,
                    state.players.len(),
                )
            });
        if updated.is_empty()
            && global_proof.is_some()
            && self.all_chunks_idle_proof == global_proof
        {
            return Ok(());
        }
        self.all_chunks_idle_proof = None;
        let viewers = state
            .players
            .iter()
            .filter_map(|(id, record)| {
                self.read_directory()
                    .recipient(id)
                    .filter(|r| r.conn_gen == record.conn_gen())
                    .map(|r| (r, record.position()))
            })
            .collect::<Vec<_>>();
        // Every accepted bake is a fresh delivery event, not a memoizable
        // set identity. On idle ticks there is no dirty-set allocation.
        let updated_slice = updated;
        let updated = (!updated_slice.is_empty())
            .then(|| updated_slice.iter().copied().collect::<BTreeSet<_>>());
        let mut all_idle = updated.is_none()
            && viewers.len() == state.players.len()
            && self.chunk_views.len() == state.players.len();
        let pass = CurrentChunkPass {
            world: &state.world,
            cache,
            distance: config.view_distance,
            world_incarnation,
            world_revision,
            updated_slice,
            updated: updated.as_ref(),
        };
        // Otherwise share a single lazy catalog, not one scan per viewer.
        let mut loaded = None;
        for (recipient, pos) in viewers {
            let key = (recipient.player, recipient.conn_gen);
            let center = match chunk_of(pos) {
                Ok(center) => center,
                Err(error) => {
                    all_idle = false;
                    if let Some(&conn) = self.active_by_player.get(&recipient.player) {
                        tracing::warn!(?conn, %error, "current chunk viewer connection fault");
                        self.disconnected(conn);
                    }
                    continue;
                }
            };
            let Some(previous) = self.chunk_views.get_mut(&key) else {
                all_idle = false;
                if let Some(&conn) = self.active_by_player.get(&recipient.player) {
                    tracing::warn!(?conn, "ready connection has no actual initial chunk view");
                    self.disconnected(conn);
                }
                continue;
            };
            // Capture the pre-advance ACK state for the global proof even
            // when the per-view helper subsequently proves no wire work.
            all_idle &= !previous.awaiting_batch_ack;
            let Some(prepared) =
                previous.prepare_current_pass(&pass, center, recipient.compression_threshold)
            else {
                continue;
            };
            let loaded = loaded.get_or_insert_with(|| state.world.loaded_chunk_positions());
            let Some(mut plan) = previous.plan_current_publication(&pass, loaded, prepared) else {
                continue;
            };
            all_idle = false; // a publication attempt is not an idle proof
            let mut frames = match plan.encode(previous, &pass) {
                Ok(frames) => frames,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = self.isolate_publication::<(), _>(recipient, Err(error));
                    continue;
                }
                // Cache lookup or actual owner count inconsistency is not
                // a transport issue; it still fails closed.
                Err(error) => return Err(error),
            };
            let batch_sent = !plan.additions.is_empty();
            let next = previous.after_publication(plan.center, plan.visible, batch_sent);
            let observed = self.publish_critical_tagged_slice(
                recipient,
                &mut frames,
                metrics,
                config.network.critical_cap,
            );
            // retain_publication already closed the exact affected connection.
            if observed.closed_connections == 0
                && observed.stale_frames == 0
                && observed.indeterminate_frames == 0
            {
                self.chunk_views.insert(key, next);
            }
        }
        if all_idle {
            self.all_chunks_idle_proof = global_proof;
        }
        Ok(())
    }
}

/// Last actual no-work reconciliation for this connection generation.
#[derive(Clone, Copy, PartialEq, Eq)]
struct IdleViewProof {
    incarnation: NonZeroU64,
    world_revision: WorldRev,
    center: ChunkPos,
    distance: u8,
    compression: Option<usize>,
    outer_cap: usize,
}

pub(in crate::engine) struct ChunkView {
    pub(in crate::engine) center: ChunkPos,
    pub(in crate::engine) visible: BTreeSet<ChunkPos>,
    awaiting_batch_ack: bool,
    chunks_per_tick: f32,
    waiting_ticks: u8,
    idle_proof: Option<IdleViewProof>,
}

impl ChunkView {
    pub(in crate::engine) fn initial(center: ChunkPos, visible: BTreeSet<ChunkPos>) -> Self {
        Self {
            center,
            visible,
            awaiting_batch_ack: true,
            chunks_per_tick: DEFAULT_CHUNKS_PER_TICK,
            waiting_ticks: 0,
            idle_proof: None,
        }
    }

    fn advance_wait(&mut self) {
        if self.awaiting_batch_ack {
            self.waiting_ticks = self.waiting_ticks.saturating_add(1).min(ACK_FALLBACK_TICKS);
        }
    }

    fn outer_batch_cap(&self) -> usize {
        if !self.awaiting_batch_ack {
            self.chunks_per_tick.floor() as usize
        } else if self.waiting_ticks >= ACK_FALLBACK_TICKS {
            // Stay in conservative per-pass fallback until real feedback.
            // A legacy client cannot stall forever; no ACK is synthesized.
            self.chunks_per_tick.min(DEFAULT_CHUNKS_PER_TICK).floor() as usize
        } else {
            0
        }
    }

    fn after_publication(
        &self,
        center: ChunkPos,
        visible: BTreeSet<ChunkPos>,
        batch_sent: bool,
    ) -> Self {
        Self {
            center,
            visible,
            chunks_per_tick: self.chunks_per_tick,
            idle_proof: None,
            awaiting_batch_ack: self.awaiting_batch_ack || batch_sent,
            // Urgent already-visible/center batches must not restart the
            // timeout or revoke an established fallback while awaiting.
            waiting_ticks: if self.awaiting_batch_ack {
                self.waiting_ticks
            } else {
                0
            },
        }
    }
}
