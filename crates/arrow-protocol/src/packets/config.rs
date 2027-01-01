//! Configuration phase packets (`ProtocolState::Configuration`).

#![forbid(unsafe_code)]

use bytes::{Bytes, BytesMut};
use uuid::Uuid;

use crate::generated::packet_ids::configuration;
use crate::nbt::{NbtCompound, NbtTag};
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter,
    ProtocolError, ProtocolResult,
};

/// All 32 registries synchronized by Minecraft 26.3 during the Configuration phase
/// (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`).
///
/// When `minecraft:core` (`26.3`) is negotiated via `select_known_packs`, vanilla
/// entries in these registries may be sent with `data: None` so the client loads
/// them from its bundled datapack.
pub const SYNCHRONIZED_REGISTRIES_26_3: &[&str] = &[
    "minecraft:worldgen/biome",
    "minecraft:chat_type",
    "minecraft:trim_pattern",
    "minecraft:trim_material",
    "minecraft:wolf_variant",
    "minecraft:wolf_sound_variant",
    "minecraft:pig_variant",
    "minecraft:pig_sound_variant",
    "minecraft:frog_variant",
    "minecraft:cat_variant",
    "minecraft:cat_sound_variant",
    "minecraft:cow_sound_variant",
    "minecraft:cow_variant",
    "minecraft:chicken_sound_variant",
    "minecraft:chicken_variant",
    "minecraft:zombie_nautilus_variant",
    "minecraft:painting_variant",
    "minecraft:sulfur_cube_archetype",
    "minecraft:dimension_type",
    "minecraft:damage_type",
    "minecraft:banner_pattern",
    "minecraft:enchantment",
    "minecraft:jukebox_song",
    "minecraft:instrument",
    "minecraft:test_environment",
    "minecraft:test_instance",
    "minecraft:dialog",
    "minecraft:world_clock",
    "minecraft:timeline",
    "minecraft:decorated_pot_pattern",
    "minecraft:block_transformer",
    "minecraft:worldgen/block_state_provider",
];

/// Known datapack descriptor exchanged via `select_known_packs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPack {
    pub namespace: String,
    pub id: String,
    pub version: String,
}

impl KnownPack {
    pub fn minecraft_core_26_3() -> Self {
        Self {
            namespace: "minecraft".to_string(),
            id: "core".to_string(),
            version: crate::state::MINECRAFT_VERSION.to_string(),
        }
    }

    fn encode(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_string(&self.namespace, DEFAULT_MAX_STRING_CHARS)?;
        w.write_string(&self.id, DEFAULT_MAX_STRING_CHARS)?;
        w.write_string(&self.version, DEFAULT_MAX_STRING_CHARS)?;
        Ok(())
    }

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            namespace: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
            id: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
            version: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
        })
    }
}

/// S2C `configuration/clientbound/minecraft:select_known_packs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectKnownPacksS2C {
    pub packs: Vec<KnownPack>,
}

impl ClientboundPacket for SelectKnownPacksS2C {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::SELECT_KNOWN_PACKS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.packs.len() as i32);
        for pack in &self.packs {
            pack.encode(&mut w)?;
        }
        Ok(())
    }
}

/// C2S `configuration/serverbound/minecraft:select_known_packs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectKnownPacksC2S {
    pub packs: Vec<KnownPack>,
}

impl SelectKnownPacksC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.packs.len() as i32);
        for pack in &self.packs {
            pack.encode(&mut w)?;
        }
        Ok(())
    }
}

impl ServerboundPacket for SelectKnownPacksC2S {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::SELECT_KNOWN_PACKS;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let packs = reader.read_vec(64, KnownPack::decode)?;
        Ok(Self { packs })
    }
}

/// A single entry inside `RegistryData`.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryEntry {
    pub id: Identifier,
    /// Optional Network NBT compound (omitted when matched by client's known pack).
    pub data: Option<NbtTag>,
}

/// Temperature modifier for Minecraft 26.3 `Biome$ClimateSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BiomeTemperatureModifier {
    #[default]
    None,
    Frozen,
}

impl BiomeTemperatureModifier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Frozen => "frozen",
        }
    }
}

/// Grass color modifier for Minecraft 26.3 `BiomeSpecialEffects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrassColorModifier {
    #[default]
    None,
    DarkForest,
    Swamp,
}

impl GrassColorModifier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DarkForest => "dark_forest",
            Self::Swamp => "swamp",
        }
    }
}

/// Visual & climate definition for a custom Minecraft 26.3 biome serialized into
/// `RegistryData` (`minecraft:worldgen/biome`).
///
/// Verified against Minecraft 26.3 `Biome.NETWORK_CODEC`, `Biome$ClimateSettings`,
/// `BiomeSpecialEffects`, and `EnvironmentAttributes` (`EnvironmentAttributeMap.NETWORK_CODEC`):
/// - Climate fields (top-level): `has_precipitation` (`Byte`), `temperature` (`Float`),
///   `downfall` (`Float`), optional `temperature_modifier` (`"frozen"`).
/// - `effects` (`BiomeSpecialEffects.CODEC`): required `water_color` (`"#rrggbb"`), optional
///   `grass_color` / `foliage_color` / `dry_foliage_color` (`"#rrggbb"`), optional
///   `grass_color_modifier` (`"dark_forest"` | `"swamp"`).
/// - `attributes` (`EnvironmentAttributeMap.NETWORK_CODEC`):
///   - `"minecraft:visual/sky_color"`: `"#rrggbb"` (`AttributeTypes.RGB_COLOR`)
///   - `"minecraft:visual/fog_color"`: `"#rrggbb"` (`AttributeTypes.RGB_COLOR`)
///   - `"minecraft:visual/water_fog_color"`: `"#rrggbb"` (`AttributeTypes.RGB_COLOR`)
///   - `"minecraft:visual/cloud_color"`: `"#aarrggbb"` (`AttributeTypes.ARGB_COLOR`; non-zero
///     24-bit `0x00RRGGBB` values automatically default alpha to `0xFF`, `0xAARRGGBB` preserves
///     explicit alpha, and `0x00000000` encodes transparent clouds).
#[derive(Debug, Clone, PartialEq)]
pub struct BiomeVisuals {
    pub has_precipitation: bool,
    pub temperature: f32,
    pub downfall: f32,
    pub temperature_modifier: BiomeTemperatureModifier,
    /// 24-bit RGB (`0xRRGGBB`) sky color (`minecraft:visual/sky_color`).
    pub sky_color: u32,
    /// 24-bit RGB (`0xRRGGBB`) fog color (`minecraft:visual/fog_color`).
    pub fog_color: u32,
    /// 24-bit RGB (`0xRRGGBB`) water surface tint (`effects.water_color`).
    pub water_color: u32,
    /// 24-bit RGB (`0xRRGGBB`) underwater fog color (`minecraft:visual/water_fog_color`).
    pub water_fog_color: u32,
    /// Optional ARGB (`0xAARRGGBB`) or 24-bit RGB (`0x00RRGGBB`, auto-alpha `0xFF`) cloud color.
    pub cloud_color: Option<u32>,
    /// Optional 24-bit RGB (`0xRRGGBB`) grass tint override (`effects.grass_color`).
    pub grass_color: Option<u32>,
    /// Optional 24-bit RGB (`0xRRGGBB`) foliage tint override (`effects.foliage_color`).
    pub foliage_color: Option<u32>,
    /// Optional 24-bit RGB (`0xRRGGBB`) dry foliage tint override (`effects.dry_foliage_color`).
    pub dry_foliage_color: Option<u32>,
    pub grass_color_modifier: GrassColorModifier,
}

/// Alias matching the Stage 2 biome NBT builder name (`BiomeVisuals`).
pub type CustomBiomeNbt = BiomeVisuals;

impl Default for BiomeVisuals {
    fn default() -> Self {
        Self {
            has_precipitation: true,
            temperature: 0.8,
            downfall: 0.4,
            temperature_modifier: BiomeTemperatureModifier::None,
            sky_color: 0x78A7FF,
            fog_color: 0xC0D8FF,
            water_color: 0x3F76E4,
            water_fog_color: 0x050533,
            cloud_color: None,
            grass_color: None,
            foliage_color: None,
            dry_foliage_color: None,
            grass_color_modifier: GrassColorModifier::None,
        }
    }
}

impl BiomeVisuals {
    #[inline]
    fn format_rgb24(rgb: u32) -> String {
        format!("#{:06x}", rgb & 0x00FF_FFFF)
    }

    #[inline]
    fn format_argb32(color: u32) -> String {
        let argb = if (color & 0xFF00_0000) == 0 && color != 0 {
            0xFF00_0000 | color
        } else {
            color
        };
        format!("#{argb:08x}")
    }

    /// Encodes this biome definition into a Minecraft 26.3 `Biome.NETWORK_CODEC` [`NbtCompound`].
    #[must_use]
    pub fn to_compound(&self) -> NbtCompound {
        let mut effects = NbtCompound::new().with(
            "water_color",
            NbtTag::String(Self::format_rgb24(self.water_color)),
        );
        if let Some(grass) = self.grass_color {
            effects.insert("grass_color", NbtTag::String(Self::format_rgb24(grass)));
        }
        if let Some(foliage) = self.foliage_color {
            effects.insert("foliage_color", NbtTag::String(Self::format_rgb24(foliage)));
        }
        if let Some(dry) = self.dry_foliage_color {
            effects.insert("dry_foliage_color", NbtTag::String(Self::format_rgb24(dry)));
        }
        if self.grass_color_modifier != GrassColorModifier::None {
            effects.insert(
                "grass_color_modifier",
                NbtTag::String(self.grass_color_modifier.as_str().to_string()),
            );
        }

        let mut attributes = NbtCompound::new()
            .with(
                "minecraft:visual/sky_color",
                NbtTag::String(Self::format_rgb24(self.sky_color)),
            )
            .with(
                "minecraft:visual/fog_color",
                NbtTag::String(Self::format_rgb24(self.fog_color)),
            )
            .with(
                "minecraft:visual/water_fog_color",
                NbtTag::String(Self::format_rgb24(self.water_fog_color)),
            );
        if let Some(cloud) = self.cloud_color {
            attributes.insert(
                "minecraft:visual/cloud_color",
                NbtTag::String(Self::format_argb32(cloud)),
            );
        }

        let mut root = NbtCompound::new()
            .with("has_precipitation", NbtTag::bool(self.has_precipitation))
            .with("temperature", NbtTag::Float(self.temperature))
            .with("downfall", NbtTag::Float(self.downfall))
            .with("effects", NbtTag::Compound(effects))
            .with("attributes", NbtTag::Compound(attributes));

        if self.temperature_modifier != BiomeTemperatureModifier::None {
            root.insert(
                "temperature_modifier",
                NbtTag::String(self.temperature_modifier.as_str().to_string()),
            );
        }

        root
    }

    /// Encodes this biome definition as an [`NbtTag::Compound`] ready for `RegistryEntry.data`.
    #[must_use]
    pub fn to_nbt(&self) -> NbtTag {
        NbtTag::Compound(self.to_compound())
    }

    /// Builds a complete [`RegistryEntry`] for `minecraft:worldgen/biome` with `data: Some(...)`.
    #[must_use]
    pub fn to_registry_entry(&self, id: Identifier) -> RegistryEntry {
        RegistryEntry {
            id,
            data: Some(self.to_nbt()),
        }
    }
}

/// S2C `configuration/clientbound/minecraft:registry_data`.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryData {
    pub registry_id: Identifier,
    pub entries: Vec<RegistryEntry>,
}

impl ClientboundPacket for RegistryData {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::REGISTRY_DATA;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_identifier(&self.registry_id)?;
        w.write_varint(self.entries.len() as i32);
        for entry in &self.entries {
            w.write_identifier(&entry.id)?;
            match &entry.data {
                Some(nbt) => {
                    w.write_bool(true);
                    nbt.encode_network(w.inner_mut())?;
                }
                None => w.write_bool(false),
            }
        }
        Ok(())
    }
}

/// A single named tag and its VarInt registry entry IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEntry {
    pub name: Identifier,
    pub entries: Vec<i32>,
}

/// Tag collection for a single registry inside `UpdateTags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryTags {
    pub registry_id: Identifier,
    pub tags: Vec<TagEntry>,
}

/// S2C `configuration/clientbound/minecraft:update_tags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateTags {
    pub registries: Vec<RegistryTags>,
}

impl ClientboundPacket for UpdateTags {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::UPDATE_TAGS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.registries.len() as i32);
        for reg in &self.registries {
            w.write_identifier(&reg.registry_id)?;
            w.write_varint(reg.tags.len() as i32);
            for tag in &reg.tags {
                w.write_identifier(&tag.name)?;
                w.write_varint(tag.entries.len() as i32);
                for &id in &tag.entries {
                    w.write_varint(id);
                }
            }
        }
        Ok(())
    }
}

/// S2C `configuration/clientbound/minecraft:update_enabled_features`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateEnabledFeatures {
    pub features: Vec<Identifier>,
}

impl ClientboundPacket for UpdateEnabledFeatures {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::UPDATE_ENABLED_FEATURES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.features.len() as i32);
        for feat in &self.features {
            w.write_identifier(feat)?;
        }
        Ok(())
    }
}

/// S2C `configuration/clientbound/minecraft:resource_pack_push`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePackPush {
    pub uuid: Uuid,
    pub url: String,
    pub hash: String,
    pub forced: bool,
    pub prompt_message: Option<NbtTag>,
}

impl ResourcePackPush {
    pub const MAX_HASH_CHARS: usize = 40;

    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let uuid = reader.read_uuid()?;
        let url = reader.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let hash = reader.read_string(Self::MAX_HASH_CHARS)?;
        let forced = reader.read_bool()?;
        let prompt_message = if reader.read_bool()? {
            Some(NbtTag::decode_network(reader)?)
        } else {
            None
        };
        if !reader.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id: configuration::clientbound::RESOURCE_PACK_PUSH,
                remaining: reader.remaining(),
            });
        }
        Ok(Self {
            uuid,
            url,
            hash,
            forced,
            prompt_message,
        })
    }

    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        let mut w = PacketWriter::new(&mut body);
        w.write_uuid(&self.uuid);
        w.write_string(&self.url, DEFAULT_MAX_STRING_CHARS)?;
        w.write_string(&self.hash, Self::MAX_HASH_CHARS)?;
        w.write_bool(self.forced);
        match &self.prompt_message {
            Some(prompt) => {
                w.write_bool(true);
                prompt.encode_network(w.inner_mut())?;
            }
            None => w.write_bool(false),
        }
        buf.extend_from_slice(&body);
        Ok(())
    }
}

impl ClientboundPacket for ResourcePackPush {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::RESOURCE_PACK_PUSH;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(buf)
    }
}

/// Client response status for `resource_pack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ResourcePackStatus {
    SuccessfullyLoaded = 0,
    Declined = 1,
    FailedDownload = 2,
    Accepted = 3,
    Downloaded = 4,
    InvalidUrl = 5,
    FailedReload = 6,
    Discarded = 7,
}

impl TryFrom<i32> for ResourcePackStatus {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::SuccessfullyLoaded),
            1 => Ok(Self::Declined),
            2 => Ok(Self::FailedDownload),
            3 => Ok(Self::Accepted),
            4 => Ok(Self::Downloaded),
            5 => Ok(Self::InvalidUrl),
            6 => Ok(Self::FailedReload),
            7 => Ok(Self::Discarded),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "ResourcePackStatus",
                value: other,
            }),
        }
    }
}

/// C2S `configuration/serverbound/minecraft:resource_pack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourcePackResponse {
    pub uuid: Uuid,
    pub status: ResourcePackStatus,
}

impl ResourcePackResponse {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_uuid(&self.uuid);
        w.write_varint(self.status as i32);
        Ok(())
    }

    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let uuid = reader.read_uuid()?;
        let status = ResourcePackStatus::try_from(reader.read_varint()?)?;
        Ok(Self { uuid, status })
    }
}

impl ServerboundPacket for ResourcePackResponse {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::RESOURCE_PACK;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(reader)
    }
}

/// S2C `configuration/clientbound/minecraft:finish_configuration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FinishConfiguration;

impl ClientboundPacket for FinishConfiguration {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::FINISH_CONFIGURATION;

    fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

/// C2S `configuration/serverbound/minecraft:finish_configuration` (Configuration Acknowledged).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigurationAcknowledged;

impl ConfigurationAcknowledged {
    pub fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

impl ServerboundPacket for ConfigurationAcknowledged {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::FINISH_CONFIGURATION;

    fn decode(_reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self)
    }
}

/// S2C `configuration/clientbound/minecraft:keep_alive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigKeepAliveS2C {
    pub id: i64,
}

impl ClientboundPacket for ConfigKeepAliveS2C {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::KEEP_ALIVE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_i64(self.id);
        Ok(())
    }
}

/// C2S `configuration/serverbound/minecraft:keep_alive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigKeepAliveC2S {
    pub id: i64,
}

impl ServerboundPacket for ConfigKeepAliveC2S {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::KEEP_ALIVE;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            id: reader.read_i64()?,
        })
    }
}

/// S2C `configuration/clientbound/minecraft:disconnect`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigDisconnect {
    pub reason: NbtTag,
}

impl ClientboundPacket for ConfigDisconnect {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::DISCONNECT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.reason.encode_network(buf)
    }
}

/// C2S `configuration/serverbound/minecraft:client_information`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInformation {
    pub locale: String,
    pub view_distance: i8,
    pub chat_mode: i32,
    pub chat_colors: bool,
    pub displayed_skin_parts: u8,
    pub main_hand: i32,
    pub enable_text_filtering: bool,
    pub allow_server_listings: bool,
    pub particle_status: i32,
}

impl ClientInformation {
    /// Legacy compatibility decoder (older callers may omit particle status).
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_fields(reader, false)
    }

    /// Protocol 777 native ingress always includes the ParticleStatus codec.
    pub fn decode_777(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_fields(reader, true)
    }

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_string(&self.locale, 16)?;
        w.write_i8(self.view_distance);
        w.write_varint(self.chat_mode);
        w.write_bool(self.chat_colors);
        w.write_u8(self.displayed_skin_parts);
        w.write_varint(self.main_hand);
        w.write_bool(self.enable_text_filtering);
        w.write_bool(self.allow_server_listings);
        w.write_varint(self.particle_status);
        Ok(())
    }

    fn decode_fields(
        reader: &mut PacketReader<'_>,
        require_particle_status: bool,
    ) -> ProtocolResult<Self> {
        let locale = reader.read_string(16)?;
        let view_distance = reader.read_i8()?;
        let chat_mode = reader.read_varint()?;
        let chat_colors = reader.read_bool()?;
        let displayed_skin_parts = reader.read_u8()?;
        let main_hand = reader.read_varint()?;
        let enable_text_filtering = reader.read_bool()?;
        let allow_server_listings = reader.read_bool()?;
        let particle_status = if require_particle_status || reader.remaining() > 0 {
            reader.read_varint()?
        } else {
            0
        };
        // Actual 26.3 Java <clinit>: ChatVisiblity and ParticleStatus use
        // ByIdMap.WRAP/positiveModulo over 3 IDs; HumanoidArm uses ZERO over
        // LEFT=0, RIGHT=1. Preserve legacy inspection's raw integers, but
        // give native protocol-777 consumers the actual resolved values.
        let (chat_mode, main_hand, particle_status) = if require_particle_status {
            (
                chat_mode.rem_euclid(3),
                if (0..=1).contains(&main_hand) {
                    main_hand
                } else {
                    0
                },
                particle_status.rem_euclid(3),
            )
        } else {
            (chat_mode, main_hand, particle_status)
        };
        Ok(Self {
            locale,
            view_distance,
            chat_mode,
            chat_colors,
            displayed_skin_parts,
            main_hand,
            enable_text_filtering,
            allow_server_listings,
            particle_status,
        })
    }
}

impl ServerboundPacket for ClientInformation {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::CLIENT_INFORMATION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(reader)
    }
}

/// C2S `minecraft:custom_click_action` (shared wire layout for Configuration and Play).
///
/// Sent by the 26.3 client when clicking a chat component or dialog with
/// `click_event: { action: "custom", id: "<namespace:path>", payload?: <nbt> }`.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomClickAction {
    pub id: Identifier,
    pub payload: Option<NbtTag>,
}

impl CustomClickAction {
    pub const MAX_PAYLOAD_BYTES: usize = 65_536;

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut nbt_buf = BytesMut::new();
        NbtTag::encode_optional_network(self.payload.as_ref(), &mut nbt_buf)?;
        if nbt_buf.len() > Self::MAX_PAYLOAD_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: nbt_buf.len(),
                max: Self::MAX_PAYLOAD_BYTES,
            });
        }
        let mut body = BytesMut::new();
        let mut w = PacketWriter::new(&mut body);
        w.write_identifier(&self.id)?;
        w.write_prefixed_bytes(&nbt_buf)?;
        buf.extend_from_slice(&body);
        Ok(())
    }

    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = reader.read_identifier()?;
        let nbt_bytes = reader.read_prefixed_bytes(Self::MAX_PAYLOAD_BYTES)?;
        let mut nbt_reader = PacketReader::new(nbt_bytes);
        let payload = NbtTag::decode_optional_network(&mut nbt_reader)?;
        if !nbt_reader.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id: configuration::serverbound::CUSTOM_CLICK_ACTION,
                remaining: nbt_reader.remaining(),
            });
        }
        Ok(Self { id, payload })
    }
}

impl ServerboundPacket for CustomClickAction {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::serverbound::CUSTOM_CLICK_ACTION;

    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_body(reader)
    }
}

/// Decoded Configuration C2S packet with graceful unknown-packet skip.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigServerbound {
    ClientInformation(ClientInformation),
    SelectKnownPacks(SelectKnownPacksC2S),
    ResourcePack(ResourcePackResponse),
    KeepAlive(ConfigKeepAliveC2S),
    ConfigurationAcknowledged(ConfigurationAcknowledged),
    CustomClickAction(CustomClickAction),
    Unknown { id: i32, payload: Bytes },
}

impl ConfigServerbound {
    pub fn decode(packet_id: i32, payload: Bytes) -> ProtocolResult<Self> {
        if payload.len() > DEFAULT_MAX_ARRAY_LEN {
            return Err(ProtocolError::LengthExceedsLimit {
                len: payload.len(),
                max: DEFAULT_MAX_ARRAY_LEN,
            });
        }
        let mut r = PacketReader::new(&payload);
        let decoded: ProtocolResult<Self> = match packet_id {
            ClientInformation::PACKET_ID => {
                Ok(Self::ClientInformation(ClientInformation::decode(&mut r)?))
            }
            SelectKnownPacksC2S::PACKET_ID => {
                Ok(Self::SelectKnownPacks(SelectKnownPacksC2S::decode(&mut r)?))
            }
            ResourcePackResponse::PACKET_ID => {
                Ok(Self::ResourcePack(ResourcePackResponse::decode(&mut r)?))
            }
            ConfigKeepAliveC2S::PACKET_ID => {
                Ok(Self::KeepAlive(ConfigKeepAliveC2S::decode(&mut r)?))
            }
            ConfigurationAcknowledged::PACKET_ID => Ok(Self::ConfigurationAcknowledged(
                ConfigurationAcknowledged::decode(&mut r)?,
            )),
            CustomClickAction::PACKET_ID => {
                Ok(Self::CustomClickAction(CustomClickAction::decode(&mut r)?))
            }
            id => return Ok(Self::Unknown { id, payload }),
        };
        let decoded = decoded?;
        if !r.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id,
                remaining: r.remaining(),
            });
        }
        Ok(decoded)
    }
}

#[cfg(test)]
mod login_config_777_tests {
    use super::*;
    use crate::packet_catalog_phase::phase_wire_matrix_report;

    #[test]
    fn configuration_packet_ids_and_roundtrip() {
        assert_eq!(crate::state::PROTOCOL_VERSION, 777);
        let report_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../generated/reports/packets.json");
        let official: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(report_path).expect("pinned official packet report"),
        )
        .unwrap();
        let phase = &official["configuration"];
        assert_eq!(phase["clientbound"].as_object().unwrap().len(), 21);
        assert_eq!(phase["serverbound"].as_object().unwrap().len(), 10);
        let audit = phase_wire_matrix_report().expect("existing real body/frame witness matrix");
        let cases: Vec<_> = audit
            .cases
            .iter()
            .filter(|c| c.packet.state == ProtocolState::Configuration)
            .collect();
        assert_eq!(cases.len(), 31);
        for c in cases {
            assert_eq!(
                phase[c.packet.direction][c.packet.name]["protocol_id"].as_i64(),
                Some(i64::from(c.packet.id)),
                "{}",
                c.packet.name
            );
            assert!(c.checks.body_samples > 0, "{}", c.packet.name);
            assert!(
                c.checks.frame_roundtrips >= 3 * c.checks.body_samples,
                "{}",
                c.packet.name
            );
            assert_eq!(
                c.checks.frame_roundtrips, c.checks.incomplete_frame_holds,
                "{}",
                c.packet.name
            );
            println!(
                "{} {} {} {:?} {:?}",
                c.packet.direction, c.packet.id, c.packet.name, c.coverage, c.checks
            );
        }

        let info = ClientInformation {
            locale: "ko_kr".into(),
            view_distance: 12,
            chat_mode: 1,
            chat_colors: true,
            displayed_skin_parts: 0x7f,
            main_hand: 1,
            enable_text_filtering: false,
            allow_server_listings: true,
            particle_status: 2,
        };
        let mut wire = BytesMut::new();
        info.encode(&mut wire).unwrap();
        let mut r = PacketReader::new(&wire);
        assert_eq!(ClientInformation::decode_777(&mut r).unwrap(), info);
        assert!(r.is_empty());
        assert!(
            ClientInformation::decode_777(&mut PacketReader::new(&wire[..wire.len() - 1])).is_err(),
            "26.3 requires ParticleStatus, even though the legacy inspection decoder tolerates omission"
        );
    }
}
