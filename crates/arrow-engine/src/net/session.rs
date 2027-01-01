//! One accepted socket's negotiation, Play handoff and terminal lifecycle event.

use super::super::codec::{PacketCodec, PreparedConfiguration, negotiate, transport_error};
use super::super::{ConnId, ConnPhase};
use super::{
    BoundaryCounters, DisconnectReason, KeepAliveConfig, LifecycleEvent, ListenerConfig,
    SocketQueues, SocketTask,
};
use crossbeam_channel::Sender;
use tokio::net::TcpStream;

impl SocketTask {
    pub(super) async fn run(mut self) {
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
        if self
            .events
            .send(LifecycleEvent::Disconnected {
                conn: self.conn,
                reason,
            })
            .is_err()
        {
            tracing::warn!(
                conn = self.conn.0,
                "tick lifecycle receiver closed before disconnect delivery"
            );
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
    let phase = match tokio::time::timeout(
        config.negotiation_timeout,
        negotiate(
            conn,
            socket,
            &mut codec,
            events,
            configuration,
            config.compression_threshold,
            config.offline_login,
        ),
    )
    .await
    {
        Ok(Ok(phase)) => phase,
        Ok(Err(reason)) => return reason,
        Err(_) => return DisconnectReason::NegotiationTimeout,
    };
    if phase == ConnPhase::Closed {
        return DisconnectReason::StatusComplete;
    }
    let ConnPhase::Play {
        player_id,
        conn_gen,
    } = phase
    else {
        return DisconnectReason::Protocol("negotiation did not reach play".into());
    };
    if !queues.begin_play(conn, player_id, conn_gen) {
        return DisconnectReason::Protocol("socket Play identity already bound".into());
    }
    // Negotiation finished and the socket's real Play identity is bound.
    // Widen only now, without discarding any already buffered Play bytes.
    codec.enter_play();
    let (mut reader, mut writer) = socket.split();
    queues
        .play(
            &mut reader,
            &mut writer,
            &mut codec,
            counters,
            config.compression_threshold,
            KeepAliveConfig::default(),
        )
        .await
}
