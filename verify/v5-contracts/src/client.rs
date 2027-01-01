//! Offline-mode Protocol 777 TCP test client. It is a black-box wire driver,
//! not a simulation of game effects; tests must assert actual server packets.

use arrow_protocol::generated::packet_ids::{configuration, login, play};
use arrow_protocol::packets::chat_commands::ChatMessage;
use arrow_protocol::packets::config::{
    ClientInformation, ConfigurationAcknowledged, ResourcePackPush, ResourcePackResponse,
    ResourcePackStatus, SelectKnownPacksC2S,
};
use arrow_protocol::packets::config_ext::{
    ClientboundCookieRequest, ServerboundCookieResponse, ServerboundPong,
};
use arrow_protocol::packets::handshake::{Intention, IntentionNextState};
use arrow_protocol::packets::login::{
    LoginAcknowledged, LoginCompression, LoginDisconnect, LoginFinished, LoginHello,
};
use arrow_protocol::packets::login_ext::{
    CookieRequest, CookieResponse, CustomQuery, CustomQueryAnswer,
};
use arrow_protocol::packets::play::{
    AcceptTeleportation, BlockFace, ChatCommand, ChunkBatchReceived, MovePlayerFlags,
    MovePlayerPosRot, PlayerAction, PlayerActionStatus, PlayerLoaded, PlayerPositionFlags,
};
use arrow_protocol::packets::play_c2s_session_chat::PongC2S;
use arrow_protocol::packets::vanilla_play::PlayerAbilitiesC2S;
use arrow_protocol::{
    BlockPos, Flate2Compressor, PROTOCOL_VERSION, PacketFramer, PacketReader, ProtocolError,
    ProtocolResult, ProtocolState, RawPacket, ServerboundPacket, offline_player_uuid,
};
use bytes::BytesMut;
use glam::DVec3;
use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, ToSocketAddrs};
use tokio::time::timeout;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

fn wire_error(error: ProtocolError) -> String {
    error.to_string()
}

fn require_end(reader: &PacketReader<'_>, packet_id: i32) -> Result<(), String> {
    if reader.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "packet {packet_id} has {} trailing bytes",
            reader.remaining()
        ))
    }
}

// The reusable protocol crate provides PlayLogin's official-order encoder,
// but not a clientbound decoder. Consume its complete 26.3 body before
// treating the packet as a login transition; preserve the raw frame for T3.
fn validate_play_login(packet: &RawPacket) -> Result<(), String> {
    let mut reader = PacketReader::new(&packet.payload);
    reader.read_i32().map_err(wire_error)?; // entity_id
    reader.read_bool().map_err(wire_error)?; // hardcore
    reader
        .read_vec(1024, |r| r.read_identifier())
        .map_err(wire_error)?;
    reader.read_varint().map_err(wire_error)?; // max_players
    reader.read_varint().map_err(wire_error)?; // view_distance
    reader.read_varint().map_err(wire_error)?; // simulation_distance
    reader.read_bool().map_err(wire_error)?; // reduced_debug_info
    reader.read_bool().map_err(wire_error)?; // enable_respawn_screen
    reader.read_bool().map_err(wire_error)?; // do_limited_crafting
    // CommonPlayerSpawnInfo
    reader.read_varint().map_err(wire_error)?; // dimension_type
    reader.read_identifier().map_err(wire_error)?;
    reader.read_i64().map_err(wire_error)?; // hashed_seed
    let game_mode = reader.read_varint().map_err(wire_error)?;
    let previous = reader.read_optional_varint().map_err(wire_error)?;
    if !(0..=3).contains(&game_mode) || previous.is_some_and(|mode| !(0..=3).contains(&mode)) {
        return Err("invalid Play Login game mode".to_owned());
    }
    reader.read_bool().map_err(wire_error)?; // is_debug
    reader.read_bool().map_err(wire_error)?; // is_flat
    if reader.read_bool().map_err(wire_error)? {
        reader.read_identifier().map_err(wire_error)?;
        reader.read_block_pos().map_err(wire_error)?;
    }
    reader.read_varint().map_err(wire_error)?; // portal_cooldown
    reader.read_varint().map_err(wire_error)?; // sea_level
    reader.read_bool().map_err(wire_error)?; // online_mode
    reader.read_bool().map_err(wire_error)?; // enforces_secure_chat
    require_end(&reader, packet.id)
}

/// Drives an actual server over TCP. No background task may consume evidence:
/// callers must poll receive during play to service keepalives, and every
/// received Play packet (including automatically answered control packets) is
/// returned in wire order. This client has no online authentication or signed
/// chat session; configure the test server accordingly.
pub struct TestClient {
    stream: TcpStream,
    framer: PacketFramer<Flate2Compressor>,
    received: BytesMut,
    pending: VecDeque<RawPacket>,
    state: ProtocolState,
    failed: bool,
    position: DVec3,
    yaw: f32,
    pitch: f32,
}

impl TestClient {
    /// Finish real Handshake -> Login -> Configuration and observe the first
    /// Play Login frame before returning. This is not a terrain-loaded proof;
    /// tests should observe initial position/chunks and call send_player_loaded.
    pub async fn connect_and_login(
        addr: impl ToSocketAddrs,
        username: &str,
    ) -> Result<Self, String> {
        timeout(LOGIN_TIMEOUT, async {
            let stream = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
            stream.set_nodelay(true).map_err(|e| e.to_string())?;
            let peer = stream.peer_addr().map_err(|e| e.to_string())?;
            let mut client = Self {
                stream,
                framer: PacketFramer::new(),
                received: BytesMut::new(),
                pending: VecDeque::new(),
                state: ProtocolState::Handshake,
                failed: false,
                position: DVec3::ZERO,
                yaw: 0.0,
                pitch: 0.0,
            };
            let intention = Intention {
                protocol_version: PROTOCOL_VERSION,
                server_address: peer.ip().to_string(),
                server_port: peer.port(),
                next_state: IntentionNextState::Login,
            };
            client.send_typed(&intention, Intention::encode).await?;
            client.state = ProtocolState::Login;
            client
                .send_typed(
                    &LoginHello {
                        username: username.to_owned(),
                        player_uuid: offline_player_uuid(username),
                    },
                    LoginHello::encode,
                )
                .await?;
            client.login(username).await?;
            client.configure().await?;
            client.wait_for_play_login().await?;
            Ok(client)
        })
        .await
        .map_err(|_| "TCP login/configuration/Play Login timed out".to_owned())?
    }

    async fn login(&mut self, username: &str) -> Result<(), String> {
        loop {
            let packet = self.read_frame().await?;
            let mut reader = PacketReader::new(&packet.payload);
            match packet.id {
                login::clientbound::LOGIN_COMPRESSION => {
                    let threshold = LoginCompression::decode(&mut reader)
                        .map_err(wire_error)?
                        .threshold;
                    require_end(&reader, packet.id)?;
                    self.framer
                        .set_compression_threshold(usize::try_from(threshold).ok());
                }
                login::clientbound::LOGIN_FINISHED => {
                    let profile = LoginFinished::decode(&mut reader).map_err(wire_error)?;
                    require_end(&reader, packet.id)?;
                    if profile.username != username {
                        return Err(format!(
                            "unexpected Login Finished username {:?}",
                            profile.username
                        ));
                    }
                    self.send_typed(&LoginAcknowledged, LoginAcknowledged::encode)
                        .await?;
                    self.state = ProtocolState::Configuration;
                    return Ok(());
                }
                login::clientbound::LOGIN_DISCONNECT => {
                    let reason = LoginDisconnect::decode(&mut reader).map_err(wire_error)?;
                    return Err(format!("login rejected: {}", reason.reason_json));
                }
                login::clientbound::HELLO => {
                    return Err(
                        "online-mode encryption/authentication is unsupported by TestClient"
                            .to_owned(),
                    );
                }
                login::clientbound::CUSTOM_QUERY => {
                    let query = CustomQuery::decode_body(&mut reader).map_err(wire_error)?;
                    let answer =
                        CustomQueryAnswer::new(query.transaction_id, None).map_err(wire_error)?;
                    self.send_typed(&answer, CustomQueryAnswer::encode_body)
                        .await?;
                }
                login::clientbound::COOKIE_REQUEST => {
                    let request = CookieRequest::decode_body(&mut reader).map_err(wire_error)?;
                    let answer = CookieResponse::new(request.key, None).map_err(wire_error)?;
                    self.send_typed(&answer, CookieResponse::encode_body)
                        .await?;
                }
                id => return Err(format!("unexpected login packet {id}")),
            }
        }
    }

    async fn configure(&mut self) -> Result<(), String> {
        let info = ClientInformation {
            locale: "en_us".to_owned(),
            view_distance: 8,
            chat_mode: 0,
            chat_colors: true,
            displayed_skin_parts: 0x7f,
            main_hand: 1,
            enable_text_filtering: false,
            allow_server_listings: true,
            particle_status: 0,
        };
        self.send_typed(&info, ClientInformation::encode).await?;
        loop {
            let packet = self.read_frame().await?;
            let mut reader = PacketReader::new(&packet.payload);
            match packet.id {
                configuration::clientbound::SELECT_KNOWN_PACKS => {
                    // Both directions share the vector codec; claim no locally
                    // cached packs so the server has to supply registry data.
                    SelectKnownPacksC2S::decode(&mut reader).map_err(wire_error)?;
                    require_end(&reader, packet.id)?;
                    self.send_typed(
                        &SelectKnownPacksC2S { packs: Vec::new() },
                        SelectKnownPacksC2S::encode,
                    )
                    .await?;
                }
                configuration::clientbound::FINISH_CONFIGURATION => {
                    require_end(&reader, packet.id)?;
                    self.send_typed(
                        &ConfigurationAcknowledged,
                        ConfigurationAcknowledged::encode,
                    )
                    .await?;
                    self.state = ProtocolState::Play;
                    return Ok(());
                }
                configuration::clientbound::KEEP_ALIVE => {
                    reader.read_i64().map_err(wire_error)?;
                    require_end(&reader, packet.id)?;
                    self.write_frame(configuration::serverbound::KEEP_ALIVE, &packet.payload)
                        .await?;
                }
                configuration::clientbound::PING => {
                    let pong = ServerboundPong {
                        id: reader.read_i32().map_err(wire_error)?,
                    };
                    require_end(&reader, packet.id)?;
                    self.send_typed(&pong, ServerboundPong::encode_body).await?;
                }
                configuration::clientbound::COOKIE_REQUEST => {
                    let request =
                        ClientboundCookieRequest::decode_body(&mut reader).map_err(wire_error)?;
                    let answer = ServerboundCookieResponse {
                        key: request.key,
                        payload: None,
                    };
                    self.send_typed(&answer, ServerboundCookieResponse::encode_body)
                        .await?;
                }
                configuration::clientbound::RESOURCE_PACK_PUSH => {
                    let pack = ResourcePackPush::decode_body(&mut reader).map_err(wire_error)?;
                    let response = ResourcePackResponse {
                        uuid: pack.uuid,
                        status: ResourcePackStatus::Declined,
                    };
                    self.send_typed(&response, ResourcePackResponse::encode)
                        .await?;
                    if pack.forced {
                        return Err(
                            "server requires a resource pack; TestClient does not download packs"
                                .to_owned(),
                        );
                    }
                }
                configuration::clientbound::DISCONNECT => {
                    return Err(format!("configuration rejected: {:02x?}", packet.payload));
                }
                configuration::clientbound::TRANSFER
                | configuration::clientbound::CODE_OF_CONDUCT => {
                    return Err(format!("unsupported configuration request {}", packet.id));
                }
                // Metadata not needed for this headless wire driver. It does
                // not claim client rendering or registry correctness.
                configuration::clientbound::REGISTRY_DATA
                | configuration::clientbound::UPDATE_TAGS
                | configuration::clientbound::UPDATE_ENABLED_FEATURES
                | configuration::clientbound::CUSTOM_PAYLOAD
                | configuration::clientbound::RESET_CHAT
                | configuration::clientbound::RESOURCE_PACK_POP
                | configuration::clientbound::POST_EFFECTS
                | configuration::clientbound::STORE_COOKIE
                | configuration::clientbound::CUSTOM_REPORT_DETAILS
                | configuration::clientbound::SERVER_LINKS
                | configuration::clientbound::CLEAR_DIALOG
                | configuration::clientbound::SHOW_DIALOG => {}
                id => return Err(format!("unexpected configuration packet {id}")),
            }
        }
    }

    async fn wait_for_play_login(&mut self) -> Result<(), String> {
        let mut queued_bytes = 0usize;
        loop {
            let packet = self.read_frame().await?;
            if packet.id == play::clientbound::DISCONNECT {
                return Err(format!(
                    "Play disconnected before login: {:02x?}",
                    packet.payload
                ));
            }
            let ready = packet.id == play::clientbound::LOGIN;
            if ready {
                validate_play_login(&packet)?;
            }
            queued_bytes += packet.payload.len();
            if queued_bytes > 16 * 1024 * 1024 || self.pending.len() >= 1024 {
                return Err("too much Play data before Login".to_owned());
            }
            self.pending.push_back(packet);
            if ready {
                return Ok(());
            }
        }
    }

    async fn read_frame(&mut self) -> Result<RawPacket, String> {
        if self.failed {
            return Err("TCP client is no longer usable".to_owned());
        }
        loop {
            match self.framer.try_decode_frame(&mut self.received) {
                Ok(Some(packet)) => return Ok(packet),
                Ok(None) => {}
                Err(error) => {
                    self.failed = true;
                    return Err(wire_error(error));
                }
            }
            // read_buf is cancellation safe; the receive buffer belongs to
            // self, so a timed-out partial frame remains for the next call.
            match self.stream.read_buf(&mut self.received).await {
                Ok(0) => {
                    self.failed = true;
                    return Err("TCP connection closed (EOF)".to_owned());
                }
                Ok(_) => {}
                Err(error) => {
                    self.failed = true;
                    return Err(error.to_string());
                }
            }
        }
    }

    async fn write_frame(&mut self, id: i32, payload: &[u8]) -> Result<(), String> {
        if self.failed {
            return Err("TCP client is no longer usable".to_owned());
        }
        let mut frame = BytesMut::new();
        self.framer
            .encode_raw(id, payload, &mut frame)
            .map_err(wire_error)?;
        match timeout(WRITE_TIMEOUT, self.stream.write_all(&frame)).await {
            Ok(Ok(())) => Ok(()),
            result => {
                // A partial wire frame cannot be retried safely.
                self.failed = true;
                Err(format!("TCP write failed: {result:?}"))
            }
        }
    }

    async fn send_typed<P: ServerboundPacket>(
        &mut self,
        packet: &P,
        encode: fn(&P, &mut BytesMut) -> ProtocolResult<()>,
    ) -> Result<(), String> {
        if self.state != P::STATE {
            return Err(format!(
                "cannot send packet {} in {:?}",
                P::PACKET_ID,
                self.state
            ));
        }
        let mut body = BytesMut::new();
        encode(packet, &mut body).map_err(wire_error)?;
        self.write_frame(P::PACKET_ID, &body).await
    }

    /// Raw Play packet injection for tests whose body codec is independent.
    pub async fn send_packet(&mut self, id: i32, payload: &[u8]) -> Result<(), String> {
        if self.state != ProtocolState::Play {
            return Err("raw Play send outside Play".to_owned());
        }
        self.write_frame(id, payload).await
    }

    /// None is only a receive timeout; EOF, malformed data, or write failure
    /// is an error. Automatic control replies are sent before returning the
    /// actual original packet, so no evidence is skipped.
    pub async fn recv_packet_timeout(
        &mut self,
        duration: Duration,
    ) -> Result<Option<RawPacket>, String> {
        let packet = if let Some(packet) = self.pending.pop_front() {
            packet
        } else {
            match timeout(duration, self.read_frame()).await {
                Ok(result) => result?,
                Err(_) => return Ok(None),
            }
        };
        if let Err(error) = self.reply_play_control(&packet).await {
            self.failed = true;
            return Err(error);
        }
        Ok(Some(packet))
    }

    async fn reply_play_control(&mut self, packet: &RawPacket) -> Result<(), String> {
        let mut reader = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::KEEP_ALIVE => {
                reader.read_i64().map_err(wire_error)?;
                require_end(&reader, packet.id)?;
                self.write_frame(play::serverbound::KEEP_ALIVE, &packet.payload)
                    .await?;
            }
            play::clientbound::PING => {
                let pong = PongC2S {
                    id: reader.read_i32().map_err(wire_error)?,
                };
                require_end(&reader, packet.id)?;
                self.send_typed(&pong, PongC2S::encode_body).await?;
            }
            play::clientbound::PLAYER_POSITION => {
                let teleport_id = reader.read_varint().map_err(wire_error)?;
                let mut position = reader.read_dvec3().map_err(wire_error)?;
                reader.read_dvec3().map_err(wire_error)?; // velocity is not a teleport-ack field
                let mut yaw = reader.read_f32().map_err(wire_error)?;
                let mut pitch = reader.read_f32().map_err(wire_error)?;
                let flags = PlayerPositionFlags::from_bits(reader.read_i32().map_err(wire_error)?)
                    .ok_or_else(|| "unknown PlayerPosition flags".to_owned())?;
                require_end(&reader, packet.id)?;
                if flags.contains(PlayerPositionFlags::X) {
                    position.x += self.position.x;
                }
                if flags.contains(PlayerPositionFlags::Y) {
                    position.y += self.position.y;
                }
                if flags.contains(PlayerPositionFlags::Z) {
                    position.z += self.position.z;
                }
                if flags.contains(PlayerPositionFlags::Y_ROT) {
                    yaw += self.yaw;
                }
                if flags.contains(PlayerPositionFlags::X_ROT) {
                    pitch += self.pitch;
                }
                self.send_typed(
                    &AcceptTeleportation {
                        teleport_id,
                        position,
                        yaw,
                        pitch,
                    },
                    AcceptTeleportation::encode,
                )
                .await?;
                self.position = position;
                self.yaw = yaw;
                self.pitch = pitch;
            }
            play::clientbound::CHUNK_BATCH_FINISHED => {
                reader.read_varint().map_err(wire_error)?;
                require_end(&reader, packet.id)?;
                // Desired delivery rate is a test-client preference, not a
                // count of actually decoded/rendered terrain chunks.
                self.send_typed(
                    &ChunkBatchReceived {
                        chunks_per_tick: 8.0,
                    },
                    ChunkBatchReceived::encode,
                )
                .await?;
            }
            play::clientbound::START_CONFIGURATION => {
                return Err(
                    "Play-to-Configuration transition unsupported by this client".to_owned(),
                );
            }
            _ => {}
        }
        Ok(())
    }

    /// Acknowledge loading only after the caller has observed initial chunks.
    pub async fn send_player_loaded(&mut self) -> Result<(), String> {
        self.send_typed(&PlayerLoaded, PlayerLoaded::encode).await
    }

    /// Unsigned offline chat, timestamped at actual send time. This does not
    /// implement signed chat or acknowledgement of signed player messages.
    pub async fn send_chat(&mut self, message: &str) -> Result<(), String> {
        let timestamp = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_millis(),
        )
        .map_err(|e| e.to_string())?;
        let chat = ChatMessage {
            message: message.to_owned(),
            timestamp,
            salt: 0,
            signature: None,
            message_count: 0,
            acknowledged: [0; 3],
            checksum: 0,
        };
        self.send_typed(&chat, ChatMessage::encode_body).await
    }

    pub async fn send_command(&mut self, command: &str) -> Result<(), String> {
        let command = command.strip_prefix('/').unwrap_or(command).to_owned();
        self.send_typed(&ChatCommand { command }, ChatCommand::encode)
            .await
    }

    pub async fn send_move(
        &mut self,
        position: DVec3,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    ) -> Result<(), String> {
        let flags = if on_ground {
            MovePlayerFlags::ON_GROUND
        } else {
            MovePlayerFlags::empty()
        };
        self.send_typed(
            &MovePlayerPosRot {
                position,
                yaw,
                pitch,
                flags,
            },
            MovePlayerPosRot::encode,
        )
        .await?;
        self.position = position;
        self.yaw = yaw;
        self.pitch = pitch;
        Ok(())
    }

    async fn send_dig(
        &mut self,
        status: PlayerActionStatus,
        location: BlockPos,
        face: BlockFace,
        sequence: i32,
    ) -> Result<(), String> {
        self.send_typed(
            &PlayerAction {
                status,
                location,
                face,
                sequence,
            },
            PlayerAction::encode,
        )
        .await
    }

    pub async fn send_dig_start(
        &mut self,
        location: BlockPos,
        face: BlockFace,
        sequence: i32,
    ) -> Result<(), String> {
        self.send_dig(
            PlayerActionStatus::StartDestroyBlock,
            location,
            face,
            sequence,
        )
        .await
    }

    pub async fn send_dig_finish(
        &mut self,
        location: BlockPos,
        face: BlockFace,
        sequence: i32,
    ) -> Result<(), String> {
        self.send_dig(
            PlayerActionStatus::StopDestroyBlock,
            location,
            face,
            sequence,
        )
        .await
    }

    pub async fn send_dig_cancel(
        &mut self,
        location: BlockPos,
        face: BlockFace,
        sequence: i32,
    ) -> Result<(), String> {
        self.send_dig(
            PlayerActionStatus::AbortDestroyBlock,
            location,
            face,
            sequence,
        )
        .await
    }

    pub async fn send_abilities_flying(&mut self, flying: bool) -> Result<(), String> {
        self.send_typed(
            &PlayerAbilitiesC2S::new(flying),
            PlayerAbilitiesC2S::encode_body,
        )
        .await
    }
}
