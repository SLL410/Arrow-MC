//! Extended Minecraft 26.3 Play packets and Entity Synched Data builders
//! verified against Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
//!
//! Verified via `javap -c` against `server-26.3.jar` and `reports/{packets,registries}.json`:
//! - `ClientboundTabListPacket` (125): `Component header`, `Component footer`.
//! - `ClientboundSetPlayerTeamPacket` (111) + `Parameters.STREAM_CODEC`:
//!   `displayName`, `playerPrefix`, `playerSuffix`, `nameTagVisibility (VarInt 0..=3)`,
//!   `collisionRule (VarInt 0..=3)`, `color (Optional<TeamColor 0..=15>)`, `options (u8)`!
//! - `ClientboundInitializeBorderPacket` (44), `SetBorderSize` (92), `SetBorderCenter` (90).
//! - `ClientboundTransferPacket` (132): `host (String)`, `port (VarInt)`.
//! - `ClientboundUpdateAdvancementsPacket` (133): `reset (bool)`,
//!   `List<PositionedAdvancement(AdvancementHolder, x: f32, y: f32)>`, `Set<Identifier> removed`,
//!   `Map<Identifier, AdvancementProgress>`, `showAdvancements (bool)`.
//!   `DisplayInfo`: `title`, `description`, `icon (ItemStackTemplate)`, `type`, `flags (i32)`,
//!   optional `background (Identifier)` (NO `x`/`y` inside `DisplayInfo`!).
//! - `ClientboundSectionBlocksUpdatePacket` (86) and `ClientboundBlockDestructionPacket` (5).
//! - `EntityDataSerializers` (exact 26.3 IDs: `POSE = 20`, `VECTOR3 = 39`, `QUATERNION = 40`,
//!   `RESOLVABLE_PROFILE = 41`, `HUMANOID_ARM = 42`, `DYE_COLOR = 43`).
//! - `EntityDataAccessor` indices traced through every superclass chain in `server-26.3.jar`:
//!   `Mannequin`, `Player`, `Interaction`, `ItemEntity`, `Snowball`, `EnderDragon`,
//!   `Shulker`, `Creaking`, `AreaEffectCloud`, `ArmorStand`, `Slime`, `MagmaCube`, `AgeableMob`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use bytes::{BufMut, BytesMut};

use crate::generated::packet_ids::play;
use crate::generated::registries::entity_type;
use crate::nbt::NbtTag;
use crate::packets::ClientboundPacket;
use crate::packets::inventory::{ItemStack, ItemStackTemplate, ResolvableProfile};
use crate::state::ProtocolState;
use crate::types::{
    BlockPos, DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, PacketReader, ProtocolError,
    ProtocolResult, read_varint, read_varlong, write_varint, write_varlong,
};

pub const TAB_LIST_ID: i32 = play::clientbound::TAB_LIST;
pub const SET_PLAYER_TEAM_ID: i32 = play::clientbound::SET_PLAYER_TEAM;
pub const INITIALIZE_BORDER_ID: i32 = play::clientbound::INITIALIZE_BORDER;
pub const SET_BORDER_SIZE_ID: i32 = play::clientbound::SET_BORDER_SIZE;
pub const SET_BORDER_CENTER_ID: i32 = play::clientbound::SET_BORDER_CENTER;
pub const TRANSFER_ID: i32 = play::clientbound::TRANSFER;
pub const UPDATE_ADVANCEMENTS_ID: i32 = play::clientbound::UPDATE_ADVANCEMENTS;
pub const SECTION_BLOCKS_UPDATE_ID: i32 = play::clientbound::SECTION_BLOCKS_UPDATE;
pub const BLOCK_DESTRUCTION_ID: i32 = play::clientbound::BLOCK_DESTRUCTION;
pub const SET_ENTITY_DATA_ID: i32 = play::clientbound::SET_ENTITY_DATA;

/// Verified Minecraft 26.3 `minecraft:entity_type` protocol registry IDs.
pub mod entity_id {
    use super::entity_type;

    pub const AREA_EFFECT_CLOUD: i32 = entity_type::AREA_EFFECT_CLOUD;
    pub const ARMOR_STAND: i32 = entity_type::ARMOR_STAND;
    pub const CREAKING: i32 = entity_type::CREAKING;
    pub const ENDER_DRAGON: i32 = entity_type::ENDER_DRAGON;
    pub const INTERACTION: i32 = entity_type::INTERACTION;
    pub const ITEM: i32 = entity_type::ITEM;
    pub const MAGMA_CUBE: i32 = entity_type::MAGMA_CUBE;
    pub const MANNEQUIN: i32 = entity_type::MANNEQUIN;
    pub const PLAYER: i32 = entity_type::PLAYER;
    pub const SHULKER: i32 = entity_type::SHULKER;
    pub const SLIME: i32 = entity_type::SLIME;
    pub const SNOWBALL: i32 = entity_type::SNOWBALL;
}

fn invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> ProtocolResult<&'a [u8]> {
    if input.len() < n {
        return Err(ProtocolError::UnexpectedEof {
            needed: n,
            remaining: input.len(),
        });
    }
    let (a, b) = input.split_at(n);
    *input = b;
    Ok(a)
}

fn fixed<const N: usize>(input: &mut &[u8]) -> ProtocolResult<[u8; N]> {
    Ok(take(input, N)?.try_into().expect("fixed length checked"))
}

fn byte(input: &mut &[u8]) -> ProtocolResult<u8> {
    Ok(take(input, 1)?[0])
}

fn boolean(input: &mut &[u8]) -> ProtocolResult<bool> {
    match byte(input)? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(invalid("Boolean", i32::from(v))),
    }
}

fn put_bool(out: &mut BytesMut, v: bool) {
    out.put_u8(u8::from(v));
}

fn i32_be(input: &mut &[u8]) -> ProtocolResult<i32> {
    Ok(i32::from_be_bytes(fixed(input)?))
}

fn i64_be(input: &mut &[u8]) -> ProtocolResult<i64> {
    Ok(i64::from_be_bytes(fixed(input)?))
}

fn f32_be(input: &mut &[u8]) -> ProtocolResult<f32> {
    Ok(f32::from_be_bytes(fixed(input)?))
}

fn f64_be(input: &mut &[u8]) -> ProtocolResult<f64> {
    Ok(f64::from_be_bytes(fixed(input)?))
}

fn read_count(input: &mut &[u8], max: usize) -> ProtocolResult<usize> {
    let n = read_varint(input)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let len = n as usize;
    if len > max {
        return Err(ProtocolError::LengthExceedsLimit { len, max });
    }
    Ok(len)
}

fn write_count(out: &mut BytesMut, len: usize, max: usize) -> ProtocolResult<()> {
    let max = max.min(i32::MAX as usize);
    if len > max {
        return Err(ProtocolError::LengthExceedsLimit { len, max });
    }
    write_varint(len as i32, out);
    Ok(())
}

fn check_string(s: &str, max_chars: usize) -> ProtocolResult<()> {
    let max_bytes = max_chars.saturating_mul(3);
    if s.len() > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: max_bytes,
            max_chars,
        });
    }
    let chars = s.encode_utf16().count();
    if chars > max_chars {
        return Err(ProtocolError::StringTooLong {
            len: chars,
            max: max_chars,
            max_chars,
        });
    }
    Ok(())
}

fn put_string(out: &mut BytesMut, s: &str, max_chars: usize) -> ProtocolResult<()> {
    check_string(s, max_chars)?;
    write_count(out, s.len(), max_chars.saturating_mul(3))?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn string(input: &mut &[u8], max_chars: usize) -> ProtocolResult<String> {
    let n = read_count(input, max_chars.saturating_mul(3))?;
    let s = std::str::from_utf8(take(input, n)?)?;
    check_string(s, max_chars)?;
    Ok(s.to_owned())
}

fn valid_identifier(s: &str) -> bool {
    let (ns, p) = s.split_once(':').unwrap_or(("minecraft", s));
    let base = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b);
    !ns.is_empty()
        && !p.is_empty()
        && ns.bytes().all(base)
        && p.bytes().all(|b| base(b) || b == b'/')
}

fn put_identifier(out: &mut BytesMut, s: &str) -> ProtocolResult<()> {
    if !valid_identifier(s) {
        return Err(ProtocolError::InvalidIdentifier(s.to_owned()));
    }
    put_string(out, s, DEFAULT_MAX_STRING_CHARS)
}

fn identifier(input: &mut &[u8]) -> ProtocolResult<String> {
    let s = string(input, DEFAULT_MAX_STRING_CHARS)?;
    if !valid_identifier(&s) {
        return Err(ProtocolError::InvalidIdentifier(s));
    }
    Ok(if s.contains(':') {
        s
    } else {
        format!("minecraft:{s}")
    })
}

fn canonical_identifier(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

fn atomic(
    out: &mut BytesMut,
    encode: impl FnOnce(&mut BytesMut) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    encode(&mut tmp)?;
    out.extend_from_slice(&tmp);
    Ok(())
}

fn exact<T>(
    packet_id: i32,
    payload: &[u8],
    decode: impl FnOnce(&mut &[u8]) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    let mut input = payload;
    let value = decode(&mut input)?;
    if !input.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: input.len(),
        });
    }
    Ok(value)
}

fn put_strings(out: &mut BytesMut, entries: &[String]) -> ProtocolResult<()> {
    write_count(out, entries.len(), DEFAULT_MAX_ARRAY_LEN)?;
    for s in entries {
        put_string(out, s, DEFAULT_MAX_STRING_CHARS)?;
    }
    Ok(())
}

fn strings(input: &mut &[u8]) -> ProtocolResult<Vec<String>> {
    let n = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
    let mut entries = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        entries.push(string(input, DEFAULT_MAX_STRING_CHARS)?);
    }
    Ok(entries)
}

/// Nested wire codec seam for Text (`NbtTag`), Slot (`ItemStack`), Icon (`ItemStackTemplate`),
/// and Profile (`ResolvableProfile`). Use [`ArrowWire26_3`] for production 26.3 encoding.
pub trait NestedWire {
    type Text;
    type Slot;
    type Icon;
    type Profile;

    fn put_text(&self, out: &mut BytesMut, value: &Self::Text) -> ProtocolResult<()>;
    fn text(&self, input: &mut &[u8]) -> ProtocolResult<Self::Text>;
    fn put_slot(&self, out: &mut BytesMut, value: &Self::Slot) -> ProtocolResult<()>;
    fn slot(&self, input: &mut &[u8]) -> ProtocolResult<Self::Slot>;
    fn put_icon(&self, out: &mut BytesMut, value: &Self::Icon) -> ProtocolResult<()>;
    fn icon(&self, input: &mut &[u8]) -> ProtocolResult<Self::Icon>;
    fn put_profile(&self, out: &mut BytesMut, value: &Self::Profile) -> ProtocolResult<()>;
    fn profile(&self, input: &mut &[u8]) -> ProtocolResult<Self::Profile>;
}

/// Canonical Minecraft 26.3 (Protocol 777) nested wire adapter backed by `arrow-protocol`'s
/// `NbtTag` (anonymous Network NBT), `ItemStack`, `ItemStackTemplate`, and `ResolvableProfile`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArrowWire26_3;

impl NestedWire for ArrowWire26_3 {
    type Text = NbtTag;
    type Slot = ItemStack;
    type Icon = ItemStackTemplate;
    type Profile = ResolvableProfile;

    fn put_text(&self, out: &mut BytesMut, value: &NbtTag) -> ProtocolResult<()> {
        value.encode_network(out)
    }

    fn text(&self, input: &mut &[u8]) -> ProtocolResult<NbtTag> {
        let mut r = PacketReader::new(input);
        let tag = NbtTag::decode_network(&mut r)?;
        *input = r.remaining_slice();
        Ok(tag)
    }

    fn put_slot(&self, out: &mut BytesMut, value: &ItemStack) -> ProtocolResult<()> {
        value.write(out)
    }

    fn slot(&self, input: &mut &[u8]) -> ProtocolResult<ItemStack> {
        let mut r = PacketReader::new(input);
        let item = ItemStack::read(&mut r)?;
        *input = r.remaining_slice();
        Ok(item)
    }

    fn put_icon(&self, out: &mut BytesMut, value: &ItemStackTemplate) -> ProtocolResult<()> {
        value.write(out)
    }

    fn icon(&self, input: &mut &[u8]) -> ProtocolResult<ItemStackTemplate> {
        let mut r = PacketReader::new(input);
        let icon = ItemStackTemplate::read(&mut r)?;
        *input = r.remaining_slice();
        Ok(icon)
    }

    fn put_profile(&self, out: &mut BytesMut, value: &ResolvableProfile) -> ProtocolResult<()> {
        value.write(out)
    }

    fn profile(&self, input: &mut &[u8]) -> ProtocolResult<ResolvableProfile> {
        let mut r = PacketReader::new(input);
        let profile = ResolvableProfile::read(&mut r)?;
        *input = r.remaining_slice();
        Ok(profile)
    }
}

fn put_opt_text<C: NestedWire>(
    c: &C,
    out: &mut BytesMut,
    value: &Option<C::Text>,
) -> ProtocolResult<()> {
    put_bool(out, value.is_some());
    if let Some(v) = value {
        c.put_text(out, v)?;
    }
    Ok(())
}

fn opt_text<C: NestedWire>(c: &C, input: &mut &[u8]) -> ProtocolResult<Option<C::Text>> {
    if boolean(input)? {
        c.text(input).map(Some)
    } else {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// TabList (clientbound 125)
// ---------------------------------------------------------------------------

/// S2C `play/clientbound/minecraft:tab_list` (ID 125).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabList<T = NbtTag> {
    pub header: T,
    pub footer: T,
}

impl<T> TabList<T> {
    pub const ID: i32 = TAB_LIST_ID;

    pub fn encode_payload<C: NestedWire<Text = T>>(
        &self,
        c: &C,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        atomic(out, |out| {
            c.put_text(out, &self.header)?;
            c.put_text(out, &self.footer)
        })
    }

    pub fn decode<C: NestedWire<Text = T>>(c: &C, input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            header: c.text(input)?,
            footer: c.text(input)?,
        })
    }

    pub fn decode_payload<C: NestedWire<Text = T>>(c: &C, payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, |input| Self::decode(c, input))
    }
}

impl ClientboundPacket for TabList {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TAB_LIST;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(&ArrowWire26_3, buf)
    }
}

// ---------------------------------------------------------------------------
// SetPlayerTeam (clientbound 111)
// ---------------------------------------------------------------------------

/// Verified against 26.3 `net.minecraft.world.scores.Team$Visibility` (`STREAM_CODEC = idMapper`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NameTagVisibility {
    Always = 0,
    Never = 1,
    HideForOtherTeams = 2,
    HideForOwnTeam = 3,
}

impl NameTagVisibility {
    fn from_id(id: i32) -> ProtocolResult<Self> {
        match id {
            0 => Ok(Self::Always),
            1 => Ok(Self::Never),
            2 => Ok(Self::HideForOtherTeams),
            3 => Ok(Self::HideForOwnTeam),
            _ => Err(invalid("NameTagVisibility", id)),
        }
    }
}

/// Verified against 26.3 `net.minecraft.world.scores.Team$CollisionRule` (`STREAM_CODEC = idMapper`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CollisionRule {
    Always = 0,
    Never = 1,
    PushOtherTeams = 2,
    PushOwnTeam = 3,
}

impl CollisionRule {
    fn from_id(id: i32) -> ProtocolResult<Self> {
        match id {
            0 => Ok(Self::Always),
            1 => Ok(Self::Never),
            2 => Ok(Self::PushOtherTeams),
            3 => Ok(Self::PushOwnTeam),
            _ => Err(invalid("CollisionRule", id)),
        }
    }
}

/// Verified against 26.3 `net.minecraft.world.scores.TeamColor` (16 colors `0..=15`;
/// absence of color is encoded as `None` via `ByteBufCodecs.optional(TeamColor.STREAM_CODEC)`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TeamColor {
    Black = 0,
    DarkBlue = 1,
    DarkGreen = 2,
    DarkAqua = 3,
    DarkRed = 4,
    DarkPurple = 5,
    Gold = 6,
    Gray = 7,
    DarkGray = 8,
    Blue = 9,
    Green = 10,
    Aqua = 11,
    Red = 12,
    LightPurple = 13,
    Yellow = 14,
    White = 15,
}

impl TeamColor {
    fn from_id(id: i32) -> ProtocolResult<Self> {
        use TeamColor::*;
        match id {
            0 => Ok(Black),
            1 => Ok(DarkBlue),
            2 => Ok(DarkGreen),
            3 => Ok(DarkAqua),
            4 => Ok(DarkRed),
            5 => Ok(DarkPurple),
            6 => Ok(Gold),
            7 => Ok(Gray),
            8 => Ok(DarkGray),
            9 => Ok(Blue),
            10 => Ok(Green),
            11 => Ok(Aqua),
            12 => Ok(Red),
            13 => Ok(LightPurple),
            14 => Ok(Yellow),
            15 => Ok(White),
            _ => Err(invalid("TeamColor", id)),
        }
    }
}

/// Verified against 26.3 `ClientboundSetPlayerTeamPacket$Parameters.STREAM_CODEC`:
/// 1. `display_name` (`Component`)
/// 2. `prefix` (`Component`)
/// 3. `suffix` (`Component`)
/// 4. `nametag_visibility` (`Team$Visibility` VarInt 0..=3)
/// 5. `collision_rule` (`Team$CollisionRule` VarInt 0..=3)
/// 6. `color` (`Optional<TeamColor>`: `bool` + VarInt 0..=15)
/// 7. `options` (`u8`: bit 0 = `friendly_fire`, bit 1 = `can_see_friendly_invisibles`)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamInfo<T = NbtTag> {
    pub display_name: T,
    pub prefix: T,
    pub suffix: T,
    pub nametag_visibility: NameTagVisibility,
    pub collision_rule: CollisionRule,
    pub color: Option<TeamColor>,
    pub friendly_fire: bool,
    pub can_see_friendly_invisibles: bool,
}

impl<T> TeamInfo<T> {
    fn encode<C: NestedWire<Text = T>>(&self, c: &C, out: &mut BytesMut) -> ProtocolResult<()> {
        c.put_text(out, &self.display_name)?;
        c.put_text(out, &self.prefix)?;
        c.put_text(out, &self.suffix)?;
        write_varint(self.nametag_visibility as i32, out);
        write_varint(self.collision_rule as i32, out);
        put_bool(out, self.color.is_some());
        if let Some(color) = self.color {
            write_varint(color as i32, out);
        }
        out.put_u8(
            u8::from(self.friendly_fire) | (u8::from(self.can_see_friendly_invisibles) << 1),
        );
        Ok(())
    }

    fn decode<C: NestedWire<Text = T>>(c: &C, input: &mut &[u8]) -> ProtocolResult<Self> {
        let display_name = c.text(input)?;
        let prefix = c.text(input)?;
        let suffix = c.text(input)?;
        let nametag_visibility = NameTagVisibility::from_id(read_varint(input)?)?;
        let collision_rule = CollisionRule::from_id(read_varint(input)?)?;
        let color = if boolean(input)? {
            Some(TeamColor::from_id(read_varint(input)?)?)
        } else {
            None
        };
        let options = byte(input)?;
        if options & !3 != 0 {
            return Err(invalid("TeamOptions", i32::from(options)));
        }
        Ok(Self {
            display_name,
            prefix,
            suffix,
            nametag_visibility,
            collision_rule,
            color,
            friendly_fire: options & 1 != 0,
            can_see_friendly_invisibles: options & 2 != 0,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeamAction<T = NbtTag> {
    Create {
        info: TeamInfo<T>,
        entities: Vec<String>,
    },
    Remove,
    UpdateInfo(TeamInfo<T>),
    AddEntities(Vec<String>),
    RemoveEntities(Vec<String>),
}

/// S2C `play/clientbound/minecraft:set_player_team` (ID 111).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetPlayerTeam<T = NbtTag> {
    pub name: String,
    pub action: TeamAction<T>,
}

impl<T> SetPlayerTeam<T> {
    pub const ID: i32 = SET_PLAYER_TEAM_ID;

    pub fn encode_payload<C: NestedWire<Text = T>>(
        &self,
        c: &C,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        atomic(out, |out| {
            put_string(out, &self.name, DEFAULT_MAX_STRING_CHARS)?;
            match &self.action {
                TeamAction::Create { info, entities } => {
                    out.put_u8(0);
                    info.encode(c, out)?;
                    put_strings(out, entities)?;
                }
                TeamAction::Remove => out.put_u8(1),
                TeamAction::UpdateInfo(info) => {
                    out.put_u8(2);
                    info.encode(c, out)?;
                }
                TeamAction::AddEntities(entities) => {
                    out.put_u8(3);
                    put_strings(out, entities)?;
                }
                TeamAction::RemoveEntities(entities) => {
                    out.put_u8(4);
                    put_strings(out, entities)?;
                }
            }
            Ok(())
        })
    }

    pub fn decode<C: NestedWire<Text = T>>(c: &C, input: &mut &[u8]) -> ProtocolResult<Self> {
        let name = string(input, DEFAULT_MAX_STRING_CHARS)?;
        let action = match byte(input)? {
            0 => TeamAction::Create {
                info: TeamInfo::decode(c, input)?,
                entities: strings(input)?,
            },
            1 => TeamAction::Remove,
            2 => TeamAction::UpdateInfo(TeamInfo::decode(c, input)?),
            3 => TeamAction::AddEntities(strings(input)?),
            4 => TeamAction::RemoveEntities(strings(input)?),
            v => return Err(invalid("TeamAction", i32::from(v))),
        };
        Ok(Self { name, action })
    }

    pub fn decode_payload<C: NestedWire<Text = T>>(c: &C, payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, |input| Self::decode(c, input))
    }
}

impl ClientboundPacket for SetPlayerTeam {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_PLAYER_TEAM;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(&ArrowWire26_3, buf)
    }
}

// ---------------------------------------------------------------------------
// World Border & Transfer
// ---------------------------------------------------------------------------

/// S2C `play/clientbound/minecraft:initialize_border` (ID 44).
///
/// Verified against 26.3 `ClientboundInitializeBorderPacket.write`:
/// `centerX/Z (f64)`, `oldSize (f64)`, `newSize (f64)`, `lerpTime (VarLong)`,
/// `newAbsoluteMaxSize (VarInt)`, `warningBlocks (VarInt)`, `warningTime (VarInt)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InitializeBorder {
    pub center_x: f64,
    pub center_z: f64,
    pub old_diameter: f64,
    pub new_diameter: f64,
    pub lerp_millis: i64,
    pub portal_teleport_boundary: i32,
    pub warning_blocks: i32,
    pub warning_time_seconds: i32,
}

impl InitializeBorder {
    pub const ID: i32 = INITIALIZE_BORDER_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        out.put_f64(self.center_x);
        out.put_f64(self.center_z);
        out.put_f64(self.old_diameter);
        out.put_f64(self.new_diameter);
        write_varlong(self.lerp_millis, out);
        write_varint(self.portal_teleport_boundary, out);
        write_varint(self.warning_blocks, out);
        write_varint(self.warning_time_seconds, out);
        Ok(())
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            center_x: f64_be(input)?,
            center_z: f64_be(input)?,
            old_diameter: f64_be(input)?,
            new_diameter: f64_be(input)?,
            lerp_millis: read_varlong(input)?,
            portal_teleport_boundary: read_varint(input)?,
            warning_blocks: read_varint(input)?,
            warning_time_seconds: read_varint(input)?,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for InitializeBorder {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::INITIALIZE_BORDER;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

/// S2C `play/clientbound/minecraft:set_border_size` (ID 92).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SetBorderSize {
    pub diameter: f64,
}

impl SetBorderSize {
    pub const ID: i32 = SET_BORDER_SIZE_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        out.put_f64(self.diameter);
        Ok(())
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            diameter: f64_be(input)?,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for SetBorderSize {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_BORDER_SIZE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

/// S2C `play/clientbound/minecraft:set_border_center` (ID 90).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SetBorderCenter {
    pub x: f64,
    pub z: f64,
}

impl SetBorderCenter {
    pub const ID: i32 = SET_BORDER_CENTER_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        out.put_f64(self.x);
        out.put_f64(self.z);
        Ok(())
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            x: f64_be(input)?,
            z: f64_be(input)?,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for SetBorderCenter {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_BORDER_CENTER;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

/// S2C `play/clientbound/minecraft:transfer` (ID 132).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub host: String,
    pub port: i32,
}

impl Transfer {
    pub const ID: i32 = TRANSFER_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |out| {
            put_string(out, &self.host, DEFAULT_MAX_STRING_CHARS)?;
            write_varint(self.port, out);
            Ok(())
        })
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            host: string(input, DEFAULT_MAX_STRING_CHARS)?,
            port: read_varint(input)?,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for Transfer {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TRANSFER;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

// ---------------------------------------------------------------------------
// UpdateAdvancements (clientbound 133)
// ---------------------------------------------------------------------------

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdvancementFrame {
    Task = 0,
    Challenge = 1,
    Goal = 2,
}

impl AdvancementFrame {
    fn from_id(id: i32) -> ProtocolResult<Self> {
        match id {
            0 => Ok(Self::Task),
            1 => Ok(Self::Challenge),
            2 => Ok(Self::Goal),
            _ => Err(invalid("AdvancementFrame", id)),
        }
    }
}

/// Verified against 26.3 `net.minecraft.advancements.DisplayInfo.serializeToNetwork`:
/// `title (Component)`, `description (Component)`, `icon (ItemStackTemplate)`,
/// `type (AdvancementType VarInt 0..=2)`, `flags (BE i32: bit0=bg, bit1=showToast, bit2=hidden)`,
/// `if bit0 { background (Identifier) }`.
///
/// Note: `x` and `y` tree coordinates are NOT inside `DisplayInfo` in 26.3; they are carried by
/// [`PositionedAdvancement`] directly after `Advancement`.
#[derive(Clone, Debug, PartialEq)]
pub struct AdvancementDisplay<T = NbtTag, I = ItemStackTemplate> {
    pub title: T,
    pub description: T,
    pub icon: I,
    pub frame: AdvancementFrame,
    pub background: Option<String>,
    pub show_toast: bool,
    pub hidden: bool,
}

impl<T, I> AdvancementDisplay<T, I> {
    fn encode<C: NestedWire<Text = T, Icon = I>>(
        &self,
        c: &C,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        c.put_text(out, &self.title)?;
        c.put_text(out, &self.description)?;
        c.put_icon(out, &self.icon)?;
        write_varint(self.frame as i32, out);
        let flags = i32::from(self.background.is_some())
            | (i32::from(self.show_toast) << 1)
            | (i32::from(self.hidden) << 2);
        out.put_i32(flags);
        if let Some(background) = &self.background {
            put_identifier(out, background)?;
        }
        Ok(())
    }

    fn decode<C: NestedWire<Text = T, Icon = I>>(c: &C, input: &mut &[u8]) -> ProtocolResult<Self> {
        let title = c.text(input)?;
        let description = c.text(input)?;
        let icon = c.icon(input)?;
        let frame = AdvancementFrame::from_id(read_varint(input)?)?;
        let flags = i32_be(input)?;
        if flags & !7 != 0 {
            return Err(invalid("AdvancementDisplay flags", flags));
        }
        let background = if flags & 1 != 0 {
            Some(identifier(input)?)
        } else {
            None
        };
        Ok(Self {
            title,
            description,
            icon,
            frame,
            background,
            show_toast: flags & 2 != 0,
            hidden: flags & 4 != 0,
        })
    }
}

/// Verified against 26.3 `Advancement.STREAM_CODEC`:
/// `Optional<Identifier> parent`, `Optional<DisplayInfo>`, `AdvancementRequirements`, `bool sendsTelemetryEvent`.
#[derive(Clone, Debug, PartialEq)]
pub struct Advancement<T = NbtTag, I = ItemStackTemplate> {
    pub parent: Option<String>,
    pub display: Option<AdvancementDisplay<T, I>>,
    /// AND of requirement groups; each inner Vec is an OR of criterion names.
    pub requirements: Vec<Vec<String>>,
    pub sends_telemetry_event: bool,
}

impl<T, I> Advancement<T, I> {
    fn encode<C: NestedWire<Text = T, Icon = I>>(
        &self,
        c: &C,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        put_bool(out, self.parent.is_some());
        if let Some(parent) = &self.parent {
            put_identifier(out, parent)?;
        }
        put_bool(out, self.display.is_some());
        if let Some(display) = &self.display {
            display.encode(c, out)?;
        }
        write_count(out, self.requirements.len(), DEFAULT_MAX_ARRAY_LEN)?;
        let mut total_names = 0usize;
        for group in &self.requirements {
            total_names = total_names.saturating_add(group.len());
            if total_names > DEFAULT_MAX_ARRAY_LEN {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: total_names,
                    max: DEFAULT_MAX_ARRAY_LEN,
                });
            }
            put_strings(out, group)?;
        }
        put_bool(out, self.sends_telemetry_event);
        Ok(())
    }

    fn decode<C: NestedWire<Text = T, Icon = I>>(c: &C, input: &mut &[u8]) -> ProtocolResult<Self> {
        let parent = if boolean(input)? {
            Some(identifier(input)?)
        } else {
            None
        };
        let display = if boolean(input)? {
            Some(AdvancementDisplay::decode(c, input)?)
        } else {
            None
        };
        let n = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
        let mut requirements = Vec::with_capacity(n.min(1024));
        let mut total_names = 0usize;
        for _ in 0..n {
            let group = strings(input)?;
            total_names = total_names.saturating_add(group.len());
            if total_names > DEFAULT_MAX_ARRAY_LEN {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: total_names,
                    max: DEFAULT_MAX_ARRAY_LEN,
                });
            }
            requirements.push(group);
        }
        let sends_telemetry_event = boolean(input)?;
        Ok(Self {
            parent,
            display,
            requirements,
            sends_telemetry_event,
        })
    }
}

/// Verified against 26.3 `ClientboundUpdateAdvancementsPacket$PositionedAdvancement.STREAM_CODEC`:
/// `AdvancementHolder (Identifier id, Advancement)`, `x: f32`, `y: f32`.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionedAdvancement<T = NbtTag, I = ItemStackTemplate> {
    pub id: String,
    pub advancement: Advancement<T, I>,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriterionProgress {
    pub name: String,
    /// `Optional<Instant>` (`ByteBufCodecs.INSTANT` = BE `i64` epoch millis).
    pub achieved_at_millis: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvancementProgress {
    pub id: String,
    pub criteria: Vec<CriterionProgress>,
}

/// S2C `play/clientbound/minecraft:update_advancements` (ID 133).
///
/// Verified against 26.3 `ClientboundUpdateAdvancementsPacket.STREAM_CODEC`.
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateAdvancements<T = NbtTag, I = ItemStackTemplate> {
    pub reset: bool,
    pub added: Vec<PositionedAdvancement<T, I>>,
    pub removed: Vec<String>,
    pub progress: Vec<AdvancementProgress>,
    pub show_advancements: bool,
}

fn unique_id(seen: &mut BTreeSet<String>, id: &str) -> ProtocolResult<()> {
    if !seen.insert(canonical_identifier(id)) {
        return Err(invalid("Duplicate advancement id", -1));
    }
    Ok(())
}

impl<T, I> UpdateAdvancements<T, I> {
    pub const ID: i32 = UPDATE_ADVANCEMENTS_ID;

    pub fn encode_payload<C: NestedWire<Text = T, Icon = I>>(
        &self,
        c: &C,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        atomic(out, |out| {
            put_bool(out, self.reset);
            let mut seen = BTreeSet::new();
            write_count(out, self.added.len(), DEFAULT_MAX_ARRAY_LEN)?;
            for entry in &self.added {
                unique_id(&mut seen, &entry.id)?;
                put_identifier(out, &entry.id)?;
                entry.advancement.encode(c, out)?;
                out.put_f32(entry.x);
                out.put_f32(entry.y);
            }
            seen.clear();
            write_count(out, self.removed.len(), DEFAULT_MAX_ARRAY_LEN)?;
            for id in &self.removed {
                unique_id(&mut seen, id)?;
                put_identifier(out, id)?;
            }
            seen.clear();
            write_count(out, self.progress.len(), DEFAULT_MAX_ARRAY_LEN)?;
            for p in &self.progress {
                unique_id(&mut seen, &p.id)?;
                put_identifier(out, &p.id)?;
                write_count(out, p.criteria.len(), DEFAULT_MAX_ARRAY_LEN)?;
                let mut names = BTreeSet::new();
                for criterion in &p.criteria {
                    if !names.insert(criterion.name.as_str()) {
                        return Err(invalid("Duplicate criterion", -1));
                    }
                    put_string(out, &criterion.name, DEFAULT_MAX_STRING_CHARS)?;
                    put_bool(out, criterion.achieved_at_millis.is_some());
                    if let Some(at) = criterion.achieved_at_millis {
                        out.put_i64(at);
                    }
                }
            }
            put_bool(out, self.show_advancements);
            Ok(())
        })
    }

    pub fn decode<C: NestedWire<Text = T, Icon = I>>(
        c: &C,
        input: &mut &[u8],
    ) -> ProtocolResult<Self> {
        let reset = boolean(input)?;
        let mut seen = BTreeSet::new();
        let n = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
        let mut added = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let id = identifier(input)?;
            unique_id(&mut seen, &id)?;
            let advancement = Advancement::decode(c, input)?;
            let x = f32_be(input)?;
            let y = f32_be(input)?;
            added.push(PositionedAdvancement {
                id,
                advancement,
                x,
                y,
            });
        }
        seen.clear();
        let n = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
        let mut removed = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let id = identifier(input)?;
            unique_id(&mut seen, &id)?;
            removed.push(id);
        }
        seen.clear();
        let n = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
        let mut progress = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let id = identifier(input)?;
            unique_id(&mut seen, &id)?;
            let count = read_count(input, DEFAULT_MAX_ARRAY_LEN)?;
            let mut names = BTreeSet::new();
            let mut criteria = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let name = string(input, DEFAULT_MAX_STRING_CHARS)?;
                if !names.insert(name.clone()) {
                    return Err(invalid("Duplicate criterion", -1));
                }
                let achieved_at_millis = if boolean(input)? {
                    Some(i64_be(input)?)
                } else {
                    None
                };
                criteria.push(CriterionProgress {
                    name,
                    achieved_at_millis,
                });
            }
            progress.push(AdvancementProgress { id, criteria });
        }
        let show_advancements = boolean(input)?;
        Ok(Self {
            reset,
            added,
            removed,
            progress,
            show_advancements,
        })
    }

    pub fn decode_payload<C: NestedWire<Text = T, Icon = I>>(
        c: &C,
        payload: &[u8],
    ) -> ProtocolResult<Self> {
        exact(Self::ID, payload, |input| Self::decode(c, input))
    }
}

impl ClientboundPacket for UpdateAdvancements {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::UPDATE_ADVANCEMENTS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(&ArrowWire26_3, buf)
    }
}

// ---------------------------------------------------------------------------
// SectionBlocksUpdate (86) and BlockDestruction (5)
// ---------------------------------------------------------------------------

fn signed_fits(v: i32, bits: u32) -> bool {
    let bound = 1i32 << (bits - 1);
    (-bound..bound).contains(&v)
}

fn sign_extend(v: u64, bits: u32) -> i32 {
    ((v << (64 - bits)) as i64 >> (64 - bits)) as i32
}

/// Chunk section coordinates (`SectionPos.asLong`: `x[63:42] | z[41:20] | y[19:0]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SectionPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl SectionPos {
    pub fn pack(self) -> ProtocolResult<i64> {
        if !signed_fits(self.x, 22) {
            return Err(invalid("SectionPos.x", self.x));
        }
        if !signed_fits(self.y, 20) {
            return Err(invalid("SectionPos.y", self.y));
        }
        if !signed_fits(self.z, 22) {
            return Err(invalid("SectionPos.z", self.z));
        }
        let x = self.x as u64 & 0x3f_ffff;
        let z = self.z as u64 & 0x3f_ffff;
        let y = self.y as u64 & 0x0f_ffff;
        Ok(((x << 42) | (z << 20) | y) as i64)
    }

    pub fn unpack(packed: i64) -> Self {
        let v = packed as u64;
        Self {
            x: sign_extend(v >> 42, 22),
            y: sign_extend(v & 0x0f_ffff, 20),
            z: sign_extend((v >> 20) & 0x3f_ffff, 22),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocalPos {
    pub x: u8,
    pub y: u8,
    pub z: u8,
}

impl LocalPos {
    pub fn pack(self) -> ProtocolResult<u16> {
        if self.x > 15 {
            return Err(invalid("LocalPos.x", i32::from(self.x)));
        }
        if self.y > 15 {
            return Err(invalid("LocalPos.y", i32::from(self.y)));
        }
        if self.z > 15 {
            return Err(invalid("LocalPos.z", i32::from(self.z)));
        }
        Ok((u16::from(self.x) << 8) | (u16::from(self.z) << 4) | u16::from(self.y))
    }

    pub fn unpack(v: u16) -> ProtocolResult<Self> {
        if v > 0xfff {
            return Err(invalid("LocalPos", i32::from(v)));
        }
        Ok(Self {
            x: (v >> 8) as u8,
            y: (v & 15) as u8,
            z: ((v >> 4) & 15) as u8,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionBlockChange {
    pub state_id: i32,
    pub local_pos: LocalPos,
}

impl SectionBlockChange {
    pub fn packed(self) -> ProtocolResult<i64> {
        if self.state_id < 0 {
            return Err(invalid("BlockState id", self.state_id));
        }
        Ok((i64::from(self.state_id) << 12) | i64::from(self.local_pos.pack()?))
    }

    pub fn from_packed(v: i64) -> ProtocolResult<Self> {
        if v < 0 || v >> 12 > i64::from(i32::MAX) {
            return Err(invalid("SectionBlockChange state id", -1));
        }
        Ok(Self {
            state_id: (v >> 12) as i32,
            local_pos: LocalPos::unpack((v & 0xfff) as u16)?,
        })
    }
}

/// S2C `play/clientbound/minecraft:section_blocks_update` (ID 86).
///
/// Verified against 26.3 `ClientboundSectionBlocksUpdatePacket.write`:
/// `SectionPos (i64)`, `VarInt(count)`, `VarLong((stateId << 12) | localPos)` per entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionBlocksUpdate {
    pub section_pos: SectionPos,
    pub changes: Vec<SectionBlockChange>,
}

impl SectionBlocksUpdate {
    pub const ID: i32 = SECTION_BLOCKS_UPDATE_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic(out, |out| {
            out.put_i64(self.section_pos.pack()?);
            write_count(out, self.changes.len(), 4096)?;
            let mut seen = [false; 4096];
            for &change in &self.changes {
                let idx = usize::from(change.local_pos.pack()?);
                if std::mem::replace(&mut seen[idx], true) {
                    return Err(invalid("Duplicate local block position", idx as i32));
                }
                write_varlong(change.packed()?, out);
            }
            Ok(())
        })
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        let section_pos = SectionPos::unpack(i64_be(input)?);
        let n = read_count(input, 4096)?;
        let mut changes = Vec::with_capacity(n);
        let mut seen = [false; 4096];
        for _ in 0..n {
            let change = SectionBlockChange::from_packed(read_varlong(input)?)?;
            let idx = usize::from(change.local_pos.pack()?);
            if std::mem::replace(&mut seen[idx], true) {
                return Err(invalid("Duplicate local block position", idx as i32));
            }
            changes.push(change);
        }
        Ok(Self {
            section_pos,
            changes,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for SectionBlocksUpdate {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SECTION_BLOCKS_UPDATE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

/// S2C `play/clientbound/minecraft:block_destruction` (ID 5).
///
/// Verified against 26.3 `ClientboundBlockDestructionPacket.write`:
/// `VarInt(breakerEntityId)`, `BlockPos(i64)`, `u8(progress)` (`0..=9` cracks; other clears).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockDestruction {
    pub breaker_entity_id: i32,
    pub pos: BlockPos,
    pub stage: u8,
}

impl BlockDestruction {
    pub const ID: i32 = BLOCK_DESTRUCTION_ID;

    pub fn encode_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.breaker_entity_id, out);
        self.pos.write(out);
        out.put_u8(self.stage);
        Ok(())
    }

    pub fn decode(input: &mut &[u8]) -> ProtocolResult<Self> {
        Ok(Self {
            breaker_entity_id: read_varint(input)?,
            pos: BlockPos::read(input)?,
            stage: byte(input)?,
        })
    }

    pub fn decode_payload(payload: &[u8]) -> ProtocolResult<Self> {
        exact(Self::ID, payload, Self::decode)
    }
}

impl ClientboundPacket for BlockDestruction {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BLOCK_DESTRUCTION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(buf)
    }
}

// ---------------------------------------------------------------------------
// Entity Metadata (26.3 verified EntityDataSerializers + EntityDataAccessor indices)
// ---------------------------------------------------------------------------

/// Verified against 26.3 `net.minecraft.world.entity.Pose` (all 18 poses `0..=17`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    Standing = 0,
    FallFlying = 1,
    Sleeping = 2,
    Swimming = 3,
    SpinAttack = 4,
    Crouching = 5,
    LongJumping = 6,
    Dying = 7,
    Croaking = 8,
    UsingTongue = 9,
    Sitting = 10,
    Roaring = 11,
    Sniffing = 12,
    Emerging = 13,
    Digging = 14,
    Sliding = 15,
    Shooting = 16,
    Inhaling = 17,
}

impl Pose {
    fn from_id(v: i32) -> ProtocolResult<Self> {
        match v {
            0 => Ok(Self::Standing),
            1 => Ok(Self::FallFlying),
            2 => Ok(Self::Sleeping),
            3 => Ok(Self::Swimming),
            4 => Ok(Self::SpinAttack),
            5 => Ok(Self::Crouching),
            6 => Ok(Self::LongJumping),
            7 => Ok(Self::Dying),
            8 => Ok(Self::Croaking),
            9 => Ok(Self::UsingTongue),
            10 => Ok(Self::Sitting),
            11 => Ok(Self::Roaring),
            12 => Ok(Self::Sniffing),
            13 => Ok(Self::Emerging),
            14 => Ok(Self::Digging),
            15 => Ok(Self::Sliding),
            16 => Ok(Self::Shooting),
            17 => Ok(Self::Inhaling),
            _ => Err(invalid("Pose", v)),
        }
    }
}

/// Verified against 26.3 `net.minecraft.world.entity.HumanoidArm` (`0 = Left`, `1 = Right`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HumanoidArm {
    Left = 0,
    Right = 1,
}

impl HumanoidArm {
    fn from_id(v: i32) -> ProtocolResult<Self> {
        match v {
            0 => Ok(Self::Left),
            1 => Ok(Self::Right),
            _ => Err(invalid("HumanoidArm", v)),
        }
    }
}

/// Verified Minecraft 26.3 `EntityDataSerializers` registration IDs (`javap -c EntityDataSerializers`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataSerializers {
    pub byte: i32,
    pub varint: i32,
    pub float: i32,
    pub text: i32,
    pub optional_text: i32,
    pub slot: i32,
    pub boolean: i32,
    pub rotations: i32,
    pub optional_block_pos: i32,
    pub direction: i32,
    pub optional_unsigned_int: i32,
    pub pose: i32,
    pub resolvable_profile: i32,
    pub humanoid_arm: i32,
}

/// Exact verified 26.3 `EntityDataSerializers` IDs from `server-26.3.jar`:
/// `BYTE=0, INT=1, FLOAT=3, COMPONENT=5, OPTIONAL_COMPONENT=6, ITEM_STACK=7, BOOLEAN=8,
/// ROTATIONS=9, OPTIONAL_BLOCK_POS=11, DIRECTION=12, OPTIONAL_UNSIGNED_INT=19, POSE=20,
/// RESOLVABLE_PROFILE=41, HUMANOID_ARM=42`.
pub const METADATA_SERIALIZERS_26_3: MetadataSerializers = MetadataSerializers {
    byte: 0,
    varint: 1,
    float: 3,
    text: 5,
    optional_text: 6,
    slot: 7,
    boolean: 8,
    rotations: 9,
    optional_block_pos: 11,
    direction: 12,
    optional_unsigned_int: 19,
    pose: 20,
    resolvable_profile: 41,
    humanoid_arm: 42,
};

impl MetadataSerializers {
    pub fn validate(self) -> ProtocolResult<()> {
        let mut seen = BTreeSet::new();
        for id in [
            self.byte,
            self.varint,
            self.float,
            self.text,
            self.optional_text,
            self.slot,
            self.boolean,
            self.rotations,
            self.optional_block_pos,
            self.direction,
            self.optional_unsigned_int,
            self.pose,
            self.resolvable_profile,
            self.humanoid_arm,
        ] {
            if id < 0 || !seen.insert(id) {
                return Err(invalid("Metadata serializer map", id));
            }
        }
        Ok(())
    }
}

/// Verified Minecraft 26.3 `SynchedEntityData` accessor indices per entity class hierarchy
/// (traced via `javap -c` across every `defineId` call in `server-26.3.jar`).
pub mod entity_metadata_index {
    // Entity (0..=7)
    pub const SHARED_FLAGS: u8 = 0;
    pub const AIR_SUPPLY: u8 = 1;
    pub const CUSTOM_NAME: u8 = 2;
    pub const CUSTOM_NAME_VISIBLE: u8 = 3;
    pub const SILENT: u8 = 4;
    pub const NO_GRAVITY: u8 = 5;
    pub const POSE: u8 = 6;
    pub const TICKS_FROZEN: u8 = 7;

    // LivingEntity (8..=14)
    pub const LIVING_FLAGS: u8 = 8;
    pub const LIVING_HEALTH: u8 = 9;
    pub const LIVING_EFFECT_PARTICLES: u8 = 10;
    pub const LIVING_EFFECT_AMBIENCE: u8 = 11;
    pub const LIVING_ARROW_COUNT: u8 = 12;
    pub const LIVING_STINGER_COUNT: u8 = 13;
    pub const LIVING_SLEEPING_POS: u8 = 14;

    // Mob (15)
    pub const MOB_FLAGS: u8 = 15;

    // AgeableMob (16..=17)
    pub const AGEABLE_BABY: u8 = 16;
    pub const AGEABLE_AGE_LOCKED: u8 = 17;

    // AbstractCubeMob -> Slime / MagmaCube (18)
    pub const SLIME_SIZE: u8 = 18;

    // Avatar -> Player / Mannequin (15..=16)
    pub const AVATAR_MAIN_HAND: u8 = 15;
    pub const AVATAR_SKIN_PARTS: u8 = 16;

    // Mannequin (Entity -> LivingEntity -> Avatar -> Mannequin: 17..=19)
    pub const MANNEQUIN_PROFILE: u8 = 17;
    pub const MANNEQUIN_IMMOVABLE: u8 = 18;
    pub const MANNEQUIN_DESCRIPTION: u8 = 19;

    // Player (Entity -> LivingEntity -> Avatar -> Player: 17..=20)
    pub const PLAYER_ABSORPTION: u8 = 17;
    pub const PLAYER_SCORE: u8 = 18;
    pub const PLAYER_SHOULDER_PARROT_LEFT: u8 = 19;
    pub const PLAYER_SHOULDER_PARROT_RIGHT: u8 = 20;

    // Interaction (Entity -> Interaction: 8..=10)
    pub const INTERACTION_WIDTH: u8 = 8;
    pub const INTERACTION_HEIGHT: u8 = 9;
    pub const INTERACTION_RESPONSE: u8 = 10;

    // ItemEntity (Entity -> ItemEntity: 8)
    pub const ITEM_ENTITY_STACK: u8 = 8;

    // Snowball (Entity -> Projectile -> ThrowableProjectile -> ThrowableItemProjectile -> Snowball: 8)
    pub const THROWABLE_ITEM_STACK: u8 = 8;

    // EnderDragon (Entity -> LivingEntity -> Mob -> EnderDragon: 16)
    pub const ENDER_DRAGON_PHASE: u8 = 16;

    // Shulker (Entity -> LivingEntity -> Mob -> PathfinderMob -> AbstractGolem -> Shulker: 16..=18)
    pub const SHULKER_ATTACH_FACE: u8 = 16;
    pub const SHULKER_PEEK: u8 = 17;
    pub const SHULKER_COLOR: u8 = 18;

    // Creaking (Entity -> LivingEntity -> Mob -> PathfinderMob -> Monster -> Creaking: 16..=19)
    pub const CREAKING_CAN_MOVE: u8 = 16;
    pub const CREAKING_IS_ACTIVE: u8 = 17;
    pub const CREAKING_IS_TEARING_DOWN: u8 = 18;
    pub const CREAKING_HOME_POS: u8 = 19;

    // AreaEffectCloud (Entity -> AreaEffectCloud: 8..=10)
    pub const AREA_EFFECT_CLOUD_RADIUS: u8 = 8;
    pub const AREA_EFFECT_CLOUD_WAITING: u8 = 9;
    pub const AREA_EFFECT_CLOUD_PARTICLE: u8 = 10;

    // ArmorStand (Entity -> LivingEntity -> ArmorStand: 15..=21)
    pub const ARMOR_STAND_CLIENT_FLAGS: u8 = 15;
    pub const ARMOR_STAND_HEAD_POSE: u8 = 16;
    pub const ARMOR_STAND_BODY_POSE: u8 = 17;
    pub const ARMOR_STAND_LEFT_ARM_POSE: u8 = 18;
    pub const ARMOR_STAND_RIGHT_ARM_POSE: u8 = 19;
    pub const ARMOR_STAND_LEFT_LEG_POSE: u8 = 20;
    pub const ARMOR_STAND_RIGHT_LEG_POSE: u8 = 21;
}

/// Verified 26.3 Mannequin accessor indices (`Avatar` 15..=16 + `Mannequin` 17..=19).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MannequinIndexes {
    pub main_hand: u8,
    pub skin_parts: u8,
    pub resolvable_profile: u8,
    pub immovable: u8,
    pub description: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataIndexes {
    pub living_flags: u8,
    pub mob_flags: u8,
    pub slime_size: u8,
    pub ageable_baby: u8,
    pub interaction_width: u8,
    pub interaction_height: u8,
    pub interaction_response: u8,
    pub item_stack: u8,
    pub mannequin: MannequinIndexes,
}

/// Exact verified 26.3 metadata index table (`server-26.3.jar`).
///
/// Key 26.3 verifications:
/// - `Slime` / `MagmaCube` inherit `AgeableMob` (`16=DATA_BABY_ID`, `17=AGE_LOCKED`) -> `AbstractCubeMob.ID_SIZE = 18`!
/// - `Mannequin` inherits `Avatar` (`15=MAIN_HAND`, `16=SKIN_PARTS`) -> `17=PROFILE`, `18=IMMOVABLE`, `19=DESCRIPTION`!
pub const METADATA_INDEXES_26_3: MetadataIndexes = MetadataIndexes {
    living_flags: entity_metadata_index::LIVING_FLAGS,
    mob_flags: entity_metadata_index::MOB_FLAGS,
    slime_size: entity_metadata_index::SLIME_SIZE,
    ageable_baby: entity_metadata_index::AGEABLE_BABY,
    interaction_width: entity_metadata_index::INTERACTION_WIDTH,
    interaction_height: entity_metadata_index::INTERACTION_HEIGHT,
    interaction_response: entity_metadata_index::INTERACTION_RESPONSE,
    item_stack: entity_metadata_index::ITEM_ENTITY_STACK,
    mannequin: MannequinIndexes {
        main_hand: entity_metadata_index::AVATAR_MAIN_HAND,
        skin_parts: entity_metadata_index::AVATAR_SKIN_PARTS,
        resolvable_profile: entity_metadata_index::MANNEQUIN_PROFILE,
        immovable: entity_metadata_index::MANNEQUIN_IMMOVABLE,
        description: entity_metadata_index::MANNEQUIN_DESCRIPTION,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedFlags(pub u8);

impl SharedFlags {
    pub const CROUCHING: u8 = 0x02;
    pub const INVISIBLE: u8 = 0x20;
    pub const GLOWING: u8 = 0x40;

    fn set(&mut self, mask: u8, value: bool) {
        self.0 = if value { self.0 | mask } else { self.0 & !mask };
    }

    pub fn crouching(mut self, enabled: bool) -> Self {
        self.set(Self::CROUCHING, enabled);
        self
    }

    pub fn invisible(mut self, enabled: bool) -> Self {
        self.set(Self::INVISIBLE, enabled);
        self
    }

    pub fn glowing(mut self, enabled: bool) -> Self {
        self.set(Self::GLOWING, enabled);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkinParts(pub u8);

impl SkinParts {
    pub const CAPE: u8 = 0x01;
    pub const JACKET: u8 = 0x02;
    pub const LEFT_SLEEVE: u8 = 0x04;
    pub const RIGHT_SLEEVE: u8 = 0x08;
    pub const LEFT_PANTS: u8 = 0x10;
    pub const RIGHT_PANTS: u8 = 0x20;
    pub const HAT: u8 = 0x40;
    pub const ALL: Self = Self(0x7f);
}

#[derive(Clone, Debug, PartialEq)]
pub enum MetadataValue<T = NbtTag, I = ItemStack, P = ResolvableProfile> {
    Byte(u8),
    VarInt(i32),
    Float(f32),
    Text(T),
    OptionalText(Option<T>),
    Slot(I),
    Boolean(bool),
    Rotations([f32; 3]),
    OptionalBlockPos(Option<BlockPos>),
    Direction(i32),
    OptionalUnsignedInt(Option<i32>),
    Pose(Pose),
    ResolvableProfile(P),
    HumanoidArm(HumanoidArm),
}

impl<T, I, P> MetadataValue<T, I, P> {
    fn serializer(&self, ids: MetadataSerializers) -> i32 {
        match self {
            Self::Byte(_) => ids.byte,
            Self::VarInt(_) => ids.varint,
            Self::Float(_) => ids.float,
            Self::Text(_) => ids.text,
            Self::OptionalText(_) => ids.optional_text,
            Self::Slot(_) => ids.slot,
            Self::Boolean(_) => ids.boolean,
            Self::Rotations(_) => ids.rotations,
            Self::OptionalBlockPos(_) => ids.optional_block_pos,
            Self::Direction(_) => ids.direction,
            Self::OptionalUnsignedInt(_) => ids.optional_unsigned_int,
            Self::Pose(_) => ids.pose,
            Self::ResolvableProfile(_) => ids.resolvable_profile,
            Self::HumanoidArm(_) => ids.humanoid_arm,
        }
    }

    fn encode<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        &self,
        c: &C,
        ids: MetadataSerializers,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        write_varint(self.serializer(ids), out);
        match self {
            Self::Byte(x) => out.put_u8(*x),
            Self::VarInt(x) => write_varint(*x, out),
            Self::Float(x) => out.put_f32(*x),
            Self::Text(x) => c.put_text(out, x)?,
            Self::OptionalText(x) => put_opt_text(c, out, x)?,
            Self::Slot(x) => c.put_slot(out, x)?,
            Self::Boolean(x) => put_bool(out, *x),
            Self::Rotations([x, y, z]) => {
                out.put_f32(*x);
                out.put_f32(*y);
                out.put_f32(*z);
            }
            Self::OptionalBlockPos(pos) => {
                put_bool(out, pos.is_some());
                if let Some(p) = pos {
                    p.write(out);
                }
            }
            Self::Direction(dir) => {
                if !(0..=5).contains(dir) {
                    return Err(invalid("Direction", *dir));
                }
                write_varint(*dir, out);
            }
            Self::OptionalUnsignedInt(val) => match val {
                None => write_varint(0, out),
                Some(v) if *v >= 0 => write_varint(
                    v.checked_add(1)
                        .ok_or_else(|| invalid("OptionalUnsignedInt", *v))?,
                    out,
                ),
                Some(v) => return Err(invalid("OptionalUnsignedInt", *v)),
            },
            Self::Pose(x) => write_varint(*x as i32, out),
            Self::ResolvableProfile(x) => c.put_profile(out, x)?,
            Self::HumanoidArm(x) => write_varint(*x as i32, out),
        }
        Ok(())
    }

    fn decode<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        c: &C,
        ids: MetadataSerializers,
        input: &mut &[u8],
    ) -> ProtocolResult<Self> {
        let t = read_varint(input)?;
        Ok(if t == ids.byte {
            Self::Byte(byte(input)?)
        } else if t == ids.varint {
            Self::VarInt(read_varint(input)?)
        } else if t == ids.float {
            Self::Float(f32_be(input)?)
        } else if t == ids.text {
            Self::Text(c.text(input)?)
        } else if t == ids.optional_text {
            Self::OptionalText(opt_text(c, input)?)
        } else if t == ids.slot {
            Self::Slot(c.slot(input)?)
        } else if t == ids.boolean {
            Self::Boolean(boolean(input)?)
        } else if t == ids.rotations {
            Self::Rotations([f32_be(input)?, f32_be(input)?, f32_be(input)?])
        } else if t == ids.optional_block_pos {
            Self::OptionalBlockPos(if boolean(input)? {
                Some(BlockPos::read(input)?)
            } else {
                None
            })
        } else if t == ids.direction {
            let d = read_varint(input)?;
            if !(0..=5).contains(&d) {
                return Err(invalid("Direction", d));
            }
            Self::Direction(d)
        } else if t == ids.optional_unsigned_int {
            let raw = read_varint(input)?;
            if raw < 0 {
                return Err(invalid("OptionalUnsignedInt", raw));
            }
            Self::OptionalUnsignedInt(if raw == 0 { None } else { Some(raw - 1) })
        } else if t == ids.pose {
            Self::Pose(Pose::from_id(read_varint(input)?)?)
        } else if t == ids.resolvable_profile {
            Self::ResolvableProfile(c.profile(input)?)
        } else if t == ids.humanoid_arm {
            Self::HumanoidArm(HumanoidArm::from_id(read_varint(input)?)?)
        } else {
            return Err(invalid("Unsupported metadata serializer", t));
        })
    }
}

/// Sparse sorted entity metadata builder (emits changed indices + `0xFF` sentinel).
#[derive(Clone, Debug, PartialEq)]
pub struct EntityMetadataBuilder<T = NbtTag, I = ItemStack, P = ResolvableProfile> {
    entries: BTreeMap<u8, MetadataValue<T, I, P>>,
}

impl<T, I, P> Default for EntityMetadataBuilder<T, I, P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, I, P> EntityMetadataBuilder<T, I, P> {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn entries(&self) -> &BTreeMap<u8, MetadataValue<T, I, P>> {
        &self.entries
    }

    pub fn insert(
        &mut self,
        index: u8,
        value: MetadataValue<T, I, P>,
    ) -> ProtocolResult<&mut Self> {
        if index == 0xff {
            return Err(invalid("Metadata index", 255));
        }
        self.entries.insert(index, value);
        Ok(self)
    }

    pub fn shared_flags(&mut self, flags: SharedFlags) -> &mut Self {
        self.entries.insert(0, MetadataValue::Byte(flags.0));
        self
    }

    pub fn custom_name(&mut self, name: Option<T>) -> &mut Self {
        self.entries.insert(2, MetadataValue::OptionalText(name));
        self
    }

    pub fn custom_name_visible(&mut self, visible: bool) -> &mut Self {
        self.entries.insert(3, MetadataValue::Boolean(visible));
        self
    }

    pub fn silent(&mut self, silent: bool) -> &mut Self {
        self.entries.insert(4, MetadataValue::Boolean(silent));
        self
    }

    pub fn no_gravity(&mut self, no_gravity: bool) -> &mut Self {
        self.entries.insert(5, MetadataValue::Boolean(no_gravity));
        self
    }

    pub fn pose(&mut self, pose: Pose) -> &mut Self {
        self.entries.insert(6, MetadataValue::Pose(pose));
        self
    }

    pub fn ticks_frozen(&mut self, ticks: i32) -> ProtocolResult<&mut Self> {
        if ticks < 0 {
            return Err(invalid("TicksFrozen", ticks));
        }
        self.insert(7, MetadataValue::VarInt(ticks))
    }

    pub fn living_flags(&mut self, flags: u8) -> &mut Self {
        self.entries.insert(
            entity_metadata_index::LIVING_FLAGS,
            MetadataValue::Byte(flags),
        );
        self
    }

    pub fn mob_flags(&mut self, flags: u8) -> &mut Self {
        self.entries
            .insert(entity_metadata_index::MOB_FLAGS, MetadataValue::Byte(flags));
        self
    }

    /// Clears bit 0 (NoAI) on `Mob.DATA_MOB_FLAGS_ID` (index 15).
    pub fn dragon_ai_enabled(&mut self, flags: u8) -> &mut Self {
        self.mob_flags(flags & !0x01)
    }

    /// Sets `AbstractCubeMob.ID_SIZE` (index 18 in 26.3 — Slime & MagmaCube).
    pub fn slime_size(&mut self, size: i32) -> ProtocolResult<&mut Self> {
        if size <= 0 {
            return Err(invalid("Slime size", size));
        }
        self.insert(
            entity_metadata_index::SLIME_SIZE,
            MetadataValue::VarInt(size),
        )
    }

    pub fn ageable_baby(&mut self, baby: bool) -> &mut Self {
        self.entries.insert(
            entity_metadata_index::AGEABLE_BABY,
            MetadataValue::Boolean(baby),
        );
        self
    }

    pub fn ageable_adult(&mut self) -> &mut Self {
        self.ageable_baby(false)
    }

    /// Sets verified 26.3 `Mannequin` metadata (`Avatar` skin parts at 16, `Mannequin` profile at 17,
    /// immovable at 18, description at 19).
    pub fn mannequin(
        &mut self,
        profile: P,
        skin_parts: SkinParts,
        immovable: bool,
        description: Option<T>,
    ) -> ProtocolResult<&mut Self> {
        let m = METADATA_INDEXES_26_3.mannequin;
        self.insert(m.skin_parts, MetadataValue::Byte(skin_parts.0))?;
        self.insert(
            m.resolvable_profile,
            MetadataValue::ResolvableProfile(profile),
        )?;
        self.insert(m.immovable, MetadataValue::Boolean(immovable))?;
        self.insert(m.description, MetadataValue::OptionalText(description))
    }

    /// Sets verified 26.3 `Interaction` metadata (`width=8, height=9, response=10`).
    pub fn interaction(
        &mut self,
        width: f32,
        height: f32,
        responsive: bool,
    ) -> ProtocolResult<&mut Self> {
        if !width.is_finite() || width < 0.0 || !height.is_finite() || height < 0.0 {
            return Err(invalid("Invalid interaction dimensions", -1));
        }
        self.insert(
            entity_metadata_index::INTERACTION_WIDTH,
            MetadataValue::Float(width),
        )?;
        self.insert(
            entity_metadata_index::INTERACTION_HEIGHT,
            MetadataValue::Float(height),
        )?;
        self.insert(
            entity_metadata_index::INTERACTION_RESPONSE,
            MetadataValue::Boolean(responsive),
        )
    }

    /// Sets `ItemEntity.DATA_ITEM` / `ThrowableItemProjectile.DATA_ITEM_STACK` (index 8 in 26.3).
    pub fn item(&mut self, item: I) -> ProtocolResult<&mut Self> {
        self.insert(
            entity_metadata_index::ITEM_ENTITY_STACK,
            MetadataValue::Slot(item),
        )
    }

    /// Sets `ArmorStand.DATA_CLIENT_FLAGS` (index 15 in 26.3).
    pub fn armor_stand_flags(&mut self, flags: u8) -> &mut Self {
        self.entries.insert(
            entity_metadata_index::ARMOR_STAND_CLIENT_FLAGS,
            MetadataValue::Byte(flags),
        );
        self
    }

    /// Sets `Shulker` metadata (`attach_face=16`, `peek=17`, `color=18`).
    pub fn shulker(&mut self, attach_face: i32, peek: u8, color: u8) -> ProtocolResult<&mut Self> {
        if !(0..=5).contains(&attach_face) {
            return Err(invalid("Shulker attach_face", attach_face));
        }
        self.insert(
            entity_metadata_index::SHULKER_ATTACH_FACE,
            MetadataValue::Direction(attach_face),
        )?;
        self.insert(
            entity_metadata_index::SHULKER_PEEK,
            MetadataValue::Byte(peek),
        )?;
        self.insert(
            entity_metadata_index::SHULKER_COLOR,
            MetadataValue::Byte(color),
        )
    }

    /// Sets `Creaking` metadata (`can_move=16`, `is_active=17`, `is_tearing_down=18`, `home_pos=19`).
    pub fn creaking(
        &mut self,
        can_move: bool,
        is_active: bool,
        is_tearing_down: bool,
        home_pos: Option<BlockPos>,
    ) -> ProtocolResult<&mut Self> {
        self.insert(
            entity_metadata_index::CREAKING_CAN_MOVE,
            MetadataValue::Boolean(can_move),
        )?;
        self.insert(
            entity_metadata_index::CREAKING_IS_ACTIVE,
            MetadataValue::Boolean(is_active),
        )?;
        self.insert(
            entity_metadata_index::CREAKING_IS_TEARING_DOWN,
            MetadataValue::Boolean(is_tearing_down),
        )?;
        self.insert(
            entity_metadata_index::CREAKING_HOME_POS,
            MetadataValue::OptionalBlockPos(home_pos),
        )
    }

    /// Sets `AreaEffectCloud` radius/waiting (`radius=8`, `waiting=9`).
    pub fn area_effect_cloud(&mut self, radius: f32, waiting: bool) -> ProtocolResult<&mut Self> {
        if !radius.is_finite() || radius < 0.0 {
            return Err(invalid("AreaEffectCloud radius", -1));
        }
        self.insert(
            entity_metadata_index::AREA_EFFECT_CLOUD_RADIUS,
            MetadataValue::Float(radius),
        )?;
        self.insert(
            entity_metadata_index::AREA_EFFECT_CLOUD_WAITING,
            MetadataValue::Boolean(waiting),
        )
    }

    /// Encodes metadata entries followed by `0xFF` terminator (without `entity_id`).
    pub fn encode_entries<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        &self,
        c: &C,
        ids: MetadataSerializers,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        ids.validate()?;
        atomic(out, |out| {
            for (&index, value) in &self.entries {
                out.put_u8(index);
                value.encode(c, ids, out)?;
            }
            out.put_u8(0xff);
            Ok(())
        })
    }

    pub fn decode_entries<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        c: &C,
        ids: MetadataSerializers,
        input: &mut &[u8],
    ) -> ProtocolResult<Self> {
        ids.validate()?;
        let mut entries = BTreeMap::new();
        loop {
            let index = byte(input)?;
            if index == 0xff {
                return Ok(Self { entries });
            }
            if entries.contains_key(&index) {
                return Err(invalid("Duplicate metadata index", i32::from(index)));
            }
            entries.insert(index, MetadataValue::decode(c, ids, input)?);
        }
    }
}

/// S2C `play/clientbound/minecraft:set_entity_data` (ID 101) typed metadata packet.
#[derive(Clone, Debug, PartialEq)]
pub struct SetEntityMetadata<T = NbtTag, I = ItemStack, P = ResolvableProfile> {
    pub entity_id: i32,
    pub metadata: EntityMetadataBuilder<T, I, P>,
}

impl<T, I, P> SetEntityMetadata<T, I, P> {
    pub const ID: i32 = SET_ENTITY_DATA_ID;

    pub fn encode_payload<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        &self,
        c: &C,
        ids: MetadataSerializers,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        atomic(out, |out| {
            write_varint(self.entity_id, out);
            self.metadata.encode_entries(c, ids, out)
        })
    }

    pub fn decode_payload<C: NestedWire<Text = T, Slot = I, Profile = P>>(
        c: &C,
        ids: MetadataSerializers,
        payload: &[u8],
    ) -> ProtocolResult<Self> {
        exact(Self::ID, payload, |input| {
            Ok(Self {
                entity_id: read_varint(input)?,
                metadata: EntityMetadataBuilder::decode_entries(c, ids, input)?,
            })
        })
    }
}

impl ClientboundPacket for SetEntityMetadata<NbtTag, ItemStack, ResolvableProfile> {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = SET_ENTITY_DATA_ID;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_payload(&ArrowWire26_3, METADATA_SERIALIZERS_26_3, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::inventory::{DataComponentPatch, PlayerModelType, PlayerSkinPatch};
    use crate::types::Identifier;
    use uuid::Uuid;

    type Builder = EntityMetadataBuilder<NbtTag, ItemStack, ResolvableProfile>;

    #[test]
    fn tab_list_exact_network_nbt() {
        let value = TabList {
            header: NbtTag::String("H".into()),
            footer: NbtTag::String("F".into()),
        };
        let mut b = BytesMut::new();
        value.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[8, 0, 1, b'H', 8, 0, 1, b'F']);
        assert_eq!(TabList::decode_payload(&ArrowWire26_3, &b).unwrap(), value);
        assert!(TabList::decode_payload(&ArrowWire26_3, &b[..7]).is_err());
        b.put_u8(0);
        assert!(matches!(
            TabList::decode_payload(&ArrowWire26_3, &b),
            Err(ProtocolError::TrailingBytes { packet_id: 125, .. })
        ));
    }

    fn team_info() -> TeamInfo<NbtTag> {
        TeamInfo {
            display_name: NbtTag::String("D".into()),
            prefix: NbtTag::String("P".into()),
            suffix: NbtTag::String("S".into()),
            nametag_visibility: NameTagVisibility::Always,
            collision_rule: CollisionRule::Never,
            color: Some(TeamColor::Green),
            friendly_fire: false,
            can_see_friendly_invisibles: true,
        }
    }

    #[test]
    fn team_26_3_parameters_order_and_optional_color() {
        let actions = [
            TeamAction::Create {
                info: team_info(),
                entities: vec!["Alice".into()],
            },
            TeamAction::Remove,
            TeamAction::UpdateInfo(TeamInfo {
                color: None,
                ..team_info()
            }),
            TeamAction::AddEntities(vec!["mob_uuid".into()]),
            TeamAction::RemoveEntities(vec!["Alice".into()]),
        ];
        for (mode, action) in actions.into_iter().enumerate() {
            let p = SetPlayerTeam {
                name: "mud_viewers".into(),
                action,
            };
            let mut b = BytesMut::new();
            p.encode(&mut b).unwrap();
            let mut cursor = b.as_ref();
            assert_eq!(string(&mut cursor, 32767).unwrap(), "mud_viewers");
            assert_eq!(byte(&mut cursor).unwrap(), mode as u8);
            if mode == 0 {
                // Verified 26.3 Parameters order: displayName, prefix, suffix, visibility, collision, Optional<TeamColor>, options
                assert_eq!(
                    ArrowWire26_3.text(&mut cursor).unwrap(),
                    NbtTag::String("D".into())
                );
                assert_eq!(
                    ArrowWire26_3.text(&mut cursor).unwrap(),
                    NbtTag::String("P".into())
                );
                assert_eq!(
                    ArrowWire26_3.text(&mut cursor).unwrap(),
                    NbtTag::String("S".into())
                );
                assert_eq!(read_varint(&mut cursor).unwrap(), 0); // Always
                assert_eq!(read_varint(&mut cursor).unwrap(), 1); // Never
                assert!(boolean(&mut cursor).unwrap()); // color present
                assert_eq!(read_varint(&mut cursor).unwrap(), 10); // Green
                assert_eq!(byte(&mut cursor).unwrap(), 0x02); // options at end!
            }
            assert_eq!(
                SetPlayerTeam::decode_payload(&ArrowWire26_3, &b).unwrap(),
                p
            );
        }
    }

    #[test]
    fn border_and_transfer_roundtrip() {
        let p = InitializeBorder {
            center_x: -0.5,
            center_z: 2.5,
            old_diameter: 100.0,
            new_diameter: 250.0,
            lerp_millis: 300,
            portal_teleport_boundary: 127,
            warning_blocks: 7,
            warning_time_seconds: 9,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(InitializeBorder::decode_payload(&b).unwrap(), p);

        b.clear();
        let s = SetBorderSize { diameter: 6.0 };
        s.encode(&mut b).unwrap();
        assert_eq!(SetBorderSize::decode_payload(&b).unwrap(), s);

        b.clear();
        let c = SetBorderCenter { x: -123.0, z: 54.5 };
        c.encode(&mut b).unwrap();
        assert_eq!(SetBorderCenter::decode_payload(&b).unwrap(), c);

        b.clear();
        let t = Transfer {
            host: "a".into(),
            port: 25565,
        };
        t.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[1, b'a', 0xdd, 0xc7, 0x01]);
        assert_eq!(Transfer::decode_payload(&b).unwrap(), t);
    }

    #[test]
    fn advancement_26_3_positioned_and_item_stack_template() {
        let p = UpdateAdvancements {
            reset: true,
            added: vec![PositionedAdvancement {
                id: "example:quiz".into(),
                advancement: Advancement {
                    parent: Some("example:root".into()),
                    display: Some(AdvancementDisplay {
                        title: NbtTag::String("Title".into()),
                        description: NbtTag::String("Info".into()),
                        icon: ItemStackTemplate {
                            item_id: 4,
                            count: 1,
                            patch: DataComponentPatch::default(),
                        },
                        frame: AdvancementFrame::Challenge,
                        background: Some("example:bg".into()),
                        show_toast: true,
                        hidden: true,
                    }),
                    requirements: vec![vec!["a".into(), "b".into()], vec!["c".into()]],
                    sends_telemetry_event: false,
                },
                x: -1.25,
                y: 2.0,
            }],
            removed: vec!["example:old".into()],
            progress: vec![AdvancementProgress {
                id: "example:quiz".into(),
                criteria: vec![
                    CriterionProgress {
                        name: "a".into(),
                        achieved_at_millis: Some(12_345_678),
                    },
                    CriterionProgress {
                        name: "b".into(),
                        achieved_at_millis: None,
                    },
                ],
            }],
            show_advancements: true,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(b[0], 1);
        assert_eq!(b[b.len() - 1], 1);
        assert_eq!(
            UpdateAdvancements::decode_payload(&ArrowWire26_3, &b).unwrap(),
            p
        );
    }

    #[test]
    fn section_blocks_update_and_block_destruction() {
        let change = SectionBlockChange {
            state_id: 1,
            local_pos: LocalPos { x: 1, y: 2, z: 3 },
        };
        let p = SectionBlocksUpdate {
            section_pos: SectionPos { x: 0, y: 0, z: 0 },
            changes: vec![change],
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0xb2, 0x22]);
        assert_eq!(SectionBlocksUpdate::decode_payload(&b).unwrap(), p);

        b.clear();
        let bd = BlockDestruction {
            breaker_entity_id: 300,
            pos: BlockPos::new(-1, -1, -1),
            stage: 255,
        };
        bd.encode(&mut b).unwrap();
        assert_eq!(
            &b[..],
            &[0xac, 2, 255, 255, 255, 255, 255, 255, 255, 255, 255]
        );
        assert_eq!(BlockDestruction::decode_payload(&b).unwrap(), bd);
    }

    #[test]
    fn verified_26_3_entity_metadata_pose_20_slime_18_mannequin_17() {
        let mut m = Builder::new();
        m.shared_flags(
            SharedFlags(0x01)
                .invisible(true)
                .glowing(true)
                .crouching(true),
        )
        .custom_name(Some(NbtTag::String("N".into())))
        .custom_name_visible(true)
        .silent(false)
        .no_gravity(true)
        .pose(Pose::Crouching)
        .ticks_frozen(300)
        .unwrap();
        let mut b = BytesMut::new();
        m.encode_entries(&ArrowWire26_3, METADATA_SERIALIZERS_26_3, &mut b)
            .unwrap();
        // Verified: POSE serializer ID is 20 (NOT 21!).
        assert_eq!(
            &b[..],
            &[
                0, 0, 0x63, 2, 6, 1, 8, 0, 1, b'N', 3, 8, 1, 4, 8, 0, 5, 8, 1, 6, 20, 5, 7, 1,
                0xac, 0x02, 0xff,
            ]
        );

        // Verified: Slime/MagmaCube size index is 18 (after AgeableMob 16=baby, 17=age_locked).
        let mut slime = Builder::new();
        slime.slime_size(12).unwrap();
        assert_eq!(slime.entries()[&18], MetadataValue::VarInt(12));

        // Verified: Mannequin (16=skin_parts, 17=profile serializer 41, 18=immovable, 19=description).
        let mut man = Builder::new();
        let prof = ResolvableProfile {
            data: crate::packets::inventory::ResolvableProfileData::Static {
                id: Uuid::from_u128(7),
                name: "Npc".into(),
                properties: vec![],
            },
            skin_patch: PlayerSkinPatch {
                body: Some(Identifier::parse("minecraft:entity/player/slim/alex").unwrap()),
                cape: None,
                elytra: None,
                model: Some(PlayerModelType::Slim),
            },
        };
        man.mannequin(
            prof,
            SkinParts::ALL,
            true,
            Some(NbtTag::String("Guard".into())),
        )
        .unwrap();
        let pkt = SetEntityMetadata {
            entity_id: 300,
            metadata: man,
        };
        b.clear();
        pkt.encode(&mut b).unwrap();
        assert_eq!(
            SetEntityMetadata::decode_payload(&ArrowWire26_3, METADATA_SERIALIZERS_26_3, &b)
                .unwrap(),
            pkt
        );

        // Shulker, Creaking, ArmorStand, AreaEffectCloud, Interaction, ItemEntity
        let mut shulker = Builder::new();
        shulker.shulker(0, 30, 14).unwrap();
        let mut creaking = Builder::new();
        creaking
            .creaking(true, true, false, Some(BlockPos::new(10, 64, -5)))
            .unwrap();
        let mut stand = Builder::new();
        stand.armor_stand_flags(0x10);
        let mut cloud = Builder::new();
        cloud.area_effect_cloud(3.0, false).unwrap();
        for builder in [shulker, creaking, stand, cloud] {
            let p = SetEntityMetadata {
                entity_id: 9,
                metadata: builder,
            };
            let mut buf = BytesMut::new();
            p.encode(&mut buf).unwrap();
            assert_eq!(
                SetEntityMetadata::decode_payload(&ArrowWire26_3, METADATA_SERIALIZERS_26_3, &buf)
                    .unwrap(),
                p
            );
        }
    }
}
