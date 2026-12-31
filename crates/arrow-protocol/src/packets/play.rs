//! Play phase packets (`ProtocolState::Play`) covering Stage 1–3 runtime needs.

use bitflags::bitflags;
use bytes::{Bytes, BytesMut};
use glam::DVec3;
use uuid::Uuid;

use crate::generated::packet_ids::play;
use crate::nbt::NbtTag;
use crate::packets::chunk::ChunkPacketData;
use crate::packets::config::{
    ClientInformation, CustomClickAction, ResourcePackPush, ResourcePackResponse,
};
use crate::packets::play_c2s_session_chat::PingRequestC2S;
use crate::packets::vanilla_play::{ChangeGameModeC2S, PlayerAbilitiesC2S};
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    BlockPos, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError,
    ProtocolResult,
};

// ---------------------------------------------------------------------------
// S2C Play packets
// ---------------------------------------------------------------------------

/// S2C `play/clientbound/minecraft:bundle_delimiter`.
///
/// Delimits an atomic bundle of S2C packets processed in a single client tick
/// (e.g. `AddEntity` + initial `SetEntityData` + `SetPassengers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BundleDelimiter;

impl ClientboundPacket for BundleDelimiter {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BUNDLE_DELIMITER;

    fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

/// Shared spawn metadata embedded in both `PlayLogin` and `Respawn`.
///
/// Verified against Minecraft 26.3:
/// - `game_mode` encodes via `GameType.STREAM_CODEC` (`VarInt`, `0..=3`).
/// - `previous_game_mode` encodes via `GameType.OPTIONAL_STREAM_CODEC` (`OPTIONAL_VAR_INT`:
///   `None => 0`, `Some(mode) => mode + 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonPlayerSpawnInfo {
    pub dimension_type: i32,
    pub dimension_name: Identifier,
    pub hashed_seed: i64,
    pub game_mode: u8,
    pub previous_game_mode: Option<u8>,
    pub is_debug: bool,
    pub is_flat: bool,
    pub death_location: Option<(Identifier, BlockPos)>,
    pub portal_cooldown: i32,
    pub sea_level: i32,
}

impl CommonPlayerSpawnInfo {
    pub fn encode(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.dimension_type);
        w.write_identifier(&self.dimension_name)?;
        w.write_i64(self.hashed_seed);
        w.write_varint(i32::from(self.game_mode));
        w.write_optional_varint(self.previous_game_mode.map(i32::from));
        w.write_bool(self.is_debug);
        w.write_bool(self.is_flat);
        match &self.death_location {
            Some((dim, pos)) => {
                w.write_bool(true);
                w.write_identifier(dim)?;
                w.write_block_pos(*pos);
            }
            None => w.write_bool(false),
        }
        w.write_varint(self.portal_cooldown);
        w.write_varint(self.sea_level);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:login` (Join Game).
///
/// Verified against Minecraft 26.3 (12 fields, including `online_mode` before `enforces_secure_chat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayLogin {
    pub entity_id: i32,
    pub is_hardcore: bool,
    pub dimension_names: Vec<Identifier>,
    pub max_players: i32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub reduced_debug_info: bool,
    pub enable_respawn_screen: bool,
    pub do_limited_crafting: bool,
    pub spawn_info: CommonPlayerSpawnInfo,
    /// Server online-mode flag introduced in Minecraft 26.3 (`ClientboundLoginPacket.onlineMode`).
    pub online_mode: bool,
    pub enforces_secure_chat: bool,
}

impl ClientboundPacket for PlayLogin {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LOGIN;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i32(self.entity_id);
        w.write_bool(self.is_hardcore);
        w.write_varint(self.dimension_names.len() as i32);
        for dim in &self.dimension_names {
            w.write_identifier(dim)?;
        }
        w.write_varint(self.max_players);
        w.write_varint(self.view_distance);
        w.write_varint(self.simulation_distance);
        w.write_bool(self.reduced_debug_info);
        w.write_bool(self.enable_respawn_screen);
        w.write_bool(self.do_limited_crafting);
        self.spawn_info.encode(&mut w)?;
        w.write_bool(self.online_mode);
        w.write_bool(self.enforces_secure_chat);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:respawn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Respawn {
    pub spawn_info: CommonPlayerSpawnInfo,
    /// Bitmask of kept player data (`0x01` = attributes, `0x02` = metadata).
    pub data_kept: u8,
}

impl ClientboundPacket for Respawn {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RESPAWN;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        self.spawn_info.encode(&mut w)?;
        w.write_u8(self.data_kept);
        Ok(())
    }
}

bitflags! {
    /// Relative position/velocity/rotation flags for `PlayerPosition` and `TeleportEntity`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PlayerPositionFlags: i32 {
        const X = 1 << 0;
        const Y = 1 << 1;
        const Z = 1 << 2;
        const Y_ROT = 1 << 3;
        const X_ROT = 1 << 4;
        const DELTA_X = 1 << 5;
        const DELTA_Y = 1 << 6;
        const DELTA_Z = 1 << 7;
        const ROTATE_DELTA = 1 << 8;
    }
}

/// S2C `play/clientbound/minecraft:player_position` (Synchronize Player Position).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerPosition {
    pub teleport_id: i32,
    pub position: DVec3,
    pub delta_movement: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub flags: PlayerPositionFlags,
}

impl ClientboundPacket for PlayerPosition {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_POSITION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.teleport_id);
        w.write_dvec3(self.position);
        w.write_dvec3(self.delta_movement);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_i32(self.flags.bits());
        Ok(())
    }
}

bitflags! {
    /// Flags for `PlayerAbilities`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PlayerAbilityFlags: u8 {
        const INVULNERABLE = 0x01;
        const FLYING = 0x02;
        const ALLOW_FLYING = 0x04;
        const CREATIVE_MODE = 0x08;
    }
}

/// S2C `play/clientbound/minecraft:player_abilities`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerAbilities {
    pub flags: PlayerAbilityFlags,
    pub flying_speed: f32,
    pub field_of_view_modifier: f32,
}

impl Default for PlayerAbilities {
    fn default() -> Self {
        Self {
            flags: PlayerAbilityFlags::empty(),
            flying_speed: 0.05,
            field_of_view_modifier: 0.1,
        }
    }
}

impl ClientboundPacket for PlayerAbilities {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_ABILITIES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_u8(self.flags.bits());
        w.write_f32(self.flying_speed);
        w.write_f32(self.field_of_view_modifier);
        Ok(())
    }
}

/// Event discriminator for `GameEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GameEventKind {
    NoRespawnBlockAvailable = 0,
    BeginRaining = 1,
    EndRaining = 2,
    ChangeGameMode = 3,
    WinGame = 4,
    DemoEvent = 5,
    ArrowHitPlayer = 6,
    RainLevelChange = 7,
    ThunderLevelChange = 8,
    PlayPufferfishStingSound = 9,
    PlayElderGuardianMobAppearance = 10,
    EnableRespawnScreen = 11,
    LimitedCrafting = 12,
    StartWaitingForLevelChunks = 13,
}

/// S2C `play/clientbound/minecraft:game_event`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameEvent {
    pub event: GameEventKind,
    pub value: f32,
}

impl GameEvent {
    pub const fn start_waiting_for_chunks() -> Self {
        Self {
            event: GameEventKind::StartWaitingForLevelChunks,
            value: 0.0,
        }
    }
}

impl ClientboundPacket for GameEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::GAME_EVENT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i8((self.event as u8) as i8);
        w.write_f32(self.value);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:keep_alive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayKeepAliveS2C {
    pub id: i64,
}

impl ClientboundPacket for PlayKeepAliveS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::KEEP_ALIVE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_i64(self.id);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:ticking_state`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickingState {
    pub tick_rate: f32,
    pub is_frozen: bool,
}

impl Default for TickingState {
    fn default() -> Self {
        Self {
            tick_rate: 20.0,
            is_frozen: false,
        }
    }
}

impl ClientboundPacket for TickingState {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TICKING_STATE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_f32(self.tick_rate);
        w.write_bool(self.is_frozen);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:level_chunk_with_light` raw pre-encoded wrapper.
///
/// Allows `arrow-runtime`'s immutable chunk cache to store pre-encoded chunk+light
/// payloads as shared `Bytes` (zero per-player or per-instance re-encoding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelChunkWithLightRaw {
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Pre-encoded chunk data + light data body (everything after `chunk_x`, `chunk_z`).
    pub raw_body: Bytes,
}

impl LevelChunkWithLightRaw {
    /// Creates a minimal all-air void chunk body with `section_count` empty sections,
    /// matching Minecraft 26.3 `ClientboundLevelChunkPacketData` + `ClientboundLightUpdatePacketData`.
    ///
    /// Each 26.3 `LevelChunkSection` starts with `non_empty_block_count: i16` and
    /// `fluid_count: i16` (4 bytes total), followed by single-valued block-state and
    /// biome `PalettedContainer`s (0 bits-per-entry, single palette VarInt, 0 fixed-size longs).
    pub fn empty_void(chunk_x: i32, chunk_z: i32, section_count: usize) -> Self {
        ChunkPacketData::empty_void(chunk_x, chunk_z, section_count)
            .to_raw_packet()
            .expect("empty void chunk always encodes cleanly")
    }
}

impl ClientboundPacket for LevelChunkWithLightRaw {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LEVEL_CHUNK_WITH_LIGHT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i32(self.chunk_x);
        w.write_i32(self.chunk_z);
        w.write_slice(&self.raw_body);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:chunk_batch_start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChunkBatchStart;

impl ClientboundPacket for ChunkBatchStart {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CHUNK_BATCH_START;

    fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:chunk_batch_finished`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkBatchFinished {
    pub batch_size: i32,
}

impl ClientboundPacket for ChunkBatchFinished {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CHUNK_BATCH_FINISHED;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_varint(self.batch_size);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:forget_level_chunk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgetLevelChunk {
    pub chunk_x: i32,
    pub chunk_z: i32,
}

impl ClientboundPacket for ForgetLevelChunk {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::FORGET_LEVEL_CHUNK;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let packed = (i64::from(self.chunk_z) << 32) | i64::from(self.chunk_x as u32);
        PacketWriter::new(buf).write_i64(packed);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_chunk_cache_center`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetChunkCacheCenter {
    pub chunk_x: i32,
    pub chunk_z: i32,
}

impl ClientboundPacket for SetChunkCacheCenter {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_CHUNK_CACHE_CENTER;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.chunk_x);
        w.write_varint(self.chunk_z);
        Ok(())
    }
}

/// Per-world-clock state carried in Minecraft 26.3 `ClientboundSetTimePacket`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockNetworkState {
    /// Total clock ticks (`VarLong`).
    pub total_ticks: i64,
    /// Sub-tick fraction in `[0.0, 1.0)`.
    pub partial_tick: f32,
    /// Advance rate (`1.0` = normal time progression, `0.0` = frozen clock).
    pub rate: f32,
}

impl ClockNetworkState {
    pub fn encode(&self, w: &mut PacketWriter<'_>) {
        w.write_varlong(self.total_ticks);
        w.write_f32(self.partial_tick);
        w.write_f32(self.rate);
    }
}

/// S2C `play/clientbound/minecraft:set_time`.
///
/// Verified against Minecraft 26.3 (`ClientboundSetTimePacket`): encodes `world_age` (`i64`)
/// followed by a map of `(world_clock_id: VarInt, ClockNetworkState)`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetTime {
    pub world_age: i64,
    pub clock_updates: Vec<(i32, ClockNetworkState)>,
}

impl SetTime {
    /// Convenience constructor targeting the primary `minecraft:overworld` world clock (registry ID 0).
    pub fn overworld(world_age: i64, time_of_day: i64, tick_day_time: bool) -> Self {
        Self {
            world_age,
            clock_updates: vec![(
                0,
                ClockNetworkState {
                    total_ticks: time_of_day,
                    partial_tick: 0.0,
                    rate: if tick_day_time { 1.0 } else { 0.0 },
                },
            )],
        }
    }
}

impl ClientboundPacket for SetTime {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_TIME;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i64(self.world_age);
        w.write_varint(self.clock_updates.len() as i32);
        for &(clock_id, state) in &self.clock_updates {
            w.write_varint(clock_id);
            state.encode(&mut w);
        }
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:system_chat`.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemChat {
    pub content: NbtTag,
    /// When `true`, displays above the hotbar (overlay / action bar); when `false`, in chat.
    pub overlay: bool,
}

impl ClientboundPacket for SystemChat {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SYSTEM_CHAT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.content.encode_network(buf)?;
        PacketWriter::new(buf).write_bool(self.overlay);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_action_bar_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetActionBarText {
    pub text: NbtTag,
}

impl ClientboundPacket for SetActionBarText {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_ACTION_BAR_TEXT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.text.encode_network(buf)
    }
}

/// S2C `play/clientbound/minecraft:set_title_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetTitleText {
    pub text: NbtTag,
}

impl ClientboundPacket for SetTitleText {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_TITLE_TEXT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.text.encode_network(buf)
    }
}

/// S2C `play/clientbound/minecraft:set_subtitle_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetSubtitleText {
    pub text: NbtTag,
}

impl ClientboundPacket for SetSubtitleText {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_SUBTITLE_TEXT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.text.encode_network(buf)
    }
}

/// S2C `play/clientbound/minecraft:set_titles_animation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetTitlesAnimation {
    pub fade_in: i32,
    pub stay: i32,
    pub fade_out: i32,
}

impl ClientboundPacket for SetTitlesAnimation {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_TITLES_ANIMATION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i32(self.fade_in);
        w.write_i32(self.stay);
        w.write_i32(self.fade_out);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:block_changed_ack`.
///
/// Verified against Minecraft 26.3 `ClientboundBlockChangedAckPacket`: single `VarInt sequence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockChangedAck {
    pub sequence: i32,
}

impl BlockChangedAck {
    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            sequence: reader.read_varint()?,
        })
    }
}

impl ClientboundPacket for BlockChangedAck {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BLOCK_CHANGED_ACK;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_varint(self.sequence);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:block_update`.
///
/// Verified against Minecraft 26.3 `ClientboundBlockUpdatePacket`:
/// packed `BlockPos` followed by `VarInt block_state_id` (`Block.BLOCK_STATE_REGISTRY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockUpdate {
    pub pos: BlockPos,
    pub block_state_id: i32,
}

impl BlockUpdate {
    pub fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let pos = reader.read_block_pos()?;
        let block_state_id = reader.read_varint()?;
        Ok(Self {
            pos,
            block_state_id,
        })
    }
}

impl ClientboundPacket for BlockUpdate {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BLOCK_UPDATE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_block_pos(self.pos);
        w.write_varint(self.block_state_id);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:disconnect`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayDisconnect {
    pub reason: NbtTag,
}

impl ClientboundPacket for PlayDisconnect {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DISCONNECT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.reason.encode_network(buf)
    }
}

/// S2C `play/clientbound/minecraft:resource_pack_push`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayResourcePackPush {
    pub inner: ResourcePackPush,
}

impl PlayResourcePackPush {
    pub fn new(
        uuid: Uuid,
        url: String,
        hash: String,
        forced: bool,
        prompt_message: Option<NbtTag>,
    ) -> Self {
        Self {
            inner: ResourcePackPush {
                uuid,
                url,
                hash,
                forced,
                prompt_message,
            },
        }
    }
}

impl ClientboundPacket for PlayResourcePackPush {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RESOURCE_PACK_PUSH;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.inner.encode_body(buf)
    }
}

// ---------------------------------------------------------------------------
// C2S Play packets
// ---------------------------------------------------------------------------

/// C2S `play/serverbound/minecraft:accept_teleportation`.
///
/// Verified against Minecraft 26.3: carries `teleport_id`, `position (x, y, z)`, `yaw`, and `pitch`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AcceptTeleportation {
    pub teleport_id: i32,
    pub position: DVec3,
    pub yaw: f32,
    pub pitch: f32,
}

impl AcceptTeleportation {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.teleport_id);
        w.write_dvec3(self.position);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        Ok(())
    }
}

impl ServerboundPacket for AcceptTeleportation {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::ACCEPT_TELEPORTATION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let teleport_id = reader.read_varint()?;
        let position = reader.read_dvec3()?;
        let yaw = reader.read_f32()?;
        let pitch = reader.read_f32()?;
        Ok(Self {
            teleport_id,
            position,
            yaw,
            pitch,
        })
    }
}

/// C2S `play/serverbound/minecraft:chunk_batch_received`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChunkBatchReceived {
    pub chunks_per_tick: f32,
}

impl ChunkBatchReceived {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_f32(self.chunks_per_tick);
        Ok(())
    }
}

impl ServerboundPacket for ChunkBatchReceived {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHUNK_BATCH_RECEIVED;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            chunks_per_tick: reader.read_f32()?,
        })
    }
}

/// C2S `play/serverbound/minecraft:keep_alive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayKeepAliveC2S {
    pub id: i64,
}

impl PlayKeepAliveC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_i64(self.id);
        Ok(())
    }
}

impl ServerboundPacket for PlayKeepAliveC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::KEEP_ALIVE;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            id: reader.read_i64()?,
        })
    }
}

bitflags! {
    /// Movement status flags on `move_player_*` packets (`ON_GROUND = 0x01`, `HORIZONTAL_COLLISION = 0x02`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct MovePlayerFlags: u8 {
        const ON_GROUND = 0x01;
        const HORIZONTAL_COLLISION = 0x02;
    }
}

/// C2S `play/serverbound/minecraft:move_player_pos`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerPos {
    pub position: DVec3,
    pub flags: MovePlayerFlags,
}

impl MovePlayerPos {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_dvec3(self.position);
        w.write_u8(self.flags.bits());
        Ok(())
    }
}

impl ServerboundPacket for MovePlayerPos {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::MOVE_PLAYER_POS;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let position = reader.read_dvec3()?;
        let flags = MovePlayerFlags::from_bits_truncate(reader.read_u8()?);
        Ok(Self { position, flags })
    }
}

/// C2S `play/serverbound/minecraft:move_player_pos_rot`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerPosRot {
    pub position: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub flags: MovePlayerFlags,
}

impl MovePlayerPosRot {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_dvec3(self.position);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_u8(self.flags.bits());
        Ok(())
    }
}

impl ServerboundPacket for MovePlayerPosRot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::MOVE_PLAYER_POS_ROT;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let position = reader.read_dvec3()?;
        let yaw = reader.read_f32()?;
        let pitch = reader.read_f32()?;
        let flags = MovePlayerFlags::from_bits_truncate(reader.read_u8()?);
        Ok(Self {
            position,
            yaw,
            pitch,
            flags,
        })
    }
}

/// C2S `play/serverbound/minecraft:move_player_rot`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerRot {
    pub yaw: f32,
    pub pitch: f32,
    pub flags: MovePlayerFlags,
}

impl MovePlayerRot {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_u8(self.flags.bits());
        Ok(())
    }
}

impl ServerboundPacket for MovePlayerRot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::MOVE_PLAYER_ROT;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let yaw = reader.read_f32()?;
        let pitch = reader.read_f32()?;
        let flags = MovePlayerFlags::from_bits_truncate(reader.read_u8()?);
        Ok(Self { yaw, pitch, flags })
    }
}

/// C2S `play/serverbound/minecraft:move_player_status_only`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovePlayerStatusOnly {
    pub flags: MovePlayerFlags,
}

impl MovePlayerStatusOnly {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_u8(self.flags.bits());
        Ok(())
    }
}

impl ServerboundPacket for MovePlayerStatusOnly {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::MOVE_PLAYER_STATUS_ONLY;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            flags: MovePlayerFlags::from_bits_truncate(reader.read_u8()?),
        })
    }
}

bitflags! {
    /// Keyboard movement input flags from C2S `player_input`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PlayerInputFlags: u8 {
        const FORWARD = 1 << 0;
        const BACKWARD = 1 << 1;
        const LEFT = 1 << 2;
        const RIGHT = 1 << 3;
        const JUMP = 1 << 4;
        const SHIFT = 1 << 5;
        const SPRINT = 1 << 6;
    }
}

/// C2S `play/serverbound/minecraft:player_input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerInput {
    pub flags: PlayerInputFlags,
}

impl PlayerInput {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_u8(self.flags.bits());
        Ok(())
    }
}

impl ServerboundPacket for PlayerInput {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLAYER_INPUT;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            flags: PlayerInputFlags::from_bits_truncate(reader.read_u8()?),
        })
    }
}

/// Action status enum for C2S `player_action` (Minecraft 26.3 ordinals `0..=8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum PlayerActionStatus {
    StartDestroyBlock = 0,
    ChangeDestroyDirection = 1,
    AbortDestroyBlock = 2,
    StopDestroyBlock = 3,
    DropAllItems = 4,
    DropItem = 5,
    ReleaseUseItem = 6,
    SwapItemWithOffhand = 7,
    Stab = 8,
}

impl TryFrom<i32> for PlayerActionStatus {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::StartDestroyBlock),
            1 => Ok(Self::ChangeDestroyDirection),
            2 => Ok(Self::AbortDestroyBlock),
            3 => Ok(Self::StopDestroyBlock),
            4 => Ok(Self::DropAllItems),
            5 => Ok(Self::DropItem),
            6 => Ok(Self::ReleaseUseItem),
            7 => Ok(Self::SwapItemWithOffhand),
            8 => Ok(Self::Stab),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "PlayerActionStatus",
                value: other,
            }),
        }
    }
}

/// Block face enum for `player_action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BlockFace {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

impl TryFrom<u8> for BlockFace {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::try_from(i32::from(value))
    }
}

impl TryFrom<i32> for BlockFace {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Down),
            1 => Ok(Self::Up),
            2 => Ok(Self::North),
            3 => Ok(Self::South),
            4 => Ok(Self::West),
            5 => Ok(Self::East),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "BlockFace",
                value: other,
            }),
        }
    }
}

/// Player interaction hand enum (`InteractionHand.STREAM_CODEC`: `0 = MainHand`, `1 = OffHand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum InteractionHand {
    MainHand = 0,
    OffHand = 1,
}

impl TryFrom<i32> for InteractionHand {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::MainHand),
            1 => Ok(Self::OffHand),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "InteractionHand",
                value: other,
            }),
        }
    }
}

/// C2S `play/serverbound/minecraft:use_item_on` (`ServerboundUseItemOnPacket`).
///
/// Verified against Minecraft 26.3:
/// `hand (VarInt)`, `location (BlockPos)`, `face (Direction.STREAM_CODEC = VarInt 0..=5)`,
/// `cursor_x/y/z (f32)`, `inside (bool)`, `world_border_hit (bool)`, `sequence (VarInt)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UseItemOn {
    pub hand: InteractionHand,
    pub location: BlockPos,
    pub face: BlockFace,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub cursor_z: f32,
    pub inside: bool,
    pub world_border_hit: bool,
    pub sequence: i32,
}

impl UseItemOn {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.hand as i32);
        w.write_block_pos(self.location);
        w.write_varint(self.face as i32);
        w.write_f32(self.cursor_x);
        w.write_f32(self.cursor_y);
        w.write_f32(self.cursor_z);
        w.write_bool(self.inside);
        w.write_bool(self.world_border_hit);
        w.write_varint(self.sequence);
        Ok(())
    }
}

impl ServerboundPacket for UseItemOn {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::USE_ITEM_ON;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let hand = InteractionHand::try_from(reader.read_varint()?)?;
        let location = reader.read_block_pos()?;
        let face = BlockFace::try_from(reader.read_varint()?)?;
        let cursor_x = reader.read_f32()?;
        let cursor_y = reader.read_f32()?;
        let cursor_z = reader.read_f32()?;
        let inside = reader.read_bool()?;
        let world_border_hit = reader.read_bool()?;
        let sequence = reader.read_varint()?;
        Ok(Self {
            hand,
            location,
            face,
            cursor_x,
            cursor_y,
            cursor_z,
            inside,
            world_border_hit,
            sequence,
        })
    }
}

/// C2S `play/serverbound/minecraft:player_action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerAction {
    pub status: PlayerActionStatus,
    pub location: BlockPos,
    pub face: BlockFace,
    pub sequence: i32,
}

impl PlayerAction {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.status as i32);
        w.write_block_pos(self.location);
        w.write_u8(self.face as u8);
        w.write_varint(self.sequence);
        Ok(())
    }
}

impl ServerboundPacket for PlayerAction {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLAYER_ACTION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let status = PlayerActionStatus::try_from(reader.read_varint()?)?;
        let location = reader.read_block_pos()?;
        let face = BlockFace::try_from(reader.read_u8()?)?;
        let sequence = reader.read_varint()?;
        Ok(Self {
            status,
            location,
            face,
            sequence,
        })
    }
}

/// C2S `play/serverbound/minecraft:player_loaded`.
///
/// Sent by the client once the world loading screen closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayerLoaded;

impl PlayerLoaded {
    pub fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

impl ServerboundPacket for PlayerLoaded {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLAYER_LOADED;

    fn decode(_reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
}

/// C2S `play/serverbound/minecraft:chat_command` (unsigned command string, e.g. `"찾기 검"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCommand {
    pub command: String,
}

impl ChatCommand {
    pub const MAX_COMMAND_CHARS: usize = DEFAULT_MAX_STRING_CHARS;

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_string(&self.command, Self::MAX_COMMAND_CHARS)
    }
}

impl ServerboundPacket for ChatCommand {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHAT_COMMAND;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            command: reader.read_string(Self::MAX_COMMAND_CHARS)?,
        })
    }
}

/// C2S `play/serverbound/minecraft:resource_pack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayResourcePackResponse(pub ResourcePackResponse);

impl ServerboundPacket for PlayResourcePackResponse {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::RESOURCE_PACK;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(ResourcePackResponse::decode_body(reader)?))
    }
}

/// C2S `play/serverbound/minecraft:client_information`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayClientInformation(pub ClientInformation);

impl ServerboundPacket for PlayClientInformation {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CLIENT_INFORMATION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(ClientInformation::decode_body(reader)?))
    }
}

/// C2S `play/serverbound/minecraft:custom_click_action`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayCustomClickAction(pub CustomClickAction);

impl ServerboundPacket for PlayCustomClickAction {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CUSTOM_CLICK_ACTION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(CustomClickAction::decode_body(reader)?))
    }
}

/// Decoded Play C2S packet with graceful unknown-packet skip.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayServerbound {
    AcceptTeleportation(AcceptTeleportation),
    ChatCommand(ChatCommand),
    ChangeGameMode(ChangeGameModeC2S),
    ChunkBatchReceived(ChunkBatchReceived),
    ClientInformation(PlayClientInformation),
    CustomClickAction(PlayCustomClickAction),
    KeepAlive(PlayKeepAliveC2S),
    MovePlayerPos(MovePlayerPos),
    MovePlayerPosRot(MovePlayerPosRot),
    MovePlayerRot(MovePlayerRot),
    MovePlayerStatusOnly(MovePlayerStatusOnly),
    PingRequest(PingRequestC2S),
    PlayerAbilities(PlayerAbilitiesC2S),
    PlayerAction(PlayerAction),
    PlayerInput(PlayerInput),
    PlayerLoaded(PlayerLoaded),
    ResourcePack(PlayResourcePackResponse),
    UseItemOn(UseItemOn),
    Unknown { id: i32, payload: Bytes },
}

impl PlayServerbound {
    pub fn decode(packet_id: i32, payload: Bytes) -> ProtocolResult<Self> {
        let mut r = PacketReader::new(&payload);
        let decoded: ProtocolResult<Self> = match packet_id {
            AcceptTeleportation::PACKET_ID => {
                Ok(Self::AcceptTeleportation(AcceptTeleportation::decode(
                    &mut r,
                )?))
            }
            ChatCommand::PACKET_ID => {
                Ok(Self::ChatCommand(ChatCommand::decode(&mut r)?))
            }
            ChangeGameModeC2S::PACKET_ID => {
                Ok(Self::ChangeGameMode(ChangeGameModeC2S::decode(&mut r)?))
            }
            ChunkBatchReceived::PACKET_ID => {
                Ok(Self::ChunkBatchReceived(ChunkBatchReceived::decode(
                    &mut r,
                )?))
            }
            PlayClientInformation::PACKET_ID => {
                Ok(Self::ClientInformation(PlayClientInformation::decode(
                    &mut r,
                )?))
            }
            PlayCustomClickAction::PACKET_ID => {
                Ok(Self::CustomClickAction(PlayCustomClickAction::decode(
                    &mut r,
                )?))
            }
            PlayKeepAliveC2S::PACKET_ID => {
                Ok(Self::KeepAlive(PlayKeepAliveC2S::decode(&mut r)?))
            }
            MovePlayerPos::PACKET_ID => {
                Ok(Self::MovePlayerPos(MovePlayerPos::decode(&mut r)?))
            }
            MovePlayerPosRot::PACKET_ID => {
                Ok(Self::MovePlayerPosRot(MovePlayerPosRot::decode(&mut r)?))
            }
            MovePlayerRot::PACKET_ID => {
                Ok(Self::MovePlayerRot(MovePlayerRot::decode(&mut r)?))
            }
            MovePlayerStatusOnly::PACKET_ID => {
                Ok(Self::MovePlayerStatusOnly(MovePlayerStatusOnly::decode(
                    &mut r,
                )?))
            }
            PingRequestC2S::PACKET_ID => {
                Ok(Self::PingRequest(PingRequestC2S::decode(&mut r)?))
            }
            PlayerAbilitiesC2S::PACKET_ID => {
                let packet = PlayerAbilitiesC2S::decode(&mut r)?;
                // Only the client flying bit is authoritative as a request. Reject
                // reserved server ability flags before ingress or plugin callbacks.
                packet.validate_request()?;
                Ok(Self::PlayerAbilities(packet))
            }
            PlayerAction::PACKET_ID => {
                Ok(Self::PlayerAction(PlayerAction::decode(&mut r)?))
            }
            PlayerInput::PACKET_ID => {
                Ok(Self::PlayerInput(PlayerInput::decode(&mut r)?))
            }
            PlayerLoaded::PACKET_ID => {
                Ok(Self::PlayerLoaded(PlayerLoaded::decode(&mut r)?))
            }
            PlayResourcePackResponse::PACKET_ID => {
                Ok(Self::ResourcePack(PlayResourcePackResponse::decode(
                    &mut r,
                )?))
            }
            UseItemOn::PACKET_ID => {
                Ok(Self::UseItemOn(UseItemOn::decode(&mut r)?))
            }
            id => return Ok(Self::Unknown { id, payload }),
        };
        let decoded = decoded?;
        if !r.is_empty() {
            return Err(ProtocolError::TrailingBytes { packet_id, remaining: r.remaining() });
        }
        Ok(decoded)
    }
}

#[cfg(test)]
mod native_play_authority_codec_tests {
    use super::*;
    use crate::packets::multiplayer::GameMode;

    #[test]
    fn play_serverbound_authority_packets_exact_fields_and_rejection() {
        assert_eq!([ChangeGameModeC2S::PACKET_ID, PingRequestC2S::PACKET_ID,
            PlayerAbilitiesC2S::PACKET_ID], [5, 38, 40]);
        let mode = ChangeGameModeC2S { mode: GameMode::Creative };
        let ping = PingRequestC2S { time: -0x0102030405060708 };
        let ability = PlayerAbilitiesC2S::new(true);
        let mut body = BytesMut::new();
        mode.encode_body(&mut body).unwrap();
        assert_eq!(&body[..], &[1]);
        assert_eq!(PlayServerbound::decode(5, body.split().freeze()).unwrap(), PlayServerbound::ChangeGameMode(mode));
        ping.encode_body(&mut body).unwrap();
        assert_eq!(&body[..], &ping.time.to_be_bytes());
        assert_eq!(PlayServerbound::decode(38, body.split().freeze()).unwrap(), PlayServerbound::PingRequest(ping));
        ability.encode_body(&mut body).unwrap();
        assert_eq!(&body[..], &[2]);
        assert_eq!(PlayServerbound::decode(40, body.split().freeze()).unwrap(), PlayServerbound::PlayerAbilities(ability));

        for (id, bad) in [
            (5, &[4][..]), (5, &[1, 0][..]),
            (38, &[0; 7][..]), (38, &[0; 9][..]),
            (40, &[0x04][..]), (40, &[0x02, 0][..]),
        ] {
            assert!(PlayServerbound::decode(id, Bytes::copy_from_slice(bad)).is_err(), "id {id}, body {bad:?}");
        }
    }
}
