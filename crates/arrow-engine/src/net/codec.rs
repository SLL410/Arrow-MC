use super::listener::{DisconnectReason, LifecycleEvent, LoginDecision};
use super::{ConnId, ConnPhase};
use arrow_protocol::packets::config::{
    ClientInformation, ConfigServerbound, FinishConfiguration, RegistryData,
    SelectKnownPacksS2C, UpdateEnabledFeatures, UpdateTags,
};
use arrow_protocol::packets::config_ext::ServerboundCustomPayload;
use arrow_protocol::packets::handshake::{HandshakeServerbound, IntentionNextState};
use arrow_protocol::packets::login::{LoginCompression, LoginDisconnect, LoginFinished, LoginServerbound};
use arrow_protocol::packets::status::{PongResponse, StatusResponse, StatusServerbound};
use arrow_protocol::{
    ClientboundPacket, DecodedServerbound, EncodedPacket, Flate2Compressor, PacketFramer,
    PacketReader, ProtocolResult, ProtocolState, RawPacket, ServerboundPacket, PROTOCOL_VERSION,
    decode_serverbound, offline_player_uuid,
};
use bytes::BytesMut;
use crossbeam_channel::Sender;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// Data is supplied by the official-data owner at startup, not read by the
/// network boundary. No omitted registry values: we advertise no known packs.
pub struct ConfigurationPackets {
    registries: Vec<RegistryData>,
    tags: UpdateTags,
    features: UpdateEnabledFeatures,
}

impl ConfigurationPackets {
    pub fn new(
        registries: Vec<RegistryData>,
        tags: UpdateTags,
        features: UpdateEnabledFeatures,
    ) -> Result<Self, String> {
        let unique: std::collections::BTreeSet<_> =
            registries.iter().map(|registry| registry.registry_id.as_str()).collect();
        if registries.is_empty() || unique.len() != registries.len() {
            return Err("missing or duplicate configuration registries".into());
        }
        if registries.iter().any(|registry| {
            let unique_entries: std::collections::BTreeSet<_> =
                registry.entries.iter().map(|entry| entry.id.as_str()).collect();
            unique_entries.len() != registry.entries.len()
                || registry.entries.iter().any(|entry| entry.data.is_none())
        }) {
            return Err("configuration requires unique entries with full registry data, without known-pack elision".into());
        }
        if features.features.is_empty() {
            return Err("configuration requires enabled features".into());
        }
        Ok(Self { registries, tags, features })
    }

    pub(super) fn prepare(self, threshold: Option<usize>) -> ProtocolResult<PreparedConfiguration> {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(threshold);
        let features = framer.encode_to_encoded(&self.features)?;
        let known_packs = framer.encode_to_encoded(&SelectKnownPacksS2C { packs: Vec::new() })?;
        let mut finish = Vec::with_capacity(self.registries.len() + 2);
        for registry in self.registries {
            finish.push(framer.encode_to_encoded(&registry)?);
        }
        finish.push(framer.encode_to_encoded(&self.tags)?);
        finish.push(framer.encode_to_encoded(&FinishConfiguration)?);
        Ok(PreparedConfiguration { features, known_packs, finish })
    }
}

pub(super) struct PreparedConfiguration {
    features: EncodedPacket,
    known_packs: EncodedPacket,
    finish: Vec<EncodedPacket>,
}

pub(super) struct PacketCodec {
    framer: PacketFramer<Flate2Compressor>,
    buffer: BytesMut,
}

impl PacketCodec {
    pub(super) fn new() -> Self {
        Self { framer: PacketFramer::new(), buffer: BytesMut::with_capacity(4096) }
    }

    pub(super) async fn read_raw(
        &mut self,
        stream: &mut (impl AsyncRead + Unpin),
    ) -> Result<RawPacket, DisconnectReason> {
        loop {
            if let Some(packet) = self.framer.try_decode_frame(&mut self.buffer)
                .map_err(|error| DisconnectReason::Protocol(error.to_string()))?
            {
                return Ok(packet);
            }
            if stream.read_buf(&mut self.buffer).await.map_err(transport_error)? == 0 {
                return if self.buffer.is_empty() {
                    Err(DisconnectReason::PeerClosed)
                } else {
                    Err(DisconnectReason::Protocol("partial frame at EOF".into()))
                };
            }
        }
    }

    async fn read(
        &mut self,
        stream: &mut TcpStream,
        phase: &ConnPhase,
    ) -> Result<DecodedServerbound, DisconnectReason> {
        let state = match phase {
            ConnPhase::Handshake => ProtocolState::Handshake,
            ConnPhase::Status => ProtocolState::Status,
            ConnPhase::Login { .. } => ProtocolState::Login,
            ConnPhase::Config { .. } => ProtocolState::Configuration,
            ConnPhase::Play { .. } => ProtocolState::Play,
            ConnPhase::Closed => return Err(DisconnectReason::PeerClosed),
        };
        let packet = self.read_raw(stream).await?;
        // Configuration's generic decoder preserves this separately verified
        // body as Unknown. Validate it before handling its registered brand or
        // protocol-defined discarded unregistered channel.
        if state == ProtocolState::Configuration && packet.id == ServerboundCustomPayload::PACKET_ID {
            ServerboundCustomPayload::decode(&mut PacketReader::new(&packet.payload))
                .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        }
        decode_serverbound(state, packet.id, packet.payload)
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))
    }

    async fn send<P: ClientboundPacket>(
        &self,
        stream: &mut TcpStream,
        packet: &P,
    ) -> Result<(), DisconnectReason> {
        let frame = self.framer.encode_to_encoded(packet)
            .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
        write_frame(stream, &frame).await
    }
}

pub(super) fn transport_error(error: std::io::Error) -> DisconnectReason {
    DisconnectReason::Transport(error.to_string())
}

pub(super) async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &EncodedPacket,
) -> Result<(), DisconnectReason> {
    stream.write_all(frame.as_bytes()).await.map_err(transport_error)
}

fn unexpected(expected: &str) -> DisconnectReason {
    DisconnectReason::Protocol(format!("expected {expected} in current phase"))
}

fn emit(events: &Sender<LifecycleEvent>, event: LifecycleEvent) -> Result<(), DisconnectReason> {
    events.send(event).map_err(|_| DisconnectReason::OwnerClosed)
}

/// Protocol transitions live on the socket; tick ownership is not delegated to
/// the codec. Admission and actual play initialization are separate owner events.
pub(super) async fn negotiate(
    conn: ConnId,
    stream: &mut TcpStream,
    codec: &mut PacketCodec,
    events: &Sender<LifecycleEvent>,
    config: &PreparedConfiguration,
    compression: Option<usize>,
    offline_login: bool,
) -> Result<ConnPhase, DisconnectReason> {
    let phase = ConnPhase::Handshake;
    let DecodedServerbound::Handshake(HandshakeServerbound::Intention(intention)) =
        codec.read(stream, &phase).await?
    else {
        return Err(unexpected("handshake intention"));
    };
    match intention.next_state {
        IntentionNextState::Status => {
            status(conn, stream, codec, events).await?;
            return Ok(ConnPhase::Closed);
        }
        IntentionNextState::Login => {}
        IntentionNextState::Transfer => return Err(unexpected("login (transfer unsupported)")),
    }
    if intention.protocol_version != PROTOCOL_VERSION {
        codec.send(stream, &LoginDisconnect::plain("Minecraft 26.3 protocol 777 required")).await?;
        return Err(DisconnectReason::Protocol("unsupported login protocol".into()));
    }
    if !offline_login {
        codec.send(stream, &LoginDisconnect::plain("Online authentication is not configured")).await?;
        return Err(DisconnectReason::LoginDenied);
    }
    let phase = ConnPhase::Login { username: None };
    let DecodedServerbound::Login(LoginServerbound::Hello(hello)) = codec.read(stream, &phase).await?
    else {
        return Err(unexpected("login hello"));
    };
    let username = hello.username;
    if username.is_empty() || !username.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
        codec.send(stream, &LoginDisconnect::plain("Invalid username")).await?;
        return Err(DisconnectReason::LoginDenied);
    }
    // This is explicitly offline admission; never trust the client-provided UUID.
    let uuid = offline_player_uuid(&username);
    let (respond, response) = oneshot::channel();
    emit(events, LifecycleEvent::LoginRequested { conn, username: username.clone(), uuid, respond })?;
    let (player_id, conn_gen, session_id) = match response.await.map_err(|_| DisconnectReason::OwnerClosed)? {
        LoginDecision::Accept { player_id, conn_gen, session_id } => (player_id, conn_gen, session_id),
        LoginDecision::Deny { reason } => {
            codec.send(stream, &LoginDisconnect::plain(&reason)).await?;
            return Err(DisconnectReason::LoginDenied);
        }
    };
    if let Some(threshold) = compression {
        let threshold_wire = i32::try_from(threshold).map_err(|_| unexpected("valid compression threshold"))?;
        codec.send(stream, &LoginCompression { threshold: threshold_wire }).await?;
        codec.framer.set_compression_threshold(Some(threshold));
    }
    let phase = ConnPhase::Login { username: Some(username.clone()) };
    codec.send(stream, &LoginFinished::new(uuid, username.clone(), Vec::new(), session_id)).await?;
    if !matches!(codec.read(stream, &phase).await?, DecodedServerbound::Login(LoginServerbound::LoginAcknowledged(_))) {
        return Err(unexpected("login acknowledgement"));
    }
    emit(events, LifecycleEvent::LoginComplete { conn, username: username.clone(), uuid, player_id, conn_gen })?;
    let phase = ConnPhase::Config { username, uuid };
    let information = configure(stream, codec, &phase, config).await?;
    emit(events, LifecycleEvent::ConfigComplete { conn, player_id, conn_gen, information })?;
    Ok(ConnPhase::Play { player_id, conn_gen })
}

async fn status(
    conn: ConnId,
    stream: &mut TcpStream,
    codec: &mut PacketCodec,
    events: &Sender<LifecycleEvent>,
) -> Result<(), DisconnectReason> {
    let phase = ConnPhase::Status;
    if !matches!(codec.read(stream, &phase).await?, DecodedServerbound::Status(StatusServerbound::StatusRequest(_))) {
        return Err(unexpected("status request"));
    }
    let (respond, response) = oneshot::channel();
    emit(events, LifecycleEvent::StatusRequested { conn, respond })?;
    let payload = response.await.map_err(|_| DisconnectReason::OwnerClosed)?;
    if payload.version.protocol != PROTOCOL_VERSION {
        return Err(DisconnectReason::Protocol("status snapshot protocol mismatch".into()));
    }
    let response = StatusResponse::from_payload(&payload).map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
    codec.send(stream, &response).await?;
    let DecodedServerbound::Status(StatusServerbound::PingRequest(ping)) = codec.read(stream, &phase).await?
    else {
        return Err(unexpected("status ping"));
    };
    codec.send(stream, &PongResponse { timestamp: ping.timestamp }).await
}

async fn configure(
    stream: &mut TcpStream,
    codec: &mut PacketCodec,
    phase: &ConnPhase,
    config: &PreparedConfiguration,
) -> Result<Option<ClientInformation>, DisconnectReason> {
    write_frame(stream, &config.features).await?;
    write_frame(stream, &config.known_packs).await?;
    let mut information = None;
    let mut sent_finish = false;
    loop {
        let DecodedServerbound::Configuration(packet) = codec.read(stream, phase).await?
        else {
            return Err(unexpected("configuration packet"));
        };
        match packet {
            ConfigServerbound::ClientInformation(info) => information = Some(info),
            ConfigServerbound::SelectKnownPacks(reply) if !sent_finish && reply.packs.is_empty() => {
                for frame in &config.finish {
                    write_frame(stream, frame).await?;
                }
                sent_finish = true;
            }
            ConfigServerbound::ConfigurationAcknowledged(_) if sent_finish => return Ok(information),
            // Already decoded with the dedicated verified body codec in read().
            ConfigServerbound::Unknown { id, .. } if id == ServerboundCustomPayload::PACKET_ID => {}
            _ => return Err(unexpected("client information, known-pack selection, or finish acknowledgement")),
        }
    }
}
