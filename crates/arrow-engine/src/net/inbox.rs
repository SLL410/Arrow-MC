use arrow_protocol::RawPacket;
use std::collections::{BTreeMap, VecDeque};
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
    // Start strictly after this ID; missing/disconnected cursor IDs are valid.
    cursor: Option<ConnId>,
    // Sorted IDs are maintained only on register/remove. The next starting
    // index is derived from the cursor, including when its ID has departed.
    ids: Vec<ConnId>,
    next_start: usize,
    waits: Vec<u64>,
    recent_wait_us: VecDeque<u64>,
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
            config, inboxes: BTreeMap::new(), cursor: None, ids: Vec::new(),
            next_start: 0, waits: Vec::new(),
            recent_wait_us: VecDeque::with_capacity(WAIT_US_WINDOW_CAPACITY),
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
        use std::collections::btree_map::Entry;
        match self.inboxes.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(ConnectionInbox::new(self.config.capacity_per_connection));
                let index = self.ids.partition_point(|&existing| existing < id);
                self.ids.insert(index, id);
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
        match inbox.try_push(packet) {
            Ok(()) => {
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
        let first = self.ids.get(start).copied();
        let mut last = None;
        let mut visited = 0;
        for id in self.ids[start..].iter().chain(&self.ids[..start]).copied() {
            if drained.len() >= self.config.max_global_per_tick {
                break;
            }
            visited += 1;
            last = Some(id);
            let inbox = self.inboxes.get_mut(&id).expect("id from inbox map");
            let budget = self.config.max_per_conn_per_tick.min(self.config.max_global_per_tick - drained.len());
            for _ in 0..budget {
                let Some((packet, enqueued_at)) = inbox.pop_timed() else { break };
                let wait_us = enqueued_at.elapsed().as_micros().min(u64::MAX as u128) as u64;
                if self.recent_wait_us.len() == WAIT_US_WINDOW_CAPACITY {
                    let _ = self.recent_wait_us.pop_front();
                }
                self.recent_wait_us.push_back(wait_us);
                self.wait_us_samples = self.wait_us_samples.saturating_add(1);
                self.max_wait_us = self.max_wait_us.max(wait_us);
                let wait = tick.saturating_sub(packet.arrival_tick);
                self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(wait);
                self.waits.push(wait);
                self.queued_packets -= 1;
                drained.push((id, packet));
            }
        }
        // A full traversal advances the next starting point by one. A truncated
        // traversal advances past the last considered connection.
        self.cursor = if visited == self.ids.len() { first } else { last.or(self.cursor) };
        self.next_start = (start + if visited == self.ids.len() { 1 } else { visited }) % self.ids.len();
        self.metrics.deferred_count += self.queued_packets as u64;
        // Also measure the age of the oldest outstanding packet in every FIFO.
        if self.queued_packets != 0 {
            for inbox in self.inboxes.values() {
                if let Some((oldest, _)) = inbox.packets.front() {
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

    /// Read-only summary: selecting the exact nearest rank from a bounded
    /// snapshot does not reorder the FIFO sample window.
    pub fn wait_us_summary(&self) -> WaitUsSummary {
        let mut samples: Vec<u64> = self.recent_wait_us.iter().copied().collect();
        let p99_us = if samples.is_empty() {
            0
        } else {
            let rank = (samples.len() * 99).div_ceil(100) - 1;
            *samples.select_nth_unstable(rank).1
        };
        WaitUsSummary { samples: self.wait_us_samples, p99_us, max_us: self.max_wait_us }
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
