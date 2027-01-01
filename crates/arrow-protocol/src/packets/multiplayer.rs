//! Player list, entity motion/rotation/animation/camera, health, and attributes (Play)
//! verified against Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use bytes::BytesMut;
use glam::DVec3;
use uuid::Uuid;

use super::chat_commands::wire::*;
use crate::generated::packet_ids::play;
use crate::nbt::NbtTag;
use crate::packets::ClientboundPacket;
use crate::state::ProtocolState;
use crate::types::{Angle, PacketReader, PacketWriter, ProtocolResult};

/// Verified against 26.3 `ByteBufCodecs$35` (`GAME_PROFILE_PROPERTIES`):
/// max 16 properties; `name <= 64`, `value <= 32767`, `signature <= 1024`.
pub const MAX_PROFILE_PROPERTIES: usize = 16;
pub const MAX_PROFILE_PROPERTY_NAME: usize = 64;
pub const MAX_PROFILE_PROPERTY_VALUE: usize = 32_767;
pub const MAX_PROFILE_PROPERTY_SIGNATURE: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

impl GameProfileProperty {
    pub(crate) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let name = string(r, MAX_PROFILE_PROPERTY_NAME)?;
        let value = string(r, MAX_PROFILE_PROPERTY_VALUE)?;
        let signature = if byte_bool(r)? {
            Some(string(r, MAX_PROFILE_PROPERTY_SIGNATURE)?)
        } else {
            None
        };
        Ok(Self {
            name,
            value,
            signature,
        })
    }

    pub(crate) fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        put_string(w, &self.name, MAX_PROFILE_PROPERTY_NAME)?;
        put_string(w, &self.value, MAX_PROFILE_PROPERTY_VALUE)?;
        w.write_bool(self.signature.is_some());
        if let Some(s) = &self.signature {
            put_string(w, s, MAX_PROFILE_PROPERTY_SIGNATURE)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedPlayer {
    /// UUID is encoded once as the surrounding `PlayerInfoEntry.id`.
    pub name: String,
    pub properties: Vec<GameProfileProperty>,
}

impl AddedPlayer {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let name = string(r, 16)?;
        let n = count(r, MAX_PROFILE_PROPERTIES)?;
        let mut properties = Vec::with_capacity(n);
        for _ in 0..n {
            properties.push(GameProfileProperty::read(r)?);
        }
        Ok(Self { name, properties })
    }

    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        put_string(w, &self.name, 16)?;
        put_count(w, self.properties.len(), MAX_PROFILE_PROPERTIES)?;
        for p in &self.properties {
            p.write(w)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSessionData {
    pub session_id: Uuid,
    pub expires_at_ms: i64,
    pub encoded_public_key: Vec<u8>,
    pub key_signature: Vec<u8>,
}

impl ChatSessionData {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            session_id: uuid(r)?,
            expires_at_ms: r.read_i64()?,
            encoded_public_key: blob(r, 512)?,
            key_signature: blob(r, 4096)?,
        })
    }

    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        put_uuid(w, self.session_id);
        w.write_i64(self.expires_at_ms);
        put_blob(w, &self.encoded_public_key, 512)?;
        put_blob(w, &self.key_signature, 4096)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum GameMode {
    Survival = 0,
    Creative = 1,
    Adventure = 2,
    Spectator = 3,
}

impl GameMode {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Survival),
            1 => Ok(Self::Creative),
            2 => Ok(Self::Adventure),
            3 => Ok(Self::Spectator),
            x => Err(bad("game mode", x)),
        }
    }
}

bitflags::bitflags! {
    /// Verified against 26.3 `ClientboundPlayerInfoUpdatePacket$Action` (8 actions in exact bit order).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct PlayerInfoActions: u8 {
        const ADD_PLAYER          = 1 << 0;
        const INITIALIZE_CHAT     = 1 << 1;
        const UPDATE_GAME_MODE    = 1 << 2;
        const UPDATE_LISTED       = 1 << 3;
        const UPDATE_LATENCY      = 1 << 4;
        const UPDATE_DISPLAY_NAME = 1 << 5;
        const UPDATE_LIST_ORDER   = 1 << 6;
        const UPDATE_HAT          = 1 << 7;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerInfoEntry {
    pub id: Uuid,
    pub add_player: Option<AddedPlayer>,
    /// `None` = action absent; `Some(None)` = explicitly clear chat session.
    pub initialize_chat: Option<Option<ChatSessionData>>,
    pub game_mode: Option<GameMode>,
    pub listed: Option<bool>,
    pub latency: Option<i32>,
    /// `None` = action absent; `Some(None)` = explicitly clear display name.
    pub display_name: Option<Option<NbtTag>>,
    pub list_order: Option<i32>,
    pub show_hat: Option<bool>,
}

impl PlayerInfoEntry {
    pub fn actions(&self) -> PlayerInfoActions {
        let mut f = PlayerInfoActions::empty();
        f.set(PlayerInfoActions::ADD_PLAYER, self.add_player.is_some());
        f.set(
            PlayerInfoActions::INITIALIZE_CHAT,
            self.initialize_chat.is_some(),
        );
        f.set(
            PlayerInfoActions::UPDATE_GAME_MODE,
            self.game_mode.is_some(),
        );
        f.set(PlayerInfoActions::UPDATE_LISTED, self.listed.is_some());
        f.set(PlayerInfoActions::UPDATE_LATENCY, self.latency.is_some());
        f.set(
            PlayerInfoActions::UPDATE_DISPLAY_NAME,
            self.display_name.is_some(),
        );
        f.set(
            PlayerInfoActions::UPDATE_LIST_ORDER,
            self.list_order.is_some(),
        );
        f.set(PlayerInfoActions::UPDATE_HAT, self.show_hat.is_some());
        f
    }

    fn read(r: &mut PacketReader<'_>, f: PlayerInfoActions) -> ProtocolResult<Self> {
        use PlayerInfoActions as A;
        let id = uuid(r)?;
        Ok(Self {
            id,
            add_player: if f.contains(A::ADD_PLAYER) {
                Some(AddedPlayer::read(r)?)
            } else {
                None
            },
            initialize_chat: if f.contains(A::INITIALIZE_CHAT) {
                Some(if byte_bool(r)? {
                    Some(ChatSessionData::read(r)?)
                } else {
                    None
                })
            } else {
                None
            },
            game_mode: if f.contains(A::UPDATE_GAME_MODE) {
                Some(GameMode::read(r)?)
            } else {
                None
            },
            listed: if f.contains(A::UPDATE_LISTED) {
                Some(byte_bool(r)?)
            } else {
                None
            },
            latency: if f.contains(A::UPDATE_LATENCY) {
                Some(r.read_varint()?)
            } else {
                None
            },
            display_name: if f.contains(A::UPDATE_DISPLAY_NAME) {
                Some(opt_nbt(r)?)
            } else {
                None
            },
            list_order: if f.contains(A::UPDATE_LIST_ORDER) {
                Some(r.read_varint()?)
            } else {
                None
            },
            show_hat: if f.contains(A::UPDATE_HAT) {
                Some(byte_bool(r)?)
            } else {
                None
            },
        })
    }

    fn write(&self, w: &mut PacketWriter<'_>, f: PlayerInfoActions) -> ProtocolResult<()> {
        if self.actions() != f {
            return Err(bad(
                "player-info action/data mismatch",
                i32::from(self.actions().bits()),
            ));
        }
        put_uuid(w, self.id);
        if let Some(v) = &self.add_player {
            v.write(w)?;
        }
        if let Some(v) = &self.initialize_chat {
            w.write_bool(v.is_some());
            if let Some(data) = v {
                data.write(w)?;
            }
        }
        if let Some(v) = self.game_mode {
            w.write_varint(v as i32);
        }
        if let Some(v) = self.listed {
            w.write_bool(v);
        }
        if let Some(v) = self.latency {
            w.write_varint(v);
        }
        if let Some(v) = &self.display_name {
            put_opt_nbt(w, v)?;
        }
        if let Some(v) = self.list_order {
            w.write_varint(v);
        }
        if let Some(v) = self.show_hat {
            w.write_bool(v);
        }
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:player_info_update` (ID 71).
///
/// Verified against 26.3 `ClientboundPlayerInfoUpdatePacket`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerInfoUpdate {
    pub actions: PlayerInfoActions,
    pub entries: Vec<PlayerInfoEntry>,
}

impl PlayerInfoUpdate {
    fn validate(&self) -> ProtocolResult<()> {
        bounded(self.entries.len(), MAX_LIST)?;
        let mut seen = BTreeSet::new();
        for e in &self.entries {
            if e.actions() != self.actions {
                return Err(bad("player-info actions", i32::from(e.actions().bits())));
            }
            if !seen.insert(e.id) {
                return Err(bad("duplicate player-info UUID", -1));
            }
        }
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let bits = r.read_u8()?;
        let actions = PlayerInfoActions::from_bits(bits)
            .ok_or_else(|| bad("player-info bitset", bits.into()))?;
        let n = count(r, MAX_LIST)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(PlayerInfoEntry::read(r, actions)?);
        }
        let v = Self { actions, entries };
        v.validate()?;
        Ok(v)
    }
}

impl ClientboundPacket for PlayerInfoUpdate {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_INFO_UPDATE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        w.write_u8(self.actions.bits());
        put_count(&mut w, self.entries.len(), MAX_LIST)?;
        for e in &self.entries {
            e.write(&mut w, self.actions)?;
        }
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:player_info_remove` (ID 70).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfoRemove {
    pub ids: Vec<Uuid>,
}

impl PlayerInfoRemove {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let n = count(r, MAX_LIST)?;
        let mut ids = Vec::with_capacity(n);
        for _ in 0..n {
            ids.push(uuid(r)?);
        }
        Ok(Self { ids })
    }
}

impl ClientboundPacket for PlayerInfoRemove {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_INFO_REMOVE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_count(&mut w, self.ids.len(), MAX_LIST)?;
        for &id in &self.ids {
            put_uuid(&mut w, id);
        }
        Ok(())
    }
}

fn entity(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    nonnegative(r.read_varint()?, "entity ID")
}

fn put_entity(w: &mut PacketWriter<'_>, id: i32) -> ProtocolResult<()> {
    w.write_varint(nonnegative(id, "entity ID")?);
    Ok(())
}

/// S2C `play/clientbound/minecraft:rotate_head` (ID 85).
///
/// Verified against 26.3 `ClientboundRotateHeadPacket`: `VarInt(entityId)`, `u8(yHeadRot)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotateHead {
    pub entity_id: i32,
    pub head_yaw: Angle,
}

impl RotateHead {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: entity(r)?,
            head_yaw: Angle(r.read_u8()?),
        })
    }
}

impl ClientboundPacket for RotateHead {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ROTATE_HEAD;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        w.write_angle(self.head_yaw);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:move_entity_rot` (ID 57).
///
/// Verified against 26.3 `ClientboundMoveEntityPacket$Rot.write`:
/// `VarInt(entityId)`, **`bool(onGround)`**, `u8(yRot)`, `u8(xRot)` (`onGround` precedes angles!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveEntityRot {
    pub entity_id: i32,
    pub yaw: Angle,
    pub pitch: Angle,
    pub on_ground: bool,
}

impl MoveEntityRot {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = entity(r)?;
        let on_ground = byte_bool(r)?;
        let yaw = Angle(r.read_u8()?);
        let pitch = Angle(r.read_u8()?);
        Ok(Self {
            entity_id,
            yaw,
            pitch,
            on_ground,
        })
    }
}

impl ClientboundPacket for MoveEntityRot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOVE_ENTITY_ROT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        w.write_bool(self.on_ground);
        w.write_angle(self.yaw);
        w.write_angle(self.pitch);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:animate` (ID 2).
///
/// Verified against 26.3 `ClientboundAnimatePacket`: `VarInt(id)`, `u8(action)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Animate {
    pub entity_id: i32,
    pub action: u8,
}

impl Animate {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: entity(r)?,
            action: r.read_u8()?,
        })
    }
}

impl ClientboundPacket for Animate {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ANIMATE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        w.write_u8(self.action);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_entity_motion` (ID 103).
///
/// Verified against 26.3 `ClientboundSetEntityMotionPacket`: `VarInt(id)`, `LpVec3(movement)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetEntityMotion {
    pub entity_id: i32,
    pub motion: DVec3,
}

impl SetEntityMotion {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = entity(r)?;
        let motion = r.read_lp_vec3()?;
        if !motion.is_finite() {
            return Err(bad("entity motion", -1));
        }
        Ok(Self { entity_id, motion })
    }
}

impl ClientboundPacket for SetEntityMotion {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_ENTITY_MOTION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        if !self.motion.is_finite() {
            return Err(bad("entity motion", -1));
        }
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        w.write_lp_vec3(self.motion);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_health` (ID 106).
///
/// Verified against 26.3 `ClientboundSetHealthPacket`: `f32(health)`, `VarInt(food)`, `f32(saturation)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetHealth {
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
}

impl SetHealth {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            health: finite(r.read_f32()?, "health")?,
            food: nonnegative(r.read_varint()?, "food")?,
            saturation: finite(r.read_f32()?, "saturation")?,
        })
    }
}

impl ClientboundPacket for SetHealth {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_HEALTH;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_f32(finite(self.health, "health")?);
        w.write_varint(nonnegative(self.food, "food")?);
        w.write_f32(finite(self.saturation, "saturation")?);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:hurt_animation` (ID 43).
///
/// Verified against 26.3 `ClientboundHurtAnimationPacket`: `VarInt(id)`, `f32(yaw)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HurtAnimation {
    pub entity_id: i32,
    pub yaw: f32,
}

impl HurtAnimation {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: entity(r)?,
            yaw: finite(r.read_f32()?, "hurt yaw")?,
        })
    }
}

impl ClientboundPacket for HurtAnimation {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::HURT_ANIMATION;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        w.write_f32(finite(self.yaw, "hurt yaw")?);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:entity_event` (ID 34).
///
/// Verified against 26.3 `ClientboundEntityEventPacket`: fixed BE `i32(entityId)`, `u8(eventId)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityEvent {
    pub entity_id: i32,
    pub event: u8,
}

impl EntityEvent {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: nonnegative(r.read_i32()?, "entity event ID")?,
            event: r.read_i8()? as u8,
        })
    }
}

impl ClientboundPacket for EntityEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ENTITY_EVENT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i32(nonnegative(self.entity_id, "entity event ID")?);
        w.write_i8(self.event as i8);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_camera` (ID 95).
///
/// Verified against 26.3 `ClientboundSetCameraPacket`: `VarInt(cameraId)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetCamera {
    pub camera_entity_id: i32,
}

impl SetCamera {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            camera_entity_id: entity(r)?,
        })
    }
}

impl ClientboundPacket for SetCamera {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_CAMERA;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.camera_entity_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ModifierOperation {
    AddValue = 0,
    AddMultipliedBase = 1,
    AddMultipliedTotal = 2,
}

impl ModifierOperation {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::AddValue),
            1 => Ok(Self::AddMultipliedBase),
            2 => Ok(Self::AddMultipliedTotal),
            v => Err(bad("attribute operation", v)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifier {
    pub id: String,
    pub amount: f64,
    pub operation: ModifierOperation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSnapshot {
    /// Raw registry ID in `minecraft:attribute` (`Attribute.STREAM_CODEC = holderRegistry`).
    pub attribute_id: i32,
    pub base_value: f64,
    pub modifiers: Vec<AttributeModifier>,
}

/// S2C `play/clientbound/minecraft:update_attributes` (ID 134).
///
/// Verified against 26.3 `ClientboundUpdateAttributesPacket`:
/// `VarInt(entityId)`, `List(max 128) of (VarInt attributeId, f64 base, List<(Identifier, f64, VarInt op)>)`.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateAttributes {
    pub entity_id: i32,
    pub attributes: Vec<AttributeSnapshot>,
}

impl UpdateAttributes {
    /// Verified from `ClientboundUpdateAttributesPacket.<clinit>`: `ByteBufCodecs.list(128)`.
    pub const MAX_ATTRIBUTES: usize = 128;

    fn validate(&self) -> ProtocolResult<()> {
        bounded(self.attributes.len(), Self::MAX_ATTRIBUTES)?;
        let mut seen = BTreeSet::new();
        let mut all_modifiers = 0usize;
        for a in &self.attributes {
            nonnegative(a.attribute_id, "attribute registry ID")?;
            finite64(a.base_value, "attribute base value")?;
            if !seen.insert(a.attribute_id) {
                return Err(bad("duplicate attribute", a.attribute_id));
            }
            bounded(a.modifiers.len(), 4096)?;
            all_modifiers = all_modifiers
                .checked_add(a.modifiers.len())
                .ok_or_else(|| bad("modifier count", -1))?;
            bounded(all_modifiers, MAX_LIST)?;
            let mut ids = BTreeSet::new();
            for m in &a.modifiers {
                validate_id(&m.id)?;
                finite64(m.amount, "attribute amount")?;
                let canonical = if m.id.contains(':') {
                    m.id.clone()
                } else {
                    format!("minecraft:{}", m.id)
                };
                if !ids.insert(canonical) {
                    return Err(bad("duplicate attribute modifier", -1));
                }
            }
        }
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = entity(r)?;
        let n = count(r, Self::MAX_ATTRIBUTES)?;
        let mut attributes = Vec::with_capacity(n);
        let mut all_modifiers = 0usize;
        for _ in 0..n {
            let attribute_id = nonnegative(r.read_varint()?, "attribute registry ID")?;
            let base_value = finite64(r.read_f64()?, "attribute base value")?;
            let k = count(r, 4096)?;
            all_modifiers = all_modifiers
                .checked_add(k)
                .ok_or_else(|| bad("modifier count", -1))?;
            bounded(all_modifiers, MAX_LIST)?;
            let mut modifiers = Vec::with_capacity(k);
            for _ in 0..k {
                modifiers.push(AttributeModifier {
                    id: id(r)?,
                    amount: finite64(r.read_f64()?, "attribute amount")?,
                    operation: ModifierOperation::read(r)?,
                });
            }
            attributes.push(AttributeSnapshot {
                attribute_id,
                base_value,
                modifiers,
            });
        }
        let v = Self {
            entity_id,
            attributes,
        };
        v.validate()?;
        Ok(v)
    }
}

impl ClientboundPacket for UpdateAttributes {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::UPDATE_ATTRIBUTES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        put_entity(&mut w, self.entity_id)?;
        put_count(&mut w, self.attributes.len(), Self::MAX_ATTRIBUTES)?;
        for a in &self.attributes {
            w.write_varint(a.attribute_id);
            w.write_f64(a.base_value);
            put_count(&mut w, a.modifiers.len(), 4096)?;
            for m in &a.modifiers {
                put_id(&mut w, &m.id)?;
                w.write_f64(m.amount);
                w.write_varint(m.operation as i32);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt<T: ClientboundPacket + PartialEq + std::fmt::Debug>(
        p: T,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) {
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        let mut r = PacketReader::new(&a);
        let q = decode(&mut r).unwrap();
        end(&mut r, T::PACKET_ID).unwrap();
        assert_eq!(p, q);
    }

    #[test]
    fn info_update_round_trip() {
        let profile = AddedPlayer {
            name: "Alex".into(),
            properties: vec![
                GameProfileProperty {
                    name: "textures".into(),
                    value: "abc".into(),
                    signature: Some("sig".into()),
                },
                GameProfileProperty {
                    name: "other".into(),
                    value: "value".into(),
                    signature: None,
                },
            ],
        };
        let session = ChatSessionData {
            session_id: Uuid::from_u128(99),
            expires_at_ms: 123456,
            encoded_public_key: vec![1, 2, 3],
            key_signature: vec![4, 5],
        };
        for (init, name) in [
            (Some(session), Some(NbtTag::String("Alex".into()))),
            (None, None),
        ] {
            let entry = PlayerInfoEntry {
                id: Uuid::from_u128(42),
                add_player: Some(profile.clone()),
                initialize_chat: Some(init),
                game_mode: Some(GameMode::Adventure),
                listed: Some(false),
                latency: Some(99),
                display_name: Some(name),
                list_order: Some(2),
                show_hat: Some(true),
            };
            rt(
                PlayerInfoUpdate {
                    actions: PlayerInfoActions::all(),
                    entries: vec![entry],
                },
                PlayerInfoUpdate::decode_body,
            );
        }
        let entry = PlayerInfoEntry {
            id: Uuid::nil(),
            add_player: None,
            initialize_chat: None,
            game_mode: None,
            listed: Some(true),
            latency: None,
            display_name: None,
            list_order: None,
            show_hat: None,
        };
        rt(
            PlayerInfoUpdate {
                actions: PlayerInfoActions::UPDATE_LISTED,
                entries: vec![entry],
            },
            PlayerInfoUpdate::decode_body,
        );
    }

    #[test]
    fn info_remove_and_camera_round_trip() {
        rt(
            PlayerInfoRemove {
                ids: vec![Uuid::from_u128(1), Uuid::from_u128(2)],
            },
            PlayerInfoRemove::decode_body,
        );
        rt(
            SetCamera {
                camera_entity_id: 99,
            },
            SetCamera::decode_body,
        );
    }

    #[test]
    fn rotate_head_and_move_entity_rot_26_3_order() {
        rt(
            RotateHead {
                entity_id: 301,
                head_yaw: Angle(233),
            },
            RotateHead::decode_body,
        );
        let rot = MoveEntityRot {
            entity_id: 5,
            yaw: Angle(0x12),
            pitch: Angle(0x34),
            on_ground: true,
        };
        let mut buf = BytesMut::new();
        rot.encode(&mut buf).unwrap();
        // Verified 26.3 ClientboundMoveEntityPacket$Rot: entityId, onGround, yRot, xRot!
        assert_eq!(&buf[..], &[5, 1, 0x12, 0x34]);
        rt(rot, MoveEntityRot::decode_body);
    }

    #[test]
    fn animate_motion_health_hurt_event_attributes_round_trip() {
        rt(
            Animate {
                entity_id: 301,
                action: 3,
            },
            Animate::decode_body,
        );
        rt(
            SetEntityMotion {
                entity_id: 301,
                motion: DVec3::ZERO,
            },
            SetEntityMotion::decode_body,
        );
        // Non-zero LpVec3 quantization tolerance check
        let vel = SetEntityMotion {
            entity_id: 12,
            motion: DVec3::new(0.25, -0.5, 1.5),
        };
        let mut vb = BytesMut::new();
        vel.encode(&mut vb).unwrap();
        let dec = SetEntityMotion::decode_body(&mut PacketReader::new(&vb)).unwrap();
        assert_eq!(dec.entity_id, 12);
        assert!((dec.motion - vel.motion).length() < 1e-3);

        rt(
            SetHealth {
                health: 13.25,
                food: 19,
                saturation: 2.5,
            },
            SetHealth::decode_body,
        );
        rt(
            HurtAnimation {
                entity_id: 301,
                yaw: -30.5,
            },
            HurtAnimation::decode_body,
        );
        let ev = EntityEvent {
            entity_id: 301,
            event: 0x80,
        };
        let mut a = BytesMut::new();
        ev.encode(&mut a).unwrap();
        assert_eq!(&a[..], &[0, 0, 1, 45, 128]);
        rt(ev, EntityEvent::decode_body);

        rt(
            UpdateAttributes {
                entity_id: 301,
                attributes: vec![AttributeSnapshot {
                    attribute_id: 12,
                    base_value: 20.0,
                    modifiers: vec![
                        AttributeModifier {
                            id: "arrow:bonus".into(),
                            amount: 3.0,
                            operation: ModifierOperation::AddValue,
                        },
                        AttributeModifier {
                            id: "arrow:base".into(),
                            amount: 0.25,
                            operation: ModifierOperation::AddMultipliedBase,
                        },
                        AttributeModifier {
                            id: "arrow:total".into(),
                            amount: 0.1,
                            operation: ModifierOperation::AddMultipliedTotal,
                        },
                    ],
                }],
            },
            UpdateAttributes::decode_body,
        );
    }
}
