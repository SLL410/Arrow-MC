use super::listener::{DisconnectReason, LifecycleEvent, LoginDecision};
use super::{ConnId, ConnPhase};
use arrow_protocol::framing::{DEFAULT_MAX_FRAME_LEN, DEFAULT_MAX_UNCOMPRESSED_LEN};
use arrow_protocol::packets::config::{
    ClientInformation, ConfigServerbound, FinishConfiguration, KnownPack, RegistryData,
    SelectKnownPacksS2C, UpdateEnabledFeatures, UpdateTags,
};
use arrow_protocol::packets::config_ext::ServerboundCustomPayload;
use arrow_protocol::packets::handshake::{HandshakeServerbound, IntentionNextState};
use arrow_protocol::packets::login::{
    LoginCompression, LoginDisconnect, LoginFinished, LoginServerbound,
};
use arrow_protocol::packets::status::{PongResponse, StatusResponse, StatusServerbound};
use arrow_protocol::{
    ClientboundPacket, DecodedServerbound, EncodedPacket, Flate2Compressor, PROTOCOL_VERSION,
    PacketFramer, PacketReader, ProtocolResult, ProtocolState, RawPacket, ServerboundPacket,
    decode_serverbound, offline_player_uuid,
};
use bytes::{Bytes, BytesMut};
use crossbeam_channel::Sender;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// Data is supplied by the official-data owner at startup, not read by the
/// network boundary. Keep the complete source data for every fallback.
pub struct ConfigurationPackets {
    registries: Vec<RegistryData>,
    tags: UpdateTags,
    features: UpdateEnabledFeatures,
    known_packs: Vec<KnownPack>,
}

impl ConfigurationPackets {
    pub fn new(
        registries: Vec<RegistryData>,
        tags: UpdateTags,
        features: UpdateEnabledFeatures,
    ) -> Result<Self, String> {
        Self::with_known_packs(registries, tags, features, Vec::new())
    }

    /// Advertise only the protocol's supported official core pack. The pack
    /// identifier is not a per-entry proof that registry NBT may be omitted.
    pub fn with_known_packs(
        registries: Vec<RegistryData>,
        tags: UpdateTags,
        features: UpdateEnabledFeatures,
        known_packs: Vec<KnownPack>,
    ) -> Result<Self, String> {
        let unique: std::collections::BTreeSet<_> = registries
            .iter()
            .map(|registry| registry.registry_id.as_str())
            .collect();
        if registries.is_empty() || unique.len() != registries.len() {
            return Err("missing or duplicate configuration registries".into());
        }
        if registries.iter().any(|registry| {
            let unique_entries: std::collections::BTreeSet<_> = registry
                .entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect();
            unique_entries.len() != registry.entries.len()
                || registry.entries.iter().any(|entry| entry.data.is_none())
        }) {
            return Err("configuration requires unique entries with full registry data, without known-pack elision".into());
        }
        if features.features.is_empty() {
            return Err("configuration requires enabled features".into());
        }
        let unique_features: std::collections::BTreeSet<_> = features
            .features
            .iter()
            .map(|feature| feature.as_str())
            .collect();
        if unique_features.len() != features.features.len() {
            return Err("duplicate configuration enabled features".into());
        }
        if !known_packs.is_empty() && known_packs != [KnownPack::minecraft_core_26_3()] {
            return Err("unsupported or duplicate configuration known packs".into());
        }
        Ok(Self {
            registries,
            tags,
            features,
            known_packs,
        })
    }

    pub(super) fn prepare(self, threshold: Option<usize>) -> ProtocolResult<PreparedConfiguration> {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(threshold);
        let mut initial_burst = BytesMut::new();
        framer.encode_packet(&self.features, &mut initial_burst)?;
        framer.encode_packet(
            &SelectKnownPacksS2C {
                packs: self.known_packs.clone(),
            },
            &mut initial_burst,
        )?;
        let mut finish_full = BytesMut::new();
        for registry in &self.registries {
            framer.encode_packet(registry, &mut finish_full)?;
        }
        framer.encode_packet(&self.tags, &mut finish_full)?;
        framer.encode_packet(&FinishConfiguration, &mut finish_full)?;
        Ok(PreparedConfiguration {
            initial_burst: initial_burst.freeze(),
            finish_full: finish_full.freeze(),
            known_packs: self.known_packs,
        })
    }
}

pub(super) struct PreparedConfiguration {
    initial_burst: Bytes,
    finish_full: Bytes,
    known_packs: Vec<KnownPack>,
}

// R599: a 128 KiB pre-Play wire and inflated bound admits the real
// configuration brand and discarded-channel codec maxima. An earlier
// proposed 64 KiB wire bound could reject those legitimate envelopes.
const PRE_PLAY_LIMIT: usize = 128 * 1024;

pub(super) struct PacketCodec {
    inbound: PacketFramer<Flate2Compressor>,
    outbound: PacketFramer<Flate2Compressor>,
    buffer: BytesMut,
}

impl PacketCodec {
    pub(super) fn new() -> Self {
        let mut inbound = PacketFramer::new();
        inbound.set_max_frame_len(PRE_PLAY_LIMIT);
        inbound.set_max_uncompressed_len(PRE_PLAY_LIMIT);
        Self {
            inbound,
            // Receive budgets do not restrict the server's outbound status
            // or login packets. Configuration bursts are prepared separately.
            outbound: PacketFramer::new(),
            buffer: BytesMut::with_capacity(4096),
        }
    }

    pub(super) fn set_compression_threshold(&mut self, threshold: Option<usize>) {
        self.inbound.set_compression_threshold(threshold);
        self.outbound.set_compression_threshold(threshold);
    }

    pub(super) fn enter_play(&mut self) {
        self.inbound.set_max_frame_len(DEFAULT_MAX_FRAME_LEN);
        self.inbound
            .set_max_uncompressed_len(DEFAULT_MAX_UNCOMPRESSED_LEN);
        // Keep the existing compression state and buffer: the last
        // configuration frame and first Play frame may share a socket read.
    }

    pub(super) async fn read_raw(
        &mut self,
        stream: &mut (impl AsyncRead + Unpin),
    ) -> Result<RawPacket, DisconnectReason> {
        loop {
            if let Some(packet) = self
                .inbound
                .try_decode_frame(&mut self.buffer)
                .map_err(|error| DisconnectReason::Protocol(error.to_string()))?
            {
                return Ok(packet);
            }
            if stream
                .read_buf(&mut self.buffer)
                .await
                .map_err(transport_error)?
                == 0
            {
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
        if state == ProtocolState::Configuration && packet.id == ServerboundCustomPayload::PACKET_ID
        {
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
        let frame = self
            .outbound
            .encode_to_encoded(packet)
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
    stream
        .write_all(frame.as_bytes())
        .await
        .map_err(transport_error)
}

fn unexpected(expected: &str) -> DisconnectReason {
    DisconnectReason::Protocol(format!("expected {expected} in current phase"))
}

fn emit(events: &Sender<LifecycleEvent>, event: LifecycleEvent) -> Result<(), DisconnectReason> {
    events
        .send(event)
        .map_err(|_| DisconnectReason::OwnerClosed)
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
        codec
            .send(
                stream,
                &LoginDisconnect::plain("Minecraft 26.3 protocol 777 required"),
            )
            .await?;
        return Err(DisconnectReason::Protocol(
            "unsupported login protocol".into(),
        ));
    }
    if !offline_login {
        codec
            .send(
                stream,
                &LoginDisconnect::plain("Online authentication is not configured"),
            )
            .await?;
        return Err(DisconnectReason::LoginDenied);
    }
    let phase = ConnPhase::Login { username: None };
    let DecodedServerbound::Login(LoginServerbound::Hello(hello)) =
        codec.read(stream, &phase).await?
    else {
        return Err(unexpected("login hello"));
    };
    let username = hello.username;
    if username.is_empty()
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        codec
            .send(stream, &LoginDisconnect::plain("Invalid username"))
            .await?;
        return Err(DisconnectReason::LoginDenied);
    }
    // This is explicitly offline admission; never trust the client-provided UUID.
    let uuid = offline_player_uuid(&username);
    let (respond, response) = oneshot::channel();
    emit(
        events,
        LifecycleEvent::LoginRequested {
            conn,
            username: username.clone(),
            uuid,
            respond,
        },
    )?;
    let (player_id, conn_gen, session_id) =
        match response.await.map_err(|_| DisconnectReason::OwnerClosed)? {
            LoginDecision::Accept {
                player_id,
                conn_gen,
                session_id,
            } => (player_id, conn_gen, session_id),
            LoginDecision::Deny { reason } => {
                codec.send(stream, &LoginDisconnect::plain(&reason)).await?;
                return Err(DisconnectReason::LoginDenied);
            }
        };
    if let Some(threshold) = compression {
        let threshold_wire =
            i32::try_from(threshold).map_err(|_| unexpected("valid compression threshold"))?;
        codec
            .send(
                stream,
                &LoginCompression {
                    threshold: threshold_wire,
                },
            )
            .await?;
        codec.set_compression_threshold(Some(threshold));
    }
    let phase = ConnPhase::Login {
        username: Some(username.clone()),
    };
    codec
        .send(
            stream,
            &LoginFinished::new(uuid, username.clone(), Vec::new(), session_id),
        )
        .await?;
    if !matches!(
        codec.read(stream, &phase).await?,
        DecodedServerbound::Login(LoginServerbound::LoginAcknowledged(_))
    ) {
        return Err(unexpected("login acknowledgement"));
    }
    emit(
        events,
        LifecycleEvent::LoginComplete {
            conn,
            username: username.clone(),
            uuid,
            player_id,
            conn_gen,
        },
    )?;
    let phase = ConnPhase::Config { username, uuid };
    let information = configure(stream, codec, &phase, config).await?;
    emit(
        events,
        LifecycleEvent::ConfigComplete {
            conn,
            player_id,
            conn_gen,
            information,
        },
    )?;
    Ok(ConnPhase::Play {
        player_id,
        conn_gen,
    })
}

async fn status(
    conn: ConnId,
    stream: &mut TcpStream,
    codec: &mut PacketCodec,
    events: &Sender<LifecycleEvent>,
) -> Result<(), DisconnectReason> {
    let phase = ConnPhase::Status;
    if !matches!(
        codec.read(stream, &phase).await?,
        DecodedServerbound::Status(StatusServerbound::StatusRequest(_))
    ) {
        return Err(unexpected("status request"));
    }
    let (respond, response) = oneshot::channel();
    emit(events, LifecycleEvent::StatusRequested { conn, respond })?;
    let payload = response.await.map_err(|_| DisconnectReason::OwnerClosed)?;
    if payload.version.protocol != PROTOCOL_VERSION {
        return Err(DisconnectReason::Protocol(
            "status snapshot protocol mismatch".into(),
        ));
    }
    let response = StatusResponse::from_payload(&payload)
        .map_err(|error| DisconnectReason::Protocol(error.to_string()))?;
    codec.send(stream, &response).await?;
    let DecodedServerbound::Status(StatusServerbound::PingRequest(ping)) =
        codec.read(stream, &phase).await?
    else {
        return Err(unexpected("status ping"));
    };
    codec
        .send(
            stream,
            &PongResponse {
                timestamp: ping.timestamp,
            },
        )
        .await
}

async fn configure(
    stream: &mut TcpStream,
    codec: &mut PacketCodec,
    phase: &ConnPhase,
    config: &PreparedConfiguration,
) -> Result<Option<ClientInformation>, DisconnectReason> {
    stream
        .write_all(&config.initial_burst)
        .await
        .map_err(transport_error)?;
    let mut information = None;
    let mut sent_finish = false;
    loop {
        let DecodedServerbound::Configuration(packet) = codec.read(stream, phase).await? else {
            return Err(unexpected("configuration packet"));
        };
        match packet {
            ConfigServerbound::ClientInformation(info) => information = Some(info),
            ConfigServerbound::SelectKnownPacks(reply) if !sent_finish => {
                // A non-empty selection must exactly match the one supported,
                // uniquely offered pack. No duplicate or unoffered pack is valid.
                if !reply.packs.is_empty() && reply.packs != config.known_packs {
                    return Err(DisconnectReason::Protocol(
                        "unsupported or duplicate selected known packs".into(),
                    ));
                }
                // HOLD: finish_elided pending verified matched-core official capture/provenance provider.
                // R445: the existing full-NBT capture does not prove entry ownership;
                // selection alone never elides NBT.
                stream
                    .write_all(&config.finish_full)
                    .await
                    .map_err(transport_error)?;
                sent_finish = true;
            }
            ConfigServerbound::ConfigurationAcknowledged(_) if sent_finish => {
                return Ok(information);
            }
            // Already decoded with the dedicated verified body codec in read().
            ConfigServerbound::Unknown { id, .. } if id == ServerboundCustomPayload::PACKET_ID => {}
            _ => {
                return Err(unexpected(
                    "client information, known-pack selection, or finish acknowledgement",
                ));
            }
        }
    }
}
