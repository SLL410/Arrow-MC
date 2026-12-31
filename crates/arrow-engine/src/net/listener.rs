use super::codec::{ConfigurationPackets, PacketCodec, PreparedConfiguration, negotiate, transport_error, write_frame};
use super::phase::TeleportIds;
use super::{ConnId, ConnPhase, InboundPacket, InboxMetrics};
use arrow_game::types::{ConnGen, PlayerId};
use arrow_protocol::packets::config::ClientInformation;
use arrow_protocol::packets::play::{PlayKeepAliveC2S, PlayKeepAliveS2C, SystemChat};
use arrow_protocol::packets::status::StatusPayload;
use arrow_protocol::{ClientboundPacket, EncodedPacket, PacketFramer, PacketReader, ProtocolResult, ServerboundPacket};
use bytes::BytesMut;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded, unbounded};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
// R2 boundary: socket tasks publish an immutable Play identity and transport
// counters to the tick thread; no mutable game/player/world state is shared.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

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
    Accept { player_id: PlayerId, conn_gen: ConnGen, session_id: Uuid },
    Deny { reason: String },
}

/// Lifecycle/control events never share an input packet queue. Socket tasks
/// enqueue them synchronously into an unbounded channel; the number of pending
/// Connected endpoints is bounded by admission permits held by each endpoint.
pub enum LifecycleEvent {
    Connected { conn: ConnId, peer: SocketAddr, io: ConnectionIo },
    StatusRequested { conn: ConnId, respond: oneshot::Sender<StatusPayload> },
    LoginRequested { conn: ConnId, username: String, uuid: Uuid, respond: oneshot::Sender<LoginDecision> },
    LoginComplete { conn: ConnId, username: String, uuid: Uuid, player_id: PlayerId, conn_gen: ConnGen },
    ConfigComplete { conn: ConnId, player_id: PlayerId, conn_gen: ConnGen, information: Option<ClientInformation> },
    Disconnected { conn: ConnId, reason: DisconnectReason },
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
        if self.max_connections == 0 || self.max_connections > Semaphore::MAX_PERMITS
            || self.packet_capacity == 0 || self.critical_capacity == 0 || self.visual_capacity == 0
            || self.negotiation_timeout.is_zero()
            || self.compression_threshold.is_some_and(|n| i32::try_from(n).is_err())
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid network capacity, timeout, or compression threshold"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct BoundaryCounters {
    tick: AtomicU64,
    refused_connections: AtomicU64,
    packet_floods: AtomicU64,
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
    }
}

pub(super) fn lifecycle_channel() -> (Sender<LifecycleEvent>, NetHandle) {
    let (sender, lifecycle) = unbounded();
    (sender, NetHandle { lifecycle, counters: Arc::new(BoundaryCounters::default()) })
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

impl ConnDeliveryCounter {
    fn new() -> Self {
        Self {
            identity: OnceLock::new(),
            active: AtomicBool::new(false),
            packets: AtomicU64::new(0),
            system_chat: AtomicU64::new(0),
        }
    }

    fn begin_play(&self, conn: ConnId, player: PlayerId, generation: ConnGen) -> bool {
        if self.identity.set(DeliveryIdentity { conn, player, generation }).is_err() {
            return false;
        }
        self.active.store(true, Ordering::Release);
        true
    }

    fn close(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn active_identity(&self) -> Option<DeliveryIdentity> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        self.identity.get().copied()
    }

    /// All flushed Play frames, including both critical and visual frames.
    pub fn flushed_packet_count(&self, conn: ConnId, generation: ConnGen) -> Option<u64> {
        let identity = self.active_identity()?;
        (identity.conn == conn && identity.generation == generation)
            .then(|| self.packets.load(Ordering::Acquire))
    }

    /// Exact SdkHost ConnDeliveryRead signature: the count is available only
    /// for the live PlayerId/ConnGen bound to this actual socket.
    pub fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        let identity = self.active_identity()?;
        (identity.player == player && identity.generation == generation)
            .then(|| self.system_chat.load(Ordering::Acquire))
    }

    /// Private single-writer receipt. Called only after successful write_all
    /// and flush, never on enqueue, visual drop, or failure.
    fn record_flushed_batch(&self, packets: u64, system_chat: u64) -> Result<(), DisconnectReason> {
        let increment = |counter: &AtomicU64, delta| {
            counter.try_update(Ordering::Release, Ordering::Relaxed, |count| count.checked_add(delta))
                .map(|_| ())
                .map_err(|_| DisconnectReason::Transport("delivery counter exhausted".into()))
        };
        increment(&self.packets, packets)?;
        if system_chat != 0 {
            increment(&self.system_chat, system_chat)?;
        }
        Ok(())
    }
}

/// Tick-owned connection endpoint (not Clone, so one ordered outbound producer).
pub struct ConnectionIo {
    packets: Receiver<InboundPacket>,
    critical: Sender<EncodedPacket>,
    visual: Sender<EncodedPacket>,
    // One order notification per successfully enqueued frame. Its maximum
    // outstanding length is bounded by the sum of the two frame queue capacities.
    order: mpsc::UnboundedSender<FrameClass>,
    compression: Option<usize>,
    teleports: TeleportIds,
    delivery: Arc<ConnDeliveryCounter>,
    _admission: Arc<OwnedSemaphorePermit>,
}

impl ConnectionIo {
    /// Allocate the latest pending correction ID. None means i32 exhaustion;
    /// the owner must disconnect rather than reuse an ID.
    pub fn next_teleport_id(&mut self) -> Option<i32> {
        self.teleports.next()
    }

    pub fn pending_teleport_id(&self) -> Option<i32> {
        self.teleports.pending()
    }

    /// Consume precisely the current pending ACK from this live socket.
    /// Older, duplicate, foreign or closed-connection ACKs cannot clear it.
    pub fn confirm_teleport_ack(&mut self, conn: ConnId, id: i32) -> bool {
        self.delivery.active_identity().is_some_and(|identity| identity.conn == conn)
            && self.teleports.confirm(id)
    }

    pub fn delivery_counter(&self) -> &ConnDeliveryCounter {
        &self.delivery
    }
    pub fn delivery_counter_handle(&self) -> Arc<ConnDeliveryCounter> {
        Arc::clone(&self.delivery)
    }

    /// Drain only when the scheduler has room. A full socket input channel
    /// explicitly disconnects the flooder; accepted earlier packets remain here.
    pub fn try_recv_packet(&self) -> Result<InboundPacket, TryRecvError> {
        self.packets.try_recv()
    }

    pub fn pending_packets(&self) -> usize {
        self.packets.len()
    }

    pub fn compression_threshold(&self) -> Option<usize> {
        self.compression
    }

    pub fn encode_play<P: ClientboundPacket>(&self, packet: &P) -> ProtocolResult<EncodedPacket> {
        if P::STATE != arrow_protocol::ProtocolState::Play {
            return Err(arrow_protocol::ProtocolError::WrongState { state: P::STATE });
        }
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(self.compression);
        framer.encode_to_encoded(packet)
    }

    /// Caller must retry a full critical frame before submitting later frames.
    pub fn try_send_critical(&mut self, frame: EncodedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        match self.critical.try_send(frame) {
            Ok(()) => self.order.send(FrameClass::Critical).map_err(|_| OutboundError::Closed),
            Err(TrySendError::Full(frame)) => {
                metrics.critical_overflows += 1;
                Err(OutboundError::CriticalFull(frame))
            }
            Err(TrySendError::Disconnected(_)) => Err(OutboundError::Closed),
        }
    }

    pub fn try_send_visual(&mut self, frame: EncodedPacket, metrics: &mut InboxMetrics) -> Result<(), OutboundError> {
        match self.visual.try_send(frame) {
            Ok(()) => self.order.send(FrameClass::Visual).map_err(|_| OutboundError::Closed),
            Err(TrySendError::Full(_)) => {
                metrics.visual_drops += 1;
                Err(OutboundError::VisualDropped)
            }
            Err(TrySendError::Disconnected(_)) => Err(OutboundError::Closed),
        }
    }
}

// A staged frame has already been dequeued and checked. Keep its transport
// origin so a later gameplay frame cannot overtake it and a ready KeepAlive
// still takes priority over a staged gameplay frame at the next batch.
struct WriterFrame {
    frame: EncodedPacket,
    packet_id: i32,
    keepalive: bool,
}

impl WriterFrame {
    fn keepalive(framer: &PacketFramer, id: i64) -> Result<Self, DisconnectReason> {
        let frame = framer.encode_to_encoded(&PlayKeepAliveS2C { id })
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        Ok(Self { frame, packet_id: PlayKeepAliveS2C::PACKET_ID, keepalive: true })
    }
}

pub(super) struct SocketQueues {
    pub(super) packets: Sender<InboundPacket>,
    critical: Receiver<EncodedPacket>,
    visual: Receiver<EncodedPacket>,
    order: mpsc::UnboundedReceiver<FrameClass>,
    delivery: Arc<ConnDeliveryCounter>,
}

impl SocketQueues {
    pub(super) fn begin_play(&self, conn: ConnId, player: PlayerId, generation: ConnGen) -> bool {
        self.delivery.begin_play(conn, player, generation)
    }

    pub(super) async fn play(
        &mut self,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        codec: &mut PacketCodec,
        counters: &BoundaryCounters,
        compression: Option<usize>,
        timing: KeepAliveConfig,
    ) -> DisconnectReason {
        let packets = self.packets.clone();
        // R2 boundary: one bounded transport-only control lane; neither
        // heartbeats nor timers consume a tick-owned ingress/egress slot.
        let (requests, mut keepalives) = mpsc::channel(1);
        tokio::select! {
            reason = read_play(reader, codec, &packets, counters, &requests, timing) => reason,
            reason = self.write_play_with_keepalive(writer, compression, &mut keepalives, timing.write_timeout) => reason,
        }
    }

    #[cfg(test)]
    pub(super) async fn write_play(
        &mut self, writer: &mut (impl tokio::io::AsyncWrite + Unpin), compression: Option<usize>,
    ) -> DisconnectReason {
        let (_requests, mut keepalives) = mpsc::channel(1);
        self.write_play_with_keepalive(writer, compression, &mut keepalives, KeepAliveConfig::default().write_timeout).await
    }

    fn ordered_writer_frame(&self, framer: &PacketFramer, class: FrameClass) -> Result<WriterFrame, DisconnectReason> {
        let frame = match class {
            FrameClass::Critical => self.critical.try_recv(),
            FrameClass::Visual => self.visual.try_recv(),
        }.map_err(|error| DisconnectReason::Transport(format!("outbound ordering invariant: {error}")))?;
        // W5 passes encoded bytes, not packet IDs. Peek the actual wire prefix
        // produced by the outbound encoders for the flushed delivery counter.
        let packet_id = framer.peek_packet_id(frame.as_bytes())
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        Ok(WriterFrame { frame, packet_id, keepalive: false })
    }

    async fn write_play_with_keepalive(
        &mut self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        compression: Option<usize>,
        keepalives: &mut mpsc::Receiver<i64>,
        write_timeout: Duration,
    ) -> DisconnectReason {
        const BATCH_BYTES: usize = 64 * 1024;
        const BATCH_PACKETS: u64 = 256;
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let mut write_buf = BytesMut::with_capacity(BATCH_BYTES);
        let mut pending: Option<WriterFrame> = None;
        loop {
            let first = if let Some(staged) = pending.take() {
                if staged.keepalive {
                    Ok(staged)
                } else {
                    match keepalives.try_recv() {
                        Ok(id) => {
                            pending = Some(staged);
                            WriterFrame::keepalive(&framer, id)
                        }
                        Err(mpsc::error::TryRecvError::Empty) => Ok(staged),
                        Err(mpsc::error::TryRecvError::Disconnected) => Err(DisconnectReason::OwnerClosed),
                    }
                }
            } else {
                tokio::select! {
                    // A congested gameplay queue must not starve transport control.
                    // Normal critical/visual frames retain their original FIFO order.
                    biased;
                    id = keepalives.recv() => {
                        match id {
                            Some(id) => WriterFrame::keepalive(&framer, id),
                            None => Err(DisconnectReason::OwnerClosed),
                        }
                    }
                    class = self.order.recv() => {
                        match class {
                            Some(class) => self.ordered_writer_frame(&framer, class),
                            None => Err(DisconnectReason::OwnerClosed),
                        }
                    }
                }
            };
            let first = match first {
                Ok(frame) => frame,
                Err(reason) => return reason,
            };
            let mut batch_packets = 1;
            let mut batch_system_chat = u64::from(first.packet_id == SystemChat::PACKET_ID);
            let mut terminal = None;
            // A single valid large frame is sent directly, never growing the
            // reusable coalescing buffer beyond its fixed byte budget.
            let direct = first.frame.len() > BATCH_BYTES;
            if !direct {
                write_buf.extend_from_slice(first.frame.as_bytes());
                // If a ready KeepAlive preempted an already staged gameplay
                // frame, flush it before resuming that frame. No second stage.
                while pending.is_none() && write_buf.len() < BATCH_BYTES && batch_packets < BATCH_PACKETS {
                    let next = match keepalives.try_recv() {
                        Ok(id) => WriterFrame::keepalive(&framer, id),
                        Err(mpsc::error::TryRecvError::Disconnected) => Err(DisconnectReason::OwnerClosed),
                        Err(mpsc::error::TryRecvError::Empty) => match self.order.try_recv() {
                            Ok(class) => self.ordered_writer_frame(&framer, class),
                            Err(mpsc::error::TryRecvError::Disconnected) => Err(DisconnectReason::OwnerClosed),
                            Err(mpsc::error::TryRecvError::Empty) => break,
                        },
                    };
                    let next = match next {
                        Ok(frame) => frame,
                        Err(reason) => {
                            // Earlier valid frames must retain their flush and
                            // receipt before the later fault closes this socket.
                            terminal = Some(reason);
                            break;
                        }
                    };
                    if next.frame.len() > BATCH_BYTES - write_buf.len() {
                        pending = Some(next);
                        break;
                    }
                    write_buf.extend_from_slice(next.frame.as_bytes());
                    batch_packets += 1;
                    batch_system_chat += u64::from(next.packet_id == SystemChat::PACKET_ID);
                }
            }
            // R2 boundary: bound the entire write_all + flush. A timeout can
            // leave a partial frame, so terminate this socket, never replay it.
            match tokio::time::timeout(write_timeout, async {
                if direct {
                    write_frame(writer, &first.frame).await?;
                } else {
                    writer.write_all(&write_buf).await.map_err(transport_error)?;
                }
                writer.flush().await.map_err(transport_error)
            }).await {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return reason,
                Err(_) => return DisconnectReason::Timeout("write timeout".into()),
            }
            write_buf.clear();
            if let Err(reason) = self.delivery.record_flushed_batch(batch_packets, batch_system_chat) {
                return reason;
            }
            if let Some(reason) = terminal {
                return reason;
            }
        }
    }
}

pub(super) fn connection_channels(config: &ListenerConfig, admission: Arc<OwnedSemaphorePermit>) -> (ConnectionIo, SocketQueues) {
    let (packet_tx, packets) = bounded(config.packet_capacity);
    let (critical, critical_rx) = bounded(config.critical_capacity);
    let (visual, visual_rx) = bounded(config.visual_capacity);
    let (order, order_rx) = mpsc::unbounded_channel();
    let delivery = Arc::new(ConnDeliveryCounter::new());
    (
        ConnectionIo {
            packets, critical, visual, order, compression: config.compression_threshold,
            teleports: TeleportIds::default(), delivery: Arc::clone(&delivery), _admission: admission,
        },
        SocketQueues { packets: packet_tx, critical: critical_rx, visual: visual_rx, order: order_rx, delivery },
    )
}

pub struct TcpServerListener {
    listener: TcpListener,
    config: Arc<ListenerConfig>,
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
        config.validate()?;
        let configuration = configuration.prepare(config.compression_threshold)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let listener = TcpListener::bind(addr).await?;
        let (events, handle) = lifecycle_channel();
        Ok((Self {
            listener,
            config: Arc::new(config),
            configuration: Arc::new(configuration),
            events,
            counters: Arc::clone(&handle.counters),
        }, handle))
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
                    let (endpoint, queues) = connection_channels(&self.config, Arc::clone(&permit));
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

impl SocketTask {
    async fn run(mut self) {
        let reason = tokio::select! {
            _ = self.cancellation.wait_for(|cancelled| *cancelled) => DisconnectReason::ServerShutdown,
            result = session(
                self.conn, &mut self.socket, &mut self.queues, &self.events,
                &self.config, &self.configuration, &self.counters,
            ) => result,
        };
        self.queues.delivery.close();
        // Unbounded independent control channel: no packet saturation can
        // suppress disconnect. If the owner is gone, there is no recipient.
        if self.events.send(LifecycleEvent::Disconnected { conn: self.conn, reason }).is_err() {
            tracing::warn!(conn = self.conn.0, "tick lifecycle receiver closed before disconnect delivery");
        }
    }
}

async fn session(
    conn: ConnId,
    socket: &mut TcpStream,
    queues: &mut SocketQueues,
    events: &Sender<LifecycleEvent>,
    config: &ListenerConfig,
    configuration: &PreparedConfiguration,
    counters: &BoundaryCounters,
) -> DisconnectReason {
    if let Err(error) = socket.set_nodelay(true) {
        return transport_error(error);
    }
    let mut codec = PacketCodec::new();
    let phase = match tokio::time::timeout(config.negotiation_timeout, negotiate(
        conn, socket, &mut codec, events, configuration, config.compression_threshold, config.offline_login,
    )).await {
        Ok(Ok(phase)) => phase,
        Ok(Err(reason)) => return reason,
        Err(_) => return DisconnectReason::NegotiationTimeout,
    };
    if phase == ConnPhase::Closed {
        return DisconnectReason::StatusComplete;
    }
    let ConnPhase::Play { player_id, conn_gen } = phase else {
        return DisconnectReason::Protocol("negotiation did not reach play".into());
    };
    if !queues.begin_play(conn, player_id, conn_gen) {
        return DisconnectReason::Protocol("socket Play identity already bound".into());
    }
    let (mut reader, mut writer) = socket.split();
    queues.play(
        &mut reader, &mut writer, &mut codec, counters,
        config.compression_threshold, KeepAliveConfig::default(),
    ).await
}

/// Transport-only defaults; all deadlines are private to this socket boundary.
#[derive(Clone, Copy)]
pub(super) struct KeepAliveConfig {
    pub(super) interval: Duration,
    pub(super) response_timeout: Duration,
    pub(super) write_timeout: Duration,
}

impl Default for KeepAliveConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            response_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
        }
    }
}

async fn read_play(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    codec: &mut PacketCodec,
    packets: &Sender<InboundPacket>,
    counters: &BoundaryCounters,
    requests: &mpsc::Sender<i64>,
    timing: KeepAliveConfig,
) -> DisconnectReason {
    // R2 boundary: one pending challenge per live socket. The response
    // deadline starts when dispatching to the bounded writer lane, not when
    // a stalled transport eventually becomes writable.
    let mut pending: Option<i64> = None;
    let mut last_id = 0_i64;
    let mut deadline = Instant::now() + timing.interval;
    loop {
        let packet = tokio::select! {
            // The clock is checked even during sustained inbound activity or
            // a partial frame. PacketCodec retains bytes across cancelled reads.
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                if pending.is_some() {
                    return DisconnectReason::Timeout("keepalive timeout".into());
                }
                let Some(id) = last_id.checked_add(1) else {
                    return DisconnectReason::Protocol("keepalive id exhausted".into());
                };
                last_id = id;
                if requests.try_send(id).is_err() {
                    return DisconnectReason::Transport("keepalive writer unavailable".into());
                }
                pending = Some(id);
                deadline = Instant::now() + timing.response_timeout;
                continue;
            }
            result = codec.read_raw(reader) => match result {
                Ok(packet) => packet,
                Err(reason) => return reason,
            }
        };
        if packet.id == PlayKeepAliveC2S::PACKET_ID {
            let mut body = PacketReader::new(&packet.payload);
            let response = match PlayKeepAliveC2S::decode(&mut body) {
                Ok(response) if body.is_empty() => response,
                Ok(_) => return DisconnectReason::Protocol("trailing keepalive data".into()),
                Err(error) => return DisconnectReason::Protocol(error.to_string()),
            };
            if pending != Some(response.id) {
                return DisconnectReason::Protocol("mismatched keepalive id".into());
            }
            pending = None;
            deadline = Instant::now() + timing.interval;
            continue;
        }
        let packet = InboundPacket { arrival_tick: counters.tick.load(Ordering::Relaxed), packet };
        match packets.try_send(packet) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // The offending input is explicitly rejected by terminating that
                // connection, never silently skipped in a live connection.
                counters.packet_floods.fetch_add(1, Ordering::Relaxed);
                return DisconnectReason::PacketFlood;
            }
            Err(TrySendError::Disconnected(_)) => return DisconnectReason::OwnerClosed,
        }
    }
}
