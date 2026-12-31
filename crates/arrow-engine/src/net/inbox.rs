use arrow_protocol::RawPacket;
use std::collections::{BTreeMap, VecDeque};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxConfig {
    pub capacity_per_connection: usize,
    pub max_per_conn_per_tick: usize,
    pub max_global_per_tick: usize,
}

pub struct ConnectionInbox {
    capacity: usize,
    packets: VecDeque<InboundPacket>,
}

impl ConnectionInbox {
    pub fn new(capacity: usize) -> Self {
        Self { capacity, packets: VecDeque::new() }
    }

    pub fn try_push(&mut self, packet: InboundPacket) -> Result<(), InboundPacket> {
        if self.packets.len() >= self.capacity {
            return Err(packet);
        }
        self.packets.push_back(packet);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<InboundPacket> {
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
    metrics: InboxMetrics,
}

impl InboxScheduler {
    pub fn new(config: InboxConfig) -> Self {
        assert!(config.capacity_per_connection > 0 && config.max_per_conn_per_tick > 0 && config.max_global_per_tick > 0,
            "network inbox budgets must be positive");
        Self { config, inboxes: BTreeMap::new(), cursor: None, metrics: InboxMetrics::default() }
    }

    /// Registers an empty inbox, without replacing one containing packets.
    pub fn register(&mut self, id: ConnId) -> bool {
        use std::collections::btree_map::Entry;
        match self.inboxes.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(ConnectionInbox::new(self.config.capacity_per_connection));
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Hands pending input back to the owner for explicit disposition on disconnect.
    pub fn remove(&mut self, id: ConnId) -> Option<ConnectionInbox> {
        self.inboxes.remove(&id)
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
            Ok(()) => Ok(()),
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
        let mut ids: Vec<_> = self.inboxes.keys().copied().collect();
        if let Some(cursor) = self.cursor {
            let start = ids.partition_point(|id| *id <= cursor);
            if start < ids.len() {
                ids.rotate_left(start);
            }
        }
        let mut drained = Vec::new();
        let mut waits = Vec::new();
        let first = ids.first().copied();
        let mut last = None;
        let mut visited = 0;
        for id in ids.iter().copied() {
            if drained.len() >= self.config.max_global_per_tick {
                break;
            }
            visited += 1;
            last = Some(id);
            let inbox = self.inboxes.get_mut(&id).expect("id from inbox map");
            let budget = self.config.max_per_conn_per_tick.min(self.config.max_global_per_tick - drained.len());
            for _ in 0..budget {
                let Some(packet) = inbox.pop() else { break };
                let wait = tick.saturating_sub(packet.arrival_tick);
                self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(wait);
                waits.push(wait);
                drained.push((id, packet));
            }
        }
        // A full traversal advances the next starting point by one. A truncated
        // traversal advances past the last considered connection.
        self.cursor = if visited == ids.len() { first } else { last.or(self.cursor) };
        self.metrics.deferred_count += self.inboxes.values().map(|inbox| inbox.len() as u64).sum::<u64>();
        // Also measure the age of the oldest outstanding packet in every FIFO.
        for inbox in self.inboxes.values() {
            if let Some(oldest) = inbox.packets.front() {
                self.metrics.max_wait_ticks = self.metrics.max_wait_ticks.max(tick.saturating_sub(oldest.arrival_tick));
            }
        }
        waits.sort_unstable();
        self.metrics.p99_wait_ticks = if waits.is_empty() {
            0
        } else {
            waits[(waits.len() * 99).div_ceil(100) - 1]
        };
        drained
    }

    pub fn metrics(&self) -> &InboxMetrics {
        &self.metrics
    }

    /// Network boundary uses this for measured transport-overflow events.
    pub fn metrics_mut(&mut self) -> &mut InboxMetrics {
        &mut self.metrics
    }
}
