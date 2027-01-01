use super::codec::{ConfigurationPackets, PreparedConfiguration};
use super::phase::TeleportIds;
use super::{ConnId, InboundPacket, InboxMetrics};
use crate::config::DEFAULT_MAX_OUTBOUND_BYTES;
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::EncodedPacket;
use arrow_protocol::packets::config::ClientInformation;
use arrow_protocol::packets::status::StatusPayload;
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
// R2 boundary: socket tasks publish an immutable Play identity and transport
// counters to the tick thread; no mutable game/player/world state is shared.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpSocket, TcpStream, ToSocketAddrs, lookup_host};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

// Private listener children share only the net boundary's transport ownership.
#[path = "connection_io.rs"]
mod connection_io;
#[path = "play_io.rs"]
mod play_io;
#[path = "session.rs"]
mod session;
pub(super) use play_io::KeepAliveConfig;

// Private listener child in the net boundary; avoid a public module export.
#[path = "outbound_budget.rs"]
mod outbound_budget;
use outbound_budget::ChargedFrame;
pub(crate) use outbound_budget::PreparedCriticalBatch;

#[derive(Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    PeerClosed,
    StatusComplete,
    LoginDenied,
    PacketFlood,
    OwnerClosed,
    NegotiationTimeout,
    Timeout(String),
    ServerShutdown,
    Transport(String),
    Protocol(String),
}

/// Explicit tick-owned admission decision. N1 only supports an explicitly
/// enabled offline login policy; online authentication is not implemented.
#[derive(Debug)]
pub enum LoginDecision {
    Accept {
        player_id: PlayerId,
        conn_gen: ConnGen,
        session_id: Uuid,
    },
    Deny {
        reason: String,
    },
}

/// Lifecycle/control events never share an input packet queue. Socket tasks
/// enqueue them synchronously into an unbounded channel; the number of pending
/// Connected endpoints is bounded by admission permits held by each endpoint.
pub enum LifecycleEvent {
    Connected {
        conn: ConnId,
        peer: SocketAddr,
        io: ConnectionIo,
    },
    StatusRequested {
        conn: ConnId,
        respond: oneshot::Sender<StatusPayload>,
    },
    LoginRequested {
        conn: ConnId,
        username: String,
        uuid: Uuid,
        respond: oneshot::Sender<LoginDecision>,
    },
    LoginComplete {
        conn: ConnId,
        username: String,
        uuid: Uuid,
        player_id: PlayerId,
        conn_gen: ConnGen,
    },
    ConfigComplete {
        conn: ConnId,
        player_id: PlayerId,
        conn_gen: ConnGen,
        information: Option<ClientInformation>,
    },
    Disconnected {
        conn: ConnId,
        reason: DisconnectReason,
    },
}

/// These budgets must be explicitly chosen by the server configuration.
#[derive(Debug, Clone)]
pub struct ListenerConfig {
    pub max_connections: usize,
    pub packet_capacity: usize,
    pub critical_capacity: usize,
    pub visual_capacity: usize,
    pub negotiation_timeout: Duration,
    pub compression_threshold: Option<usize>,
    pub offline_login: bool,
}

impl ListenerConfig {
    fn validate(&self) -> io::Result<()> {
        if self.max_connections == 0
            || self.max_connections > Semaphore::MAX_PERMITS
            || self.packet_capacity == 0
            || self.critical_capacity == 0
            || self.visual_capacity == 0
            || self.critical_capacity.saturating_add(self.visual_capacity) > Semaphore::MAX_PERMITS
            || self.negotiation_timeout.is_zero()
            || self
                .compression_threshold
                .is_some_and(|n| i32::try_from(n).is_err())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid network capacity, timeout, or compression threshold",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct BoundaryCounters {
    tick: AtomicU64,
    refused_connections: AtomicU64,
    packet_floods: AtomicU64,
    retained_visual_drops: AtomicU64,
    retained_critical_overflows: AtomicU64,
}

/// Tick-thread receive endpoint; all methods are non-blocking.
pub struct NetHandle {
    lifecycle: Receiver<LifecycleEvent>,
    counters: Arc<BoundaryCounters>,
}

impl NetHandle {
    pub fn try_recv_lifecycle(&self) -> Result<LifecycleEvent, TryRecvError> {
        self.lifecycle.try_recv()
    }

    pub fn publish_tick(&self, tick: u64) {
        self.counters.tick.store(tick, Ordering::Relaxed);
    }

    /// Merge transport overflow deltas once per tick into scheduler metrics.
    pub fn collect_overflow_metrics(&self, metrics: &mut InboxMetrics) {
        metrics.rejected_count += self.counters.refused_connections.swap(0, Ordering::Relaxed);
        let floods = self.counters.packet_floods.swap(0, Ordering::Relaxed);
        metrics.rejected_count += floods;
        metrics.kicked_flood_count += floods;
        metrics.visual_drops = metrics.visual_drops.saturating_add(
            self.counters
                .retained_visual_drops
                .swap(0, Ordering::Relaxed),
        );
        metrics.critical_overflows = metrics.critical_overflows.saturating_add(
            self.counters
                .retained_critical_overflows
                .swap(0, Ordering::Relaxed),
        );
    }
}

pub(super) fn lifecycle_channel() -> (Sender<LifecycleEvent>, NetHandle) {
    // R9 lifecycle: non-droppable connection admission/disconnect channel (spec §3.7 / R9)
    let (sender, lifecycle) = unbounded();
    (
        sender,
        NetHandle {
            lifecycle,
            counters: Arc::new(BoundaryCounters::default()),
        },
    )
}

#[derive(Debug)]
pub enum OutboundError {
    /// The critical frame was not queued; the caller retains it to retry in FIFO
    /// order (or explicitly disconnect). Never replace a critical frame silently.
    CriticalFull(EncodedPacket),
    /// Visual-only performance policy explicitly counted this dropped frame.
    VisualDropped,
    /// Connection ended; do not replay old frames into another generation.
    Closed,
}

#[derive(Debug, Clone, Copy)]
enum FrameClass {
    Critical,
    Visual,
}

#[derive(Clone, Copy)]
struct DeliveryIdentity {
    conn: ConnId,
    player: PlayerId,
    generation: ConnGen,
}

/// Read-only view of this socket's successfully written and flushed Play
/// frames, bound to the authoritative identity from completed negotiation.
/// None means not in Play, disconnected, or a different connection/generation.
pub struct ConnDeliveryCounter {
    identity: OnceLock<DeliveryIdentity>,
    active: AtomicBool,
    packets: AtomicU64,
    system_chat: AtomicU64,
}

// R2 boundary: one logical encoded-byte budget spans the tick-owned
// retained suffix, socket queues and the writer's not-yet-flushed batch.
// No player/world data is shared and transport KeepAlive is independent.
struct OutboundBudget {
    limit: usize,
    used: AtomicUsize,
}
impl OutboundBudget {
    fn can_reserve(&self, bytes: usize) -> bool {
        self.used
            .load(Ordering::Relaxed)
            .checked_add(bytes)
            .is_some_and(|next| next <= self.limit)
    }

    fn reserve(&self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = current
                .checked_add(bytes)
                .filter(|&next| next <= self.limit)
            else {
                return false;
            };
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    fn release(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            let next = current
                .checked_sub(bytes)
                .expect("outbound byte ownership underflow");
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }
}

// R2 boundary: physical packet occupancy is shared only between the tick
// producer and socket consumer. A queue entry may contain several packets,
// but neither it nor the writer's unstaged suffix may conceal any slot.
struct FrameCredits {
    limit: usize,
    used: AtomicUsize,
}
impl FrameCredits {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
        }
    }

    fn can_reserve(&self, count: usize) -> bool {
        self.used
            .load(Ordering::Relaxed)
            .checked_add(count)
            .is_some_and(|next| next <= self.limit)
    }

    fn reserve(&self, count: usize) -> bool {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(count).filter(|&next| next <= self.limit)
            })
            .is_ok()
    }

    fn release(&self, count: usize) {
        if count == 0 {
            return;
        }
        assert!(
            self.used
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| used
                    .checked_sub(count))
                .is_ok(),
            "outbound packet credit underflow"
        );
    }
}

/// Tick-owned connection endpoint (not Clone, so one ordered outbound producer).
pub struct ConnectionIo {
    packets: Receiver<InboundPacket>,
    critical: mpsc::Sender<ChargedFrame>,
    visual: mpsc::Sender<ChargedFrame>,
    critical_credits: Arc<FrameCredits>,
    visual_credits: Arc<FrameCredits>,
    budget: Arc<OutboundBudget>,
    retained_bytes: usize,
    budget_closed: watch::Sender<bool>,
    counters: Arc<BoundaryCounters>,
    // One order notification per enqueued entry, including a contiguous
    // batch. Packet credits still bound the physical packet count in both
    // queues and any unstaged batch suffix by the original capacities.
    order: Option<mpsc::Sender<FrameClass>>,
    compression: Option<usize>,
    teleports: TeleportIds,
    delivery: Arc<ConnDeliveryCounter>,
    _admission: Arc<OwnedSemaphorePermit>,
}

pub(super) struct SocketQueues {
    pub(super) packets: Sender<InboundPacket>,
    critical: mpsc::Receiver<ChargedFrame>,
    visual: mpsc::Receiver<ChargedFrame>,
    order: mpsc::Receiver<FrameClass>,
    delivery: Arc<ConnDeliveryCounter>,
    budget: Arc<OutboundBudget>,
    budget_closed: watch::Receiver<bool>,
}

#[cfg(test)]
pub(super) fn connection_channels(
    config: &ListenerConfig,
    admission: Arc<OwnedSemaphorePermit>,
) -> (ConnectionIo, SocketQueues) {
    connection_channels_with_budget(
        config,
        admission,
        DEFAULT_MAX_OUTBOUND_BYTES,
        Arc::new(BoundaryCounters::default()),
    )
}

fn connection_channels_with_budget(
    config: &ListenerConfig,
    admission: Arc<OwnedSemaphorePermit>,
    max_outbound_bytes: usize,
    counters: Arc<BoundaryCounters>,
) -> (ConnectionIo, SocketQueues) {
    // The inbound packet bridge retains its existing crossbeam error API.
    let (packet_tx, packets) = bounded(config.packet_capacity);
    // R2 boundary: bounded block-allocated outbound entry channels avoid
    // eagerly constructing every configured slot at connection admission.
    // Exact per-packet FrameCredits remain independent of entry occupancy.
    let (critical, critical_rx) = mpsc::channel(config.critical_capacity);
    let (visual, visual_rx) = mpsc::channel(config.visual_capacity);
    let (order, order_rx) = mpsc::channel(
        config
            .critical_capacity
            .saturating_add(config.visual_capacity)
            .max(1),
    );
    let delivery = Arc::new(ConnDeliveryCounter::new());
    let budget = Arc::new(OutboundBudget {
        limit: max_outbound_bytes,
        used: AtomicUsize::new(0),
    });
    let (budget_closed, closed_rx) = watch::channel(false);
    (
        ConnectionIo {
            packets,
            critical,
            visual,
            order: Some(order),
            compression: config.compression_threshold,
            critical_credits: Arc::new(FrameCredits::new(config.critical_capacity)),
            visual_credits: Arc::new(FrameCredits::new(config.visual_capacity)),
            budget: Arc::clone(&budget),
            retained_bytes: 0,
            budget_closed,
            counters,
            teleports: TeleportIds::default(),
            delivery: Arc::clone(&delivery),
            _admission: admission,
        },
        SocketQueues {
            packets: packet_tx,
            critical: critical_rx,
            visual: visual_rx,
            order: order_rx,
            delivery,
            budget,
            budget_closed: closed_rx,
        },
    )
}

// Resolve the same addresses in the same order as Tokio's default bind.
// The kernel may cap the requested pending-connection backlog.
async fn bind_listener_with_backlog(
    addr: impl ToSocketAddrs,
    backlog: u32,
) -> io::Result<TcpListener> {
    let mut last_err = None;
    for addr in lookup_host(addr).await? {
        match bind_listener_addr(addr, backlog) {
            Ok(listener) => return Ok(listener),
            Err(error) => last_err = Some(error),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not resolve to any address",
        )
    }))
}

fn bind_listener_addr(addr: SocketAddr, backlog: u32) -> io::Result<TcpListener> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    // Match Mio's Unix reuse behavior, without relaxing Windows bind policy.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(backlog)
}

pub struct TcpServerListener {
    listener: TcpListener,
    config: Arc<ListenerConfig>,
    max_outbound_bytes: usize,
    configuration: Arc<PreparedConfiguration>,
    events: Sender<LifecycleEvent>,
    counters: Arc<BoundaryCounters>,
}

impl TcpServerListener {
    pub async fn bind(
        addr: impl ToSocketAddrs,
        config: ListenerConfig,
        configuration: ConfigurationPackets,
    ) -> io::Result<(Self, NetHandle)> {
        Self::bind_with_outbound_budget(addr, config, configuration, DEFAULT_MAX_OUTBOUND_BYTES)
            .await
    }

    pub async fn bind_with_outbound_budget(
        addr: impl ToSocketAddrs,
        config: ListenerConfig,
        configuration: ConfigurationPackets,
        max_outbound_bytes: usize,
    ) -> io::Result<(Self, NetHandle)> {
        config.validate()?;
        if max_outbound_bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "outbound byte budget must be positive",
            ));
        }
        let configuration = configuration
            .prepare(config.compression_threshold)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let backlog = u32::try_from(config.max_connections.clamp(1024, 4096)).unwrap_or(1024);
        let listener = bind_listener_with_backlog(addr, backlog).await?;
        let (events, handle) = lifecycle_channel();
        Ok((
            Self {
                listener,
                config: Arc::new(config),
                max_outbound_bytes,
                configuration: Arc::new(configuration),
                events,
                counters: Arc::clone(&handle.counters),
            },
            handle,
        ))
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Stop accepting on shutdown; each socket task sends its terminal lifecycle
    /// event before the listener joins it. No abort-all that could lose events.
    pub async fn run(self, mut shutdown: oneshot::Receiver<()>) -> io::Result<()> {
        let admission = Arc::new(Semaphore::new(self.config.max_connections));
        let (cancel, cancellation) = watch::channel(false);
        let mut next_conn = 0_u64;
        let mut tasks = JoinSet::new();
        let result = loop {
            tokio::select! {
                _ = &mut shutdown => break Ok(()),
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(error)) = joined {
                        break Err(io::Error::other(error.to_string()));
                    }
                }
                accepted = self.listener.accept() => {
                    let (socket, peer) = match accepted {
                        Ok(value) => value,
                        Err(error) => break Err(error),
                    };
                    let Ok(permit) = Arc::clone(&admission).try_acquire_owned() else {
                        // Explicitly close the unadmitted socket and count it.
                        self.counters.refused_connections.fetch_add(1, Ordering::Relaxed);
                        drop(socket);
                        continue;
                    };
                    let Some(id) = next_conn.checked_add(1) else {
                        break Err(io::Error::other("connection identifier exhausted"));
                    };
                    next_conn = id;
                    let conn = ConnId(id);
                    let permit = Arc::new(permit);
                    let (endpoint, queues) = connection_channels_with_budget(
                        &self.config, Arc::clone(&permit), self.max_outbound_bytes, Arc::clone(&self.counters),
                    );
                    if self.events.send(LifecycleEvent::Connected { conn, peer, io: endpoint }).is_err() {
                        break Err(io::Error::other("tick lifecycle receiver closed"));
                    }
                    let task = SocketTask {
                        conn, socket, queues, events: self.events.clone(),
                        config: Arc::clone(&self.config), configuration: Arc::clone(&self.configuration),
                        counters: Arc::clone(&self.counters), cancellation: cancellation.clone(),
                        _admission: permit,
                    };
                    tasks.spawn(task.run());
                }
            }
        };
        cancel.send_replace(true);
        while let Some(joined) = tasks.join_next().await {
            if let Err(error) = joined {
                return Err(io::Error::other(error.to_string()));
            }
        }
        result
    }
}

struct SocketTask {
    conn: ConnId,
    socket: TcpStream,
    queues: SocketQueues,
    events: Sender<LifecycleEvent>,
    config: Arc<ListenerConfig>,
    configuration: Arc<PreparedConfiguration>,
    counters: Arc<BoundaryCounters>,
    cancellation: watch::Receiver<bool>,
    _admission: Arc<OwnedSemaphorePermit>,
}
