//! Ordered ownership indexes and logical retained-byte gauges.
use std::{collections::{BTreeMap, BTreeSet, VecDeque}, ops::Bound::{Excluded, Unbounded}};
use arrow_game::types::{ConnGen, PlayerId, SaveGen};
use crate::persist::PersistKey;
use super::PersistQueueError;
use super::queue_payload::{gauge_add, gauge_sub, FinalSaveIntent, PendingCommand, PendingSave, RegionKey};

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

    pub(super) fn insert(&mut self, player: PlayerId, generation: ConnGen) {
        if self.buckets[Self::bucket(player)].insert(player, generation).is_none() {
            self.count = gauge_add(self.count, 1);
        }
    }

    pub(super) fn remove(&mut self, player: PlayerId) {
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

    pub(super) fn all(&self) -> Vec<(PlayerId, ConnGen)> {
        self.buckets.iter().flat_map(|bucket| bucket.iter().map(|(&player, &generation)| (player, generation))).collect()
    }

    pub(super) fn len(&self) -> usize { self.count }
}

/// One owned command per monotonic token. Physical FIFO rotation never
/// changes chronological same-key order or the latest replacement fence.
#[derive(Default)]
pub(super) struct IndexedPending {
    latest_token: u64,
    fifo: VecDeque<u64>,
    commands: BTreeMap<u64, PendingCommand>,
    by_key: BTreeMap<PersistKey, BTreeSet<u64>>,
    by_region: BTreeMap<RegionKey, BTreeSet<u64>>,
    pub(super) save_count: usize,
    pub(super) payload_bytes: usize,
}

impl IndexedPending {
    pub(super) fn next_token(&self) -> Option<u64> { self.latest_token.checked_add(1) }
    pub(super) fn len(&self) -> usize { self.fifo.len() }
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool { self.by_key.contains_key(key) }
    pub(super) fn iter(&self) -> impl Iterator<Item = &PendingCommand> { self.commands.values() }

    pub(super) fn has_save(&self, key: &PersistKey) -> bool {
        self.by_key.get(key).is_some_and(|tokens| tokens.iter().any(|token|
            matches!(self.commands.get(token), Some(PendingCommand::Save(_)))))
    }

    pub(super) fn replaceable(&self, key: &PersistKey) -> Option<(u64, SaveGen)> {
        let &token = self.by_key.get(key)?.last()?;
        match self.commands.get(&token)? {
            PendingCommand::Save(save) if !save.command.is_final() => Some((token, save.command.single_info()?.1)),
            _ => None,
        }
    }

    pub(super) fn replace_save(&mut self, token: u64, save: PendingSave) -> Result<(), PersistQueueError> {
        let prior = self.commands.get_mut(&token).ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, prior.retained_payload_bytes());
        self.payload_bytes = gauge_add(self.payload_bytes, save.command.retained_payload_bytes());
        *prior = PendingCommand::Save(save);
        Ok(())
    }

    pub(super) fn append(&mut self, token: u64, command: PendingCommand) {
        debug_assert_eq!(self.next_token(), Some(token));
        self.latest_token = token;
        self.restore(token, command, false);
    }

    pub(super) fn restore(&mut self, token: u64, command: PendingCommand, front: bool) {
        self.save_count += usize::from(matches!(command, PendingCommand::Save(_)));
        self.payload_bytes = gauge_add(self.payload_bytes, command.retained_payload_bytes());
        let mut valid = !self.commands.contains_key(&token);
        for key in command.keys() { valid &= self.by_key.entry(key).or_default().insert(token); }
        for region in command.regions() { valid &= self.by_region.entry(region).or_default().insert(token); }
        let previous = self.commands.insert(token, command);
        if !valid || previous.is_some() { tracing::error!("persistence restored duplicate pending owner; measurement invalid"); self.payload_bytes = usize::MAX; }
        debug_assert!(valid && previous.is_none());
        if front { self.fifo.push_front(token); } else { self.fifo.push_back(token); }
    }

    pub(super) fn pop_front(&mut self) -> Result<Option<(u64, PendingCommand)>, PersistQueueError> {
        let Some(&token) = self.fifo.front() else { return Ok(None); };
        let command = self.commands.get(&token).ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        let keys = command.keys(); let regions = command.regions();
        if keys.iter().any(|key| !self.by_key.get(key).is_some_and(|tokens| tokens.contains(&token)))
            || regions.iter().any(|key| !self.by_region.get(key).is_some_and(|tokens| tokens.contains(&token))) {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        let command = self.commands.remove(&token).ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        self.fifo.pop_front();
        for key in keys { remove_token(&mut self.by_key, &key, token); }
        for region in regions { remove_token(&mut self.by_region, &region, token); }
        self.save_count -= usize::from(matches!(command, PendingCommand::Save(_)));
        self.payload_bytes = gauge_sub(self.payload_bytes, command.retained_payload_bytes());
        Ok(Some((token, command)))
    }

    /// Rotating disjoint work cannot bypass a previously indexed key/region.
    pub(super) fn has_earlier(&self, command: &PendingCommand, token: u64) -> bool {
        command.keys().iter().any(|key| earlier(&self.by_key,key,token))
            || command.regions().iter().any(|region| earlier(&self.by_region,region,token))
    }

}

fn earlier<K: Ord>(map: &BTreeMap<K,BTreeSet<u64>>, key: &K, token: u64) -> bool {
    map.get(key).and_then(BTreeSet::first).is_some_and(|&first| first < token)
}
fn remove_token<K: Ord>(map: &mut BTreeMap<K,BTreeSet<u64>>, key: &K, token: u64) {
    if let Some(tokens) = map.get_mut(key) {
        tokens.remove(&token);
        if tokens.is_empty() { map.remove(key); }
    }
}

/// Failure owners retain actual snapshots, including permanent failures.
/// Read-only map deref preserves existing lookups; every mutation updates
/// the payload charge through these entrypoints.
#[derive(Default)]
pub(super) struct FailedSaves {
    entries: BTreeMap<PersistKey, PendingSave>,
    pub(super) payload_bytes: usize,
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
    pub(super) payload_bytes: usize,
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

/// ARW checkpoints are accepted atomically. The worker owns their payload;
/// the tick owner retains only exact completion identity and the single charge.
pub(super) enum ArwFlight {
    Coupled { tx_id: u64, infos: Vec<(PersistKey,SaveGen)>, regions: BTreeSet<RegionKey>,
        final_intents: Vec<FinalSaveIntent>, attempts: u8, payload_bytes: usize },
    Compact { region: RegionKey, recovery: bool },
}
impl ArwFlight {
    pub(super) fn contains_key(&self,key:&PersistKey)->bool {
        matches!(self,Self::Coupled {infos,..} if infos.iter().any(|(owned,_)|owned==key))
    }
    pub(super) fn payload_bytes(&self)->usize {
        match self {Self::Coupled {payload_bytes,..}=>*payload_bytes,Self::Compact {..}=>0}
    }
}

/// Only a proven pre-intent limit may trigger a recovery compaction/retry.
/// Retain the original complete command; never split or regenerate it.
pub(super) enum RecoveryPhase { NeedCompact(RegionKey), Compacting(RegionKey), Retry, Permanent }
pub(super) struct ArwFailure {
    pub(super) save: PendingSave,
    pub(super) phase: RecoveryPhase,
    pub(super) payload_bytes: usize,
}
impl ArwFailure {
    pub(super) fn contains_key(&self,key:&PersistKey)->bool {
        self.save.command.infos().iter().any(|(owned,_)|owned==key)
    }
    pub(super) fn payload_bytes(&self)->usize { self.payload_bytes }
}
