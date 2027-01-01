//! Ordered ownership indexes and logical retained-byte gauges.
use super::PersistQueueError;
use super::queue_payload::{
    FinalSaveIntent, PendingCommand, PendingSave, RegionKey, SaveCommand, gauge_add, gauge_sub,
};
use crate::persist::PersistKey;
use arrow_game::types::{ConnGen, PlayerId, SaveGen};
use arrow_world::arw::wal::RegionCoord;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Bound::{Excluded, Unbounded},
};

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
        Self {
            buckets: std::array::from_fn(|_| BTreeMap::new()),
            cursors: [None; PLAYER_BUCKETS],
            count: 0,
        }
    }
}

impl DirtyPlayers {
    fn bucket(player: PlayerId) -> usize {
        (player.0.saturating_sub(1) % AUTOSAVE_INTERVAL_TICKS) as usize
    }

    pub(super) fn insert(&mut self, player: PlayerId, generation: ConnGen) {
        if self.buckets[Self::bucket(player)]
            .insert(player, generation)
            .is_none()
        {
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
            Some(last) => players
                .range((Excluded(last), Unbounded))
                .chain(players.range(..=last))
                .map(pair)
                .collect(),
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
        self.buckets
            .iter()
            .flat_map(|bucket| {
                bucket
                    .iter()
                    .map(|(&player, &generation)| (player, generation))
            })
            .collect()
    }

    pub(super) fn len(&self) -> usize {
        self.count
    }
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
    reads: BTreeSet<u64>,
    writes: BTreeSet<u64>,
    priority_barriers: BTreeSet<u64>,
    rejected: Option<u64>,
    pub(super) save_count: usize,
    pub(super) payload_bytes: usize,
}

impl IndexedPending {
    pub(super) fn next_token(&self) -> Option<u64> {
        self.latest_token.checked_add(1)
    }
    pub(super) fn len(&self) -> usize {
        self.fifo.len()
    }
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool {
        self.by_key.contains_key(key)
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = &PendingCommand> {
        self.commands.values()
    }

    pub(super) fn first_is_load(&self, key: &PersistKey) -> bool {
        self.by_key
            .get(key)
            .and_then(BTreeSet::first)
            .is_some_and(|token| self.reads.contains(token))
    }

    /// Each lane is ordered by the original token, never by physical
    /// rotation or a new retry token. Readiness is checked against live fences.
    pub(super) fn ready_read(&self, ready: &impl Fn(u64, &PendingCommand) -> bool) -> Option<u64> {
        self.reads.iter().copied().find(|token| {
            self.commands
                .get(token)
                .is_some_and(|cmd| ready(*token, cmd))
        })
    }

    pub(super) fn ready_write(
        &self,
        strict_fifo: bool,
        ready: &impl Fn(u64, &PendingCommand) -> bool,
    ) -> Option<u64> {
        let ready = |token: &u64| {
            self.commands
                .get(token)
                .is_some_and(|cmd| ready(*token, cmd))
        };
        if strict_fifo {
            self.writes.first().filter(|token| ready(token)).copied()
        } else {
            self.writes.iter().find(|token| ready(token)).copied()
        }
    }

    pub(super) fn priority_barrier(&self) -> Option<u64> {
        self.priority_barriers.first().copied()
    }

    pub(super) fn rejected_ready(
        &self,
        ready: &impl Fn(u64, &PendingCommand) -> bool,
    ) -> Option<u64> {
        self.rejected.filter(|token| {
            self.commands
                .get(token)
                .is_some_and(|cmd| ready(*token, cmd))
        })
    }

    pub(super) fn is_read(&self, token: u64) -> bool {
        self.reads.contains(&token)
    }

    pub(super) fn restore_rejected(&mut self, token: u64, command: PendingCommand) {
        self.restore(token, command, true);
        self.rejected = Some(token);
    }

    pub(super) fn has_save(&self, key: &PersistKey) -> bool {
        self.by_key.get(key).is_some_and(|tokens| {
            tokens
                .iter()
                .any(|token| matches!(self.commands.get(token), Some(PendingCommand::Save(_))))
        })
    }

    pub(super) fn replaceable(&self, key: &PersistKey) -> Option<(u64, SaveGen)> {
        let &token = self.by_key.get(key)?.last()?;
        match self.commands.get(&token)? {
            PendingCommand::Save(save) if !save.command.is_final() => {
                Some((token, save.command.single_info()?.1))
            }
            _ => None,
        }
    }

    pub(super) fn replace_save(
        &mut self,
        token: u64,
        save: PendingSave,
    ) -> Result<(), PersistQueueError> {
        let prior = self
            .commands
            .get_mut(&token)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, prior.retained_payload_bytes());
        self.payload_bytes = gauge_add(self.payload_bytes, save.command.retained_payload_bytes());
        *prior = PendingCommand::Save(save);
        if priority_barrier(prior) {
            self.priority_barriers.insert(token);
        } else {
            self.priority_barriers.remove(&token);
        }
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
        let keys = command.keys();
        for region in indexed_regions(&command, &keys) {
            valid &= self.by_region.entry(region).or_default().insert(token);
        }
        for key in keys {
            valid &= self.by_key.entry(key).or_default().insert(token);
        }
        if matches!(&command, PendingCommand::Load(_)) {
            valid &= self.reads.insert(token);
        } else {
            valid &= self.writes.insert(token);
        }
        if priority_barrier(&command) {
            valid &= self.priority_barriers.insert(token);
        }
        let previous = self.commands.insert(token, command);
        if !valid || previous.is_some() {
            tracing::error!("persistence restored duplicate pending owner; measurement invalid");
            self.payload_bytes = usize::MAX;
        }
        debug_assert!(valid && previous.is_none());
        if front {
            self.fifo.push_front(token);
        } else {
            self.fifo.push_back(token);
        }
    }

    pub(super) fn pop_front(&mut self) -> Result<Option<(u64, PendingCommand)>, PersistQueueError> {
        let Some(&token) = self.fifo.front() else {
            return Ok(None);
        };
        self.take(token).map(|command| Some((token, command)))
    }

    pub(super) fn take(&mut self, token: u64) -> Result<PendingCommand, PersistQueueError> {
        let position = self
            .fifo
            .iter()
            .position(|&queued| queued == token)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        let command = self
            .commands
            .get(&token)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        let keys = command.keys();
        let regions = indexed_regions(command, &keys);
        let read = matches!(command, PendingCommand::Load(_));
        let barrier = priority_barrier(command);
        if keys.iter().any(|key| {
            !self
                .by_key
                .get(key)
                .is_some_and(|tokens| tokens.contains(&token))
        }) || regions.iter().any(|key| {
            !self
                .by_region
                .get(key)
                .is_some_and(|tokens| tokens.contains(&token))
        }) || self.reads.contains(&token) != read
            || self.writes.contains(&token) == read
            || self.priority_barriers.contains(&token) != barrier
        {
            return Err(PersistQueueError::FinalSaveFenceMismatch);
        }
        let command = self
            .commands
            .remove(&token)
            .ok_or(PersistQueueError::FinalSaveFenceMismatch)?;
        self.fifo.remove(position);
        self.reads.remove(&token);
        self.writes.remove(&token);
        self.priority_barriers.remove(&token);
        if self.rejected == Some(token) {
            self.rejected = None;
        }
        for key in keys {
            remove_token(&mut self.by_key, &key, token);
        }
        for region in regions {
            remove_token(&mut self.by_region, &region, token);
        }
        self.save_count -= usize::from(matches!(command, PendingCommand::Save(_)));
        self.payload_bytes = gauge_sub(self.payload_bytes, command.retained_payload_bytes());
        Ok(command)
    }

    /// Rotating disjoint work cannot bypass a previously indexed key/region.
    pub(super) fn has_earlier(&self, command: &PendingCommand, token: u64) -> bool {
        let keys = command.keys();
        keys.iter().any(|key| earlier(&self.by_key, key, token))
            || indexed_regions(command, &keys)
                .iter()
                .any(|region| earlier(&self.by_region, region, token))
    }
}

// All actual chunk keys carry the same region footprint as the WAL owner,
// including a legacy Load. ARW-only generic chunk loads remain forbidden.
fn indexed_regions(command: &PendingCommand, keys: &BTreeSet<PersistKey>) -> BTreeSet<RegionKey> {
    let mut regions = command.regions();
    for key in keys {
        if let PersistKey::Chunk { world, chunk } = key {
            regions.insert((world.clone(), RegionCoord::from_chunk(chunk.x, chunk.z)));
        }
    }
    regions
}

// A coupled periodic checkpoint is atomic but has no final intents.
// Final-save and compaction barriers are not ordinary periodic writes.
fn priority_barrier(command: &PendingCommand) -> bool {
    match command {
        PendingCommand::Compact { .. } => true,
        PendingCommand::Save(PendingSave {
            command: SaveCommand::Player { final_save, .. },
            ..
        }) => final_save.is_some(),
        PendingCommand::Save(PendingSave {
            command: SaveCommand::Coupled { final_intents, .. },
            ..
        }) => !final_intents.is_empty(),
        _ => false,
    }
}

fn earlier<K: Ord>(map: &BTreeMap<K, BTreeSet<u64>>, key: &K, token: u64) -> bool {
    map.get(key)
        .and_then(BTreeSet::first)
        .is_some_and(|&first| first < token)
}
fn remove_token<K: Ord>(map: &mut BTreeMap<K, BTreeSet<u64>>, key: &K, token: u64) {
    if let Some(tokens) = map.get_mut(key) {
        tokens.remove(&token);
        if tokens.is_empty() {
            map.remove(key);
        }
    }
}

/// Failure owners retain actual snapshots, including permanent failures.
/// Read-only map deref preserves existing lookups; every mutation updates
/// the payload charge through these entrypoints.
#[derive(Default)]
pub(super) struct FailedSaves {
    entries: BTreeMap<PersistKey, (u64, PendingSave)>,
    pub(super) payload_bytes: usize,
}

impl std::ops::Deref for FailedSaves {
    type Target = BTreeMap<PersistKey, (u64, PendingSave)>;
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl FailedSaves {
    pub(super) fn insert(&mut self, key: PersistKey, token: u64, save: PendingSave) {
        let bytes = save.command.retained_payload_bytes();
        let previous = self.entries.insert(key, (token, save));
        if let Some((_, old)) = previous {
            self.payload_bytes =
                gauge_sub(self.payload_bytes, old.command.retained_payload_bytes());
        }
        self.payload_bytes = gauge_add(self.payload_bytes, bytes);
    }

    pub(super) fn remove(&mut self, key: &PersistKey) -> Option<(u64, PendingSave)> {
        let (token, save) = self.entries.remove(key)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, save.command.retained_payload_bytes());
        Some((token, save))
    }
}

/// The actual accepted save remains logically unsettled until its observed
/// completion. Only metadata and the transferred payload charge are retained
/// here; there is no duplicate of the worker-owned snapshot.
#[derive(Default)]
pub(super) struct FlightSaves {
    entries: BTreeMap<PersistKey, ((u64, SaveGen, u8), usize)>,
    pub(super) payload_bytes: usize,
}

impl FlightSaves {
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool {
        self.entries.contains_key(key)
    }
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn insert(
        &mut self,
        key: PersistKey,
        info: (u64, SaveGen, u8),
        payload_bytes: usize,
    ) {
        if self.entries.insert(key, (info, payload_bytes)).is_some() {
            // The dispatcher excludes same-key in-flight saves; replacement
            // could otherwise conceal an outstanding accepted owner.
            tracing::error!("persistence replaced live in-flight owner; measurement invalid");
            self.payload_bytes = usize::MAX;
        } else {
            self.payload_bytes = gauge_add(self.payload_bytes, payload_bytes);
        }
    }

    pub(super) fn remove(&mut self, key: &PersistKey) -> Option<(u64, SaveGen, u8)> {
        let (info, bytes) = self.entries.remove(key)?;
        self.payload_bytes = gauge_sub(self.payload_bytes, bytes);
        Some(info)
    }
}

/// ARW checkpoints are accepted atomically. The worker owns their payload;
/// the tick owner retains only exact completion identity and the single charge.
pub(super) enum ArwFlight {
    Coupled {
        tx_id: u64,
        infos: Vec<(PersistKey, SaveGen)>,
        regions: BTreeSet<RegionKey>,
        final_intents: Vec<FinalSaveIntent>,
        attempts: u8,
        payload_bytes: usize,
    },
    Compact {
        region: RegionKey,
        recovery: bool,
    },
}
impl ArwFlight {
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool {
        matches!(self,Self::Coupled {infos,..} if infos.iter().any(|(owned,_)|owned==key))
    }
    pub(super) fn payload_bytes(&self) -> usize {
        match self {
            Self::Coupled { payload_bytes, .. } => *payload_bytes,
            Self::Compact { .. } => 0,
        }
    }
}

/// Only a proven pre-intent limit may trigger a recovery compaction/retry.
/// Retain the original complete command; never split or regenerate it.
pub(super) enum RecoveryPhase {
    NeedCompact(RegionKey),
    Compacting(RegionKey),
    Retry,
    Permanent,
}
pub(super) struct ArwFailure {
    pub(super) save: PendingSave,
    pub(super) phase: RecoveryPhase,
    pub(super) payload_bytes: usize,
}
impl ArwFailure {
    pub(super) fn contains_key(&self, key: &PersistKey) -> bool {
        self.save
            .command
            .infos()
            .iter()
            .any(|(owned, _)| owned == key)
    }
    pub(super) fn payload_bytes(&self) -> usize {
        self.payload_bytes
    }
}
