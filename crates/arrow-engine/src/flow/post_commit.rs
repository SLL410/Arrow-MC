use super::FlowReadView;
use crate::state::player::PlayerStore;
use arrow_game::change::{
    CommitReceipt, PostEventSpec, Precondition, PreparedTx, PublishHint, Reject, RejectCode,
    ResyncHint, StateOp,
};
use arrow_game::neighbor::{
    NeighborEnqueueError, NeighborKind, NeighborPumpConfig, NeighborQueue, NeighborUpdate,
};
use arrow_game::types::{BlockPos, ChunkPos, ConnGen, EntityKey, Footprint, PlayerId};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Post-event attempts are terminal. An adapter may report a definite
/// non-invocation (e.g. no subscriber), or an uncertain invocation, but flow
/// never repeats a post-event after the receipt was consumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostEventDelivery {
    Invoked,
    NotInvoked,
    Indeterminate,
}

pub trait PostEventHook {
    fn post_event(&mut self, event: &PostEventSpec, view: FlowReadView<'_>) -> PostEventDelivery;
}

#[derive(Debug)]
pub struct PostEventInvocation {
    pub event: PostEventSpec,
    pub delivery: PostEventDelivery,
}

#[derive(Debug, Default)]
pub struct PostEventReport {
    pub invocations: Vec<PostEventInvocation>,
}

/// A neighbor callback only remains pending when definitively not invoked.
/// Accepted or uncertain invocations are never attempted again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeighborDelivery {
    Accepted,
    /// N2 has no applicable neighbor rule: consume the source without
    /// reporting it as an invoked or accepted rule.
    DiscardedNoRule,
    NotInvoked,
    Indeterminate,
}

/// Generic publication reason; feature adapters decide packet semantics,
/// not the transaction execution pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PublicationOrigin {
    Committed,
    Rejected,
}

/// Actual downstream acceptance. A false dirty/hint result retains the
/// corresponding work for retry. Publish hints are resolved against CURRENT
/// authoritative state, never a cached packet from an earlier commit.
pub trait PostCommitSink {
    fn neighbor(&mut self, pos: BlockPos) -> NeighborDelivery;
    fn neighbor_update(&mut self, update: NeighborUpdate) -> NeighborDelivery {
        self.neighbor(update.target)
    }
    fn mark_chunk_dirty(&mut self, chunk: ChunkPos) -> bool;
    fn mark_player_dirty(&mut self, player: PlayerId) -> bool;
    fn publish_current(
        &mut self,
        origin: PublicationOrigin,
        conn_gen: Option<ConnGen>,
        hint: &PublishHint,
    ) -> bool;

    /// One contiguous committed-position run, at its original publication
    /// position. One actual downstream acceptance result per input, in order.
    /// A sink without a batch owner preserves the exact single-hint behavior.
    fn publish_committed_positions(
        &mut self,
        positions: &[(PlayerId, Option<ConnGen>)],
    ) -> Vec<bool> {
        positions
            .iter()
            .map(|&(player, generation)| {
                self.publish_current(
                    PublicationOrigin::Committed,
                    generation,
                    &PublishHint::Resync(ResyncHint::PlayerPosition(player)),
                )
            })
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct DispatchReport {
    pub accepted_neighbors: usize,
    pub discarded_neighbors: usize,
    pub depth_capped_neighbors: usize,
    pub uncertain_neighbors: Vec<BlockPos>,
    pub accepted_dirty_chunks: usize,
    pub accepted_dirty_players: usize,
    pub accepted_packets: usize,
}

/// Actual plan evidence for a quarantined install. This contains the narrow
/// declared operations/preconditions, not copies of authoritative game state.
#[derive(Debug)]
pub struct IsolatedCommit {
    pub footprint: Footprint,
    pub operations: Vec<StateOp>,
    pub preconditions: Vec<Precondition>,
    pub reserved_neighbors: usize,
}

/// Actual owner dirty scope from the just-installed prepared transaction.
/// Declared receipt work may include a drop's spatial chunk or a no-op block;
/// only genuinely changed terrain is a chunk-overlay save key.
#[derive(Debug, Default)]
pub(super) struct OwnerDirtyScope {
    pub(super) chunks: BTreeSet<ChunkPos>,
    pub(super) players: BTreeSet<PlayerId>,
}

/// Persistent, single tick-owner recovery queues. Neighbor admission is
/// reserved before mutation; dirty marks and packet resync requests can retry
/// independently; post events are invoked synchronously once per receipt.
pub struct PostCommitDispatcher {
    neighbor_capacity: usize,
    reserved_neighbors: usize,
    completed_reservation_slots: u64,
    neighbors: VecDeque<NeighborUpdate>,
    neighbor_config: NeighborPumpConfig,
    carried_over_neighbors: usize,
    depth_capped_neighbors: u64,
    dirty_chunks: BTreeSet<ChunkPos>,
    dirty_players: BTreeSet<PlayerId>,
    packet_hints: BTreeMap<(PublicationOrigin, PublishHint), Option<ConnGen>>,
    next_ticket: u64,
    uncertain_neighbors: u64,
    reservation_faults: u64,
    stale_player_hints: u64,
    isolated_transactions: BTreeSet<u64>,
    isolated_plans: BTreeMap<u64, IsolatedCommit>,
}

impl PostCommitDispatcher {
    pub fn new(neighbor_capacity: usize) -> Self {
        Self {
            neighbor_capacity,
            reserved_neighbors: 0,
            completed_reservation_slots: 0,
            neighbors: VecDeque::new(),
            neighbor_config: NeighborPumpConfig {
                max_queue_capacity: neighbor_capacity,
                ..NeighborPumpConfig::default()
            },
            carried_over_neighbors: 0,
            depth_capped_neighbors: 0,
            dirty_chunks: BTreeSet::new(),
            dirty_players: BTreeSet::new(),
            packet_hints: BTreeMap::new(),
            next_ticket: 1,
            uncertain_neighbors: 0,
            reservation_faults: 0,
            stale_player_hints: 0,
            isolated_transactions: BTreeSet::new(),
            isolated_plans: BTreeMap::new(),
        }
    }

    pub fn pending_neighbors(&self) -> usize {
        self.neighbors.len()
    }

    /// Actual outstanding neighbor-slot grants, not queued work.
    pub fn reserved_neighbor_slots(&self) -> usize {
        self.reserved_neighbors
    }

    /// Lifetime count of reserved slots successfully transferred to this
    /// queue by an applied receipt, excluding releases without admission.
    pub fn completed_reservation_slots(&self) -> u64 {
        self.completed_reservation_slots
    }

    /// Remaining work after the last pump, not a cumulative retry count.
    pub fn carried_over_neighbors(&self) -> usize {
        self.carried_over_neighbors
    }

    pub fn depth_capped_neighbors(&self) -> u64 {
        self.depth_capped_neighbors
    }

    pub fn enqueue_neighbor_update(
        &mut self,
        update: NeighborUpdate,
    ) -> Result<(), NeighborEnqueueError> {
        self.enqueue_neighbor_updates(&[update])
    }

    /// Atomic explicit admission. A full or capped cascade batch is refused
    /// without appending any subset or consuming already-reserved slots.
    pub fn enqueue_neighbor_updates(
        &mut self,
        updates: &[NeighborUpdate],
    ) -> Result<(), NeighborEnqueueError> {
        if self.reservation_faults != 0 || self.unknown_isolation() {
            return Err(NeighborEnqueueError::ReservationFault);
        }
        NeighborQueue::enqueue_bounded(
            &mut self.neighbors,
            self.reserved_neighbors,
            &self.neighbor_config,
            updates,
            &mut self.depth_capped_neighbors,
        )
    }

    pub fn pending_dirty_chunks(&self) -> usize {
        self.dirty_chunks.len()
    }

    pub fn pending_dirty_players(&self) -> usize {
        self.dirty_players.len()
    }

    pub fn pending_packet_hints(&self) -> usize {
        self.packet_hints.len()
    }

    /// Dirty work still eligible for persistence. Isolated keys remain
    /// pending for reconciliation and do not block a nonisolated drain.
    pub fn pending_nonisolated_dirty(&self) -> usize {
        self.dirty_chunks
            .iter()
            .filter(|&&chunk| !self.is_chunk_isolated(chunk))
            .count()
            + self
                .dirty_players
                .iter()
                .filter(|&&player| !self.is_player_isolated(player))
                .count()
    }

    pub fn uncertain_neighbors(&self) -> u64 {
        self.uncertain_neighbors
    }

    pub fn reservation_faults(&self) -> u64 {
        self.reservation_faults
    }

    pub fn isolated_transactions(&self) -> &BTreeSet<u64> {
        &self.isolated_transactions
    }

    pub fn isolated_plan(&self, ticket: u64) -> Option<&IsolatedCommit> {
        self.isolated_plans.get(&ticket)
    }

    // A lost grant/receipt without its footprint is an engine invariant
    // fault, distinct from an ordinary recorded Indeterminate transaction.
    fn unknown_isolation(&self) -> bool {
        self.isolated_transactions.len() != self.isolated_plans.len()
    }

    pub fn is_footprint_isolated(&self, footprint: &Footprint) -> bool {
        self.unknown_isolation()
            || self.isolated_plans.values().any(|plan| {
                let other = &plan.footprint;
                !other.chunks().is_disjoint(footprint.chunks())
                    || !other.blocks().is_disjoint(footprint.blocks())
                    || !other.players().is_disjoint(footprint.players())
                    || !other.entities().is_disjoint(footprint.entities())
            })
    }

    pub fn is_player_isolated(&self, player: PlayerId) -> bool {
        self.unknown_isolation()
            || self
                .isolated_plans
                .values()
                .any(|plan| plan.footprint.contains_player(player))
    }

    pub fn is_chunk_isolated(&self, chunk: ChunkPos) -> bool {
        self.unknown_isolation()
            || self
                .isolated_plans
                .values()
                .any(|plan| plan.footprint.contains_chunk(chunk))
    }

    pub fn is_entity_isolated(&self, entity: EntityKey) -> bool {
        // The footprint owns the entity ID slot; an uncertain generation
        // change must not allow reuse of that same slot.
        self.unknown_isolation()
            || self
                .isolated_plans
                .values()
                .any(|plan| plan.footprint.contains_entity(entity.id))
    }

    pub fn has_isolated_entities(&self) -> bool {
        self.unknown_isolation()
            || self
                .isolated_plans
                .values()
                .any(|plan| !plan.footprint.entities().is_empty())
    }

    /// Reserve actual queue capacity before applying any operation. The grant
    /// ledger lives in CommitExecutor while this owner holds queue capacity.
    pub(super) fn reserve_neighbors(&mut self, count: usize) -> Result<u64, Reject> {
        if self.reservation_faults != 0 {
            return Err(Reject::new(
                RejectCode::InternalInvariant,
                "commit reservation ledger corrupted",
                None,
            ));
        }
        if self.unknown_isolation() {
            return Err(Reject::new(
                RejectCode::IsolatedFootprint,
                "commit dispatcher contains an unresolved transaction",
                None,
            ));
        }
        let reserved = self.reserved_neighbors.checked_add(count).ok_or_else(|| {
            Reject::new(
                RejectCode::ReservationFailed,
                "neighbor reservation overflow",
                None,
            )
        })?;
        if self
            .neighbors
            .len()
            .checked_add(reserved)
            .is_none_or(|n| n > self.neighbor_capacity)
        {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "neighbor capacity exhausted",
                None,
            ));
        }
        let next = self.next_ticket.checked_add(1).ok_or_else(|| {
            Reject::new(
                RejectCode::ReservationFailed,
                "reservation ticket exhausted",
                None,
            )
        })?;
        self.neighbors
            .try_reserve(reserved)
            .map_err(|error| Reject::new(RejectCode::ReservationFailed, error.to_string(), None))?;
        let ticket = self.next_ticket;
        self.next_ticket = next;
        self.reserved_neighbors = reserved;
        Ok(ticket)
    }

    pub(super) fn release_neighbors(&mut self, count: usize) {
        match self.reserved_neighbors.checked_sub(count) {
            Some(remaining) => self.reserved_neighbors = remaining,
            None => {
                // Do not disguise an inconsistent grant as capacity success.
                self.reservation_faults = self.reservation_faults.saturating_add(1);
            }
        }
    }

    pub(super) fn record_reservation_fault(&mut self) {
        self.reservation_faults = self.reservation_faults.saturating_add(1);
    }

    pub(super) fn isolate(&mut self, ticket: u64) {
        self.isolated_transactions.insert(ticket);
    }

    pub(super) fn isolate_transaction(&mut self, ticket: u64, tx: &PreparedTx, actual: &Footprint) {
        self.isolate(ticket);
        let mut footprint = tx.footprint().clone();
        footprint.merge(actual);
        self.isolated_plans.insert(
            ticket,
            IsolatedCommit {
                footprint,
                operations: tx.operations().to_vec(),
                preconditions: tx.preconditions().to_vec(),
                reserved_neighbors: tx.reservations().request().neighbor_slots,
            },
        );
    }

    pub fn stale_player_hints(&self) -> u64 {
        self.stale_player_hints
    }

    /// The connection lifecycle owner MUST evict before disconnect or re-admit.
    /// The downstream publisher must validate the passed generation as well.
    pub fn evict_player(&mut self, player: PlayerId) -> usize {
        let before = self.packet_hints.len();
        self.packet_hints
            .retain(|(_, hint), _| Self::hint_player(hint) != Some(player));
        let evicted = before - self.packet_hints.len();
        self.stale_player_hints = self.stale_player_hints.saturating_add(evicted as u64);
        evicted
    }

    fn hint_player(hint: &PublishHint) -> Option<PlayerId> {
        match hint {
            PublishHint::Resync(
                ResyncHint::PlayerPosition(player)
                | ResyncHint::PlayerInventory(player)
                | ResyncHint::PlayerAbilities(player),
            ) => Some(*player),
            _ => None,
        }
    }

    fn queue_hint(&mut self, origin: PublicationOrigin, hint: PublishHint, players: &PlayerStore) {
        // Flatten batches before generation-binding; a batch may contain
        // corrections for different connections and different generations.
        let mut pending = vec![hint];
        while let Some(hint) = pending.pop() {
            if let PublishHint::Resync(ResyncHint::Batch(hints)) = hint {
                pending.extend(hints.into_iter().rev().map(PublishHint::Resync));
                continue;
            }
            let conn_gen = match Self::hint_player(&hint) {
                Some(player) => match players.get(player) {
                    Some(record) => Some(record.conn_gen()),
                    None => {
                        self.stale_player_hints = self.stale_player_hints.saturating_add(1);
                        continue;
                    }
                },
                None => None,
            };
            self.packet_hints.insert((origin, hint), conn_gen);
        }
    }

    pub(super) fn queue_resync(&mut self, hint: ResyncHint, players: &PlayerStore) {
        self.queue_hint(
            PublicationOrigin::Rejected,
            PublishHint::Resync(hint),
            players,
        );
    }

    pub(super) fn accept_receipt<H: PostEventHook>(
        &mut self,
        receipt: CommitReceipt,
        reserved_neighbors: usize,
        hooks: &mut H,
        view: FlowReadView<'_>,
        dirty_scope: Option<&OwnerDirtyScope>,
    ) -> PostEventReport {
        let mut work = receipt.into_post_commit();
        if let Some(scope) = dirty_scope {
            work.dirty_chunks
                .retain(|chunk| scope.chunks.contains(chunk));
            work.dirty_players
                .retain(|player| scope.players.contains(player));
        }
        let transferred = dirty_scope.is_some()
            && work.neighbor_updates.len() == reserved_neighbors
            && reserved_neighbors <= self.reserved_neighbors;
        if work.neighbor_updates.len() != reserved_neighbors {
            // An internal invariant fault is explicit. Retain every committed
            // neighbor; new reservations see the real queue pressure and fail
            // instead of silently dropping work.
            self.reservation_faults = self.reservation_faults.saturating_add(1);
        }
        self.release_neighbors(reserved_neighbors);
        // Legacy receipt entries are source work (one per changed block),
        // not pre-expanded callbacks. Preserve the grant's exact job count.
        self.neighbors
            .extend(work.neighbor_updates.into_iter().map(|pos| NeighborUpdate {
                source: pos,
                target: pos,
                kind: NeighborKind::BlockChanged,
                depth: 0,
            }));
        // Count only the real matching grant after its work enters the
        // queue. Existing mismatch/underflow recovery remains unchanged.
        if transferred {
            self.completed_reservation_slots = self
                .completed_reservation_slots
                .saturating_add(reserved_neighbors as u64);
        }
        self.dirty_chunks.extend(work.dirty_chunks);
        self.dirty_players.extend(work.dirty_players);
        for hint in work.packet_hints {
            self.queue_hint(PublicationOrigin::Committed, hint, view.players);
        }
        let mut report = PostEventReport::default();
        for event in work.post_events {
            let delivery = hooks.post_event(&event, view);
            report
                .invocations
                .push(PostEventInvocation { event, delivery });
        }
        report
    }

    /// Deliver independently; dirty or packet backpressure cannot prevent the
    /// unrelated neighbor phase or force a second invocation of a post event.
    pub fn dispatch(
        &mut self,
        sink: &mut impl PostCommitSink,
        neighbor_budget: usize,
    ) -> DispatchReport {
        self.dispatch_with_config(
            sink,
            &NeighborPumpConfig {
                max_updates_per_tick: neighbor_budget,
                max_queue_capacity: self.neighbor_capacity,
                ..NeighborPumpConfig::default()
            },
        )
    }

    pub fn dispatch_with_config(
        &mut self,
        sink: &mut impl PostCommitSink,
        config: &NeighborPumpConfig,
    ) -> DispatchReport {
        // The caller's cap governs later explicit admissions; the constructor
        // remains the upper bound for the actual commit reservation owner.
        self.neighbor_config = NeighborPumpConfig {
            max_queue_capacity: config.max_queue_capacity.min(self.neighbor_capacity),
            ..*config
        };
        let mut report = DispatchReport::default();
        for _ in 0..config.max_updates_per_tick {
            let Some(update) = self.neighbors.front().copied() else {
                break;
            };
            if update.depth > config.max_depth {
                let consumed = self.neighbors.pop_front().expect("front was observed");
                debug_assert_eq!(consumed, update);
                self.depth_capped_neighbors = self.depth_capped_neighbors.saturating_add(1);
                report.depth_capped_neighbors += 1;
                continue;
            }
            match sink.neighbor_update(update) {
                NeighborDelivery::Accepted => {
                    let consumed = self.neighbors.pop_front().expect("front was observed");
                    debug_assert_eq!(consumed, update);
                    report.accepted_neighbors += 1;
                }
                NeighborDelivery::DiscardedNoRule => {
                    let consumed = self.neighbors.pop_front().expect("front was observed");
                    debug_assert_eq!(consumed, update);
                    report.discarded_neighbors += 1;
                }
                NeighborDelivery::NotInvoked => break,
                NeighborDelivery::Indeterminate => {
                    let consumed = self.neighbors.pop_front().expect("front was observed");
                    debug_assert_eq!(consumed, update);
                    self.uncertain_neighbors = self.uncertain_neighbors.saturating_add(1);
                    report.uncertain_neighbors.push(update.target);
                }
            }
        }
        self.carried_over_neighbors = self.neighbors.len();
        let unknown = self.unknown_isolation();
        let isolated = &self.isolated_plans;
        self.dirty_chunks.retain(|chunk| {
            if unknown
                || isolated
                    .values()
                    .any(|plan| plan.footprint.contains_chunk(*chunk))
            {
                return true;
            }
            if sink.mark_chunk_dirty(*chunk) {
                report.accepted_dirty_chunks += 1;
                false
            } else {
                true
            }
        });
        self.dirty_players.retain(|player| {
            if unknown
                || isolated
                    .values()
                    .any(|plan| plan.footprint.contains_player(*player))
            {
                return true;
            }
            if sink.mark_player_dirty(*player) {
                report.accepted_dirty_players += 1;
                false
            } else {
                true
            }
        });
        // Walk the actual ordered hints, retaining each false disposition.
        // Only adjacent committed positions enter one callback; every other
        // hint (including rejected positions) is an observable order barrier.
        let mut pending = std::mem::take(&mut self.packet_hints)
            .into_iter()
            .peekable();
        while let Some(((origin, hint), generation)) = pending.next() {
            match (origin, hint) {
                (
                    PublicationOrigin::Committed,
                    PublishHint::Resync(ResyncHint::PlayerPosition(player)),
                ) => {
                    let mut positions = vec![(player, generation)];
                    while let Some((
                        (
                            PublicationOrigin::Committed,
                            PublishHint::Resync(ResyncHint::PlayerPosition(player)),
                        ),
                        generation,
                    )) = pending.peek()
                    {
                        positions.push((*player, *generation));
                        let _ = pending.next();
                    }
                    let accepted = sink.publish_committed_positions(&positions);
                    // A malformed acceptance vector is an unrecoverable sink
                    // contract violation, never an invitation to replay.
                    assert_eq!(
                        accepted.len(),
                        positions.len(),
                        "movement acceptance count mismatch"
                    );
                    for ((player, generation), accepted) in positions.into_iter().zip(accepted) {
                        if accepted {
                            report.accepted_packets += 1;
                        } else {
                            self.packet_hints.insert(
                                (
                                    PublicationOrigin::Committed,
                                    PublishHint::Resync(ResyncHint::PlayerPosition(player)),
                                ),
                                generation,
                            );
                        }
                    }
                }
                (origin, hint) => {
                    if sink.publish_current(origin, generation, &hint) {
                        report.accepted_packets += 1;
                    } else {
                        self.packet_hints.insert((origin, hint), generation);
                    }
                }
            }
        }
        report
    }
}
