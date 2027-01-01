//! Bounded FIFO ownership, generation fences, and authoritative snapshots.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem::size_of;
use std::ops::Bound::{Excluded, Unbounded};

use arrow_game::item::{ComponentPatchEntry, InventoryRead, ItemStack, SlotIndex, TextComponent};
use arrow_game::types::{BlockStateId, ChunkPos, ConnGen, EnchantId, LocalPos, PlayerId, SaveGen};
use serde_json::Value;
use uuid::Uuid;

use crate::flow::{CommitExecutor, PostEventHook, PreEventHook};
use crate::persist::{
    ChunkDeltaRecord, DropSaveRecord, PersistCommand, PersistHandle, PersistKey, PersistMetrics,
    PersistedDrop, PlayerSaveRecord, SavedEffect, WorldDeltaRecord, WorldStorageKey,
    PERSIST_SCHEMA_VERSION,
};
use crate::state::entity::EntityStore;
use crate::state::player::PlayerStore;
use crate::state::shared::StoreError;

use super::super::connections::{AdmissionIds, AdmittedSession};
use super::super::ingress::{return_cursor_before_final_save, CursorReturn};
use super::super::EngineState;
use super::{FinalSaveError, FinalSaveFlow, PersistQueueError};

/// Metadata for the exact queued final-owned player record, not acceptance
/// evidence yet. The SaveGen and UUID must match the submitted record.
#[derive(Clone, Copy)]
pub(super) struct FinalSaveIntent {
    pub(super) player: PlayerId,
    pub(super) generation: ConnGen,
    pub(super) uuid: Uuid,
    pub(super) save_gen: SaveGen,
}

/// Only a load carries a bare key. Retry state and final-save evidence can
/// belong only to an owned save, with final evidence restricted to players.
pub(super) struct LoadCommand(pub(super) PersistKey);

pub(super) enum SaveCommand {
    Player { record: PlayerSaveRecord, final_save: Option<FinalSaveIntent> },
    World { world: WorldStorageKey, delta: WorldDeltaRecord },
}

pub(super) struct PendingSave {
    pub(super) command: SaveCommand,
    pub(super) attempts: u8,
}

pub(super) enum PendingCommand {
    Load(LoadCommand),
    Save(PendingSave),
}

// usize::MAX is a sticky invalid measurement, not a valid payload size.
// Saturation alone could conceal corrupt ownership accounting on a later
// subtraction. Report the first arithmetic violation and preserve invalidity.
fn gauge_add(lhs: usize, rhs: usize) -> usize {
    if lhs == usize::MAX || rhs == usize::MAX {
        return usize::MAX;
    }
    let result = lhs.saturating_add(rhs);
    if result == usize::MAX {
        tracing::error!(lhs, rhs, "persistence payload gauge overflow; measurement invalid");
    }
    result
}

fn gauge_sub(lhs: usize, rhs: usize) -> usize {
    if lhs == usize::MAX || rhs == usize::MAX {
        return usize::MAX;
    }
    if lhs < rhs {
        tracing::error!(lhs, rhs, "persistence payload gauge underflow; measurement invalid");
        return usize::MAX;
    }
    lhs.saturating_sub(rhs)
}

fn gauge_mul(count: usize, row: usize) -> usize {
    if count == usize::MAX || row == usize::MAX {
        return usize::MAX;
    }
    let result = count.saturating_mul(row);
    if result == usize::MAX {
        tracing::error!(count, row, "persistence payload gauge overflow; measurement invalid");
    }
    result
}

// Logical owned record payload, excluding allocator slack, collection
// node metadata, retry/index bookkeeping and any live unsnapshotted world
// state. Fixed scalars/inline enum values are already in size_of of the
// owning row. serde_json uses the actual normal inline-number representation
// in this workspace; nested object/array entries and UTF-8 strings are charged.
fn json_extra_bytes(value: &Value) -> usize {
    let mut bytes = 0;
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => bytes = gauge_add(bytes, text.len()),
            Value::Array(values) => {
                bytes = gauge_add(bytes, gauge_mul(values.len(), size_of::<Value>()));
                pending.extend(values);
            }
            Value::Object(values) => {
                for (key, child) in values {
                    bytes = gauge_add(bytes, gauge_add(size_of::<String>() + size_of::<Value>(), key.len()));
                    pending.push(child);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    bytes
}

fn item_extra_bytes(stack: &ItemStack) -> usize {
    let components = &stack.components;
    let name = match &components.custom_name {
        ComponentPatchEntry::Add(TextComponent::Plain(text)) => text.len(),
        ComponentPatchEntry::Add(TextComponent::Json(value)) => json_extra_bytes(value),
        ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
    };
    let enchantments = match &components.enchantments {
        ComponentPatchEntry::Add(levels) => gauge_mul(levels.0.len(), size_of::<EnchantId>() + size_of::<u16>()),
        ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
    };
    components.unknown_raw.iter().fold(gauge_add(name, enchantments), |bytes, (key, value)| {
        let row = gauge_add(size_of::<String>() + size_of::<Value>(), key.len());
        gauge_add(bytes, gauge_add(row, json_extra_bytes(value)))
    })
}

impl SaveCommand {
    fn retained_payload_bytes(&self) -> usize {
        match self {
            Self::Player { record, .. } => {
                let base = gauge_add(size_of::<PlayerSaveRecord>(), gauge_mul(record.effects.len(), size_of::<SavedEffect>()));
                record.slots.values().fold(base, |bytes, stack| {
                    gauge_add(bytes, gauge_add(size_of::<u8>() + size_of::<ItemStack>(), item_extra_bytes(stack)))
                })
            }
            Self::World { world, delta } => {
                let base = gauge_add(size_of::<WorldStorageKey>(), world.as_str().len());
                let record_bytes = match delta {
                    WorldDeltaRecord::Chunk(record) => gauge_add(size_of::<ChunkDeltaRecord>(),
                        gauge_mul(record.blocks.len(), size_of::<LocalPos>() + size_of::<BlockStateId>())),
                    WorldDeltaRecord::Drops(record) => record.drops.iter().fold(size_of::<DropSaveRecord>(), |bytes, drop| {
                        gauge_add(bytes, gauge_add(size_of::<PersistedDrop>(), item_extra_bytes(&drop.item)))
                    }),
                };
                gauge_add(base, record_bytes)
            }
        }
    }

    pub(super) fn info(&self) -> (PersistKey, SaveGen) {
        match self {
            Self::Player { record, .. } => (PersistKey::Player(record.uuid), record.save_gen),
            Self::World { world, delta: WorldDeltaRecord::Chunk(record) } =>
                (PersistKey::Chunk { world: world.clone(), chunk: record.chunk }, record.save_gen),
            Self::World { world, delta: WorldDeltaRecord::Drops(record) } =>
                (PersistKey::Drops { world: world.clone() }, record.save_gen),
        }
    }

    fn is_final(&self) -> bool {
        matches!(self, Self::Player { final_save: Some(_), .. })
    }
}

impl PendingSave {
    fn new(command: SaveCommand) -> Self {
        Self { command, attempts: 0 }
    }
}

impl PendingCommand {
    pub(super) fn retained_payload_bytes(&self) -> usize {
        match self { Self::Save(save) => save.command.retained_payload_bytes(), Self::Load(_) => 0 }
    }

    pub(super) fn key(&self) -> PersistKey {
        match self {
            Self::Load(LoadCommand(key)) => key.clone(),
            Self::Save(save) => save.command.info().0,
        }
    }

    pub(super) fn save_info(&self) -> Option<(PersistKey, SaveGen)> {
        match self {
            Self::Load(_) => None,
            Self::Save(save) => Some(save.command.info()),
        }
    }
}

/// This wrapper is created only after the actual worker queue accepts the
/// exact final record. It is not a durable-write acknowledgement.
pub(super) struct FinalAccepted(pub(super) FinalSaveIntent);

pub(super) const AUTOSAVE_INTERVAL_TICKS: u64 = 100;
const PLAYER_BUCKETS: usize = AUTOSAVE_INTERVAL_TICKS as usize;

/// Only the due bucket is traversed. A cursor advances on successful queue
/// ownership so a repeatedly dirtied low ID cannot starve deferred peers.
pub(super) struct DirtyPlayers {
    buckets: [BTreeMap<PlayerId, ConnGen>; PLAYER_BUCKETS],
    cursors: [Option<PlayerId>; PLAYER_BUCKETS],
    count: usize,
}

impl Default for DirtyPlayers {
    fn default() -> Self {
        Self { buckets: std::array::from_fn(|_| BTreeMap::new()), cursors: [None; PLAYER_BUCKETS], count: 0 }
    }
}

impl DirtyPlayers {
    fn bucket(player: PlayerId) -> usize {
        (player.0.saturating_sub(1) % AUTOSAVE_INTERVAL_TICKS) as usize
    }

    fn insert(&mut self, player: PlayerId, generation: ConnGen) {
        if self.buckets[Self::bucket(player)].insert(player, generation).is_none() {
            self.count = gauge_add(self.count, 1);
        }
    }

    fn remove(&mut self, player: PlayerId) {
        if self.buckets[Self::bucket(player)].remove(&player).is_some() {
            self.count = gauge_sub(self.count, 1);
        }
    }

    pub(super) fn due(&self, tick: u64) -> Vec<(PlayerId, ConnGen)> {
        let bucket = (tick % AUTOSAVE_INTERVAL_TICKS) as usize;
        let players = &self.buckets[bucket];
        let pair = |(&player, &generation): (&PlayerId, &ConnGen)| (player, generation);
        match self.cursors[bucket] {
            Some(last) => players.range((Excluded(last), Unbounded)).chain(players.range(..=last)).map(pair).collect(),
            None => players.iter().map(pair).collect(),
        }
    }

    pub(super) fn saved(&mut self, player: PlayerId) {
        self.remove(player);
        self.cursors[Self::bucket(player)] = Some(player);
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &PlayerId> {
        self.buckets.iter().flat_map(BTreeMap::keys)
    }

    fn len(&self) -> usize { self.count }
}

/// One owned command per monotonic token. Physical FIFO rotation never
/// changes chronological same-key order or the latest replacement fence.
#[derive(Default)]
pub(super) struct IndexedPending {
    latest_token: u64,
    fifo: VecDeque<u64>,
    commands: BTreeMap<u64, PendingCommand>,
    by_key: BTreeMap<PersistKey, BTreeSet<u64>>,
    save_count: usize,
    payload_bytes: usize,
}

impl IndexedPending {
    fn next_token(&self) -> Option<u64> { self.latest_token.checked_add(1) }
    pub(super) fn len(&self) -> usize { self.fifo.len() }
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool { self.by_key.contains_key(key) }
    pub(super) fn iter(&self) -> impl Iterator<Item = &PendingCommand> { self.commands.values() }

    fn has_save(&self, key: &PersistKey) -> bool {
        self.by_key.get(key).is_some_and(|tokens| tokens.iter().any(|token|
            matches!(self.commands.get(token), Some(PendingCommand::Save(_)))))
    }

    fn replaceable(&self, key: &PersistKey) -> Option<(u64, SaveGen)> {
        let &token = self.by_key.get(key)?.last()?;
        match self.commands.get(&token)? {
            PendingCommand::Save(save) if !save.command.is_final() => Some((token, save.command.info().1)),
            _ => None,
        }
    }

    fn replace_save(&mut self, token: u64, save: PendingSave) {
        let prior = self.commands.get_mut(&token).expect("indexed replaceable command");
        self.payload_bytes = gauge_sub(self.payload_bytes, prior.retained_payload_bytes());
        self.payload_bytes = gauge_add(self.payload_bytes, save.command.retained_payload_bytes());
        *prior = PendingCommand::Save(save);
    }

    fn append(&mut self, token: u64, command: PendingCommand) {
        debug_assert_eq!(self.next_token(), Some(token));
        self.latest_token = token;
        self.restore(token, command, false);
    }

    pub(super) fn restore(&mut self, token: u64, command: PendingCommand, front: bool) {
        let key = command.key();
        self.save_count += usize::from(matches!(command, PendingCommand::Save(_)));
        self.payload_bytes = gauge_add(self.payload_bytes, command.retained_payload_bytes());
        let inserted = self.by_key.entry(key).or_default().insert(token);
        let previous = self.commands.insert(token, command);
        if !inserted || previous.is_some() { tracing::error!("persistence restored duplicate pending owner; measurement invalid"); self.payload_bytes = usize::MAX; }
        debug_assert!(inserted && previous.is_none());
        if front { self.fifo.push_front(token); } else { self.fifo.push_back(token); }
    }

    pub(super) fn pop_front(&mut self) -> Option<(u64, PendingCommand)> {
        let token = self.fifo.pop_front()?;
        let command = self.commands.remove(&token).expect("FIFO token owns a pending command");
        let key = command.key();
        let tokens = self.by_key.get_mut(&key).expect("pending key index");
        let removed = tokens.remove(&token);
        if !removed { tracing::error!("persistence pending key index mismatch; measurement invalid"); self.payload_bytes = usize::MAX; }
        debug_assert!(removed);
        if tokens.is_empty() { self.by_key.remove(&key); }
        self.save_count -= usize::from(matches!(command, PendingCommand::Save(_)));
        self.payload_bytes = gauge_sub(self.payload_bytes, command.retained_payload_bytes());
        Some((token, command))
    }

    /// Called after pop. A partial blocked rotation may put a later token
    /// earlier in the physical FIFO; it still cannot pass an older same key.
    pub(super) fn has_earlier(&self, key: &PersistKey, token: u64) -> bool {
        self.by_key.get(key).and_then(BTreeSet::first).is_some_and(|&first| first < token)
    }
}

/// Failure owners retain actual snapshots, including permanent failures.
/// Read-only map deref preserves existing lookups; every mutation updates
/// the payload charge through these entrypoints.
#[derive(Default)]
pub(super) struct FailedSaves {
    entries: BTreeMap<PersistKey, PendingSave>,
    payload_bytes: usize,
}

impl std::ops::Deref for FailedSaves {
    type Target = BTreeMap<PersistKey, PendingSave>;
    fn deref(&self) -> &Self::Target { &self.entries }
}

impl FailedSaves {
    pub(super) fn insert(&mut self, key: PersistKey, save: PendingSave) -> Option<PendingSave> {
        let bytes = save.command.retained_payload_bytes();
        let previous = self.entries.insert(key, save);
        if let Some(old) = &previous {
            self.payload_bytes = gauge_sub(self.payload_bytes, old.command.retained_payload_bytes());
        }
        self.payload_bytes = gauge_add(self.payload_bytes, bytes);
        previous
    }

    pub(super) fn remove(&mut self, key: &PersistKey) -> Option<PendingSave> {
        let save = self.entries.remove(key)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, save.command.retained_payload_bytes());
        Some(save)
    }
}

/// The actual accepted save remains logically unsettled until its observed
/// completion. Only metadata and the transferred payload charge are retained
/// here; there is no duplicate of the worker-owned snapshot.
#[derive(Default)]
pub(super) struct FlightSaves {
    entries: BTreeMap<PersistKey, ((SaveGen, u8), usize)>,
    payload_bytes: usize,
}

impl FlightSaves {
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool { self.entries.contains_key(key) }
    pub(super) fn len(&self) -> usize { self.entries.len() }
    pub(super) fn is_empty(&self) -> bool { self.entries.is_empty() }

    pub(super) fn insert(&mut self, key: PersistKey, info: (SaveGen, u8), payload_bytes: usize) {
        if self.entries.insert(key, (info, payload_bytes)).is_some() {
            // The dispatcher excludes same-key in-flight saves; replacement
            // could otherwise conceal an outstanding accepted owner.
            tracing::error!("persistence replaced live in-flight owner; measurement invalid");
            self.payload_bytes = usize::MAX;
        } else {
            self.payload_bytes = gauge_add(self.payload_bytes, payload_bytes);
        }
    }

    pub(super) fn remove(&mut self, key: &PersistKey) -> Option<(SaveGen, u8)> {
        let (info, bytes) = self.entries.remove(key)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, bytes);
        Some(info)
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
    world: WorldStorageKey,
    chunk_generations: BTreeMap<ChunkPos, SaveGen>,
    drop_generation: Option<SaveGen>,
    pub(super) drops_dirty: bool,
    pub(super) dirty_players: DirtyPlayers,
    pub(super) dirty_chunks: BTreeSet<ChunkPos>,
    pub(super) in_flight: FlightSaves,
    pub(super) failed: FailedSaves,
    pub(super) retryable_failures: u64,
    pub(super) shutdown_checkpoint: bool,
    pub(super) latest_admission: BTreeMap<PlayerId, ConnGen>,
    pub(super) final_accepted: BTreeMap<PlayerId, FinalAccepted>,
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
            shutdown_checkpoint: false,
            latest_admission: BTreeMap::new(),
            final_accepted: BTreeMap::new(),
        }
    }

    pub(in crate::engine) fn pending_commands(&self) -> usize {
        self.pending.len()
    }
    pub(crate) fn pending_save_commands(&self) -> usize { debug_assert!(self.pending.save_count <= self.pending_commands()); self.pending.save_count }
    pub(in crate::engine) fn metrics(&self) -> PersistMetrics {
        self.handle.metrics()
    }
    pub(crate) fn is_worker_alive(&self) -> bool { self.handle.is_worker_alive() }
    pub(in crate::engine) fn dirty_key_count(&self) -> usize {
        [
            self.dirty_players.len(), self.dirty_chunks.len(), usize::from(self.drops_dirty()),
            self.failed.len(), self.in_flight.len(), self.pending.save_count,
        ].into_iter().fold(0, gauge_add)
    }

    /// O(1) logical unsaved payload: actual pending saves, accepted saves
    /// until observed completion, retry snapshots, and dirty key metadata.
    /// Does not measure allocator slack/node headers, worker RSS, worker
    /// serialization buffers, or live data not yet captured into a save.
    /// usize::MAX means invalid measurement (an invariant fault was logged).
    pub(in crate::engine) fn retained_unsaved_bytes(&self) -> usize {
        [
            self.pending.payload_bytes, self.in_flight.payload_bytes, self.failed.payload_bytes,
            gauge_mul(self.dirty_players.len(), size_of::<PlayerId>() + size_of::<ConnGen>()),
            gauge_mul(self.dirty_chunks.len(), size_of::<ChunkPos>()),
            gauge_mul(usize::from(self.drops_dirty()), size_of::<bool>()),
        ].into_iter().fold(0, gauge_add)
    }

    pub(in crate::engine) fn retryable_failures(&self) -> u64 { self.retryable_failures }

    pub(in crate::engine) fn has_unsettled_player_save(&self, uuid: Uuid) -> bool {
        let key = PersistKey::Player(uuid);
        self.in_flight.contains_key(&key) || self.failed.contains_key(&key)
            || self.pending.has_save(&key)
    }

    // Replace only an unsent ordinary snapshot after every same-key fence.
    pub(super) fn can_queue_save(&self, key: &PersistKey) -> bool {
        (self.pending.len() < self.capacity && self.pending.next_token().is_some())
            || self.pending.replaceable(key).is_some()
    }

    pub(super) fn push_save(&mut self, pending: PendingSave) -> Result<(), PersistQueueError> {
        let (key, generation) = pending.command.info();
        if let Some((token, previous)) = self.pending.replaceable(&key) {
            if previous <= generation { self.pending.replace_save(token, pending); }
        } else {
            debug_assert!(self.pending.len() < self.capacity);
            let token = self.pending.next_token().ok_or(PersistQueueError::GenerationExhausted)?;
            self.pending.append(token, PendingCommand::Save(pending));
        }
        Ok(())
    }

    /// Accept an already-owned command into the FIFO, or return exactly that
    /// command to the caller when backpressured. No input is silently lost.
    pub(in crate::engine) fn enqueue(&mut self, command: PersistCommand) -> Result<(), Box<PersistCommand>> {
        let Some(token) = self.pending.next_token().filter(|_| self.pending.len() < self.capacity) else {
            return Err(Box::new(command));
        };
        self.pending.append(token, PendingCommand::from_wire(command, None, 0)?);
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
        self.push_save(PendingSave::new(SaveCommand::Player { record: snapshot, final_save: None }))?;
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
    pub(in crate::engine) fn queue_chunk_delta(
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
        self.push_save(PendingSave::new(SaveCommand::World {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Chunk(ChunkDeltaRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                chunk,
                save_gen: generation,
                blocks,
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
        self.push_save(PendingSave::new(SaveCommand::World {
            world: self.world.clone(),
            delta: WorldDeltaRecord::Drops(DropSaveRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                save_gen: generation,
                drops,
            }),
        }))?;
        self.drop_generation = Some(generation);
        self.drops_dirty = false;
        Ok(true)
    }

    pub(in crate::engine) fn mark_chunk_dirty(&mut self, chunk: ChunkPos) {
        self.dirty_chunks.insert(chunk);
    }
}

fn next_generation(current: Option<SaveGen>) -> Result<SaveGen, PersistQueueError> {
    current
        .map_or(0, |generation| generation.0)
        .checked_add(1)
        .map(SaveGen)
        .ok_or(PersistQueueError::GenerationExhausted)
}
