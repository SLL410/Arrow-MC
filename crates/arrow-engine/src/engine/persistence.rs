//! Persistence completion handling. Disk I/O remains in the persist worker.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{BlockStateId, ChunkPos, ConnGen, DeterministicRng, EntityKey, LocalPos, PlayerId, SaveGen};
use thiserror::Error;
use uuid::Uuid;

use crate::persist::{
    ChunkDeltaRecord, DropSaveRecord, PersistCommand, PersistError, PersistEvent,
    PersistHandle, PersistKey, PersistMetrics, PersistRecord, PersistedDrop, ShutdownReport,
    PlayerSaveRecord, SavedEffect, SubmitError, WorldDeltaRecord, WorldStorageKey,
    PERSIST_SCHEMA_VERSION,
};

use crate::flow::{CommitExecutor, PostCommitDispatcher, PostEventHook, PreEventHook};
use crate::official::OfficialData;
use crate::state::entity::EntityStore;
use crate::state::player::PlayerStore;
use crate::state::shared::StoreError;

use super::connections::{AdmissionIds, AdmittedSession};
use super::ingress::{return_cursor_before_final_save, CursorReturn, CursorReturnError};
use super::startup::StartupError;
use super::EngineState;

/// This is the existing accepted-command/completion boundary, not an
/// invented persistence API. It runs at startup only, before live ticks.
pub(super) async fn load_startup_drops(
    persist: &mut PersistHandle,
    world: &WorldStorageKey,
    timeout: Duration,
) -> Result<Option<DropSaveRecord>, StartupError> {
    let expected = PersistKey::Drops {
        world: world.clone(),
    };
    persist.try_submit(PersistCommand::Load(expected.clone()))?;
    tokio::time::timeout(timeout, async {
        loop {
            match persist.poll_event()? {
                Some(PersistEvent::Loaded { key, record }) if key == expected => {
                    return match record {
                        Some(PersistRecord::Drops(record)) => Ok(Some(record)),
                        None => Ok(None),
                        _ => Err(StartupError::UnexpectedRestoreEvent),
                    };
                }
                Some(PersistEvent::Failed { error, .. }) => return Err(error.into()),
                Some(_) => return Err(StartupError::UnexpectedRestoreEvent),
                None => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        }
    })
    .await
    .map_err(|_| StartupError::RestoreTimeout)?
}

#[derive(Debug, Error)]
pub(super) enum PersistQueueError {
    #[error(transparent)]
    Persist(#[from] PersistError),
    #[error("state owner save snapshot: {0:?}")]
    Store(StoreError),
    #[error("pending persistence command queue closed")]
    Closed,
    #[error("save generation exhausted")]
    GenerationExhausted,
    #[error("final-save generation fence or owned record mismatch")]
    FinalSaveFenceMismatch,
    #[error("dirty chunk {0:?} has no cumulative block overlay")]
    MissingChunkOverlay(ChunkPos),
    #[error("player {0:?} has a cursor item not representable by persistence v1")]
    UnrepresentableCursor(PlayerId),
    #[error("drop {0:?} has an unresolved owner or noncanonical age")]
    UnrepresentableDrop(EntityKey),
}

#[derive(Debug, Error)]
pub(super) enum FinalSaveError {
    #[error(transparent)]
    CursorReturn(#[from] CursorReturnError),
    #[error(transparent)]
    Snapshot(#[from] PersistQueueError),
}

/// Temporary actual transaction-owner borrows for a disconnected or
/// shutting-down session's final save; no state or receipt is duplicated.
pub(super) struct FinalSaveFlow<'a, H> {
    pub(super) official: &'a OfficialData,
    pub(super) dispatcher: &'a mut PostCommitDispatcher,
    pub(super) rng: &'a mut DeterministicRng,
    pub(super) hooks: &'a mut H,
}

/// Metadata for the exact queued final-owned player record, not acceptance
/// evidence yet. The SaveGen and UUID must match the submitted record.
#[derive(Clone, Copy)]
struct FinalSaveIntent {
    player: PlayerId,
    generation: ConnGen,
    uuid: Uuid,
    save_gen: SaveGen,
}

const AUTOSAVE_INTERVAL_TICKS: u64 = 100;
const MAX_SAVE_ATTEMPTS: u8 = 3;

struct PendingCommand {
    command: PersistCommand,
    final_save: Option<FinalSaveIntent>,
    attempts: u8,
}

impl PendingCommand {
    fn ordinary(command: PersistCommand) -> Self {
        Self { command, final_save: None, attempts: 0 }
    }
}

/// This wrapper is created only after the actual worker queue accepts the
/// exact final record. It is not a durable-write acknowledgement.
struct FinalAccepted(FinalSaveIntent);

/// Sole orchestration owner of bounded unsent persistence commands and
/// per-key generation metadata. Authoritative gameplay remains in state/.
/// The configured persistence capacity bounds both this retained FIFO and
/// the worker's accepted-command queue.
pub(super) struct PersistenceQueue {
    handle: PersistHandle,
    pending: VecDeque<PendingCommand>,
    capacity: usize,
    world: WorldStorageKey,
    chunk_generations: BTreeMap<ChunkPos, SaveGen>,
    drop_generation: Option<SaveGen>,
    drops_dirty: bool,
    dirty_players: BTreeMap<PlayerId, ConnGen>,
    dirty_chunks: BTreeSet<ChunkPos>,
    in_flight: BTreeMap<PersistKey, (SaveGen, u8)>,
    failed: BTreeMap<PersistKey, PendingCommand>,
    retryable_failures: u64,
    shutdown_checkpoint: bool,
    latest_admission: BTreeMap<PlayerId, ConnGen>,
    final_accepted: BTreeMap<PlayerId, FinalAccepted>,
}

impl PersistenceQueue {
    pub(super) fn new(
        handle: PersistHandle,
        world: WorldStorageKey,
        chunk_generations: BTreeMap<ChunkPos, SaveGen>,
        drop_generation: Option<SaveGen>,
        capacity: usize,
    ) -> Self {
        Self {
            handle,
            pending: VecDeque::new(),
            capacity,
            world,
            chunk_generations,
            drop_generation,
            drops_dirty: false,
            dirty_players: BTreeMap::new(),
            dirty_chunks: BTreeSet::new(),
            in_flight: BTreeMap::new(),
            failed: BTreeMap::new(),
            retryable_failures: 0,
            shutdown_checkpoint: false,
            latest_admission: BTreeMap::new(),
            final_accepted: BTreeMap::new(),
        }
    }

    pub(super) fn pending_commands(&self) -> usize {
        self.pending.len()
    }

    pub(super) fn metrics(&self) -> PersistMetrics {
        self.handle.metrics()
    }

    pub(super) fn dirty_key_count(&self) -> usize {
        self.dirty_players.len() + self.dirty_chunks.len()
            + usize::from(self.drops_dirty()) + self.failed.len() + self.in_flight.len()
            + self.pending.iter().filter(|item| save_info(&item.command).is_some()).count()
    }

    pub(super) fn retryable_failures(&self) -> u64 { self.retryable_failures }

    pub(super) fn has_unsettled_player_save(&self, uuid: Uuid) -> bool {
        let key = PersistKey::Player(uuid);
        self.in_flight.contains_key(&key) || self.failed.contains_key(&key)
            || self.pending.iter().any(|item| save_info(&item.command).is_some_and(|(k, _)| k == key))
    }

    // Replace only an unsent ordinary snapshot of the same key, and never
    // pass a load or final-save fence for that key.
    fn replaceable(&self, key: &PersistKey) -> Option<usize> {
        for (index, item) in self.pending.iter().enumerate().rev() {
            if command_key(&item.command) == *key {
                return (item.final_save.is_none() && save_info(&item.command).is_some()).then_some(index);
            }
        }
        None
    }

    fn can_queue_save(&self, key: &PersistKey) -> bool {
        self.pending.len() < self.capacity || self.replaceable(key).is_some()
    }

    fn push_save(&mut self, pending: PendingCommand) {
        let (key, generation) = save_info(&pending.command).expect("save command");
        if let Some(index) = self.replaceable(&key) {
            let prior = &self.pending[index];
            let (_, previous) = save_info(&prior.command).expect("replaceable save");
            if previous <= generation { self.pending[index] = pending; }
        } else {
            debug_assert!(self.pending.len() < self.capacity);
            self.pending.push_back(pending);
        }
    }

    /// Accept an already-owned command into the FIFO, or return exactly that
    /// command to the caller when backpressured. No input is silently lost.
    pub(super) fn enqueue(&mut self, command: PersistCommand) -> Result<(), Box<PersistCommand>> {
        if self.pending.len() >= self.capacity {
            Err(Box::new(command))
        } else {
            self.pending.push_back(PendingCommand::ordinary(command));
            Ok(())
        }
    }

    /// R319: periodic saves defer while a cursor item is present; the actual
    /// dirty marker and SaveGen remain unchanged for the next safe save.
    pub(super) fn queue_periodic_player_save(
        &mut self,
        players: &mut PlayerStore,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<bool, PersistQueueError> {
        let current = players
            .get(player)
            .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
        if current.conn_gen() != generation {
            return Err(PersistQueueError::Store(StoreError::StaleConnection));
        }
        if current.cursor_item().is_some() || !self.can_queue_save(&PersistKey::Player(current.uuid())) {
            return Ok(false);
        }
        let snapshot = Self::player_snapshot(players, player, generation)?;
        self.push_save(PendingCommand::ordinary(PersistCommand::SavePlayer(snapshot)));
        Ok(true)
    }

    /// R323: record a real new current admission only after successful
    /// lifecycle admission. Older acceptance metadata cannot be handed to
    /// a newer connection generation, even if the old FIFO submits later.
    pub(super) fn note_admission(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<(), PersistQueueError> {
        if self.latest_admission.get(&player).is_some_and(|&old| generation <= old) {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        self.latest_admission.insert(player, generation);
        self.final_accepted.remove(&player);
        Ok(())
    }

    /// R323 option B for the actual PostCommitSink dirty-player path.
    /// Live ownership always snapshots the current generation. A missing
    /// owner alone is never success; only the matching latest final record's
    /// actual worker-queue acceptance may consume the retired dirty mark.
    pub(super) fn mark_player_dirty(
        &mut self,
        players: &mut PlayerStore,
        player: PlayerId,
    ) -> Result<bool, PersistQueueError> {
        if let Some(current) = players.get(player) {
            let generation = current.conn_gen();
            if self.latest_admission.get(&player) != Some(&generation) {
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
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
    pub(super) fn queue_final_player_save<H: PreEventHook + PostEventHook>(
        &mut self,
        state: &mut EngineState,
        session: &AdmittedSession,
        flow: &mut FinalSaveFlow<'_, H>,
    ) -> Result<bool, FinalSaveError> {
        if flow.dispatcher.is_player_isolated(session.player)
            || !self.can_queue_save(&PersistKey::Player(session.uuid))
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
        if current.save_gen().0 == u64::MAX {
            return Err(PersistQueueError::GenerationExhausted.into());
        }

        let returned = {
            let mut executor = CommitExecutor::new(
                &mut state.world,
                &mut state.players,
                &mut state.entities,
                &mut state.shared,
                flow.dispatcher,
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
        if matches!(returned, CursorReturn::Returned { spawned_drops: true }) {
            // Actual committed overflow is now authoritative world state.
            // Keep its world save dirty until a real drop snapshot is queued.
            self.drops_dirty = true;
        }
        let snapshot = Self::player_snapshot(
            &mut state.players,
            session.player,
            session.generation,
        )?;
        let intent = FinalSaveIntent {
            player: session.player,
            generation: session.generation,
            uuid: snapshot.uuid,
            save_gen: snapshot.save_gen,
        };
        self.push_save(PendingCommand {
            command: PersistCommand::SavePlayer(snapshot),
            final_save: Some(intent),
            attempts: 0,
        });
        self.dirty_players.remove(&session.player);
        // Only the bounded retained FIFO has accepted this final snapshot.
        // R323 final evidence is not recorded until flush_pending really
        // submits this exact owned record to the persistence worker.
        Ok(true)
    }

    /// Snapshot every frozen v1 field from the actual current owner.
    /// Unknown item component bytes are retained via the actual ItemStack clone.
    /// The caller checked bounded queue space before issuing this SaveGen.
    fn player_snapshot(
        players: &mut PlayerStore,
        player: PlayerId,
        generation: ConnGen,
    ) -> Result<PlayerSaveRecord, PersistQueueError> {
        let current = players
            .get(player)
            .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
        if current.conn_gen() != generation {
            return Err(PersistQueueError::Store(StoreError::StaleConnection));
        }
        if current.cursor_item().is_some() {
            return Err(PersistQueueError::UnrepresentableCursor(player));
        }
        let inventory = current.inventory();
        let slots = (0..=40)
            .filter_map(|index| inventory.slot(SlotIndex(index)).map(|item| (index, item.clone())))
            .collect();
        let effects = current
            .effects()
            .iter()
            .map(|effect| SavedEffect {
                effect: effect.effect,
                amplifier: effect.amplifier,
                remaining_ticks: effect.remaining_ticks,
            })
            .collect();
        let mut snapshot = PlayerSaveRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            uuid: current.uuid(),
            save_gen: current.save_gen(),
            pos: current.position(),
            rot: current.rotation(),
            gamemode: current.mode(),
            allow_flight: current.allow_flight(),
            flying: current.flying(),
            held_slot: inventory.held_slot().0,
            slots,
            effects,
        };
        snapshot.save_gen = players
            .next_save_gen(player, generation)
            .map_err(PersistQueueError::Store)?;
        Ok(snapshot)
    }

    /// The supplied map is the actual cumulative WorldState overlay selected
    /// by the dirty dispatcher, not a full chunk rescan or calculated fake.
    /// False leaves the upstream dirty marker live for a later retry.
    pub(super) fn queue_chunk_delta(
        &mut self,
        chunk: ChunkPos,
        blocks: BTreeMap<LocalPos, BlockStateId>,
    ) -> Result<bool, PersistQueueError> {
        let key = PersistKey::Chunk { world: self.world.clone(), chunk };
        if !self.can_queue_save(&key) { return Ok(false); }
        if blocks.is_empty() {
            return Err(PersistQueueError::MissingChunkOverlay(chunk));
        }
        let generation = next_generation(self.chunk_generations.get(&chunk).copied())?;
        self.push_save(PendingCommand::ordinary(PersistCommand::SaveWorld {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Chunk(ChunkDeltaRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                chunk,
                save_gen: generation,
                blocks,
            }),
        }));
        self.chunk_generations.insert(chunk, generation);
        Ok(true)
    }

    /// The actual committed drop owner/receipt path marks the aggregate dirty.
    pub(super) fn mark_drops_dirty(&mut self) {
        self.drops_dirty = true;
    }

    pub(super) fn drops_dirty(&self) -> bool {
        self.drops_dirty
    }

    /// The actual full ground-item snapshot (including a legitimate empty set)
    /// fences previous saves. Do not silently discard owner affinity or signed
    /// infinite age which the frozen schema cannot round-trip.
    pub(super) fn queue_drop_save(
        &mut self,
        entities: &EntityStore,
        ids: &AdmissionIds,
    ) -> Result<bool, PersistQueueError> {
        if !self.can_queue_save(&PersistKey::Drops { world: self.world.clone() }) { return Ok(false); }
        let mut drops = Vec::with_capacity(entities.len());
        for record in entities.iter() {
            let pickup_owner = record.pickup_owner.map(|player| {
                ids.uuid_of(player).ok_or(PersistQueueError::UnrepresentableDrop(record.key))
            }).transpose()?;
            let (infinite_age, age_ticks) = match record.age_ticks {
                -32768 => (true, 0),
                age @ 0..=6000 => (false, u32::try_from(age)
                    .map_err(|_| PersistQueueError::UnrepresentableDrop(record.key))?),
                _ => return Err(PersistQueueError::UnrepresentableDrop(record.key)),
            };
            drops.push(PersistedDrop {
                entity: record.key,
                pos: record.pos,
                velocity: record.velocity,
                item: record.stack.clone(),
                age_ticks,
                infinite_age,
                pickup_owner,
                pickup_delay_ticks: u32::from(record.pickup_delay_ticks),
            });
        }
        let generation = next_generation(self.drop_generation)?;
        self.push_save(PendingCommand::ordinary(PersistCommand::SaveWorld {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Drops(DropSaveRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                save_gen: generation,
                drops,
            }),
        }));
        self.drop_generation = Some(generation);
        self.drops_dirty = false;
        Ok(true)
    }

    pub(super) fn mark_chunk_dirty(&mut self, chunk: ChunkPos) {
        self.dirty_chunks.insert(chunk);
    }

    /// A regular tick flushes only already-owned commands (including loads
    /// and final disconnect saves). Snapshot dirty keys at actual cadence.
    pub(super) fn flush_periodic(
        &mut self, state: &mut EngineState, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher,
        tick: u64, shutdown: bool,
    ) -> Result<(), PersistQueueError> {
        self.flush_pending(ids, dispatcher)?;
        if !shutdown && !tick.is_multiple_of(AUTOSAVE_INTERVAL_TICKS) { return Ok(()); }
        if !shutdown || !self.shutdown_checkpoint {
            self.drops_dirty |= !state.entities.is_empty();
            self.shutdown_checkpoint |= shutdown;
        }
        // New current snapshots supersede older failed ordinary writes;
        // a disconnected owner's exact failed snapshot remains retryable.
        let players = if shutdown { BTreeMap::new() } else { self.dirty_players.clone() };
        for (player, generation) in players {
            if dispatcher.is_player_isolated(player) { continue; }
            if state.players.get(player).is_none() { continue; }
            if self.queue_periodic_player_save(&mut state.players, player, generation)? {
                self.dirty_players.remove(&player);
            }
        }
        // Only terrain dirty keys trigger an overlay copy, never drop-only
        // ticks or a periodic checkpoint of moving/ticking ground items.
        if self.dirty_chunks.iter().any(|&chunk| !dispatcher.is_chunk_isolated(chunk)) {
            let overlays = state.world.dirty_chunk_deltas();
            let keys: BTreeSet<_> = overlays.iter().map(|(chunk, _)| *chunk).collect();
            if let Some(&missing) = self.dirty_chunks.iter().find(|&&chunk|
                !dispatcher.is_chunk_isolated(chunk) && !keys.contains(&chunk))
            {
                return Err(PersistQueueError::MissingChunkOverlay(missing));
            }
            for (chunk, blocks) in overlays {
                if self.dirty_chunks.contains(&chunk) && !dispatcher.is_chunk_isolated(chunk)
                    && self.queue_chunk_delta(chunk, blocks)?
                {
                    self.dirty_chunks.remove(&chunk);
                }
            }
        }
        if self.drops_dirty && !dispatcher.has_isolated_entities() {
            self.queue_drop_save(&state.entities, ids)?;
        }

        // Retry bounded exact owned generations. No sleep/disk access on a
        // tick, and no requeue of a superseded generation ahead of a newer one.
        let keys: Vec<_> = self.failed.keys().cloned().collect();
        for key in keys {
            if key_is_isolated(&key, ids, dispatcher) || !self.can_queue_save(&key)
                || self.in_flight.contains_key(&key)
                || self.pending.iter().any(|item| command_key(&item.command) == key)
            { continue; }
            if self.failed[&key].attempts >= MAX_SAVE_ATTEMPTS { continue; }
            let retry = self.failed.remove(&key).expect("observed failed save");
            self.push_save(retry);
        }
        self.flush_pending(ids, dispatcher)?;
        Ok(())
    }

    pub(super) fn observe_save_completion(&mut self, event: &PersistEvent) -> Result<bool, PersistQueueError> {
        let (key, generation) = match event {
            PersistEvent::Saved { key, generation } | PersistEvent::Stale { key, generation, .. } => (key.clone(), *generation),
            PersistEvent::Failed { command, .. } => match save_info(command) {
                Some(info) => info, None => return Ok(false),
            },
            PersistEvent::Loaded { .. } => return Ok(false),
        };
        let (expected, attempts) = self.in_flight.remove(&key)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        if expected != generation { return Err(PersistQueueError::FinalSaveFenceMismatch); }
        if let PersistEvent::Failed { command, error } = event {
            // The worker owns and returns the exact failed snapshot. Preserve
            // it even when no live player remains after a final disconnect.
            let retryable = matches!(error, PersistError::Io { .. });
            if retryable { self.retryable_failures = self.retryable_failures.saturating_add(1); }
            let mut pending = PendingCommand::ordinary(clone_save(command).expect("save completion"));
            pending.attempts = if retryable { attempts.saturating_add(1) } else { MAX_SAVE_ATTEMPTS };
            self.failed.insert(key, pending);
        } else if self.failed.get(&key).is_some_and(|item|
            save_info(&item.command).is_some_and(|(_, old)| old <= generation))
        {
            self.failed.remove(&key);
        }
        Ok(true)
    }

    pub(super) fn has_nonisolated_work(&self, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher) -> bool {
        self.pending.iter().any(|item| !key_is_isolated(&command_key(&item.command), ids, dispatcher))
            || !self.in_flight.is_empty() || self.handle.metrics().pending_commands != 0
            || self.dirty_players.keys().any(|&player| !dispatcher.is_player_isolated(player))
            || self.dirty_chunks.iter().any(|&chunk| !dispatcher.is_chunk_isolated(chunk))
            || (self.drops_dirty && !dispatcher.has_isolated_entities())
            || self.failed.iter().any(|(key, item)| item.attempts < MAX_SAVE_ATTEMPTS
                && !key_is_isolated(key, ids, dispatcher))
    }

    /// Nonblocking dispatch. The exact first unsent Full or Closed command
    /// stays at the front; nothing later can overtake it.
    fn flush_pending(&mut self, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher) -> Result<usize, PersistQueueError> {
        let mut accepted = 0;
        let mut blocked = BTreeSet::new();
        for _ in 0..self.pending.len() {
            let pending = self.pending.pop_front().expect("bounded pending pass");
            let key = command_key(&pending.command);
            let already_owned = self.failed.contains_key(&key);
            let save_capacity_exhausted = save_info(&pending.command).is_some()
                && !already_owned && self.failed.len() + self.in_flight.len() >= self.capacity;
            if blocked.contains(&key) || self.in_flight.contains_key(&key)
                || save_capacity_exhausted || key_is_isolated(&key, ids, dispatcher)
            {
                blocked.insert(key);
                self.pending.push_back(pending);
                continue;
            }
            if let Some(intent) = pending.final_save {
                if !matches!(&pending.command, PersistCommand::SavePlayer(record)
                    if record.uuid == intent.uuid && record.save_gen == intent.save_gen)
                {
                    self.pending.push_front(pending);
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                if self.latest_admission.get(&intent.player).is_none_or(|&latest| latest < intent.generation) {
                    self.pending.push_front(pending);
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
            }
            let info = save_info(&pending.command);
            let PendingCommand { command, final_save, attempts } = pending;
            match self.handle.try_submit(command) {
                Ok(()) => {
                    accepted += 1;
                    if let Some((key, generation)) = info {
                        self.in_flight.insert(key, (generation, attempts));
                    }
                    // Only actual try_submit Ok for this exact owned
                    // PlayerSaveRecord may create accepted evidence.
                    // A newer admission invalidates the older generation.
                    if let Some(intent) = final_save
                        && self.latest_admission.get(&intent.player) == Some(&intent.generation)
                    {
                        self.final_accepted.insert(intent.player, FinalAccepted(intent));
                    }
                }
                Err(SubmitError::Full(command)) => {
                    self.pending.push_front(PendingCommand { command: *command, final_save, attempts });
                    break;
                }
                Err(SubmitError::Closed(command)) => {
                    self.pending.push_front(PendingCommand { command: *command, final_save, attempts });
                    return Err(PersistQueueError::Closed);
                }
            }
        }
        Ok(accepted)
    }

    /// Only the tick owner polls actual completed commands. The caller must
    /// route loads (including failures) and retain/report actual save failures.
    pub(super) fn shutdown_and_drain(&mut self, timeout: Duration) -> Result<ShutdownReport, PersistQueueError> {
        // The engine has already drained all non-isolated commands. Retained
        // isolated snapshots are never submitted here and prevent a clean
        // engine stop report, but accepted safe commands still drain.
        self.handle.shutdown_and_drain(timeout).map_err(Into::into)
    }

    pub(super) fn poll_event(&mut self) -> Result<Option<PersistEvent>, PersistQueueError> {
        self.handle.poll_event().map_err(Into::into)
    }
}

fn save_info(command: &PersistCommand) -> Option<(PersistKey, SaveGen)> {
    match command {
        PersistCommand::SavePlayer(record) => Some((PersistKey::Player(record.uuid), record.save_gen)),
        PersistCommand::SaveWorld { world, delta: WorldDeltaRecord::Chunk(record) } =>
            Some((PersistKey::Chunk { world: world.clone(), chunk: record.chunk }, record.save_gen)),
        PersistCommand::SaveWorld { world, delta: WorldDeltaRecord::Drops(record) } =>
            Some((PersistKey::Drops { world: world.clone() }, record.save_gen)),
        PersistCommand::Load(_) => None,
    }
}

fn command_key(command: &PersistCommand) -> PersistKey {
    match command {
        PersistCommand::Load(key) => key.clone(),
        _ => save_info(command).expect("save command key").0,
    }
}

fn clone_save(command: &PersistCommand) -> Option<PersistCommand> {
    match command {
        PersistCommand::SavePlayer(record) => Some(PersistCommand::SavePlayer(record.clone())),
        PersistCommand::SaveWorld { world, delta } => Some(PersistCommand::SaveWorld {
            world: world.clone(), delta: match delta {
                WorldDeltaRecord::Chunk(record) => WorldDeltaRecord::Chunk(record.clone()),
                WorldDeltaRecord::Drops(record) => WorldDeltaRecord::Drops(record.clone()),
            },
        }),
        PersistCommand::Load(_) => None,
    }
}

fn key_is_isolated(key: &PersistKey, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher) -> bool {
    match key {
        PersistKey::Player(uuid) => ids.owner_ids().get(uuid).is_some_and(|&player| dispatcher.is_player_isolated(player)),
        PersistKey::Chunk { chunk, .. } => dispatcher.is_chunk_isolated(*chunk),
        PersistKey::Drops { .. } => dispatcher.has_isolated_entities(),
    }
}

fn next_generation(current: Option<SaveGen>) -> Result<SaveGen, PersistQueueError> {
    current
        .map_or(0, |generation| generation.0)
        .checked_add(1)
        .map(SaveGen)
        .ok_or(PersistQueueError::GenerationExhausted)
}

use super::{ArrowEngine, EngineRunError, EngineStopReport};
impl ArrowEngine {
    /// Stop all live admission. Cursor return and the exact final durable
    /// snapshots precede player removal; then drain both queues.
    pub async fn shutdown(mut self) -> Result<EngineStopReport, EngineRunError> {
        drop(self.listener.take());
        self.connections.close_all();
        let closed_unsent_frames = self.connections.closed_unsent_frames;
        let timeout = Duration::from_millis(self.config.runtime.stop_timeout_ms);
        let deadline = tokio::time::Instant::now() + timeout;
        // R20/D025: isolated owners remain quarantined, but never cut off
        // another player's or chunk's final durable save.
        loop {
            self.finish_closing()?;
            self.dispatch_receipts()?;
            self.persist_dispatch(self.next_tick, true)?;
            while let Some(event) = self.persistence.poll_event()
                .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?
            {
                self.persistence.observe_save_completion(&event)
                    .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?;
                if let PersistEvent::Failed { error, .. } = &event {
                    tracing::error!(%error, "shutdown persistence completion failed; retained save retry owner");
                }
            }
            if self.connections.closing_nonisolated_count(&self.post_commit) == 0
                && !self.persistence.has_nonisolated_work(&self.connections.ids, &self.post_commit)
                && self.post_commit.pending_nonisolated_dirty() == 0
                && self.post_commit.pending_packet_hints() == 0
                && self.post_commit.pending_neighbors() == 0
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineRunError::InvariantFault("shutdown non-isolated work did not drain before deadline".into()));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let isolated = !self.post_commit.isolated_transactions().is_empty() || self.post_commit.reservation_faults() != 0;
        let unresolved = !self.persistence.failed.is_empty() || self.persistence.dirty_key_count() != 0;
        tracing::debug!(retryable_failures = self.persistence.retryable_failures(), "observed save retry failures");
        let critical_overflows = self.inbox.metrics().critical_overflows;
        let snapshot_overflows = self.sdk.snapshot_metrics().overflow_failures;
        let sdk_command_overflows = self.sdk_command_overflows;
        for plugin in self.sdk.shutdown() {
            if let Err(error) = plugin.state {
                self.sdk_callback_faults = self.sdk_callback_faults.saturating_add(1);
                tracing::warn!(plugin = %plugin.plugin_id, %error, "isolated plugin export failure");
            }
            if let Err(error) = plugin.disable {
                self.sdk_callback_faults = self.sdk_callback_faults.saturating_add(1);
                tracing::warn!(plugin = %plugin.plugin_id, %error, "isolated plugin disable failure");
            }
        }
        let sdk_callback_faults = self.sdk_callback_faults;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let persistence = self.persistence.shutdown_and_drain(remaining)
            .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?;
        if isolated || unresolved {
            return Err(EngineRunError::InvariantFault("non-isolated owner saves drained; unresolved isolated or failed owner work retained".into()));
        }
        Ok(EngineStopReport { persistence, critical_overflows, snapshot_overflows, sdk_command_overflows, sdk_callback_faults, closed_unsent_frames })
    }

}
