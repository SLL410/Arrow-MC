use arrow_protocol::RawPacket;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};
use std::time::Instant;

const WAIT_US_WINDOW_CAPACITY: usize = 4_096;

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
    Overloaded { action: OverloadAction, packet: InboundPacket },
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
        Self { capacity, packets: VecDeque::new() }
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
    wait_hist: BTreeMap<u64, u32>,
    cached_wait_p99_us: u64,
    wait_us_samples: u64,
    max_wait_us: u64,
    queued_packets: usize,
    metrics: InboxMetrics,
}

impl InboxScheduler {
    pub fn new(config: InboxConfig) -> Self {
        assert!(config.capacity_per_connection > 0 && config.max_per_conn_per_tick > 0 && config.max_global_per_tick > 0,
            "network inbox budgets must be positive");
        Self {
            config, inboxes: BTreeMap::new(), non_empty: BTreeSet::new(), active_ids: Vec::new(),
            cursor: None, ids: Vec::new(), next_start: 0, waits: Vec::new(),
            recent_wait_us: VecDeque::with_capacity(WAIT_US_WINDOW_CAPACITY),
            wait_hist: BTreeMap::new(), cached_wait_p99_us: 0,
            wait_us_samples: 0, max_wait_us: 0,
            queued_packets: 0, metrics: InboxMetrics::default(),
        }
    }

    // Lifecycle changes may insert before the cursor or remove its ID.
    // Keep the original strict successor + wrap rule in either case.
    fn refresh_start(&mut self) {
        self.next_start = self.cursor.map_or(0, |cursor| self.ids.partition_point(|&id| id <= cursor));
        if self.next_start == self.ids.len() { self.next_start = 0; }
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
        self.inboxes.get(&id).map(ConnectionInbox::remaining_capacity)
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
                if was_empty { self.non_empty.insert(id); }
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
            self.next_start = if start + 1 < self.ids.len() { start + 1 } else { 0 };
            self.metrics.p99_wait_ticks = 0;
            return Vec::new();
        }
        let mut drained = Vec::new();
        let start_id = self.ids[start];
        self.active_ids.clear();
        self.active_ids.extend(self.non_empty.range(start_id..).copied()
            .chain(self.non_empty.range(..start_id).copied()));
        debug_assert!(!self.active_ids.is_empty());
        let mut last = start_id;
        for &id in &self.active_ids {
            if drained.len() >= self.config.max_global_per_tick {
                break;
            }
            last = id;
            let inbox = self.inboxes.get_mut(&id).expect("id from inbox map");
            let budget = self.config.max_per_conn_per_tick.min(self.config.max_global_per_tick - drained.len());
            for _ in 0..budget {
                let Some((packet, enqueued_at)) = inbox.pop_timed() else { break };
                let wait_us = enqueued_at.elapsed().as_micros().min(u64::MAX as u128) as u64;
                record_wait_us(&mut self.recent_wait_us, &mut self.wait_hist, wait_us);
                self.wait_us_samples = self.wait_us_samples.saturating_add(1);
                self.max_wait_us = self.max_wait_us.max(wait_us);
                let wait = tick.saturating_sub(packet.arrival_tick);
                self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(wait);
                self.waits.push(wait);
                self.queued_packets -= 1;
                drained.push((id, packet));
            }
            if inbox.is_empty() { self.non_empty.remove(&id); }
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
            if last_index >= start { last_index - start + 1 }
            else { self.ids.len() - start + last_index + 1 }
        };
        let full = visited == self.ids.len();
        self.cursor = Some(if full { start_id } else { last });
        self.next_start = (start + if full { 1 } else { visited }) % self.ids.len();
        if !drained.is_empty() {
            self.cached_wait_p99_us = wait_us_p99(self.recent_wait_us.len(), &self.wait_hist);
        }
        self.metrics.deferred_count += self.queued_packets as u64;
        // Also measure the age of the oldest outstanding packet in every FIFO.
        if self.queued_packets != 0 {
            for id in &self.non_empty {
                if let Some((oldest, _)) = self.inboxes[id].packets.front() {
                    self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(tick.saturating_sub(oldest.arrival_tick));
                }
            }
        }
        self.waits.sort_unstable();
        self.metrics.p99_wait_ticks = if self.waits.is_empty() {
            0
        } else {
            self.waits[(self.waits.len() * 99).div_ceil(100) - 1]
        };
        drained
    }

    /// Exact cached nearest rank of the same bounded FIFO sample window.
    /// No mutation, sorting, sample copy or allocation on the read path.
    pub fn wait_us_summary(&self) -> WaitUsSummary {
        WaitUsSummary { samples: self.wait_us_samples, p99_us: self.cached_wait_p99_us, max_us: self.max_wait_us }
    }

    /// Exact queued packet count in this scheduler, excluding transport and
    /// already-drained engine staging queues.
    pub fn pending_packets(&self) -> usize { self.queued_packets }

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
fn record_wait_us(recent: &mut VecDeque<u64>, histogram: &mut BTreeMap<u64, u32>, wait: u64) {
    if recent.len() == WAIT_US_WINDOW_CAPACITY
        && let Some(evicted) = recent.pop_front()
    {
        let Entry::Occupied(mut entry) = histogram.entry(evicted) else {
            unreachable!("evicted wait sample missing from histogram");
        };
        if *entry.get() == 1 { entry.remove(); }
        else { *entry.get_mut() -= 1; }
    }
    recent.push_back(wait);
    *histogram.entry(wait).or_default() += 1;
}

// Nearest-rank index from the bottom is ceil(99 * len / 100) - 1.
// Walk down from the top, counting exact multiplicities: at most 41
// distinct positive-frequency entries for the 4096-sample window.
fn wait_us_p99(len: usize, histogram: &BTreeMap<u64, u32>) -> u64 {
    if len == 0 { return 0; }
    let mut from_top = len - (len * 99).div_ceil(100);
    for (&wait, &count) in histogram.iter().rev() {
        let count = count as usize;
        if from_top < count { return wait; }
        from_top -= count;
    }
    unreachable!("wait histogram does not cover the FIFO sample rank");
}
