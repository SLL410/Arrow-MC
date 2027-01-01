//! Tick-side dispatch and completion routing at the existing worker boundary.

use std::collections::BTreeSet;

use crate::flow::PostCommitDispatcher;
use crate::persist::{PersistCommand, PersistError, PersistEvent, PersistKey, SubmitError};

use super::super::{EngineState, connections::AdmissionIds};
use super::PersistQueueError;
use super::queue::{AUTOSAVE_INTERVAL_TICKS, FinalAccepted, FinalSaveIntent, LoadCommand, PendingCommand, PendingSave, PersistenceQueue, SaveCommand};
const MAX_SAVE_ATTEMPTS: u8 = 3;

impl PendingCommand {
    /// The existing PersistHandle returns the exact rejected command on Full
    /// or Closed, so this conversion restores that ownership without cloning.
    /// Final intent belongs only to SavePlayer at this wire boundary.
    pub(super) fn from_wire(command: PersistCommand, final_save: Option<FinalSaveIntent>, attempts: u8) -> Result<Self, Box<PersistCommand>> {
        match command {
            PersistCommand::Load(key) => Ok(Self::Load(LoadCommand(key))),
            PersistCommand::SavePlayer(record) => Ok(Self::Save(PendingSave {
                command: SaveCommand::Player { record, final_save }, attempts,
            })),
            PersistCommand::SaveWorld { world, delta } => Ok(Self::Save(PendingSave {
                command: SaveCommand::World { world, delta }, attempts,
            })),
            unsupported @ (PersistCommand::SaveCoupled { .. } | PersistCommand::CompactRegionWal { .. }) => Err(Box::new(unsupported)),
        }
    }

    fn into_wire(self) -> (PersistCommand, Option<FinalSaveIntent>, u8) {
        match self {
            Self::Load(LoadCommand(key)) => (PersistCommand::Load(key), None, 0),
            Self::Save(PendingSave { command, attempts }) => match command {
                SaveCommand::Player { record, final_save } =>
                    (PersistCommand::SavePlayer(record), final_save, attempts),
                SaveCommand::World { world, delta } =>
                    (PersistCommand::SaveWorld { world, delta }, None, attempts),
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
            PersistCommand::SavePlayer(record) =>
                Ok(Some(Self::Player { record: record.clone(), final_save: None })),
            PersistCommand::SaveWorld { world, delta } =>
                Ok(Some(Self::World { world: world.clone(), delta: delta.clone() })),
            PersistCommand::SaveCoupled { .. } | PersistCommand::CompactRegionWal { .. } => Err(unsupported_persistence()),
        }
    }
}

fn unsupported_persistence() -> PersistQueueError {
    PersistError::InvalidRecord("new WAL command/event outside existing engine persistence queue".into()).into()
}

impl PersistenceQueue {
    /// A regular tick flushes only already-owned commands (including loads
    /// and final disconnect saves). Snapshot dirty keys at actual cadence.
    pub(in crate::engine) fn flush_periodic(
        &mut self, state: &mut EngineState, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher,
        tick: u64, shutdown: bool,
    ) -> Result<(), PersistQueueError> {
        self.flush_pending(ids, dispatcher)?;
        let mut queued_player = false;
        // Only the actual due dirty bucket is snapshotted. Final shutdown
        // snapshots already belong to the exact disconnect lifecycle path.
        if !shutdown {
            for (player, generation) in self.dirty_players.due(tick) {
                if dispatcher.is_player_isolated(player) || state.players.get(player).is_none() { continue; }
                if self.queue_periodic_player_save(&mut state.players, player, generation)? {
                    self.dirty_players.saved(player);
                    queued_player = true;
                }
            }
        }
        // Preserve the original global terrain/drop/failed-write cadence.
        if !shutdown && !tick.is_multiple_of(AUTOSAVE_INTERVAL_TICKS) {
            if queued_player { self.flush_pending(ids, dispatcher)?; }
            return Ok(());
        }
        if !shutdown || !self.shutdown_checkpoint {
            self.drops_dirty |= !state.entities.is_empty();
            self.shutdown_checkpoint |= shutdown;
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
                || self.pending.contains_key(&key)
            { continue; }
            if self.failed.get(&key).is_some_and(|retry| retry.attempts < MAX_SAVE_ATTEMPTS)
                && let Some(retry) = self.failed.remove(&key)
            {
                self.push_save(retry)?;
            }
        }
        self.flush_pending(ids, dispatcher)?;
        Ok(())
    }

    pub(in crate::engine) fn observe_save_completion(&mut self, event: &PersistEvent) -> Result<bool, PersistQueueError> {
        let (key, generation, failed_save) = match event {
            PersistEvent::Saved { key, generation } | PersistEvent::Stale { key, generation, .. } =>
                (key.clone(), *generation, None),
            PersistEvent::Failed { command, error } => {
                let Some(save) = SaveCommand::clone_failed(command)? else { return Ok(false); };
                let (key, generation) = save.info();
                (key, generation, Some((save, error)))
            }
            PersistEvent::Loaded { .. } => return Ok(false),
            PersistEvent::CoupledSaved { .. } | PersistEvent::RegionWalCompacted { .. } => return Err(unsupported_persistence()),
        };
        let (expected, attempts) = self.in_flight.remove(&key)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        if expected != generation { return Err(PersistQueueError::FinalSaveFenceMismatch); }
        if let Some((command, error)) = failed_save {
            // The worker owns and returns the exact failed snapshot. Preserve
            // it even when no live player remains after a final disconnect.
            let retryable = matches!(error, PersistError::Io { .. });
            if retryable { self.retryable_failures = self.retryable_failures.saturating_add(1); }
            let attempts = if retryable { attempts.saturating_add(1) } else { MAX_SAVE_ATTEMPTS };
            self.failed.insert(key, PendingSave { command, attempts });
        } else if self.failed.get(&key).is_some_and(|item|
            item.command.info().1 <= generation)
        {
            self.failed.remove(&key);
        }
        Ok(true)
    }

    pub(in crate::engine) fn has_nonisolated_work(&self, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher) -> bool {
        self.pending.iter().any(|item| !key_is_isolated(&item.key(), ids, dispatcher))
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
            let Some((token, pending)) = self.pending.pop_front() else { break; };
            let key = pending.key();
            if self.pending.has_earlier(&key, token) {
                self.pending.restore(token, pending, false);
                continue;
            }
            let already_owned = self.failed.contains_key(&key);
            let save_capacity_exhausted = matches!(&pending, PendingCommand::Save(_))
                && !already_owned && self.failed.len() + self.in_flight.len() >= self.capacity;
            if blocked.contains(&key) || self.in_flight.contains_key(&key)
                || save_capacity_exhausted || key_is_isolated(&key, ids, dispatcher)
            {
                blocked.insert(key);
                self.pending.restore(token, pending, false);
                continue;
            }
            if let PendingCommand::Save(PendingSave {
                command: SaveCommand::Player { record, final_save: Some(intent) }, ..
            }) = &pending
            {
                if record.uuid != intent.uuid || record.save_gen != intent.save_gen {
                    self.pending.restore(token, pending, true);
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
                if self.latest_admission.get(&intent.player).is_none_or(|&latest| latest < intent.generation) {
                    self.pending.restore(token, pending, true);
                    return Err(PersistQueueError::FinalSaveFenceMismatch);
                }
            }
            let info = pending.save_info();
            let payload_bytes = pending.retained_payload_bytes();
            let (command, final_save, attempts) = pending.into_wire();
            match self.handle.try_submit(command) {
                Ok(()) => {
                    accepted += 1;
                    if let Some((key, generation)) = info {
                        self.in_flight.insert(key, (generation, attempts), payload_bytes);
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
                    self.pending.restore(token, PendingCommand::from_wire(*command, final_save, attempts).map_err(|_| unsupported_persistence())?, true);
                    break;
                }
                Err(SubmitError::Closed(command)) => {
                    self.pending.restore(token, PendingCommand::from_wire(*command, final_save, attempts).map_err(|_| unsupported_persistence())?, true);
                    return Err(PersistQueueError::Closed);
                }
            }
        }
        Ok(accepted)
    }

    pub(in crate::engine) fn poll_event(&mut self) -> Result<Option<PersistEvent>, PersistQueueError> {
        self.handle.poll_event().map_err(Into::into)
    }
}

fn key_is_isolated(key: &PersistKey, ids: &AdmissionIds, dispatcher: &PostCommitDispatcher) -> bool {
    match key {
        PersistKey::Player(uuid) => ids.owner_ids().get(uuid).is_some_and(|&player| dispatcher.is_player_isolated(player)),
        PersistKey::Chunk { chunk, .. } => dispatcher.is_chunk_isolated(*chunk),
        PersistKey::Drops { .. } => dispatcher.has_isolated_entities(),
    }
}
