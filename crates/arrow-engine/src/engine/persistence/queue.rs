//! Bounded FIFO ownership and generation-fenced save orchestration.
use super::super::{
    EngineState,
    connections::{AdmissionIds, AdmittedSession},
    ingress::{CursorReturn, return_cursor_before_final_save},
};
use super::dispatch::{drop_snapshot, player_snapshot};
pub(super) use super::queue_index::AUTOSAVE_INTERVAL_TICKS;
use super::queue_index::{
    ArwFailure, ArwFlight, DirtyPlayers, FailedSaves, FlightSaves, IndexedPending,
};
pub(super) use super::queue_payload::{
    FinalAccepted, FinalSaveIntent, LoadCommand, PendingCommand, PendingSave, SaveCommand,
};
use super::queue_payload::{RegionKey, gauge_add, gauge_mul};
use super::{FinalSaveError, FinalSaveFlow, PersistQueueError};
use crate::flow::{CommitExecutor, PostEventHook, PreEventHook};
use crate::persist::{
    ChunkDeltaRecord, PERSIST_SCHEMA_VERSION, PersistCommand, PersistHandle, PersistKey,
    PersistMetrics, WorldDeltaRecord, WorldStorageKey,
};
use crate::state::{entity::EntityStore, player::PlayerStore, shared::StoreError};
use arrow_game::types::{BlockStateId, ChunkPos, ConnGen, LocalPos, PlayerId, SaveGen};
use std::{
    collections::{BTreeMap, BTreeSet},
    mem::size_of,
};
use uuid::Uuid;

/// Coupled ARW saves acknowledged as durable. Failed, pending and accepted
/// but unacknowledged saves are not counted. Payload bytes are the memory the
/// queue held for the whole epoch, not the bytes written to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CheckpointStats {
    pub acknowledged: u64,
    pub total_keys: u64,
    pub peak_keys: u64,
    pub peak_payload_bytes: u64,
}

impl CheckpointStats {
    pub(super) fn record(&mut self, keys: usize, payload_bytes: usize) {
        let keys = keys as u64;
        self.acknowledged = self.acknowledged.saturating_add(1);
        self.total_keys = self.total_keys.saturating_add(keys);
        self.peak_keys = self.peak_keys.max(keys);
        self.peak_payload_bytes = self.peak_payload_bytes.max(payload_bytes as u64);
    }
}

/// Sole orchestration owner of bounded unsent persistence commands and
/// per-key generation metadata. Authoritative gameplay remains in state/.
/// The configured persistence capacity bounds both this retained FIFO and
/// the worker's accepted-command queue.
pub(in crate::engine) struct PersistenceQueue {
    pub(super) handle: PersistHandle,
    pub(super) pending: IndexedPending,
    pub(super) capacity: usize,
    pub(super) world: WorldStorageKey,
    pub(super) chunk_generations: BTreeMap<ChunkPos, SaveGen>,
    pub(super) drop_generation: Option<SaveGen>,
    pub(super) drops_dirty: bool,
    pub(super) dirty_players: DirtyPlayers,
    pub(super) dirty_chunks: BTreeSet<ChunkPos>,
    pub(super) in_flight: FlightSaves,
    pub(super) failed: FailedSaves,
    pub(super) retryable_failures: u64,
    pub(super) prioritized_loads: u8,
    pub(super) shutdown_checkpoint: bool,
    pub(super) latest_admission: BTreeMap<PlayerId, ConnGen>,
    pub(super) final_accepted: BTreeMap<PlayerId, FinalAccepted>,
    pub(super) arw_flight: Option<ArwFlight>,
    pub(super) arw_failed: Option<ArwFailure>,
    pub(super) arw_compaction_failed: Option<RegionKey>,
    pub(super) arw_dirty_regions: BTreeSet<RegionKey>,
    pub(super) latest_tx_id: u64,
    pub(super) arw_final_requested: BTreeMap<PlayerId, ConnGen>,
    pub(super) arw_final_retained: BTreeMap<PlayerId, FinalSaveIntent>,
    pub(super) checkpoint_stats: CheckpointStats,
}

impl PersistenceQueue {
    pub(in crate::engine) fn new(
        handle: PersistHandle,
        world: WorldStorageKey,
        chunk_generations: BTreeMap<ChunkPos, SaveGen>,
        drop_generation: Option<SaveGen>,
        capacity: usize,
    ) -> Self {
        Self {
            handle,
            pending: IndexedPending::default(),
            capacity,
            world,
            chunk_generations,
            drop_generation,
            drops_dirty: false,
            dirty_players: DirtyPlayers::default(),
            dirty_chunks: BTreeSet::new(),
            in_flight: FlightSaves::default(),
            failed: FailedSaves::default(),
            retryable_failures: 0,
            prioritized_loads: 0,
            shutdown_checkpoint: false,
            latest_admission: BTreeMap::new(),
            final_accepted: BTreeMap::new(),
            arw_flight: None,
            arw_failed: None,
            arw_compaction_failed: None,
            arw_dirty_regions: BTreeSet::new(),
            latest_tx_id: 0,
            arw_final_requested: BTreeMap::new(),
            arw_final_retained: BTreeMap::new(),
            checkpoint_stats: CheckpointStats::default(),
        }
    }

    pub(in crate::engine) fn checkpoint_stats(&self) -> CheckpointStats {
        self.checkpoint_stats
    }

    pub fn arw_only(&self) -> bool {
        self.handle.arw_only()
    }

    pub(in crate::engine) fn pending_commands(&self) -> usize {
        self.pending.len()
    }
    pub(crate) fn pending_save_commands(&self) -> usize {
        debug_assert!(self.pending.save_count <= self.pending_commands());
        self.pending.save_count
    }
    pub(in crate::engine) fn metrics(&self) -> PersistMetrics {
        self.handle.metrics()
    }
    pub(crate) fn is_worker_alive(&self) -> bool {
        self.handle.is_worker_alive()
    }
    pub(in crate::engine) fn dirty_key_count(&self) -> usize {
        [
            self.dirty_players.len(),
            self.dirty_chunks.len(),
            usize::from(self.drops_dirty()),
            self.failed.len(),
            self.in_flight.len(),
            self.pending.save_count,
            usize::from(self.arw_flight.is_some()),
            usize::from(self.arw_failed.is_some()),
            usize::from(self.arw_compaction_failed.is_some()),
        ]
        .into_iter()
        .fold(0, gauge_add)
    }

    /// O(1) logical unsaved payload: actual pending saves, accepted saves
    /// until observed completion, retry snapshots, and dirty key metadata.
    /// Does not measure allocator slack/node headers, worker RSS, worker
    /// serialization buffers, or live data not yet captured into a save.
    /// usize::MAX means invalid measurement (an invariant fault was logged).
    pub(in crate::engine) fn retained_unsaved_bytes(&self) -> usize {
        [
            self.pending.payload_bytes,
            self.in_flight.payload_bytes,
            self.failed.payload_bytes,
            self.arw_flight.as_ref().map_or(0, ArwFlight::payload_bytes),
            self.arw_failed
                .as_ref()
                .map_or(0, ArwFailure::payload_bytes),
            gauge_mul(
                self.dirty_players.len(),
                size_of::<PlayerId>() + size_of::<ConnGen>(),
            ),
            gauge_mul(self.dirty_chunks.len(), size_of::<ChunkPos>()),
            gauge_mul(usize::from(self.drops_dirty()), size_of::<bool>()),
        ]
        .into_iter()
        .fold(0, gauge_add)
    }

    pub(in crate::engine) fn retryable_failures(&self) -> u64 {
        self.retryable_failures
    }

    pub(in crate::engine) fn has_unsettled_player_save(&self, uuid: Uuid) -> bool {
        let key = PersistKey::Player(uuid);
        self.in_flight.contains_key(&key)
            || self.failed.contains_key(&key)
            || self.pending.has_save(&key)
            || self
                .arw_flight
                .as_ref()
                .is_some_and(|flight| flight.contains_key(&key))
            || self
                .arw_failed
                .as_ref()
                .is_some_and(|failure| failure.contains_key(&key))
    }

    // Replace only an unsent ordinary snapshot after every same-key fence.
    pub(super) fn can_queue_save(&self, key: &PersistKey) -> bool {
        (self.pending.len() < self.capacity && self.pending.next_token().is_some())
            || self.pending.replaceable(key).is_some()
    }

    pub(super) fn push_save(&mut self, pending: PendingSave) -> Result<(), PersistQueueError> {
        let (key, generation) = pending
            .command
            .single_info()
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        if let Some((token, previous)) = self.pending.replaceable(&key) {
            if previous <= generation {
                self.pending.replace_save(token, pending)?;
            }
        } else {
            debug_assert!(self.pending.len() < self.capacity);
            let token = self
                .pending
                .next_token()
                .ok_or(PersistQueueError::GenerationExhausted)?;
            self.pending.append(token, PendingCommand::Save(pending));
        }
        Ok(())
    }

    /// Accept an already-owned command into the FIFO, or return exactly that
    /// command to the caller when backpressured. No input is silently lost.
    pub(in crate::engine) fn enqueue(
        &mut self,
        command: PersistCommand,
    ) -> Result<(), Box<PersistCommand>> {
        let Some(token) = self
            .pending
            .next_token()
            .filter(|_| self.pending.len() < self.capacity)
        else {
            return Err(Box::new(command));
        };
        match &command {
            // Coupled checkpoints are minted only by the whole-epoch
            // snapshot owner; callers cannot bypass dirty/cursor fencing.
            PersistCommand::CompactRegionWal { .. } if self.arw_only() => {}
            PersistCommand::SaveCoupled { .. } | PersistCommand::CompactRegionWal { .. } => {
                return Err(Box::new(command));
            }
            PersistCommand::Load(PersistKey::Chunk { .. }) if self.arw_only() => {
                return Err(Box::new(command));
            }
            PersistCommand::SavePlayer(_) | PersistCommand::SaveWorld { .. } if self.arw_only() => {
                return Err(Box::new(command));
            }
            _ => {}
        }
        self.pending
            .append(token, PendingCommand::from_wire(command, Vec::new(), 0));
        Ok(())
    }

    /// R319: periodic saves defer while a cursor item is present; the actual
    /// dirty marker and SaveGen remain unchanged for the next safe save.
    pub(in crate::engine) fn queue_periodic_player_save(
        &mut self,
        players: &mut PlayerStore,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<bool, PersistQueueError> {
        if self.arw_only() {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        let current = players
            .get(player)
            .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
        if current.conn_gen() != generation {
            return Err(PersistQueueError::Store(StoreError::StaleConnection));
        }
        if current.cursor_item().is_some()
            || !self.can_queue_save(&PersistKey::Player(current.uuid()))
        {
            return Ok(false);
        }
        let snapshot = player_snapshot(players, player, generation)?;
        self.push_save(PendingSave::new(SaveCommand::Player {
            record: snapshot,
            final_save: None,
        }))?;
        Ok(true)
    }

    /// R323: record a real new current admission only after successful
    /// lifecycle admission. Older acceptance metadata cannot be handed to
    /// a newer connection generation, even if the old FIFO submits later.
    pub(in crate::engine) fn note_admission(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<(), PersistQueueError> {
        if self
            .latest_admission
            .get(&player)
            .is_some_and(|&old| generation <= old)
        {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        self.latest_admission.insert(player, generation);
        self.final_accepted.remove(&player);
        self.arw_final_retained.remove(&player);
        self.arw_final_requested.remove(&player);
        Ok(())
    }

    /// R323 option B for the actual PostCommitSink dirty-player path.
    /// Live ownership always snapshots the current generation. A missing
    /// owner alone is never success; only the matching latest final record's
    /// actual worker-queue acceptance may consume the retired dirty mark.
    pub(in crate::engine) fn mark_player_dirty(
        &mut self,
        players: &mut PlayerStore,
        player: PlayerId,
    ) -> Result<bool, PersistQueueError> {
        if let Some(current) = players.get(player) {
            let generation = current.conn_gen();
            if self.latest_admission.get(&player) != Some(&generation) {
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
            self.arw_final_retained.remove(&player);
            self.dirty_players.insert(player, generation);
            return Ok(true);
        }
        let Some(FinalAccepted(evidence)) = self.final_accepted.get(&player) else {
            return Ok(false);
        };
        if self.latest_admission.get(&player) != Some(&evidence.generation) {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        tracing::debug!(
            ?player,
            generation = ?evidence.generation,
            save_gen = ?evidence.save_gen,
            "retired player dirty mark matched accepted final persistence command"
        );
        self.final_accepted.remove(&player);
        Ok(true)
    }

    /// R319: on disconnect or shutdown, execute the actual lossless cursor
    /// return transaction before capturing the final durable record. A full
    /// backlog defers before mutation, and a rejection/uncertain receipt
    /// prevents both snapshot and lifecycle removal.
    pub(in crate::engine) fn queue_final_player_save<H: PreEventHook + PostEventHook>(
        &mut self,
        state: &mut EngineState,
        session: &AdmittedSession,
        flow: &mut FinalSaveFlow<'_, H>,
    ) -> Result<bool, FinalSaveError> {
        if flow.dispatcher.is_player_isolated(session.player)
            || (!self.arw_only() && !self.can_queue_save(&PersistKey::Player(session.uuid)))
        {
            return Ok(false);
        }
        let current = state
            .players
            .get(session.player)
            .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
        if current.conn_gen() != session.generation || current.uuid() != session.uuid {
            return Err(PersistQueueError::Store(StoreError::StaleConnection).into());
        }
        if self.latest_admission.get(&session.player) != Some(&session.generation) {
            return Err(PersistQueueError::FinalSaveFenceMismatch.into());
        }
        if self.arw_only()
            && current.cursor_item().is_none()
            && self
                .arw_final_retained
                .get(&session.player)
                .is_some_and(|intent| {
                    intent.generation == session.generation
                        && intent.uuid == session.uuid
                        && intent.save_gen == current.save_gen()
                })
        {
            // An unrelated outstanding receipt may delay retirement but
            // must not re-dirty this already retained, unchanged final owner.
            // A real later dirty-player receipt invalidates the intent above.
            if self.arw_compaction_failed.is_some()
                || self.arw_failed.as_ref().is_some_and(|failed| {
                    matches!(failed.phase, super::queue_index::RecoveryPhase::Permanent)
                })
                || flow.dispatcher.pending_nonisolated_dirty() != 0
                || flow.dispatcher.pending_packet_hints() != 0
                || !flow.dispatcher.isolated_transactions().is_empty()
                || flow.dispatcher.reservation_faults() != 0
            {
                return Ok(false);
            }
            self.arw_final_retained.remove(&session.player);
            self.arw_final_requested.remove(&session.player);
            return Ok(true);
        }
        if current.save_gen().0 == u64::MAX {
            return Err(PersistQueueError::GenerationExhausted.into());
        }

        let returned = {
            let mut executor = CommitExecutor::new_with_official(
                &mut state.world,
                &mut state.players,
                &mut state.entities,
                &mut state.shared,
                flow.dispatcher,
                flow.official,
            );
            return_cursor_before_final_save(
                &mut executor,
                flow.official,
                session.player,
                session.generation,
                flow.rng,
                flow.hooks,
            )?
        };
        if matches!(
            returned,
            CursorReturn::Returned {
                spawned_drops: true
            }
        ) {
            // Actual committed overflow is now authoritative world state.
            // Keep its world save dirty until a real drop snapshot is queued.
            self.drops_dirty = true;
        }
        if self.arw_only() {
            // Do not transfer a final owner before the cursor-return receipt
            // joins the same complete dirty epoch in flush_periodic.
            self.arw_final_retained.remove(&session.player);
            self.arw_final_requested
                .insert(session.player, session.generation);
            self.dirty_players
                .insert(session.player, session.generation);
            return Ok(false);
        }
        let snapshot = player_snapshot(&mut state.players, session.player, session.generation)?;
        let intent = FinalSaveIntent {
            player: session.player,
            generation: session.generation,
            uuid: snapshot.uuid,
            save_gen: snapshot.save_gen,
        };
        self.push_save(PendingSave::new(SaveCommand::Player {
            record: snapshot,
            final_save: Some(intent),
        }))?;
        self.dirty_players.remove(session.player);
        // Only the bounded retained FIFO has accepted this final snapshot.
        // R323 final evidence is not recorded until flush_pending really
        // submits this exact owned record to the persistence worker.
        Ok(true)
    }

    /// The supplied map is the actual cumulative WorldState overlay selected
    /// by the dirty dispatcher, not a full chunk rescan or calculated fake.
    /// False leaves the upstream dirty marker live for a later retry.
    pub(in crate::engine) fn queue_chunk_delta(
        &mut self,
        chunk: ChunkPos,
        blocks: &BTreeMap<LocalPos, BlockStateId>,
    ) -> Result<bool, PersistQueueError> {
        if self.arw_only() {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        let key = PersistKey::Chunk {
            world: self.world.clone(),
            chunk,
        };
        if !self.can_queue_save(&key) {
            return Ok(false);
        }
        if blocks.is_empty() {
            return Err(PersistQueueError::MissingChunkOverlay(chunk));
        }
        let generation = next_generation(self.chunk_generations.get(&chunk).copied())?;
        self.push_save(PendingSave::new(SaveCommand::World {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Chunk(ChunkDeltaRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                chunk,
                save_gen: generation,
                blocks: blocks.clone(),
            }),
        }))?;
        self.chunk_generations.insert(chunk, generation);
        Ok(true)
    }

    /// The actual committed drop owner/receipt path marks the aggregate dirty.
    pub(in crate::engine) fn mark_drops_dirty(&mut self) {
        self.drops_dirty = true;
    }

    pub(in crate::engine) fn drops_dirty(&self) -> bool {
        self.drops_dirty
    }

    /// The actual full ground-item snapshot (including a legitimate empty set)
    /// fences previous saves. Do not silently discard owner affinity or signed
    /// infinite age which the frozen schema cannot round-trip.
    pub(in crate::engine) fn queue_drop_save(
        &mut self,
        entities: &EntityStore,
        ids: &AdmissionIds,
    ) -> Result<bool, PersistQueueError> {
        if self.arw_only() {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        if !self.can_queue_save(&PersistKey::Drops {
            world: self.world.clone(),
        }) {
            return Ok(false);
        }
        let generation = next_generation(self.drop_generation)?;
        let snapshot = drop_snapshot(entities, ids, generation)?;
        self.push_save(PendingSave::new(SaveCommand::World {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Drops(snapshot),
        }))?;
        self.drop_generation = Some(generation);
        self.drops_dirty = false;
        Ok(true)
    }

    pub(in crate::engine) fn mark_chunk_dirty(&mut self, chunk: ChunkPos) {
        self.dirty_chunks.insert(chunk);
    }
}

pub(super) fn next_generation(current: Option<SaveGen>) -> Result<SaveGen, PersistQueueError> {
    current
        .map_or(0, |generation| generation.0)
        .checked_add(1)
        .map(SaveGen)
        .ok_or(PersistQueueError::GenerationExhausted)
}
