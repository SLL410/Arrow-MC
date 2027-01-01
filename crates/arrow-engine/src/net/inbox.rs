use arrow_protocol::RawPacket;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};
use std::time::Instant;

const WAIT_US_WINDOW_CAPACITY: usize = 4_096;
const SMALL_WAIT_BUCKETS: usize = 4_096;
const SMALL_WAIT_WORDS: usize = SMALL_WAIT_BUCKETS / 64;

/// Exact microsecond histogram for the bounded recent-wait window.
/// Values below 4096 us update in O(1) via a flat array + 64-word bitmap;
/// higher waits spill into a BTreeMap with identical nearest-rank semantics.
struct WaitHistogram {
    small: Box<[u32]>,
    small_bitmap: [u64; SMALL_WAIT_WORDS],
    overflow: BTreeMap<u64, u32>,
    overflow_count: usize,
}

impl WaitHistogram {
    fn new() -> Self {
        Self {
            small: vec![0u32; SMALL_WAIT_BUCKETS].into_boxed_slice(),
            small_bitmap: [0u64; SMALL_WAIT_WORDS],
            overflow: BTreeMap::new(),
            overflow_count: 0,
        }
    }

    fn insert(&mut self, wait: u64) {
        if let Ok(index) = usize::try_from(wait)
            && index < SMALL_WAIT_BUCKETS
        {
            let slot = &mut self.small[index];
            if *slot == 0 {
                self.small_bitmap[index >> 6] |= 1u64 << (index & 63);
            }
            *slot += 1;
        } else {
            *self.overflow.entry(wait).or_default() += 1;
            self.overflow_count += 1;
        }
    }

    fn remove(&mut self, wait: u64) {
        if let Ok(index) = usize::try_from(wait)
            && index < SMALL_WAIT_BUCKETS
        {
            let slot = &mut self.small[index];
            debug_assert!(
                *slot > 0,
                "evicted wait sample missing from small histogram"
            );
            *slot = slot.saturating_sub(1);
            if *slot == 0 {
                self.small_bitmap[index >> 6] &= !(1u64 << (index & 63));
            }
        } else if let Entry::Occupied(mut entry) = self.overflow.entry(wait) {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
            self.overflow_count = self.overflow_count.saturating_sub(1);
        }
    }

    fn p99(&self, len: usize) -> u64 {
        if len == 0 {
            return 0;
        }
        let mut from_top = len - (len * 99).div_ceil(100);
        if from_top < self.overflow_count {
            for (&wait, &count) in self.overflow.iter().rev() {
                let count = count as usize;
                if from_top < count {
                    return wait;
                }
                from_top -= count;
            }
        }
        from_top = from_top.saturating_sub(self.overflow_count);
        for word_index in (0..SMALL_WAIT_WORDS).rev() {
            let mut word = self.small_bitmap[word_index];
            while word != 0 {
                let bit = 63 - word.leading_zeros() as usize;
                let index = (word_index << 6) | bit;
                let count = self.small[index] as usize;
                if from_top < count {
                    return index as u64;
                }
                from_top -= count;
                word &= !(1u64 << bit);
            }
        }
        0
    }
}

/// Unique within one listener lifetime; never reused on reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConnId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundPacket {
    pub arrival_tick: u64,
    pub packet: RawPacket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverloadAction {
    DeferToNextTick,
    RejectWithResync,
    DisconnectFlooder,
}

/// The caller retains the original input and must perform the named action.
/// A deferred packet must be retried before any later input on that connection.
#[derive(Debug, PartialEq, Eq)]
pub enum EnqueueFailure {
    UnknownConnection(InboundPacket),
    Overloaded {
        action: OverloadAction,
        packet: InboundPacket,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InboxMetrics {
    /// Packet-ticks deferred by scheduler budgets or explicit overflow deferral.
    pub deferred_count: u64,
    pub rejected_count: u64,
    pub kicked_flood_count: u64,
    /// Lifetime high-water mark of observed input wait.
    pub max_wait_ticks: u64,
    /// Exact p99 of packets serviced in the most recent drain (zero if empty).
    pub p99_wait_ticks: u64,
    pub critical_overflows: u64,
    pub visual_drops: u64,
}

/// Real service wait in microseconds: lifetime sample count and maximum,
/// nearest-rank p99 of the bounded recent service window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WaitUsSummary {
    pub samples: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxConfig {
    pub capacity_per_connection: usize,
    pub max_per_conn_per_tick: usize,
    pub max_global_per_tick: usize,
}

pub struct ConnectionInbox {
    capacity: usize,
    packets: VecDeque<(InboundPacket, Instant)>,
}

impl ConnectionInbox {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            packets: VecDeque::new(),
        }
    }

    pub fn try_push(&mut self, packet: InboundPacket) -> Result<(), InboundPacket> {
        if self.packets.len() >= self.capacity {
            return Err(packet);
        }
        self.packets.push_back((packet, Instant::now()));
        Ok(())
    }

    pub fn pop(&mut self) -> Option<InboundPacket> {
        self.pop_timed().map(|(packet, _)| packet)
    }

    fn pop_timed(&mut self) -> Option<(InboundPacket, Instant)> {
        self.packets.pop_front()
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    pub fn remaining_capacity(&self) -> usize {
        self.capacity - self.len()
    }
}

/// Tick-owned scheduler. No shared game state or blocking locks.
/// Rotation is by sorted connection ID, independent of registration order.
pub struct InboxScheduler {
    config: InboxConfig,
    inboxes: BTreeMap<ConnId, ConnectionInbox>,
    // Exactly the inboxes owning at least one pending packet.
    non_empty: BTreeSet<ConnId>,
    // Reused active traversal IDs; capacity grows on registration, not drain.
    active_ids: Vec<ConnId>,
    // Start strictly after this ID; missing/disconnected cursor IDs are valid.
    cursor: Option<ConnId>,
    // Sorted IDs are maintained only on register/remove. The next starting
    // index is derived from the cursor, including when its ID has departed.
    ids: Vec<ConnId>,
    next_start: usize,
    waits: Vec<u64>,
    recent_wait_us: VecDeque<u64>,
    wait_hist: WaitHistogram,
    cached_wait_p99_us: u64,
    wait_us_samples: u64,
    max_wait_us: u64,
    queued_packets: usize,
    metrics: InboxMetrics,
}

impl InboxScheduler {
    pub fn new(config: InboxConfig) -> Self {
        assert!(
            config.capacity_per_connection > 0
                && config.max_per_conn_per_tick > 0
                && config.max_global_per_tick > 0,
            "network inbox budgets must be positive"
        );
        Self {
            config,
            inboxes: BTreeMap::new(),
            non_empty: BTreeSet::new(),
            active_ids: Vec::new(),
            cursor: None,
            ids: Vec::new(),
            next_start: 0,
            waits: Vec::new(),
            recent_wait_us: VecDeque::with_capacity(WAIT_US_WINDOW_CAPACITY),
            wait_hist: WaitHistogram::new(),
            cached_wait_p99_us: 0,
            wait_us_samples: 0,
            max_wait_us: 0,
            queued_packets: 0,
            metrics: InboxMetrics::default(),
        }
    }

    // Lifecycle changes may insert before the cursor or remove its ID.
    // Keep the original strict successor + wrap rule in either case.
    fn refresh_start(&mut self) {
        self.next_start = self
            .cursor
            .map_or(0, |cursor| self.ids.partition_point(|&id| id <= cursor));
        if self.next_start == self.ids.len() {
            self.next_start = 0;
        }
    }

    /// Registers an empty inbox, without replacing one containing packets.
    pub fn register(&mut self, id: ConnId) -> bool {
        match self.inboxes.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(ConnectionInbox::new(self.config.capacity_per_connection));
                let index = self.ids.partition_point(|&existing| existing < id);
                self.ids.insert(index, id);
                self.active_ids.clear();
                self.active_ids.reserve(self.ids.len());
                self.refresh_start();
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Hands pending input back to the owner for explicit disposition on disconnect.
    pub fn remove(&mut self, id: ConnId) -> Option<ConnectionInbox> {
        let inbox = self.inboxes.remove(&id)?;
        self.queued_packets -= inbox.len();
        self.non_empty.remove(&id);
        let index = self.ids.binary_search(&id).expect("id from inbox map");
        self.ids.remove(index);
        self.refresh_start();
        Some(inbox)
    }

    pub fn remaining_capacity(&self, id: ConnId) -> Option<usize> {
        self.inboxes
            .get(&id)
            .map(ConnectionInbox::remaining_capacity)
    }

    /// Pull available packets from one live transport queue into its registered
    /// inbox with a single map lookup, stopping strictly at remaining capacity.
    pub fn enqueue_available(
        &mut self,
        id: ConnId,
        mut next_packet: impl FnMut() -> Option<InboundPacket>,
    ) -> Option<usize> {
        let inbox = self.inboxes.get_mut(&id)?;
        let mut remaining = inbox.remaining_capacity();
        if remaining == 0 {
            return Some(0);
        }
        let was_empty = inbox.is_empty();
        let mut pushed = 0usize;
        while remaining != 0 {
            let Some(packet) = next_packet() else { break };
            if inbox.try_push(packet).is_err() {
                break;
            }
            pushed += 1;
            remaining -= 1;
        }
        if pushed != 0 {
            if was_empty {
                self.non_empty.insert(id);
            }
            self.queued_packets += pushed;
        }
        Some(pushed)
    }

    pub fn enqueue(
        &mut self,
        id: ConnId,
        packet: InboundPacket,
        action: OverloadAction,
    ) -> Result<(), EnqueueFailure> {
        let Some(inbox) = self.inboxes.get_mut(&id) else {
            return Err(EnqueueFailure::UnknownConnection(packet));
        };
        let was_empty = inbox.is_empty();
        match inbox.try_push(packet) {
            Ok(()) => {
                if was_empty {
                    self.non_empty.insert(id);
                }
                self.queued_packets += 1;
                Ok(())
            }
            Err(packet) => {
                match action {
                    OverloadAction::DeferToNextTick => self.metrics.deferred_count += 1,
                    OverloadAction::RejectWithResync => self.metrics.rejected_count += 1,
                    OverloadAction::DisconnectFlooder => self.metrics.kicked_flood_count += 1,
                }
                Err(EnqueueFailure::Overloaded { action, packet })
            }
        }
    }

    /// Returns actual packets to the tick dispatcher in deterministic execution
    /// order. Each connection's FIFO is preserved across successive ticks.
    pub fn drain_tick(&mut self, tick: u64) -> Vec<(ConnId, InboundPacket)> {
        self.waits.clear();
        let start = self.next_start;
        if self.queued_packets == 0 {
            // Exactly the full traversal's cursor advance, even when no
            // packets are visited; lifetime max and deferred count stay put.
            self.cursor = self.ids.get(start).copied();
            self.next_start = if start + 1 < self.ids.len() {
                start + 1
            } else {
                0
            };
            self.metrics.p99_wait_ticks = 0;
            return Vec::new();
        }
        let mut drained = Vec::new();
        let mut small_tick_waits = [0u32; 64];
        let start_id = self.ids[start];
        self.active_ids.clear();
        self.active_ids.extend(
            self.non_empty
                .range(start_id..)
                .copied()
                .chain(self.non_empty.range(..start_id).copied()),
        );
        debug_assert!(!self.active_ids.is_empty());
        let mut last = start_id;
        for &id in &self.active_ids {
            if drained.len() >= self.config.max_global_per_tick {
                break;
            }
            last = id;
            let inbox = self.inboxes.get_mut(&id).expect("id from inbox map");
            let budget = self
                .config
                .max_per_conn_per_tick
                .min(self.config.max_global_per_tick - drained.len());
            for _ in 0..budget {
                let Some((packet, enqueued_at)) = inbox.pop_timed() else {
                    break;
                };
                let wait_us = enqueued_at.elapsed().as_micros().min(u64::MAX as u128) as u64;
                record_wait_us(&mut self.recent_wait_us, &mut self.wait_hist, wait_us);
                self.wait_us_samples = self.wait_us_samples.saturating_add(1);
                self.max_wait_us = self.max_wait_us.max(wait_us);
                let wait = tick.saturating_sub(packet.arrival_tick);
                self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(wait);
                if let Ok(bucket) = usize::try_from(wait)
                    && bucket < small_tick_waits.len()
                {
                    small_tick_waits[bucket] += 1;
                } else {
                    self.waits.push(wait);
                }
                self.queued_packets -= 1;
                drained.push((id, packet));
            }
            if inbox.is_empty() {
                self.non_empty.remove(&id);
            }
        }
        self.active_ids.clear();
        // When the cap is not hit, the original loop traverses EVERY ID,
        // including trailing empty inboxes. If it is hit, the next iteration
        // stops before counting another ID. Recover that exact visited length
        // from the last serviced connection in the full sorted membership.
        let visited = if drained.len() < self.config.max_global_per_tick {
            self.ids.len()
        } else {
            let Ok(last_index) = self.ids.binary_search(&last) else {
                unreachable!("active inbox missing from sorted membership");
            };
            if last_index >= start {
                last_index - start + 1
            } else {
                self.ids.len() - start + last_index + 1
            }
        };
        let full = visited == self.ids.len();
        self.cursor = Some(if full { start_id } else { last });
        self.next_start = (start + if full { 1 } else { visited }) % self.ids.len();
        if !drained.is_empty() {
            self.cached_wait_p99_us = self.wait_hist.p99(self.recent_wait_us.len());
        }
        self.metrics.deferred_count += self.queued_packets as u64;
        // Also measure the age of the oldest outstanding packet in every FIFO.
        if self.queued_packets != 0 {
            for id in &self.non_empty {
                if let Some((oldest, _)) = self.inboxes[id].packets.front() {
                    self.metrics.max_wait_ticks = self
                        .metrics
                        .max_wait_ticks
                        .max(tick.saturating_sub(oldest.arrival_tick));
                }
            }
        }
        let total_waits = drained.len();
        self.metrics.p99_wait_ticks = if total_waits == 0 {
            0
        } else {
            let mut from_top = total_waits - (total_waits * 99).div_ceil(100);
            if from_top < self.waits.len() {
                let target = self.waits.len() - 1 - from_top;
                *self.waits.select_nth_unstable(target).1
            } else {
                from_top -= self.waits.len();
                let mut found = 0u64;
                for (bucket, &count) in small_tick_waits.iter().enumerate().rev() {
                    let count = count as usize;
                    if from_top < count {
                        found = bucket as u64;
                        break;
                    }
                    from_top -= count;
                }
                found
            }
        };
        drained
    }

    /// Exact cached nearest rank of the same bounded FIFO sample window.
    /// No mutation, sorting, sample copy or allocation on the read path.
    pub fn wait_us_summary(&self) -> WaitUsSummary {
        WaitUsSummary {
            samples: self.wait_us_samples,
            p99_us: self.cached_wait_p99_us,
            max_us: self.max_wait_us,
        }
    }

    /// Exact queued packet count in this scheduler, excluding transport and
    /// already-drained engine staging queues.
    pub fn pending_packets(&self) -> usize {
        self.queued_packets
    }

    pub fn metrics(&self) -> &InboxMetrics {
        &self.metrics
    }

    /// Network boundary uses this for measured transport-overflow events.
    pub fn metrics_mut(&mut self) -> &mut InboxMetrics {
        &mut self.metrics
    }
}

// The FIFO is the eviction owner. The histogram represents exactly its
// values, including duplicates; it never grows beyond the bounded window.
fn record_wait_us(recent: &mut VecDeque<u64>, histogram: &mut WaitHistogram, wait: u64) {
    if recent.len() == WAIT_US_WINDOW_CAPACITY
        && let Some(evicted) = recent.pop_front()
    {
        histogram.remove(evicted);
    }
    recent.push_back(wait);
    histogram.insert(wait);
}

#[cfg(test)]
mod wait_histogram_tests {
    use super::*;

    #[test]
    fn window_eviction_preserves_nearest_rank_across_bitmap_and_overflow() {
        let n = WAIT_US_WINDOW_CAPACITY;
        let edge = [0, 1, 63, 64, 4095, 4096, u64::MAX];
        let stream: Vec<u64> = (0..2 * n)
            .map(|i| if i < n { edge[i % edge.len()] } else { 0 })
            .collect();
        let (mut q, mut h) = (VecDeque::new(), WaitHistogram::new());
        assert_eq!(h.p99(0), 0);
        for (i, &v) in stream.iter().enumerate() {
            record_wait_us(&mut q, &mut h, v);
            if i >= 100 && i % 100 != 99 && i != 2 * n - 1 {
                continue;
            }
            let want = &stream[(i + 1).saturating_sub(n)..=i];
            assert!(q.iter().copied().eq(want.iter().copied()));
            let mut sorted = want.to_vec();
            sorted.sort_unstable();
            assert_eq!(
                h.p99(q.len()),
                sorted[(99 * want.len()).div_ceil(100) - 1],
                "sample {i}"
            );
        }
        assert!(h.overflow.is_empty());
        assert_eq!(h.overflow_count, 0);
        assert_eq!(h.small[0] as usize, n);
        assert!(h.small[1..].iter().all(|&x| x == 0));
        assert_eq!(h.small_bitmap[0], 1);
        assert!(h.small_bitmap[1..].iter().all(|&x| x == 0));
    }
}
