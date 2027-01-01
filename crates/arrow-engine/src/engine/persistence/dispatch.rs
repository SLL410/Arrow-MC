//! Tick-side dispatch and completion routing at the existing worker boundary.

use crate::persist::{
    ArwChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION,
    PersistedBlockEntity, PersistedDrop, PlayerSaveRecord, SavedEffect,
};
use crate::state::{entity::EntityStore, player::PlayerStore, shared::StoreError};
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{ConnGen, PlayerId, SaveGen};
use std::collections::{BTreeMap, BTreeSet};

use crate::flow::PostCommitDispatcher;
use crate::persist::{PersistCommand, PersistError, PersistEvent, PersistKey, SubmitError};

use super::super::{EngineState, connections::AdmissionIds};
use super::queue::next_generation;
use super::queue::{
    AUTOSAVE_INTERVAL_TICKS, FinalAccepted, FinalSaveIntent, LoadCommand, PendingCommand,
    PendingSave, PersistenceQueue, SaveCommand,
};
use super::queue_index::{ArwFailure, ArwFlight, RecoveryPhase};
use super::queue_payload::{MAX_OPS, coupled_info};
use super::{CheckpointDelay, PersistQueueError};
const MAX_SAVE_ATTEMPTS: u8 = 3;
const MAX_PRIORITIZED_LOADS: u8 = 4;
// Leave half the whole-epoch operation capacity as headroom while a
// checkpoint is in flight or another owner temporarily prevents dispatch.
const ARW_CHECKPOINT_WATERMARK: usize = MAX_OPS / 2;

impl PendingCommand {
    /// The existing PersistHandle returns the exact rejected command on Full
    /// or Closed, so this conversion restores that ownership without cloning.
    /// Final intents remain local metadata; the wire carries the exact records.
    pub(super) fn from_wire(
        command: PersistCommand,
        final_intents: Vec<FinalSaveIntent>,
        attempts: u8,
    ) -> Self {
        match command {
            PersistCommand::Load(key) => Self::Load(LoadCommand(key)),
            PersistCommand::SavePlayer(record) => Self::Save(PendingSave {
                command: SaveCommand::Player {
                    record,
                    final_save: final_intents.into_iter().next(),
                },
                attempts,
            }),
            PersistCommand::SaveWorld { world, delta } => Self::Save(PendingSave {
                command: SaveCommand::World { world, delta },
                attempts,
            }),
            PersistCommand::SaveCoupled { tx_id, ops } => Self::Save(PendingSave {
                command: SaveCommand::Coupled {
                    tx_id,
                    ops,
                    final_intents,
                },
                attempts,
            }),
            PersistCommand::CompactRegionWal { world, region } => Self::Compact { world, region },
        }
    }

    fn into_wire(self) -> (PersistCommand, Vec<FinalSaveIntent>, u8) {
        match self {
            Self::Load(LoadCommand(key)) => (PersistCommand::Load(key), Vec::new(), 0),
            Self::Compact { world, region } => (
                PersistCommand::CompactRegionWal { world, region },
                Vec::new(),
                0,
            ),
            Self::Save(PendingSave { command, attempts }) => match command {
                SaveCommand::Player { record, final_save } => (
                    PersistCommand::SavePlayer(record),
                    final_save.into_iter().collect(),
                    attempts,
                ),
                SaveCommand::World { world, delta } => (
                    PersistCommand::SaveWorld { world, delta },
                    Vec::new(),
                    attempts,
                ),
                SaveCommand::Coupled {
                    tx_id,
                    ops,
                    final_intents,
                } => (
                    PersistCommand::SaveCoupled { tx_id, ops },
                    final_intents,
                    attempts,
                ),
            },
        }
    }
}

impl SaveCommand {
    /// Only failed saves become retry owners; load failures are still routed
    /// to the connection owner. A retry retains the exact worker snapshot,
    /// but does not recreate a final acceptance intent.
    fn clone_failed(command: &PersistCommand) -> Result<Option<Self>, PersistQueueError> {
        match command {
            PersistCommand::Load(_) => Ok(None),
            PersistCommand::SavePlayer(record) => Ok(Some(Self::Player {
                record: record.clone(),
                final_save: None,
            })),
            PersistCommand::SaveWorld { world, delta } => Ok(Some(Self::World {
                world: world.clone(),
                delta: delta.clone(),
            })),
            PersistCommand::SaveCoupled { .. } | PersistCommand::CompactRegionWal { .. } => {
                Err(unsupported_persistence())
            }
        }
    }
}

fn unsupported_persistence() -> PersistQueueError {
    PersistError::InvalidRecord(
        "new WAL command/event outside existing engine persistence queue".into(),
    )
    .into()
}

impl PersistenceQueue {
    /// A regular tick flushes only already-owned commands (including loads
    /// and final disconnect saves). Snapshot dirty keys at actual cadence.
    pub(in crate::engine) fn flush_periodic(
        &mut self,
        state: &mut EngineState,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
        tick: u64,
        shutdown: bool,
    ) -> Result<(), PersistQueueError> {
        if self.arw_only() {
            return self.flush_arw_periodic(state, ids, dispatcher, tick, shutdown);
        }
        self.flush_pending(ids, dispatcher, shutdown)?;
        let mut queued_player = false;
        // Only the actual due dirty bucket is snapshotted. Final shutdown
        // snapshots already belong to the exact disconnect lifecycle path.
        if !shutdown {
            for (player, generation) in self.dirty_players.due(tick) {
                if dispatcher.is_player_isolated(player) || state.players.get(player).is_none() {
                    continue;
                }
                if self.queue_periodic_player_save(&mut state.players, player, generation)? {
                    self.dirty_players.saved(player);
                    queued_player = true;
                }
            }
        }
        // Preserve the original global terrain/drop/failed-write cadence.
        if !shutdown && !tick.is_multiple_of(AUTOSAVE_INTERVAL_TICKS) {
            if queued_player {
                self.flush_pending(ids, dispatcher, shutdown)?;
            }
            return Ok(());
        }
        if !shutdown || !self.shutdown_checkpoint {
            self.drops_dirty |= !state.entities.is_empty();
            self.shutdown_checkpoint |= shutdown;
        }
        // Validate the entire pending set before issuing any generations.
        // Retained overlays include old edits that are already durable.
        let dirty: Vec<_> = self
            .dirty_chunks
            .iter()
            .copied()
            .filter(|chunk| !dispatcher.is_chunk_isolated(*chunk))
            .map(|chunk| {
                state
                    .world
                    .dirty_chunk_delta(chunk)
                    .filter(|blocks| !blocks.is_empty())
                    .map(|blocks| (chunk, blocks))
                    .ok_or(PersistQueueError::MissingChunkOverlay(chunk))
            })
            .collect::<Result<_, _>>()?;
        for (chunk, blocks) in dirty {
            if self.queue_chunk_delta(chunk, blocks)? {
                self.dirty_chunks.remove(&chunk);
            }
        }
        if self.drops_dirty && !dispatcher.has_isolated_entities() {
            self.queue_drop_save(&state.entities, ids)?;
        }

        self.retry_failed_saves(ids, dispatcher)?;
        self.flush_pending(ids, dispatcher, shutdown)?;
        Ok(())
    }

    pub(in crate::engine) fn observe_save_completion(
        &mut self,
        event: &PersistEvent,
    ) -> Result<bool, PersistQueueError> {
        if self.arw_only() {
            return self.observe_arw_completion(event);
        }
        let (key, generation, failed_save) = match event {
            PersistEvent::Saved { key, generation }
            | PersistEvent::Stale {
                key, generation, ..
            } => (key.clone(), *generation, None),
            PersistEvent::Failed { command, error } => {
                let Some(save) = SaveCommand::clone_failed(command)? else {
                    return Ok(false);
                };
                let (key, generation) = save.single_info().ok_or_else(unsupported_persistence)?;
                (key, generation, Some((save, error)))
            }
            PersistEvent::Loaded { .. } => return Ok(false),
            PersistEvent::CoupledSaved { .. } | PersistEvent::RegionWalCompacted { .. } => {
                return Err(unsupported_persistence());
            }
        };
        let (token, expected, attempts) = self
            .in_flight
            .remove(&key)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        if expected != generation {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        if let Some((command, error)) = failed_save {
            // The worker owns and returns the exact failed snapshot. Preserve
            // it even when no live player remains after a final disconnect.
            let retryable = matches!(error, PersistError::Io { .. });
            if retryable {
                self.retryable_failures = self.retryable_failures.saturating_add(1);
            }
            let attempts = if retryable {
                attempts.saturating_add(1)
            } else {
                MAX_SAVE_ATTEMPTS
            };
            self.failed
                .insert(key, token, PendingSave { command, attempts });
        } else if matches!(event, PersistEvent::Saved { .. })
            && self.failed.get(&key).is_some_and(|(_, item)| {
                item.command
                    .single_info()
                    .is_some_and(|(_, saved)| saved <= generation)
            })
        {
            self.failed.remove(&key);
        }
        Ok(true)
    }

    pub(in crate::engine) fn has_nonisolated_work(
        &self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
    ) -> bool {
        if self.arw_only() {
            return self.pending.len() != 0
                || self.arw_flight.is_some()
                || self
                    .arw_failed
                    .as_ref()
                    .is_some_and(|failure| !matches!(failure.phase, RecoveryPhase::Permanent))
                || self.handle.metrics().pending_commands != 0
                || self.dirty_players.len() != 0
                || !self.dirty_chunks.is_empty()
                || self.drops_dirty
                || !self.arw_final_requested.is_empty();
        }
        self.pending.iter().any(|item| {
            item.keys()
                .iter()
                .any(|key| !key_is_isolated(key, ids, dispatcher))
        }) || !self.in_flight.is_empty()
            || self.handle.metrics().pending_commands != 0
            || self
                .dirty_players
                .keys()
                .any(|&player| !dispatcher.is_player_isolated(player))
            || self
                .dirty_chunks
                .iter()
                .any(|&chunk| !dispatcher.is_chunk_isolated(chunk))
            || (self.drops_dirty && !dispatcher.has_isolated_entities())
            || self.failed.iter().any(|(key, (_, item))| {
                item.attempts < MAX_SAVE_ATTEMPTS && !key_is_isolated(key, ids, dispatcher)
            })
    }

    /// Pending key/region indexes represent every older unsent owner. ARW's
    /// single accepted/recovery barrier is checked by its outer dispatcher.
    fn ready(
        &self,
        token: u64,
        pending: &PendingCommand,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
    ) -> bool {
        if self.pending.has_earlier(pending, token) {
            return false;
        }
        let load = matches!(pending, PendingCommand::Load(_));
        let save = matches!(pending, PendingCommand::Save(_));
        pending.keys().iter().all(|key| {
            let failed = self.failed.contains_key(key);
            if key_is_isolated(key, ids, dispatcher)
                || self.in_flight.contains_key(key)
                || (load && failed)
                || (save && !failed && self.failed.len() + self.in_flight.len() >= self.capacity)
            {
                return false;
            }
            !self
                .arw_flight
                .as_ref()
                .is_some_and(|flight| flight.contains_key(key))
                && !self
                    .arw_failed
                    .as_ref()
                    .is_some_and(|failure| failure.contains_key(key))
        })
    }

    /// Original tokens order both ready classes. A load may pass a periodic
    /// checkpoint, never a ready final/compaction barrier. One rejected
    /// submission remains the exact next eligible owner. ARW never rotates
    /// writes past each other, even if the first write is blocked.
    fn select_live(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
        arw: bool,
        loads_only: bool,
    ) -> Option<(u64, bool)> {
        let ready = |token, pending: &PendingCommand| self.ready(token, pending, ids, dispatcher);
        let read = self.pending.ready_read(&ready);
        // Early dispatch has no write work to select when no load is ready.
        // The read lane still consults every necessary live causal fence.
        if loads_only && read.is_none() {
            return None;
        }
        let write = self.pending.ready_write(arw, &ready);
        let rejected = self.pending.rejected_ready(&ready);
        let barrier = self.pending.priority_barrier();
        if write.is_none() {
            self.prioritized_loads = 0;
        }
        let token = if let Some(rejected) = rejected {
            rejected
        } else {
            match (read, write) {
                (Some(read), Some(write))
                    if self.prioritized_loads < MAX_PRIORITIZED_LOADS
                        && (read < write || barrier.is_none_or(|barrier| read < barrier)) =>
                {
                    read
                }
                (_, Some(write)) => write,
                (Some(read), None) if !arw || barrier.is_none_or(|barrier| read < barrier) => read,
                _ => return None,
            }
        };
        let load = self.pending.is_read(token);
        // Do not skip over a rejected/ready write or a fairness barrier.
        if loads_only && !load {
            return None;
        }
        Some((token, load && write.is_some()))
    }

    fn account_prioritized_load(&mut self, prioritized: bool) {
        if prioritized {
            self.prioritized_loads = self.prioritized_loads.saturating_add(1);
        }
    }

    /// A failed single-key snapshot is already charged against retained
    /// owner capacity and is the causal predecessor of any later key token.
    /// At the existing cadence restore its original token at the FIFO tail.
    /// Only a full pending queue with a causally blocked load needs a direct
    /// retry from the retained owner. Full/Closed returns the exact owner.
    fn retry_failed_saves(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
    ) -> Result<(), PersistQueueError> {
        let mut keys: Vec<_> = self
            .failed
            .iter()
            .map(|(key, (token, _))| (*token, key.clone()))
            .collect();
        keys.sort_unstable();
        for (_, key) in keys {
            if key_is_isolated(&key, ids, dispatcher)
                || self.in_flight.contains_key(&key)
                || (self.pending.contains_key(&key) && !self.pending.first_is_load(&key))
                || self
                    .failed
                    .get(&key)
                    .is_none_or(|(_, retry)| retry.attempts >= MAX_SAVE_ATTEMPTS)
            {
                continue;
            }
            let full = self.pending.len() >= self.capacity;
            if full && !self.pending.first_is_load(&key) {
                continue;
            }
            let Some((token, retry)) = self.failed.remove(&key) else {
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            };
            if !full {
                self.pending
                    .restore(token, PendingCommand::Save(retry), false);
                continue;
            }
            if let Err(rejected) = self.submit_legacy(token, PendingCommand::Save(retry)) {
                let (pending, closed) = *rejected;
                let PendingCommand::Save(retry) = pending else {
                    return Err(unsupported_persistence());
                };
                self.failed.insert(key, token, retry);
                if closed {
                    return Err(PersistQueueError::Closed);
                }
                break;
            }
        }
        Ok(())
    }

    fn submit_legacy(
        &mut self,
        token: u64,
        pending: PendingCommand,
    ) -> Result<(), Box<(PendingCommand, bool)>> {
        let info = pending.save_info();
        let payload_bytes = pending.retained_payload_bytes();
        let (command, final_save, attempts) = pending.into_wire();
        match self.handle.try_submit(command) {
            Ok(()) => {
                if let Some((key, generation)) = info {
                    self.in_flight
                        .insert(key, (token, generation, attempts), payload_bytes);
                    self.prioritized_loads = 0;
                }
                // Only actual try_submit Ok for this exact owned record
                // creates final acceptance evidence.
                if let Some(intent) = final_save.first().copied()
                    && self.latest_admission.get(&intent.player) == Some(&intent.generation)
                {
                    self.final_accepted
                        .insert(intent.player, FinalAccepted(intent));
                }
                Ok(())
            }
            Err(SubmitError::Full(command)) => Err(Box::new((
                PendingCommand::from_wire(*command, final_save, attempts),
                false,
            ))),
            Err(SubmitError::Closed(command)) => Err(Box::new((
                PendingCommand::from_wire(*command, final_save, attempts),
                true,
            ))),
        }
    }

    /// Early nonblocking admission reads use the same live selector and
    /// submission owner as the ordinary phase; they never dispatch writes.
    pub(in crate::engine) fn dispatch_ready_loads(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
    ) -> Result<(), PersistQueueError> {
        let count = self.pending.len();
        if count == 0 || self.pending.save_count == count {
            return Ok(());
        }
        let arw = self.arw_only();
        // Loads change nothing, and the worker runs commands in order, so any
        // number may wait together. One load per tick let a burst of 300
        // logins run into the negotiation timeout. A write still goes alone:
        // arw_dispatch_busy holds it until every accepted load has completed.
        if arw
            && (self.arw_flight.is_some()
                || self.arw_failed.is_some()
                || self.arw_compaction_failed.is_some())
        {
            return Ok(());
        }
        for _ in 0..count {
            let Some((token, prioritized)) = self.select_live(ids, dispatcher, arw, true) else {
                break;
            };
            let pending = self.pending.take(token)?;
            if !matches!(&pending, PendingCommand::Load(_)) {
                self.pending.restore(token, pending, true);
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
            let submitted = if arw {
                let flight = match self.arw_flight_for(&pending, false) {
                    Ok(flight) => flight,
                    Err(error) => {
                        self.pending.restore(token, pending, true);
                        return Err(error);
                    }
                };
                self.submit_arw(pending, flight)
            } else {
                self.submit_legacy(token, pending)
            };
            match submitted {
                Ok(()) => self.account_prioritized_load(prioritized),
                Err(error) => {
                    let (pending, closed) = *error;
                    self.pending.restore_rejected(token, pending);
                    if closed {
                        return Err(PersistQueueError::Closed);
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    /// Bounded nonblocking dispatch. Shutdown retains the original physical
    /// FIFO rotation/drain, with no read priority. Normal dispatch uses the
    /// ordered lanes without duplicating or re-minting any payload.
    fn flush_pending(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
        shutdown: bool,
    ) -> Result<usize, PersistQueueError> {
        let mut accepted = 0;
        if shutdown {
            self.prioritized_loads = 0;
        }
        for _ in 0..self.pending.len() {
            let (token, pending, prioritized) = if shutdown {
                let Some((token, pending)) = self.pending.pop_front()? else {
                    break;
                };
                if !self.ready(token, &pending, ids, dispatcher) {
                    self.pending.restore(token, pending, false);
                    continue;
                }
                (token, pending, false)
            } else {
                let Some((token, prioritized)) = self.select_live(ids, dispatcher, false, false)
                else {
                    break;
                };
                (token, self.pending.take(token)?, prioritized)
            };
            if pending.keys().len() != 1 {
                self.pending.restore(token, pending, true);
                return Err(unsupported_persistence());
            }
            if let PendingCommand::Save(PendingSave {
                command:
                    SaveCommand::Player {
                        record,
                        final_save: Some(intent),
                    },
                ..
            }) = &pending
                && (record.uuid != intent.uuid
                    || record.save_gen != intent.save_gen
                    || self
                        .latest_admission
                        .get(&intent.player)
                        .is_none_or(|&latest| latest < intent.generation))
            {
                self.pending.restore(token, pending, true);
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
            match self.submit_legacy(token, pending) {
                Ok(()) => {
                    accepted += 1;
                    self.account_prioritized_load(prioritized);
                }
                Err(error) => {
                    let (pending, closed) = *error;
                    self.pending.restore_rejected(token, pending);
                    if closed {
                        return Err(PersistQueueError::Closed);
                    }
                    break;
                }
            }
        }
        Ok(accepted)
    }

    pub(in crate::engine) fn poll_event(
        &mut self,
    ) -> Result<Option<PersistEvent>, PersistQueueError> {
        self.handle.poll_event().map_err(Into::into)
    }
}

fn key_is_isolated(
    key: &PersistKey,
    ids: &AdmissionIds,
    dispatcher: &PostCommitDispatcher,
) -> bool {
    match key {
        PersistKey::Player(uuid) => ids
            .owner_ids()
            .get(uuid)
            .is_some_and(|&player| dispatcher.is_player_isolated(player)),
        PersistKey::Chunk { chunk, .. } => dispatcher.is_chunk_isolated(*chunk),
        PersistKey::Drops { .. } => dispatcher.has_isolated_entities(),
    }
}

/// Snapshot every frozen v1 field from the actual current owner.
/// Unknown item component bytes are retained via the actual ItemStack clone.
/// The caller checked bounded queue space before issuing this SaveGen.
pub(super) fn player_snapshot(
    players: &mut PlayerStore,
    player: PlayerId,
    generation: ConnGen,
) -> Result<PlayerSaveRecord, PersistQueueError> {
    let mut snapshot = player_snapshot_fields(players, player, generation)?;
    snapshot.save_gen = players
        .next_save_gen(player, generation)
        .map_err(PersistQueueError::Store)?;
    Ok(snapshot)
}

fn player_snapshot_fields(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
) -> Result<PlayerSaveRecord, PersistQueueError> {
    let current = players
        .get(player)
        .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
    if current.conn_gen() != generation {
        return Err(PersistQueueError::Store(StoreError::StaleConnection));
    }
    if current.restore_pending() {
        return Err(PersistQueueError::Store(StoreError::RestoreClosed));
    }
    let inventory = current.inventory();
    let slots = (0..=40)
        .filter_map(|index| {
            inventory
                .slot(SlotIndex(index))
                .map(|item| (index, item.clone()))
        })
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
    let snapshot = PlayerSaveRecord {
        schema_version: if current.cursor_item().is_some() {
            PlayerSaveRecord::CURSOR_VERSION
        } else {
            PERSIST_SCHEMA_VERSION
        },
        cursor_item: current.cursor_item().cloned().map(Box::new),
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
    if !snapshot.valid_cursor_schema() {
        return Err(PersistQueueError::Store(StoreError::InvalidPersistRecord));
    }
    Ok(snapshot)
}

pub(super) fn drop_snapshot(
    entities: &EntityStore,
    ids: &AdmissionIds,
    generation: SaveGen,
) -> Result<DropSaveRecord, PersistQueueError> {
    let mut drops = Vec::with_capacity(entities.len());
    for record in entities.iter() {
        let pickup_owner = record
            .pickup_owner
            .map(|player| {
                ids.uuid_of(player)
                    .ok_or(PersistQueueError::UnrepresentableDrop(record.key))
            })
            .transpose()?;
        let (infinite_age, age_ticks) = match record.age_ticks {
            -32768 => (true, 0),
            age @ 0..=6000 => (
                false,
                u32::try_from(age)
                    .map_err(|_| PersistQueueError::UnrepresentableDrop(record.key))?,
            ),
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
    Ok(DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: generation,
        drops,
    })
}

/// Actual admission preflight, before queue token, snapshots or generations.
fn checked_checkpoint_epoch_size(
    players: usize,
    chunks: usize,
    drops_dirty: bool,
) -> Result<usize, PersistQueueError> {
    let count = players
        .checked_add(chunks)
        .and_then(|count| count.checked_add(usize::from(drops_dirty)))
        .ok_or(PersistQueueError::GenerationExhausted)?;
    if count > MAX_OPS {
        return Err(PersistQueueError::Deferred(
            CheckpointDelay::EpochTooLarge {
                count,
                limit: MAX_OPS,
            },
        ));
    }
    Ok(count)
}

/// ARW capacity safety exception to the ordinary autosave cadence. No
/// payload scan, snapshot, generation change or separate epoch is required
/// to decide when to attempt the existing whole-owner checkpoint.
fn arw_checkpoint_due(
    dirty_count: usize,
    final_requested: bool,
    tick: u64,
    shutdown: bool,
) -> bool {
    shutdown
        || final_requested
        || tick.is_multiple_of(AUTOSAVE_INTERVAL_TICKS)
        || dirty_count >= ARW_CHECKPOINT_WATERMARK
}

fn arw_error(reason: &str) -> PersistQueueError {
    PersistError::InvalidRecord(reason.into()).into()
}

impl PersistenceQueue {
    fn flush_arw_periodic(
        &mut self,
        state: &mut EngineState,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
        tick: u64,
        shutdown: bool,
    ) -> Result<(), PersistQueueError> {
        self.flush_arw_pending(ids, dispatcher, shutdown)?;
        if self.arw_compaction_failed.is_some()
            || self
                .arw_failed
                .as_ref()
                .is_some_and(|failed| matches!(failed.phase, RecoveryPhase::Permanent))
        {
            return Err(arw_error(
                "ARW checkpoint or compaction failed permanently; retained owner requires reconciliation",
            ));
        }
        // Count actual dirty keys before any cadence or owner-wait gate.
        // A single tick can exceed even the hard bound; waiting cannot shrink
        // that set, so return its exact permanent capacity fault immediately.
        let dirty_count = checked_checkpoint_epoch_size(
            self.dirty_players.len(),
            self.dirty_chunks.len(),
            self.drops_dirty,
        )?;
        if !arw_checkpoint_due(
            dirty_count,
            !self.arw_final_requested.is_empty(),
            tick,
            shutdown,
        ) {
            return Ok(());
        }
        if !shutdown || !self.shutdown_checkpoint {
            self.drops_dirty |= !state.entities.is_empty();
            self.shutdown_checkpoint |= shutdown;
        }
        // The periodic/final drop snapshot can itself add one owner. Check
        // this complete prospective epoch before returning a transient wait.
        checked_checkpoint_epoch_size(
            self.dirty_players.len(),
            self.dirty_chunks.len(),
            self.drops_dirty,
        )?;
        // A cursor is part of its player's snapshot. Wait only for owners
        // whose changes have not yet reached this atomic checkpoint.
        if dispatcher.pending_nonisolated_dirty() != 0
            || dispatcher.pending_packet_hints() != 0
            || !dispatcher.isolated_transactions().is_empty()
            || dispatcher.reservation_faults() != 0
            || self.arw_failed.is_some()
            || self.arw_compaction_failed.is_some()
            || self.arw_flight.is_some()
            || self.pending.save_count != 0
        {
            return Err(PersistQueueError::Deferred(
                CheckpointDelay::OutstandingOwners,
            ));
        }
        self.queue_arw_epoch(state, ids)?;
        self.flush_arw_pending(ids, dispatcher, shutdown)?;
        Ok(())
    }

    fn queue_arw_epoch(
        &mut self,
        state: &mut EngineState,
        ids: &AdmissionIds,
    ) -> Result<(), PersistQueueError> {
        let count = checked_checkpoint_epoch_size(
            self.dirty_players.len(),
            self.dirty_chunks.len(),
            self.drops_dirty,
        )?;
        if count == 0 {
            return Ok(());
        }
        if self.pending.len() >= self.capacity {
            return Err(PersistQueueError::Deferred(CheckpointDelay::QueueFull));
        }
        let players = self.dirty_players.all();
        for &(player, generation) in &players {
            let current = state
                .players
                .get(player)
                .ok_or(PersistQueueError::Store(StoreError::MissingPlayer))?;
            if current.conn_gen() != generation
                || self.latest_admission.get(&player) != Some(&generation)
            {
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
        }
        let token = self
            .pending
            .next_token()
            .ok_or(PersistQueueError::GenerationExhausted)?;
        let tx_id = self
            .latest_tx_id
            .checked_add(1)
            .ok_or(PersistQueueError::GenerationExhausted)?;
        let mut ops = Vec::with_capacity(count);
        let mut final_intents = Vec::new();
        for &(player, generation) in &players {
            let mut record = player_snapshot_fields(&state.players, player, generation)?;
            record.save_gen = next_generation(Some(record.save_gen))?;
            if self.arw_final_requested.get(&player) == Some(&generation) {
                final_intents.push(FinalSaveIntent {
                    player,
                    generation,
                    uuid: record.uuid,
                    save_gen: record.save_gen,
                });
            }
            ops.push(CoupledSaveOp::Player(record));
        }
        for &pos in &self.dirty_chunks {
            let chunk = state
                .world
                .chunk(pos)
                .ok_or(PersistQueueError::MissingChunkOverlay(pos))?;
            let blocks = state
                .world
                .dirty_chunk_delta(pos)
                .cloned()
                .unwrap_or_default();
            let mut block_entities = BTreeMap::new();
            if let Some(dirty) = state.world.dirty_be_positions(pos) {
                for &local in dirty {
                    let record = chunk
                        .block_entities()
                        .get(&local)
                        .map(PersistedBlockEntity::from_live)
                        .transpose()?;
                    block_entities.insert(local, record);
                }
            }
            if blocks.is_empty() && block_entities.is_empty() {
                return Err(PersistQueueError::MissingChunkOverlay(pos));
            }
            let save_gen = next_generation(self.chunk_generations.get(&pos).copied())?;
            let record = ArwChunkDeltaRecord {
                schema_version: PERSIST_SCHEMA_VERSION,
                chunk: pos,
                save_gen,
                blocks,
                block_entities,
            };
            record.validate()?;
            ops.push(CoupledSaveOp::ArwChunk {
                world: self.world.clone(),
                record,
            });
        }
        if self.drops_dirty {
            let generation = next_generation(self.drop_generation)?;
            let record = drop_snapshot(&state.entities, ids, generation)?;
            ops.push(CoupledSaveOp::Drops {
                world: self.world.clone(),
                record,
            });
        }
        let command = SaveCommand::Coupled {
            tx_id,
            ops,
            final_intents,
        };
        if !command.valid_coupled() {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        let SaveCommand::Coupled {
            ops, final_intents, ..
        } = &command
        else {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        };
        // Generation issuance cannot happen for a deferred capacity
        // epoch. On a later invariant failure dirty ownership is retained.
        for (&(player, generation), op) in players.iter().zip(ops) {
            let expected = coupled_info(op).1;
            if state
                .players
                .next_save_gen(player, generation)
                .map_err(PersistQueueError::Store)?
                != expected
            {
                return Err(PersistQueueError::FinalSaveFenceMismatch);
            }
        }
        for op in ops {
            match op {
                CoupledSaveOp::ArwChunk { record, .. } => {
                    self.chunk_generations.insert(record.chunk, record.save_gen);
                }
                CoupledSaveOp::Drops { record, .. } => {
                    self.drop_generation = Some(record.save_gen);
                }
                _ => {}
            }
        }
        let retained_intents = final_intents.clone();
        self.pending
            .append(token, PendingCommand::Save(PendingSave::new(command)));
        for intent in retained_intents {
            self.arw_final_retained.insert(intent.player, intent);
        }
        self.latest_tx_id = tx_id;
        for (player, _) in players {
            self.dirty_players.remove(player);
        }
        self.dirty_chunks.clear();
        self.drops_dirty = false;
        Ok(())
    }

    fn arw_flight_for(
        &self,
        pending: &PendingCommand,
        recovery: bool,
    ) -> Result<Option<ArwFlight>, PersistQueueError> {
        match pending {
            PendingCommand::Load(_) => Ok(None),
            PendingCommand::Compact { world, region } => Ok(Some(ArwFlight::Compact {
                region: (world.clone(), *region),
                recovery,
            })),
            PendingCommand::Save(save) => {
                let SaveCommand::Coupled {
                    tx_id,
                    final_intents,
                    ..
                } = &save.command
                else {
                    return Err(unsupported_persistence());
                };
                let infos = save.command.infos();
                if !save.command.valid_coupled()
                    || final_intents
                        .iter()
                        .map(|intent| intent.player)
                        .collect::<BTreeSet<_>>()
                        .len()
                        != final_intents.len()
                    || final_intents.iter().any(|intent| {
                        !infos.contains(&(PersistKey::Player(intent.uuid), intent.save_gen))
                            || self
                                .latest_admission
                                .get(&intent.player)
                                .is_none_or(|&latest| latest < intent.generation)
                    })
                {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                Ok(Some(ArwFlight::Coupled {
                    tx_id: *tx_id,
                    infos,
                    regions: pending.regions(),
                    final_intents: final_intents.clone(),
                    attempts: save.attempts,
                    payload_bytes: pending.retained_payload_bytes(),
                }))
            }
        }
    }

    fn submit_arw(
        &mut self,
        pending: PendingCommand,
        flight: Option<ArwFlight>,
    ) -> Result<(), Box<(PendingCommand, bool)>> {
        let (command, intents, attempts) = pending.into_wire();
        match self.handle.try_submit(command) {
            Ok(()) => {
                for intent in intents {
                    if self.latest_admission.get(&intent.player) == Some(&intent.generation) {
                        self.final_accepted
                            .insert(intent.player, FinalAccepted(intent));
                    }
                }
                if flight.is_some() {
                    self.prioritized_loads = 0;
                }
                self.arw_flight = flight;
                Ok(())
            }
            Err(SubmitError::Full(command)) => Err(Box::new((
                PendingCommand::from_wire(*command, intents, attempts),
                false,
            ))),
            Err(SubmitError::Closed(command)) => Err(Box::new((
                PendingCommand::from_wire(*command, intents, attempts),
                true,
            ))),
        }
    }

    fn arw_dispatch_busy(&self) -> bool {
        self.arw_flight.is_some()
            || self.handle.metrics().pending_commands != 0
            || self.arw_compaction_failed.is_some()
    }

    fn flush_arw_pending(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
        shutdown: bool,
    ) -> Result<(), PersistQueueError> {
        // Keep the sole accepted ARW owner and the whole recovery barrier.
        // Priority is only between unaccepted commands, never during a WAL
        // write/compaction, uncertain recovery, or shutdown drain.
        if self.arw_dispatch_busy() {
            return Ok(());
        }
        if self.arw_failed.is_some() {
            return self.flush_arw_recovery(ids, dispatcher);
        }
        let (token, pending, prioritized) = if shutdown {
            self.prioritized_loads = 0;
            let Some((token, pending)) = self.pending.pop_front()? else {
                return Ok(());
            };
            if !self.ready(token, &pending, ids, dispatcher) {
                self.pending.restore(token, pending, true);
                return Ok(());
            }
            (token, pending, false)
        } else {
            let Some((token, prioritized)) = self.select_live(ids, dispatcher, true, false) else {
                return Ok(());
            };
            (token, self.pending.take(token)?, prioritized)
        };
        let flight = match self.arw_flight_for(&pending, false) {
            Ok(flight) => flight,
            Err(error) => {
                self.pending.restore(token, pending, true);
                return Err(error);
            }
        };
        match self.submit_arw(pending, flight) {
            Ok(()) => self.account_prioritized_load(prioritized),
            Err(error) => {
                let (pending, closed) = *error;
                self.pending.restore_rejected(token, pending);
                if closed {
                    return Err(PersistQueueError::Closed);
                }
            }
        }
        Ok(())
    }

    fn flush_arw_recovery(
        &mut self,
        ids: &AdmissionIds,
        dispatcher: &PostCommitDispatcher,
    ) -> Result<(), PersistQueueError> {
        let Some(mut failure) = self.arw_failed.take() else {
            return Ok(());
        };
        let payload_bytes = failure.payload_bytes;
        if failure
            .save
            .command
            .infos()
            .iter()
            .any(|(key, _)| key_is_isolated(key, ids, dispatcher))
        {
            self.arw_failed = Some(failure);
            return Ok(());
        }
        match &failure.phase {
            RecoveryPhase::NeedCompact(region) => {
                // The retained failure is the predecessor of all indexed
                // pending tokens. This priority barrier cannot be starved by
                // a full FIFO of later commands.
                let region = region.clone();
                let pending = PendingCommand::Compact {
                    world: region.0.clone(),
                    region: region.1,
                };
                let flight = Some(ArwFlight::Compact {
                    region: region.clone(),
                    recovery: true,
                });
                match self.submit_arw(pending, flight) {
                    Ok(()) => failure.phase = RecoveryPhase::Compacting(region),
                    Err(error) => {
                        let (_, closed) = *error;
                        self.arw_failed = Some(failure);
                        return if closed {
                            Err(PersistQueueError::Closed)
                        } else {
                            Ok(())
                        };
                    }
                }
                self.arw_failed = Some(failure);
            }
            RecoveryPhase::Retry => {
                let pending = PendingCommand::Save(failure.save);
                let flight = match self.arw_flight_for(&pending, true) {
                    Ok(flight) => flight,
                    Err(error) => {
                        if let PendingCommand::Save(save) = pending {
                            self.arw_failed = Some(ArwFailure {
                                save,
                                phase: RecoveryPhase::Permanent,
                                payload_bytes,
                            });
                        }
                        return Err(error);
                    }
                };
                if let Err(error) = self.submit_arw(pending, flight) {
                    let (pending, closed) = *error;
                    if let PendingCommand::Save(save) = pending {
                        self.arw_failed = Some(ArwFailure {
                            save,
                            phase: RecoveryPhase::Retry,
                            payload_bytes,
                        });
                    }
                    if closed {
                        return Err(PersistQueueError::Closed);
                    }
                }
            }
            RecoveryPhase::Compacting(_) | RecoveryPhase::Permanent => {
                self.arw_failed = Some(failure);
            }
        }
        Ok(())
    }

    fn observe_arw_completion(&mut self, event: &PersistEvent) -> Result<bool, PersistQueueError> {
        match event {
            PersistEvent::Loaded { .. }
            | PersistEvent::Failed {
                command: PersistCommand::Load(_),
                ..
            } => return Ok(false),
            PersistEvent::CoupledSaved { tx_id, generations } => {
                let Some(ArwFlight::Coupled {
                    tx_id: expected,
                    infos,
                    regions,
                    payload_bytes,
                    ..
                }) = &self.arw_flight
                else {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                };
                if tx_id != expected || generations != infos {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                self.checkpoint_stats
                    .record(generations.len(), *payload_bytes);
                self.arw_dirty_regions.extend(regions.iter().cloned());
                self.arw_flight = None;
            }
            PersistEvent::RegionWalCompacted { world, region } => {
                let Some(ArwFlight::Compact {
                    region: expected,
                    recovery,
                }) = &self.arw_flight
                else {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                };
                if expected != &(world.clone(), *region) {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                if *recovery {
                    let failure = self
                        .arw_failed
                        .as_mut()
                        .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
                    if !matches!(&failure.phase, RecoveryPhase::Compacting(region) if region == expected)
                    {
                        return Err(PersistQueueError::FinalSaveFenceMismatch);
                    }
                    failure.phase = RecoveryPhase::Retry;
                }
                self.arw_dirty_regions.remove(expected);
                self.arw_flight = None;
            }
            PersistEvent::Failed {
                command: PersistCommand::SaveCoupled { tx_id, ops },
                error,
            } => {
                let Some(ArwFlight::Coupled {
                    tx_id: expected,
                    infos,
                    regions,
                    final_intents,
                    attempts,
                    payload_bytes,
                }) = &self.arw_flight
                else {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                };
                if tx_id != expected || ops.iter().map(coupled_info).collect::<Vec<_>>() != *infos {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                let phase = match error {
                    PersistError::RegionCompactionRequired { world, region }
                        if *attempts < MAX_SAVE_ATTEMPTS - 1
                            && regions.contains(&(world.clone(), *region)) =>
                    {
                        self.retryable_failures = self.retryable_failures.saturating_add(1);
                        RecoveryPhase::NeedCompact((world.clone(), *region))
                    }
                    // JournalUncertain and every unproven failure are terminal
                    // for this in-memory epoch; never blindly replay.
                    _ => RecoveryPhase::Permanent,
                };
                let save = PendingSave {
                    command: SaveCommand::Coupled {
                        tx_id: *tx_id,
                        ops: ops.clone(),
                        final_intents: final_intents.clone(),
                    },
                    attempts: attempts.saturating_add(1),
                };
                self.arw_failed = Some(ArwFailure {
                    save,
                    phase,
                    payload_bytes: *payload_bytes,
                });
                self.arw_flight = None;
            }
            PersistEvent::Failed {
                command: PersistCommand::CompactRegionWal { world, region },
                ..
            } => {
                let Some(ArwFlight::Compact {
                    region: expected,
                    recovery,
                }) = &self.arw_flight
                else {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                };
                if expected != &(world.clone(), *region) {
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                if *recovery {
                    let failure = self
                        .arw_failed
                        .as_mut()
                        .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
                    failure.phase = RecoveryPhase::Permanent;
                }
                self.arw_compaction_failed = Some(expected.clone());
                self.arw_flight = None;
            }
            _ => return Err(unsupported_persistence()),
        }
        Ok(true)
    }

    pub(super) fn queue_shutdown_compaction(&mut self) -> Result<bool, PersistQueueError> {
        if self.arw_compaction_failed.is_some() || self.arw_failed.is_some() {
            return Err(arw_error("unresolved ARW checkpoint or compaction failure"));
        }
        let Some((world, region)) = self.arw_dirty_regions.first().cloned() else {
            return Ok(false);
        };
        self.enqueue(PersistCommand::CompactRegionWal { world, region })
            .map_err(|_| arw_error("shutdown compaction barrier could not be retained"))?;
        Ok(true)
    }
}

#[cfg(test)]
mod checkpoint_epoch_tests {
    use super::{
        ARW_CHECKPOINT_WATERMARK, AUTOSAVE_INTERVAL_TICKS, CheckpointDelay, MAX_OPS,
        PersistQueueError, arw_checkpoint_due, checked_checkpoint_epoch_size,
    };

    #[test]
    fn arw_checkpoint_watermark_preserves_ordinary_cadence() {
        let below = checked_checkpoint_epoch_size(ARW_CHECKPOINT_WATERMARK - 2, 1, false).unwrap();
        let at = checked_checkpoint_epoch_size(ARW_CHECKPOINT_WATERMARK - 2, 1, true).unwrap();
        let above = checked_checkpoint_epoch_size(ARW_CHECKPOINT_WATERMARK, 1, false).unwrap();
        assert_eq!(ARW_CHECKPOINT_WATERMARK, 2048);
        for count in [0, 1, below] {
            assert!(!arw_checkpoint_due(count, false, 1, false));
            assert!(!arw_checkpoint_due(
                count,
                false,
                AUTOSAVE_INTERVAL_TICKS - 1,
                false,
            ));
        }
        for count in [at, above, MAX_OPS] {
            assert!(arw_checkpoint_due(count, false, 1, false));
            assert!(arw_checkpoint_due(
                count,
                false,
                AUTOSAVE_INTERVAL_TICKS - 1,
                false,
            ));
        }
        assert!(arw_checkpoint_due(
            below,
            false,
            AUTOSAVE_INTERVAL_TICKS,
            false,
        ));
        assert!(arw_checkpoint_due(below, true, 1, false));
        assert!(arw_checkpoint_due(below, false, 1, true));
    }

    #[test]
    fn whole_epoch_capacity_preflight_includes_drop_owner_and_never_splits() {
        assert_eq!(checked_checkpoint_epoch_size(0, 0, false).unwrap(), 0);
        assert_eq!(
            checked_checkpoint_epoch_size(MAX_OPS - 2, 1, true).unwrap(),
            MAX_OPS
        );
        for (players, chunks, drops_dirty) in [(MAX_OPS, 1, false), (MAX_OPS, 0, true)] {
            assert!(matches!(
                checked_checkpoint_epoch_size(players, chunks, drops_dirty),
                Err(PersistQueueError::Deferred(CheckpointDelay::EpochTooLarge { count, limit }))
                    if count == MAX_OPS + 1 && limit == MAX_OPS
            ));
        }
        assert!(matches!(
            checked_checkpoint_epoch_size(usize::MAX, 1, false),
            Err(PersistQueueError::GenerationExhausted)
        ));
        assert!(matches!(
            checked_checkpoint_epoch_size(usize::MAX, 0, true),
            Err(PersistQueueError::GenerationExhausted)
        ));
    }
}
