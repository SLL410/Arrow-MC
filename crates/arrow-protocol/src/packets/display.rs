//! High-performance Display Entity wire layer.
//!
//! Designed specifically for dense Display Entity workloads:
//! - Dirty-bitmask delta encoding (`DisplayDirtyMask` + `DisplayMetadataDelta`) that
//!   ONLY emits changed metadata fields.
//! - Omits `right_rotation` by design (all rotations are folded into `left_rotation`).
//! - Emits `interpolation_delay` ONLY when at least one interpolated transform field
//!   (`translation`, `scale`, `left_rotation`) actually changed, eliminating client-side
//!   interpolation restart jitter.
//! - Supports `item_display` (`item_model`, `custom_model_data`, `dyed_color` DataComponentPatch
//!   subset), `text_display`, and `block_display`.
//! - Supports pre-baked metadata body slicing (`encode_set_entity_data_with_prebaked_body`)
//!   for zero-math repeated animations.

#![forbid(unsafe_code)]

use bitflags::bitflags;
use bytes::{BufMut, Bytes, BytesMut};
use glam::{DVec3, Quat, Vec3};
use uuid::Uuid;

use crate::framing::{Compressor, PacketFramer};
use crate::generated::packet_ids::play;
use crate::generated::registries;
use crate::nbt::NbtTag;
use crate::packets::ClientboundPacket;
use crate::packets::play::PlayerPositionFlags;
use crate::state::ProtocolState;
use crate::types::{
    Angle, DEFAULT_MAX_STRING_CHARS, Identifier, PacketWriter, ProtocolResult, write_varint,
};

// ---------------------------------------------------------------------------
// Entity lifecycle & movement packets
// ---------------------------------------------------------------------------

/// S2C `play/clientbound/minecraft:add_entity`.
///
/// Verified against Minecraft 26.3: encodes `velocity` via `LpVec3` immediately after
/// `(x, y, z)` and before `(pitch, yaw, head_yaw, data)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AddEntity {
    pub entity_id: i32,
    pub entity_uuid: Uuid,
    pub entity_type: i32,
    pub position: DVec3,
    pub velocity: DVec3,
    pub pitch: Angle,
    pub yaw: Angle,
    pub head_yaw: Angle,
    pub data: i32,
}

impl AddEntity {
    /// Creates an `AddEntity` packet for an `item_display`.
    pub fn item_display(entity_id: i32, entity_uuid: Uuid, position: DVec3) -> Self {
        Self::display(
            entity_id,
            entity_uuid,
            registries::entity_type::ITEM_DISPLAY,
            position,
        )
    }

    /// Creates an `AddEntity` packet for a `text_display`.
    pub fn text_display(entity_id: i32, entity_uuid: Uuid, position: DVec3) -> Self {
        Self::display(
            entity_id,
            entity_uuid,
            registries::entity_type::TEXT_DISPLAY,
            position,
        )
    }

    /// Creates an `AddEntity` packet for a `block_display`.
    pub fn block_display(entity_id: i32, entity_uuid: Uuid, position: DVec3) -> Self {
        Self::display(
            entity_id,
            entity_uuid,
            registries::entity_type::BLOCK_DISPLAY,
            position,
        )
    }

    fn display(entity_id: i32, entity_uuid: Uuid, entity_type: i32, position: DVec3) -> Self {
        Self {
            entity_id,
            entity_uuid,
            entity_type,
            position,
            velocity: DVec3::ZERO,
            pitch: Angle(0),
            yaw: Angle(0),
            head_yaw: Angle(0),
            data: 0,
        }
    }
}

impl ClientboundPacket for AddEntity {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ADD_ENTITY;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.entity_id);
        w.write_uuid(&self.entity_uuid);
        w.write_varint(self.entity_type);
        w.write_dvec3(self.position);
        w.write_lp_vec3(self.velocity);
        w.write_angle(self.pitch);
        w.write_angle(self.yaw);
        w.write_angle(self.head_yaw);
        w.write_varint(self.data);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:remove_entities`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveEntities {
    pub entity_ids: Vec<i32>,
}

/// Zero-allocation slice encoder for `remove_entities` packet body.
pub fn encode_remove_entities_slice(entity_ids: &[i32], buf: &mut BytesMut) {
    write_varint(entity_ids.len() as i32, buf);
    for &id in entity_ids {
        write_varint(id, buf);
    }
}

impl ClientboundPacket for RemoveEntities {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::REMOVE_ENTITIES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        encode_remove_entities_slice(&self.entity_ids, buf);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_passengers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPassengers {
    pub vehicle_entity_id: i32,
    pub passenger_ids: Vec<i32>,
}

/// Zero-allocation slice encoder for `set_passengers` packet body.
pub fn encode_set_passengers_slice(
    vehicle_entity_id: i32,
    passenger_ids: &[i32],
    buf: &mut BytesMut,
) {
    write_varint(vehicle_entity_id, buf);
    write_varint(passenger_ids.len() as i32, buf);
    for &id in passenger_ids {
        write_varint(id, buf);
    }
}

impl ClientboundPacket for SetPassengers {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_PASSENGERS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        encode_set_passengers_slice(self.vehicle_entity_id, &self.passenger_ids, buf);
        Ok(())
    }
}

/// Single sub-step in a 26.3 stepped relative entity movement delta (`VecDelta.Stepped.DeltaStep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeltaStep {
    pub tick_offset: i32,
    pub delta_x: i16,
    pub delta_y: i16,
    pub delta_z: i16,
}

/// Minecraft 26.3 `VecDelta` payload for `MoveEntityPos` and `MoveEntityPosRot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VecDelta {
    /// Standard single linear delta (`step_count = 0`).
    Linear {
        delta_x: i16,
        delta_y: i16,
        delta_z: i16,
    },
    /// Multi-step trajectory delta (`step_count = steps.len() > 0`).
    Stepped(Vec<DeltaStep>),
}

impl VecDelta {
    #[inline]
    pub fn step_count(&self) -> usize {
        match self {
            Self::Linear { .. } => 0,
            Self::Stepped(steps) => steps.len(),
        }
    }

    pub fn encode(&self, w: &mut PacketWriter<'_>) {
        match self {
            Self::Linear {
                delta_x,
                delta_y,
                delta_z,
            } => {
                w.write_i16(*delta_x);
                w.write_i16(*delta_y);
                w.write_i16(*delta_z);
            }
            Self::Stepped(steps) => {
                for step in steps {
                    w.write_varint(step.tick_offset);
                    w.write_i16(step.delta_x);
                    w.write_i16(step.delta_y);
                    w.write_i16(step.delta_z);
                }
            }
        }
    }
}

#[inline]
const fn pack_move_properties(on_ground: bool, step_count: usize) -> i32 {
    ((step_count as i32) << 1) | (if on_ground { 1 } else { 0 })
}

/// S2C `play/clientbound/minecraft:move_entity_pos` (relative delta in `[-8.0, 8.0)` blocks).
///
/// Verified against Minecraft 26.3: encodes `VarInt(entity_id)`,
/// `VarInt((step_count << 1) | on_ground)`, then `VecDelta`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEntityPos {
    pub entity_id: i32,
    pub delta: VecDelta,
    pub on_ground: bool,
}

impl MoveEntityPos {
    /// Converts a world-space delta (`new_pos - old_pos`) into a linear 1/4096-block `VecDelta`.
    /// Returns `None` if any axis falls outside `[-8.0, 8.0)` (caller should emit `TeleportEntity`).
    pub fn from_delta(entity_id: i32, delta: DVec3, on_ground: bool) -> Option<Self> {
        let delta_x = quantize_pos_delta(delta.x)?;
        let delta_y = quantize_pos_delta(delta.y)?;
        let delta_z = quantize_pos_delta(delta.z)?;
        Some(Self {
            entity_id,
            delta: VecDelta::Linear {
                delta_x,
                delta_y,
                delta_z,
            },
            on_ground,
        })
    }
}

impl ClientboundPacket for MoveEntityPos {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOVE_ENTITY_POS;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.entity_id);
        w.write_varint(pack_move_properties(
            self.on_ground,
            self.delta.step_count(),
        ));
        self.delta.encode(&mut w);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:move_entity_pos_rot`.
///
/// Verified against Minecraft 26.3: encodes `VarInt(entity_id)`,
/// `VarInt((step_count << 1) | on_ground)`, `VecDelta`, `yaw: Angle`, `pitch: Angle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEntityPosRot {
    pub entity_id: i32,
    pub delta: VecDelta,
    pub yaw: Angle,
    pub pitch: Angle,
    pub on_ground: bool,
}

impl MoveEntityPosRot {
    pub fn from_delta(
        entity_id: i32,
        delta: DVec3,
        yaw: Angle,
        pitch: Angle,
        on_ground: bool,
    ) -> Option<Self> {
        let delta_x = quantize_pos_delta(delta.x)?;
        let delta_y = quantize_pos_delta(delta.y)?;
        let delta_z = quantize_pos_delta(delta.z)?;
        Some(Self {
            entity_id,
            delta: VecDelta::Linear {
                delta_x,
                delta_y,
                delta_z,
            },
            yaw,
            pitch,
            on_ground,
        })
    }
}

impl ClientboundPacket for MoveEntityPosRot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOVE_ENTITY_POS_ROT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.entity_id);
        w.write_varint(pack_move_properties(
            self.on_ground,
            self.delta.step_count(),
        ));
        self.delta.encode(&mut w);
        w.write_angle(self.yaw);
        w.write_angle(self.pitch);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:teleport_entity`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeleportEntity {
    pub entity_id: i32,
    pub position: DVec3,
    pub delta_movement: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub flags: PlayerPositionFlags,
    pub on_ground: bool,
}

impl ClientboundPacket for TeleportEntity {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TELEPORT_ENTITY;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.entity_id);
        w.write_dvec3(self.position);
        w.write_dvec3(self.delta_movement);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_i32(self.flags.bits());
        w.write_bool(self.on_ground);
        Ok(())
    }
}

#[inline]
fn quantize_pos_delta(delta: f64) -> Option<i16> {
    let scaled = (delta * 4096.0).round();
    if scaled >= f64::from(i16::MIN) && scaled <= f64::from(i16::MAX) {
        Some(scaled as i16)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Display Entity Metadata indices & serializer IDs
// ---------------------------------------------------------------------------

/// Entity synced data metadata indices for Display entities (verified against Minecraft 26.3).
pub mod metadata_index {
    pub const ENTITY_FLAGS: u8 = 0;

    pub const INTERPOLATION_DELAY: u8 = 8;
    pub const INTERPOLATION_DURATION: u8 = 9;
    pub const TELEPORT_DURATION: u8 = 10;
    pub const TRANSLATION: u8 = 11;
    pub const SCALE: u8 = 12;
    pub const LEFT_ROTATION: u8 = 13;
    // Index 14 (`right_rotation`) is intentionally omitted by design.
    pub const BILLBOARD: u8 = 15;
    pub const BRIGHTNESS_OVERRIDE: u8 = 16;
    pub const VIEW_RANGE: u8 = 17;
    pub const SHADOW_RADIUS: u8 = 18;
    pub const SHADOW_STRENGTH: u8 = 19;
    pub const CULLING_WIDTH: u8 = 20;
    pub const CULLING_HEIGHT: u8 = 21;
    pub const GLOW_COLOR_OVERRIDE: u8 = 22;

    // ItemDisplay
    pub const ITEM_STACK: u8 = 23;
    pub const ITEM_DISPLAY_TRANSFORM: u8 = 24;

    // TextDisplay
    pub const TEXT_CONTENT: u8 = 23;
    pub const TEXT_LINE_WIDTH: u8 = 24;
    pub const TEXT_BACKGROUND_COLOR: u8 = 25;
    pub const TEXT_OPACITY: u8 = 26;
    pub const TEXT_STYLE_FLAGS: u8 = 27;

    // BlockDisplay
    pub const BLOCK_STATE: u8 = 23;

    /// End-of-metadata sentinel byte.
    pub const TERMINATOR: u8 = 0xFF;
}

/// Metadata value serializer VarInt type IDs (verified against Minecraft 26.3 `EntityDataSerializers`).
pub mod metadata_serializer {
    pub const BYTE: i32 = 0;
    pub const VARINT: i32 = 1;
    pub const FLOAT: i32 = 3;
    pub const TEXT_COMPONENT: i32 = 5;
    pub const SLOT: i32 = 7;
    pub const BLOCK_STATE: i32 = 14;
    pub const VECTOR3: i32 = 39;
    pub const QUATERNION: i32 = 40;
}

// ---------------------------------------------------------------------------
// Display value types & DataComponentPatch subset
// ---------------------------------------------------------------------------

/// Billboard mode for Display entities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum DisplayBillboard {
    #[default]
    Fixed = 0,
    Vertical = 1,
    Horizontal = 2,
    Center = 3,
}

/// Packed brightness override for Display entities (`-1` means inherit world lighting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayBrightness(pub i32);

impl DisplayBrightness {
    pub const NONE: Self = Self(-1);
    pub const FULLBRIGHT: Self = Self::from_light(15, 15);

    #[inline]
    pub const fn from_light(block_light: u8, sky_light: u8) -> Self {
        let block = (block_light as i32) & 0x0F;
        let sky = (sky_light as i32) & 0x0F;
        Self((block << 4) | (sky << 20))
    }
}

impl Default for DisplayBrightness {
    fn default() -> Self {
        Self::NONE
    }
}

/// Item display context transform (`ItemDisplay` index 24).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum ItemDisplayTransform {
    #[default]
    None = 0,
    ThirdPersonLeftHand = 1,
    ThirdPersonRightHand = 2,
    FirstPersonLeftHand = 3,
    FirstPersonRightHand = 4,
    Head = 5,
    Gui = 6,
    Ground = 7,
    Fixed = 8,
}

bitflags! {
    /// Style flags for `TextDisplay` (metadata index 27).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct TextDisplayStyleFlags: u8 {
        const SHADOW = 0x01;
        const SEE_THROUGH = 0x02;
        const DEFAULT_BACKGROUND = 0x04;
        const ALIGN_LEFT = 0x08;
        const ALIGN_RIGHT = 0x10;
    }
}

/// `minecraft:custom_model_data` component payload (verified against Minecraft 26.3).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CustomModelData {
    pub floats: Vec<f32>,
    pub flags: Vec<bool>,
    pub strings: Vec<String>,
    pub colors: Vec<i32>,
}

impl CustomModelData {
    pub fn from_float(value: f32) -> Self {
        Self {
            floats: vec![value],
            ..Self::default()
        }
    }

    pub fn from_string(value: impl Into<String>) -> Self {
        Self {
            strings: vec![value.into()],
            ..Self::default()
        }
    }

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.floats.len() as i32);
        for &v in &self.floats {
            w.write_f32(v);
        }
        w.write_varint(self.flags.len() as i32);
        for &b in &self.flags {
            w.write_bool(b);
        }
        w.write_varint(self.strings.len() as i32);
        for s in &self.strings {
            w.write_string(s, DEFAULT_MAX_STRING_CHARS)?;
        }
        w.write_varint(self.colors.len() as i32);
        for &c in &self.colors {
            w.write_i32(c);
        }
        Ok(())
    }
}

/// `minecraft:dyed_color` component payload (24-bit RGB integer, verified against Minecraft 26.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DyedColor {
    pub rgb: i32,
}

impl DyedColor {
    #[inline]
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            rgb: ((r as i32) << 16) | ((g as i32) << 8) | (b as i32),
        }
    }
}

/// Wire `Slot` representation for `ItemDisplay` supporting the Display DataComponentPatch subset:
/// `minecraft:item_model`, `minecraft:custom_model_data`, and `minecraft:dyed_color`
/// (verified against Minecraft 26.3 `ItemStack` and `DataComponentPatch`).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemDisplaySlot {
    pub item_id: i32,
    pub count: i32,
    pub item_model: Option<Identifier>,
    pub custom_model_data: Option<CustomModelData>,
    pub dyed_color: Option<DyedColor>,
}

impl ItemDisplaySlot {
    pub fn empty() -> Self {
        Self {
            item_id: registries::item::AIR,
            count: 0,
            item_model: None,
            custom_model_data: None,
            dyed_color: None,
        }
    }

    pub fn new(item_id: i32) -> Self {
        Self {
            item_id,
            count: 1,
            item_model: None,
            custom_model_data: None,
            dyed_color: None,
        }
    }

    pub fn with_item_model(mut self, model: Identifier) -> Self {
        self.item_model = Some(model);
        self
    }

    pub fn with_custom_model_data(mut self, cmd: CustomModelData) -> Self {
        self.custom_model_data = Some(cmd);
        self
    }

    pub fn with_dyed_color(mut self, color: DyedColor) -> Self {
        self.dyed_color = Some(color);
        self
    }

    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        if self.count <= 0 {
            write_varint(0, buf);
            return Ok(());
        }

        let added_count = i32::from(self.item_model.is_some())
            + i32::from(self.custom_model_data.is_some())
            + i32::from(self.dyed_color.is_some());

        let mut w = PacketWriter::new(buf);
        w.write_varint(self.count);
        w.write_varint(self.item_id);
        w.write_varint(added_count);
        w.write_varint(0); // removed_components count

        if let Some(model) = &self.item_model {
            w.write_varint(registries::data_component_type::ITEM_MODEL);
            w.write_identifier(model)?;
        }
        if let Some(cmd) = &self.custom_model_data {
            w.write_varint(registries::data_component_type::CUSTOM_MODEL_DATA);
            cmd.encode(w.inner_mut())?;
        }
        if let Some(color) = self.dyed_color {
            w.write_varint(registries::data_component_type::DYED_COLOR);
            w.write_i32(color.rgb);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// DisplayDirtyMask & DisplayMetadataDelta
// ---------------------------------------------------------------------------

bitflags! {
    /// Bitmask tracking which Display Entity metadata fields changed since the last sync.
    ///
    /// `right_rotation` is intentionally omitted by design: fold all rotations into
    /// `LEFT_ROTATION` to save 18 bytes per transform update.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct DisplayDirtyMask: u32 {
        const ENTITY_FLAGS           = 1 << 0;
        const INTERPOLATION_DURATION = 1 << 1;
        const TELEPORT_DURATION      = 1 << 2;
        const TRANSLATION            = 1 << 3;
        const SCALE                  = 1 << 4;
        const LEFT_ROTATION          = 1 << 5;
        const BILLBOARD              = 1 << 6;
        const BRIGHTNESS             = 1 << 7;
        const VIEW_RANGE             = 1 << 8;
        const SHADOW_RADIUS          = 1 << 9;
        const SHADOW_STRENGTH        = 1 << 10;
        const CULLING_WIDTH          = 1 << 11;
        const CULLING_HEIGHT         = 1 << 12;
        const GLOW_COLOR             = 1 << 13;

        // ItemDisplay subtype fields
        const ITEM_STACK             = 1 << 14;
        const ITEM_DISPLAY_TRANSFORM = 1 << 15;

        // TextDisplay subtype fields
        const TEXT_CONTENT           = 1 << 16;
        const TEXT_LINE_WIDTH        = 1 << 17;
        const TEXT_BACKGROUND        = 1 << 18;
        const TEXT_OPACITY           = 1 << 19;
        const TEXT_STYLE_FLAGS       = 1 << 20;

        // BlockDisplay subtype field
        const BLOCK_STATE            = 1 << 21;

        /// Subset of fields that participate in client-side transform interpolation.
        /// `interpolation_delay` is emitted if and only if at least one bit in this mask is set.
        const TRANSFORM_INTERPOLATED = Self::TRANSLATION.bits()
                                     | Self::SCALE.bits()
                                     | Self::LEFT_ROTATION.bits();
    }
}

/// Partial delta payload for `set_entity_data` on Display entities.
///
/// Guarantees:
/// 1. Only fields whose bits are set in `dirty` are written to the wire.
/// 2. `right_rotation` (index 14) is never emitted.
/// 3. `interpolation_delay` (index 8) is emitted **only** when `dirty` intersects
///    [`DisplayDirtyMask::TRANSFORM_INTERPOLATED`], preventing client interpolation jitter.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMetadataDelta {
    pub dirty: DisplayDirtyMask,
    pub entity_flags: u8,
    pub interpolation_delay: i32,
    pub interpolation_duration: i32,
    pub teleport_duration: i32,
    pub translation: Vec3,
    pub scale: Vec3,
    pub left_rotation: Quat,
    pub billboard: DisplayBillboard,
    pub brightness: DisplayBrightness,
    pub view_range: f32,
    pub shadow_radius: f32,
    pub shadow_strength: f32,
    pub culling_width: f32,
    pub culling_height: f32,
    pub glow_color: i32,

    // ItemDisplay fields
    pub item_stack: Option<ItemDisplaySlot>,
    pub item_display_transform: ItemDisplayTransform,

    // TextDisplay fields
    pub text_content: Option<NbtTag>,
    pub text_line_width: i32,
    pub text_background: i32,
    pub text_opacity: i8,
    pub text_style_flags: TextDisplayStyleFlags,

    // BlockDisplay field
    pub block_state_id: i32,
}

impl Default for DisplayMetadataDelta {
    fn default() -> Self {
        Self {
            dirty: DisplayDirtyMask::empty(),
            entity_flags: 0,
            interpolation_delay: 0,
            interpolation_duration: 0,
            teleport_duration: 0,
            translation: Vec3::ZERO,
            scale: Vec3::ONE,
            left_rotation: Quat::IDENTITY,
            billboard: DisplayBillboard::Fixed,
            brightness: DisplayBrightness::NONE,
            view_range: 1.0,
            shadow_radius: 0.0,
            shadow_strength: 1.0,
            culling_width: 0.0,
            culling_height: 0.0,
            glow_color: -1,
            item_stack: None,
            item_display_transform: ItemDisplayTransform::None,
            text_content: None,
            text_line_width: 200,
            text_background: 0x4000_0000,
            text_opacity: -1,
            text_style_flags: TextDisplayStyleFlags::empty(),
            block_state_id: 0,
        }
    }
}

impl DisplayMetadataDelta {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dirty.is_empty()
    }

    pub fn set_entity_flags(&mut self, flags: u8) -> &mut Self {
        self.entity_flags = flags;
        self.dirty |= DisplayDirtyMask::ENTITY_FLAGS;
        self
    }

    pub fn set_interpolation_delay(&mut self, delay_ticks: i32) -> &mut Self {
        self.interpolation_delay = delay_ticks;
        self
    }

    pub fn set_interpolation_duration(&mut self, duration_ticks: i32) -> &mut Self {
        self.interpolation_duration = duration_ticks;
        self.dirty |= DisplayDirtyMask::INTERPOLATION_DURATION;
        self
    }

    pub fn set_teleport_duration(&mut self, duration_ticks: i32) -> &mut Self {
        self.teleport_duration = duration_ticks;
        self.dirty |= DisplayDirtyMask::TELEPORT_DURATION;
        self
    }

    pub fn set_translation(&mut self, translation: Vec3) -> &mut Self {
        self.translation = translation;
        self.dirty |= DisplayDirtyMask::TRANSLATION;
        self
    }

    pub fn set_scale(&mut self, scale: Vec3) -> &mut Self {
        self.scale = scale;
        self.dirty |= DisplayDirtyMask::SCALE;
        self
    }

    pub fn set_left_rotation(&mut self, rotation: Quat) -> &mut Self {
        self.left_rotation = rotation;
        self.dirty |= DisplayDirtyMask::LEFT_ROTATION;
        self
    }

    pub fn set_billboard(&mut self, billboard: DisplayBillboard) -> &mut Self {
        self.billboard = billboard;
        self.dirty |= DisplayDirtyMask::BILLBOARD;
        self
    }

    pub fn set_brightness(&mut self, brightness: DisplayBrightness) -> &mut Self {
        self.brightness = brightness;
        self.dirty |= DisplayDirtyMask::BRIGHTNESS;
        self
    }

    pub fn set_view_range(&mut self, view_range: f32) -> &mut Self {
        self.view_range = view_range;
        self.dirty |= DisplayDirtyMask::VIEW_RANGE;
        self
    }

    pub fn set_shadow_radius(&mut self, radius: f32) -> &mut Self {
        self.shadow_radius = radius;
        self.dirty |= DisplayDirtyMask::SHADOW_RADIUS;
        self
    }

    pub fn set_shadow_strength(&mut self, strength: f32) -> &mut Self {
        self.shadow_strength = strength;
        self.dirty |= DisplayDirtyMask::SHADOW_STRENGTH;
        self
    }

    pub fn set_culling_width(&mut self, width: f32) -> &mut Self {
        self.culling_width = width;
        self.dirty |= DisplayDirtyMask::CULLING_WIDTH;
        self
    }

    pub fn set_culling_height(&mut self, height: f32) -> &mut Self {
        self.culling_height = height;
        self.dirty |= DisplayDirtyMask::CULLING_HEIGHT;
        self
    }

    pub fn set_culling_bounds(&mut self, width: f32, height: f32) -> &mut Self {
        self.set_culling_width(width).set_culling_height(height)
    }

    pub fn set_glow_color(&mut self, color_rgb: i32) -> &mut Self {
        self.glow_color = color_rgb;
        self.dirty |= DisplayDirtyMask::GLOW_COLOR;
        self
    }

    pub fn set_item_stack(&mut self, slot: ItemDisplaySlot) -> &mut Self {
        self.item_stack = Some(slot);
        self.dirty |= DisplayDirtyMask::ITEM_STACK;
        self
    }

    pub fn set_item_display_transform(&mut self, transform: ItemDisplayTransform) -> &mut Self {
        self.item_display_transform = transform;
        self.dirty |= DisplayDirtyMask::ITEM_DISPLAY_TRANSFORM;
        self
    }

    pub fn set_text(&mut self, text: NbtTag) -> &mut Self {
        self.text_content = Some(text);
        self.dirty |= DisplayDirtyMask::TEXT_CONTENT;
        self
    }

    pub fn set_text_line_width(&mut self, line_width: i32) -> &mut Self {
        self.text_line_width = line_width;
        self.dirty |= DisplayDirtyMask::TEXT_LINE_WIDTH;
        self
    }

    pub fn set_text_background(&mut self, argb: i32) -> &mut Self {
        self.text_background = argb;
        self.dirty |= DisplayDirtyMask::TEXT_BACKGROUND;
        self
    }

    pub fn set_text_opacity(&mut self, opacity: i8) -> &mut Self {
        self.text_opacity = opacity;
        self.dirty |= DisplayDirtyMask::TEXT_OPACITY;
        self
    }

    pub fn set_text_style_flags(&mut self, flags: TextDisplayStyleFlags) -> &mut Self {
        self.text_style_flags = flags;
        self.dirty |= DisplayDirtyMask::TEXT_STYLE_FLAGS;
        self
    }

    pub fn set_block_state(&mut self, block_state_id: i32) -> &mut Self {
        self.block_state_id = block_state_id;
        self.dirty |= DisplayDirtyMask::BLOCK_STATE;
        self
    }

    /// Encodes ONLY the changed metadata entries + `0xFF` terminator (without `entity_id`).
    ///
    /// Returns `Ok(false)` and writes nothing when `self.dirty` is empty.
    pub fn encode_metadata_body(&self, buf: &mut BytesMut) -> ProtocolResult<bool> {
        if self.dirty.is_empty() {
            return Ok(false);
        }

        let mut w = PacketWriter::new(buf);

        if self.dirty.contains(DisplayDirtyMask::ENTITY_FLAGS) {
            write_entry_header(
                &mut w,
                metadata_index::ENTITY_FLAGS,
                metadata_serializer::BYTE,
            );
            w.write_u8(self.entity_flags);
        }

        // CRITICAL JITTER-PREVENTION RULE:
        // Only emit `interpolation_delay` when at least one transform field actually changed!
        if self
            .dirty
            .intersects(DisplayDirtyMask::TRANSFORM_INTERPOLATED)
        {
            write_entry_header(
                &mut w,
                metadata_index::INTERPOLATION_DELAY,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.interpolation_delay);
        }

        if self
            .dirty
            .contains(DisplayDirtyMask::INTERPOLATION_DURATION)
        {
            write_entry_header(
                &mut w,
                metadata_index::INTERPOLATION_DURATION,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.interpolation_duration);
        }

        if self.dirty.contains(DisplayDirtyMask::TELEPORT_DURATION) {
            write_entry_header(
                &mut w,
                metadata_index::TELEPORT_DURATION,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.teleport_duration);
        }

        if self.dirty.contains(DisplayDirtyMask::TRANSLATION) {
            write_entry_header(
                &mut w,
                metadata_index::TRANSLATION,
                metadata_serializer::VECTOR3,
            );
            w.write_vec3(self.translation);
        }

        if self.dirty.contains(DisplayDirtyMask::SCALE) {
            write_entry_header(&mut w, metadata_index::SCALE, metadata_serializer::VECTOR3);
            w.write_vec3(self.scale);
        }

        if self.dirty.contains(DisplayDirtyMask::LEFT_ROTATION) {
            write_entry_header(
                &mut w,
                metadata_index::LEFT_ROTATION,
                metadata_serializer::QUATERNION,
            );
            w.write_quat(self.left_rotation);
        }

        // NOTE: metadata_index 14 (`right_rotation`) is intentionally omitted by design.

        if self.dirty.contains(DisplayDirtyMask::BILLBOARD) {
            write_entry_header(&mut w, metadata_index::BILLBOARD, metadata_serializer::BYTE);
            w.write_u8(self.billboard as u8);
        }

        if self.dirty.contains(DisplayDirtyMask::BRIGHTNESS) {
            write_entry_header(
                &mut w,
                metadata_index::BRIGHTNESS_OVERRIDE,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.brightness.0);
        }

        if self.dirty.contains(DisplayDirtyMask::VIEW_RANGE) {
            write_entry_header(
                &mut w,
                metadata_index::VIEW_RANGE,
                metadata_serializer::FLOAT,
            );
            w.write_f32(self.view_range);
        }

        if self.dirty.contains(DisplayDirtyMask::SHADOW_RADIUS) {
            write_entry_header(
                &mut w,
                metadata_index::SHADOW_RADIUS,
                metadata_serializer::FLOAT,
            );
            w.write_f32(self.shadow_radius);
        }

        if self.dirty.contains(DisplayDirtyMask::SHADOW_STRENGTH) {
            write_entry_header(
                &mut w,
                metadata_index::SHADOW_STRENGTH,
                metadata_serializer::FLOAT,
            );
            w.write_f32(self.shadow_strength);
        }

        if self.dirty.contains(DisplayDirtyMask::CULLING_WIDTH) {
            write_entry_header(
                &mut w,
                metadata_index::CULLING_WIDTH,
                metadata_serializer::FLOAT,
            );
            w.write_f32(self.culling_width);
        }

        if self.dirty.contains(DisplayDirtyMask::CULLING_HEIGHT) {
            write_entry_header(
                &mut w,
                metadata_index::CULLING_HEIGHT,
                metadata_serializer::FLOAT,
            );
            w.write_f32(self.culling_height);
        }

        if self.dirty.contains(DisplayDirtyMask::GLOW_COLOR) {
            write_entry_header(
                &mut w,
                metadata_index::GLOW_COLOR_OVERRIDE,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.glow_color);
        }

        // ItemDisplay subtype fields
        if self.dirty.contains(DisplayDirtyMask::ITEM_STACK) {
            write_entry_header(
                &mut w,
                metadata_index::ITEM_STACK,
                metadata_serializer::SLOT,
            );
            if let Some(slot) = &self.item_stack {
                slot.encode(w.inner_mut())?;
            } else {
                ItemDisplaySlot::empty().encode(w.inner_mut())?;
            }
        }

        if self
            .dirty
            .contains(DisplayDirtyMask::ITEM_DISPLAY_TRANSFORM)
        {
            write_entry_header(
                &mut w,
                metadata_index::ITEM_DISPLAY_TRANSFORM,
                metadata_serializer::BYTE,
            );
            w.write_u8(self.item_display_transform as u8);
        }

        // TextDisplay subtype fields
        if self.dirty.contains(DisplayDirtyMask::TEXT_CONTENT) {
            write_entry_header(
                &mut w,
                metadata_index::TEXT_CONTENT,
                metadata_serializer::TEXT_COMPONENT,
            );
            if let Some(text) = &self.text_content {
                text.encode_network(w.inner_mut())?;
            } else {
                NbtTag::text_literal("").encode_network(w.inner_mut())?;
            }
        }

        if self.dirty.contains(DisplayDirtyMask::TEXT_LINE_WIDTH) {
            write_entry_header(
                &mut w,
                metadata_index::TEXT_LINE_WIDTH,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.text_line_width);
        }

        if self.dirty.contains(DisplayDirtyMask::TEXT_BACKGROUND) {
            write_entry_header(
                &mut w,
                metadata_index::TEXT_BACKGROUND_COLOR,
                metadata_serializer::VARINT,
            );
            w.write_varint(self.text_background);
        }

        if self.dirty.contains(DisplayDirtyMask::TEXT_OPACITY) {
            write_entry_header(
                &mut w,
                metadata_index::TEXT_OPACITY,
                metadata_serializer::BYTE,
            );
            w.write_i8(self.text_opacity);
        }

        if self.dirty.contains(DisplayDirtyMask::TEXT_STYLE_FLAGS) {
            write_entry_header(
                &mut w,
                metadata_index::TEXT_STYLE_FLAGS,
                metadata_serializer::BYTE,
            );
            w.write_u8(self.text_style_flags.bits());
        }

        // BlockDisplay subtype field
        if self.dirty.contains(DisplayDirtyMask::BLOCK_STATE) {
            write_entry_header(
                &mut w,
                metadata_index::BLOCK_STATE,
                metadata_serializer::BLOCK_STATE,
            );
            w.write_varint(self.block_state_id);
        }

        w.write_u8(metadata_index::TERMINATOR);
        Ok(true)
    }

    /// Pre-bakes the metadata body (entries + `0xFF` terminator, excluding `entity_id`)
    /// into an immutable `Bytes` buffer for zero-math repeated animation playback.
    ///
    /// Returns `Ok(None)` if `self.dirty` is empty.
    pub fn bake_body(&self) -> ProtocolResult<Option<Bytes>> {
        if self.dirty.is_empty() {
            return Ok(None);
        }
        let mut buf = BytesMut::with_capacity(64);
        self.encode_metadata_body(&mut buf)?;
        Ok(Some(buf.freeze()))
    }

    /// Encodes a full `set_entity_data` packet body (`VarInt(entity_id)` + delta metadata + `0xFF`).
    ///
    /// Returns `Ok(false)` and writes nothing when `self.dirty` is empty.
    pub fn encode_set_entity_data(
        &self,
        entity_id: i32,
        buf: &mut BytesMut,
    ) -> ProtocolResult<bool> {
        if self.dirty.is_empty() {
            return Ok(false);
        }
        write_varint(entity_id, buf);
        self.encode_metadata_body(buf)
    }
}

#[inline]
fn write_entry_header(w: &mut PacketWriter<'_>, index: u8, serializer_id: i32) {
    w.write_u8(index);
    w.write_varint(serializer_id);
}

// ---------------------------------------------------------------------------
// SetEntityData & Pre-baked metadata body slicing
// ---------------------------------------------------------------------------

/// S2C `play/clientbound/minecraft:set_entity_data` wrapping a pre-encoded metadata body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetEntityData {
    pub entity_id: i32,
    /// Metadata entries ending with the `0xFF` terminator (e.g. from [`DisplayMetadataDelta::bake_body`]).
    pub metadata_body: Bytes,
}

impl ClientboundPacket for SetEntityData {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_ENTITY_DATA;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        encode_set_entity_data_with_prebaked_body(self.entity_id, &self.metadata_body, buf);
        Ok(())
    }
}

/// Encodes a `set_entity_data` packet body by prefixing `VarInt(entity_id)` onto an
/// already-baked metadata body slice (zero floating-point math, zero per-entity encoding).
///
/// `prebaked_body` should be produced by [`DisplayMetadataDelta::bake_body`] or
/// [`DisplayMetadataDelta::encode_metadata_body`] (which already ends with `0xFF`).
/// If `prebaked_body` is empty, writes the `0xFF` terminator defensively.
#[inline]
pub fn encode_set_entity_data_with_prebaked_body(
    entity_id: i32,
    prebaked_body: &[u8],
    out: &mut BytesMut,
) {
    out.reserve(5 + prebaked_body.len().max(1));
    write_varint(entity_id, out);
    if prebaked_body.is_empty() {
        out.put_u8(metadata_index::TERMINATOR);
    } else {
        debug_assert_eq!(
            prebaked_body.last().copied(),
            Some(metadata_index::TERMINATOR),
            "prebaked metadata body must end with 0xFF terminator"
        );
        out.extend_from_slice(prebaked_body);
    }
}

/// Frames a `set_entity_data` packet directly into `out` using a pre-baked metadata body slice.
pub fn encode_framed_set_entity_data_with_prebaked_body<C: Compressor>(
    framer: &PacketFramer<C>,
    entity_id: i32,
    prebaked_body: &[u8],
    payload_scratch: &mut BytesMut,
    out: &mut BytesMut,
) -> ProtocolResult<()> {
    payload_scratch.clear();
    encode_set_entity_data_with_prebaked_body(entity_id, prebaked_body, payload_scratch);
    framer.encode_raw(play::clientbound::SET_ENTITY_DATA, payload_scratch, out)
}

use super::inventory::{ItemStack as InventoryItemStack, ItemStackTemplate, ResolvableProfile};
use super::play_s2c_scoreboard_border::TrustedComponentWire;
use crate::types::{BlockPos, DEFAULT_MAX_ARRAY_LEN, PacketReader, ProtocolError};
use std::collections::{BTreeMap, BTreeSet};

const MAX_METADATA_BODY: usize = DEFAULT_MAX_ARRAY_LEN;
const MAX_METADATA_PARTICLES: usize = 1024;
fn metadata_invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn finite(value: f32) -> ProtocolResult<f32> {
    if !value.is_finite() {
        return Err(metadata_invalid(
            "nonfinite entity data float",
            value.to_bits() as i32,
        ));
    }
    Ok(value)
}
fn point3(v: Vec3) -> ProtocolResult<Vec3> {
    finite(v.x)?;
    finite(v.y)?;
    finite(v.z)?;
    Ok(v)
}
fn quat(q: Quat) -> ProtocolResult<Quat> {
    for x in q.to_array() {
        finite(x)?;
    }
    Ok(q)
}
fn state_id(id: i32) -> ProtocolResult<i32> {
    crate::generated::blocks::block_state_info(id)
        .ok_or(metadata_invalid("unknown metadata block state", id))?;
    Ok(id)
}
fn checked_pos(v: BlockPos) -> ProtocolResult<BlockPos> {
    if BlockPos::unpack(v.pack()) != v {
        return Err(metadata_invalid("metadata packed block position", v.y));
    }
    Ok(v)
}
fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
    if v < 0 {
        return Err(metadata_invalid(kind, v));
    }
    Ok(v)
}
fn metadata_text(s: &str) -> ProtocolResult<()> {
    if s.encode_utf16().count() > DEFAULT_MAX_STRING_CHARS || s.len() > DEFAULT_MAX_STRING_CHARS * 3
    {
        return Err(ProtocolError::LengthExceedsLimit {
            len: s.encode_utf16().count().max(s.len() / 3),
            max: DEFAULT_MAX_STRING_CHARS,
        });
    }
    Ok(())
}
/// Exact trusted StringTag literal, using Java modified UTF-8. Rich
/// Components need the registry-aware Component codec; do not guess
/// their boundary or reinterpret arbitrary NBT as a valid Component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataLiteralComponent(pub String);
impl MetadataLiteralComponent {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let tag = r.read_u8()?;
        if tag != 8 {
            return Err(metadata_invalid(
                "metadata Component requires native rich codec",
                tag.into(),
            ));
        }
        let n = usize::from(r.read_u16()?);
        let raw = r.read_bytes(n)?;
        let mut units = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            let b = raw[i];
            i += 1;
            let mut continuation = || -> ProtocolResult<u8> {
                let v = *raw
                    .get(i)
                    .ok_or_else(|| ProtocolError::Nbt("truncated MUTF-8".into()))?;
                if v & 0xc0 != 0x80 {
                    return Err(ProtocolError::Nbt("invalid MUTF-8 continuation".into()));
                }
                i += 1;
                Ok(v & 0x3f)
            };
            let unit = match b {
                1..=0x7f => u16::from(b),
                0xc0..=0xdf => {
                    let v = (u16::from(b & 0x1f) << 6) | u16::from(continuation()?);
                    if v != 0 && v < 0x80 {
                        return Err(ProtocolError::Nbt("overlong MUTF-8".into()));
                    }
                    v
                }
                0xe0..=0xef => {
                    let h = continuation()?;
                    let l = continuation()?;
                    let v = (u16::from(b & 15) << 12) | (u16::from(h) << 6) | u16::from(l);
                    if v < 0x800 {
                        return Err(ProtocolError::Nbt("overlong MUTF-8".into()));
                    }
                    v
                }
                invalid => return Err(metadata_invalid("invalid MUTF-8 lead", i32::from(invalid))),
            };
            units.push(unit);
        }
        Ok(Self(String::from_utf16(&units).map_err(|_| {
            ProtocolError::Nbt("unpaired MUTF-8 surrogate".into())
        })?))
    }
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        let literal = TrustedComponentWire::literal(&self.0)?;
        out.extend_from_slice(literal.raw());
        Ok(())
    }
}
fn read_optional<T>(
    r: &mut PacketReader<'_>,
    f: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<Option<T>> {
    if r.read_bool()? {
        Ok(Some(f(r)?))
    } else {
        Ok(None)
    }
}
fn write_optional<T>(
    out: &mut BytesMut,
    value: Option<&T>,
    f: impl FnOnce(&T, &mut BytesMut) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    out.put_u8(u8::from(value.is_some()));
    if let Some(v) = value {
        f(v, out)?;
    }
    Ok(())
}
macro_rules! metadata_enum{
    ($name:ident {$($variant:ident=$id:literal),+$(,)?})=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq)] #[repr(i32)]
        pub enum $name{$($variant=$id),+}
        impl $name{
            fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
                match r.read_varint()?{$($id=>Ok(Self::$variant),)+value=>Err(metadata_invalid(stringify!($name),value))}
            }
            fn write(self,out:&mut BytesMut){write_varint(self as i32,out);}
        }
    }
}
metadata_enum!(MetadataDirection{Down=0,Up=1,North=2,South=3,West=4,East=5});
metadata_enum!(MetadataPose{Standing=0,FallFlying=1,Sleeping=2,Swimming=3,SpinAttack=4,Crouching=5,LongJumping=6,Dying=7,Croaking=8,UsingTongue=9,Sitting=10,Roaring=11,Sniffing=12,Emerging=13,Digging=14,Sliding=15,Shooting=16,Inhaling=17});
metadata_enum!(MetadataSnifferState{Idling=0,FeelingHappy=1,Scenting=2,Sniffing=3,Searching=4,Digging=5,Rising=6});
metadata_enum!(MetadataArmadilloState{Idle=0,Rolling=1,Scared=2,Unrolling=3});
metadata_enum!(MetadataCopperGolemState{Idle=0,GettingItem=1,GettingNoItem=2,DroppingItem=3,DroppingNoItem=4});
metadata_enum!(MetadataWeatheringCopperState{Unaffected=0,Exposed=1,Weathered=2,Oxidized=3});
metadata_enum!(MetadataHumanoidArm{Left=0,Right=1});
metadata_enum!(MetadataDyeColor{White=0,Orange=1,Magenta=2,LightBlue=3,Yellow=4,Lime=5,Pink=6,Gray=7,LightGray=8,Cyan=9,Purple=10,Blue=11,Brown=12,Green=13,Red=14,Black=15});

/// Dynamic synchronized registries are not in the static registries report.
/// Pass the exact owner snapshot for any of these IDs; absence fails closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MetadataRegistry {
    CatVariant,
    CatSoundVariant,
    CowVariant,
    CowSoundVariant,
    WolfVariant,
    WolfSoundVariant,
    FrogVariant,
    PigVariant,
    PigSoundVariant,
    ChickenVariant,
    ChickenSoundVariant,
    ZombieNautilusVariant,
    PaintingVariant,
}
#[derive(Clone, Debug, Default)]
pub struct MetadataRegistryContext {
    entries: BTreeMap<MetadataRegistry, BTreeSet<i32>>,
}
impl MetadataRegistryContext {
    pub fn new(entries: BTreeMap<MetadataRegistry, BTreeSet<i32>>) -> ProtocolResult<Self> {
        for ids in entries.values() {
            if ids.len() > 65536 || ids.iter().enumerate().any(|(i, &id)| i as i32 != id) {
                return Err(metadata_invalid("invalid metadata registry context", -1));
            }
        }
        Ok(Self { entries })
    }
    fn check(&self, registry: MetadataRegistry, id: i32) -> ProtocolResult<i32> {
        if !self
            .entries
            .get(&registry)
            .is_some_and(|ids| ids.contains(&id))
        {
            return Err(metadata_invalid(
                "missing metadata registry context or holder",
                id,
            ));
        }
        Ok(id)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataVillagerData {
    pub villager_type: i32,
    pub profession: i32,
    pub level: i32,
}
impl MetadataVillagerData {
    fn valid(&self) -> ProtocolResult<()> {
        if registries::villager_type::by_id(self.villager_type).is_none()
            || registries::villager_profession::by_id(self.profession).is_none()
            || !(1..=5).contains(&self.level)
        {
            return Err(metadata_invalid("invalid villager metadata", self.level));
        }
        Ok(())
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            villager_type: r.read_varint()?,
            profession: r.read_varint()?,
            level: r.read_varint()?,
        };
        v.valid()?;
        Ok(v)
    }
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.valid()?;
        write_varint(self.villager_type, out);
        write_varint(self.profession, out);
        write_varint(self.level, out);
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataGlobalPos {
    pub dimension: Identifier,
    pub pos: BlockPos,
}
impl MetadataGlobalPos {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            dimension: r.read_identifier()?,
            pos: r.read_block_pos()?,
        })
    }
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(out);
        w.write_identifier(&self.dimension)?;
        w.write_block_pos(checked_pos(self.pos)?);
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataPaintingVariant {
    Reference(i32),
    Direct {
        width: i32,
        height: i32,
        asset_id: Identifier,
        title: Option<MetadataLiteralComponent>,
        author: Option<MetadataLiteralComponent>,
    },
}
impl MetadataPaintingVariant {
    fn read(r: &mut PacketReader<'_>, ctx: &MetadataRegistryContext) -> ProtocolResult<Self> {
        let tag = nonnegative(r.read_varint()?, "painting holder")?;
        if tag != 0 {
            return Ok(Self::Reference(
                ctx.check(MetadataRegistry::PaintingVariant, tag - 1)?,
            ));
        }
        let width = r.read_varint()?;
        let height = r.read_varint()?;
        if width <= 0 || height <= 0 {
            return Err(metadata_invalid("painting dimensions", width.min(height)));
        }
        let asset_id = r.read_identifier()?;
        let title = read_optional(r, MetadataLiteralComponent::read)?;
        let author = read_optional(r, MetadataLiteralComponent::read)?;
        Ok(Self::Direct {
            width,
            height,
            asset_id,
            title,
            author,
        })
    }
    fn write(&self, out: &mut BytesMut, ctx: &MetadataRegistryContext) -> ProtocolResult<()> {
        match self {
            Self::Reference(id) => {
                let n = ctx
                    .check(MetadataRegistry::PaintingVariant, *id)?
                    .checked_add(1)
                    .ok_or(metadata_invalid("painting holder overflow", *id))?;
                write_varint(n, out);
            }
            Self::Direct {
                width,
                height,
                asset_id,
                title,
                author,
            } => {
                if *width <= 0 || *height <= 0 {
                    return Err(metadata_invalid(
                        "painting dimensions",
                        (*width).min(*height),
                    ));
                }
                write_varint(0, out);
                write_varint(*width, out);
                write_varint(*height, out);
                PacketWriter::new(out).write_identifier(asset_id)?;
                write_optional(out, title.as_ref(), MetadataLiteralComponent::write)?;
                write_optional(out, author.as_ref(), MetadataLiteralComponent::write)?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum MetadataPositionSource {
    Block(BlockPos),
    Entity { entity_id: i32, y_offset: f32 },
}
impl MetadataPositionSource {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Block(r.read_block_pos()?)),
            1 => Ok(Self::Entity {
                entity_id: nonnegative(r.read_varint()?, "particle position entity")?,
                y_offset: finite(r.read_f32()?)?,
            }),
            invalid => Err(metadata_invalid("particle position source", invalid)),
        }
    }
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Block(pos) => {
                write_varint(0, out);
                out.put_i64(checked_pos(*pos)?.pack());
            }
            Self::Entity {
                entity_id,
                y_offset,
            } => {
                write_varint(1, out);
                write_varint(nonnegative(*entity_id, "particle position entity")?, out);
                out.put_f32(finite(*y_offset)?);
            }
        }
        Ok(())
    }
}
// All 106 SimpleParticleType registrations were identified by the actual
// register(String,bool) descriptor in ParticleTypes.<clinit>.
const SIMPLE_PARTICLES: &[&str] = &[
    "angry_villager",
    "bubble",
    "sulfur_bubbles",
    "noxious_gas",
    "noxious_gas_cloud",
    "cloud",
    "copper_fire_flame",
    "crit",
    "damage_indicator",
    "dripping_lava",
    "falling_lava",
    "landing_lava",
    "dripping_water",
    "falling_water",
    "elder_guardian",
    "enchanted_hit",
    "enchant",
    "end_rod",
    "explosion_emitter",
    "explosion",
    "gust",
    "small_gust",
    "gust_emitter_large",
    "gust_emitter_small",
    "sonic_boom",
    "firework",
    "fishing",
    "flame",
    "infested",
    "cherry_leaves",
    "pale_oak_leaves",
    "red_poplar_leaves",
    "orange_poplar_leaves",
    "yellow_poplar_leaves",
    "sculk_soul",
    "sculk_charge_pop",
    "soul_fire_flame",
    "soul",
    "happy_villager",
    "composter",
    "heart",
    "pause_mob_growth",
    "reset_mob_growth",
    "item_slime",
    "item_cobweb",
    "item_snowball",
    "large_smoke",
    "lava",
    "mycelium",
    "note",
    "poof",
    "portal",
    "rain",
    "smoke",
    "white_smoke",
    "sneeze",
    "spit",
    "squid_ink",
    "sweep_attack",
    "totem_of_undying",
    "underwater",
    "splash",
    "witch",
    "bubble_pop",
    "current_down",
    "bubble_column_up",
    "nautilus",
    "dolphin",
    "campfire_cosy_smoke",
    "campfire_signal_smoke",
    "dripping_honey",
    "falling_honey",
    "landing_honey",
    "falling_nectar",
    "falling_spore_blossom",
    "ash",
    "crimson_spore",
    "warped_spore",
    "spore_blossom_air",
    "dripping_obsidian_tear",
    "falling_obsidian_tear",
    "landing_obsidian_tear",
    "reverse_portal",
    "white_ash",
    "small_flame",
    "snowflake",
    "dripping_dripstone_lava",
    "falling_dripstone_lava",
    "dripping_dripstone_water",
    "falling_dripstone_water",
    "glow_squid_ink",
    "glow",
    "wax_on",
    "wax_off",
    "electric_spark",
    "scrape",
    "egg_crack",
    "dust_plume",
    "trial_spawner_detection",
    "trial_spawner_detection_ominous",
    "vault_connection",
    "ominous_spawning",
    "raid_omen",
    "trial_omen",
    "firefly",
    "sulfur_cube_goo",
];
#[derive(Clone, Debug, PartialEq)]
pub enum MetadataParticlePayload {
    Simple,
    BlockState(i32),
    Geyser(i32),
    GeyserBase {
        color: i32,
        value: f32,
    },
    Power(f32),
    Dust {
        color: i32,
        scale: f32,
    },
    DustTransition {
        from: i32,
        to: i32,
        scale: f32,
    },
    Color(i32),
    Spell {
        color: i32,
        power: f32,
    },
    SculkCharge(f32),
    Item(ItemStackTemplate),
    Vibration {
        source: MetadataPositionSource,
        arrival_ticks: i32,
    },
    Trail {
        target: DVec3,
        color: i32,
        duration: i32,
    },
    Shriek(i32),
}
#[derive(Clone, Debug, PartialEq)]
pub struct MetadataParticle {
    pub type_id: i32,
    pub payload: MetadataParticlePayload,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ParticleLayout {
    Simple,
    Block,
    Geyser,
    GeyserBase,
    Power,
    Dust,
    DustTransition,
    Color,
    Spell,
    Sculk,
    Item,
    Vibration,
    Trail,
    Shriek,
}
fn particle_layout(id: i32) -> ProtocolResult<ParticleLayout> {
    use ParticleLayout::*;
    let name = registries::particle_type::by_id(id)
        .ok_or(metadata_invalid("unknown metadata particle", id))?;
    let name = name
        .strip_prefix("minecraft:")
        .ok_or(metadata_invalid("particle namespace", id))?;
    Ok(match name {
        "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble" => Block,
        "geyser" | "geyser_plume" => Geyser,
        "geyser_base" | "geyser_poof" => GeyserBase,
        "dragon_breath" => Power,
        "dust" => Dust,
        "dust_color_transition" => DustTransition,
        "entity_effect" | "tinted_leaves" | "flash" => Color,
        "effect" | "instant_effect" => Spell,
        "sculk_charge" => Sculk,
        "item" => Item,
        "vibration" => Vibration,
        "trail" => Trail,
        "shriek" => Shriek,
        n if SIMPLE_PARTICLES.contains(&n) => Simple,
        n => {
            return Err(ProtocolError::Nbt(format!(
                "unverified registered metadata particle {n}"
            )));
        }
    })
}
fn template_check(v: &ItemStackTemplate) -> ProtocolResult<()> {
    if registries::item::by_id(v.item_id).is_none() {
        return Err(metadata_invalid("particle item ID", v.item_id));
    }
    Ok(())
}
impl MetadataParticle {
    /// Reads exactly one registered particle: its VarInt selector and options.
    /// The enclosing reader owns any following packet fields.
    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        use MetadataParticlePayload as P;
        let type_id = r.read_varint()?;
        let payload = match particle_layout(type_id)? {
            ParticleLayout::Simple => P::Simple,
            ParticleLayout::Block => P::BlockState(state_id(r.read_varint()?)?),
            ParticleLayout::Geyser => P::Geyser(r.read_i32()?),
            ParticleLayout::GeyserBase => P::GeyserBase {
                color: r.read_i32()?,
                value: finite(r.read_f32()?)?,
            },
            ParticleLayout::Power => P::Power(finite(r.read_f32()?)?),
            ParticleLayout::Dust => P::Dust {
                color: r.read_i32()?,
                scale: finite(r.read_f32()?)?,
            },
            ParticleLayout::DustTransition => P::DustTransition {
                from: r.read_i32()?,
                to: r.read_i32()?,
                scale: finite(r.read_f32()?)?,
            },
            ParticleLayout::Color => P::Color(r.read_i32()?),
            ParticleLayout::Spell => P::Spell {
                color: r.read_i32()?,
                power: finite(r.read_f32()?)?,
            },
            ParticleLayout::Sculk => P::SculkCharge(finite(r.read_f32()?)?),
            ParticleLayout::Item => {
                let v = ItemStackTemplate::read(r)?;
                template_check(&v)?;
                P::Item(v)
            }
            ParticleLayout::Vibration => P::Vibration {
                source: MetadataPositionSource::read(r)?,
                arrival_ticks: nonnegative(r.read_varint()?, "particle arrival ticks")?,
            },
            ParticleLayout::Trail => {
                let target = DVec3::new(r.read_f64()?, r.read_f64()?, r.read_f64()?);
                if !target.is_finite() {
                    return Err(metadata_invalid("particle trail target", type_id));
                }
                P::Trail {
                    target,
                    color: r.read_i32()?,
                    duration: nonnegative(r.read_varint()?, "particle trail duration")?,
                }
            }
            ParticleLayout::Shriek => {
                P::Shriek(nonnegative(r.read_varint()?, "particle shriek delay")?)
            }
        };
        Ok(Self { type_id, payload })
    }
    /// Writes the type selector and matching typed, unframed options.
    /// Rejects a registry/layout mismatch or invalid nested payload.
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        use MetadataParticlePayload as P;
        let actual = match &self.payload {
            P::Simple => ParticleLayout::Simple,
            P::BlockState(_) => ParticleLayout::Block,
            P::Geyser(_) => ParticleLayout::Geyser,
            P::GeyserBase { .. } => ParticleLayout::GeyserBase,
            P::Power(_) => ParticleLayout::Power,
            P::Dust { .. } => ParticleLayout::Dust,
            P::DustTransition { .. } => ParticleLayout::DustTransition,
            P::Color(_) => ParticleLayout::Color,
            P::Spell { .. } => ParticleLayout::Spell,
            P::SculkCharge(_) => ParticleLayout::Sculk,
            P::Item(_) => ParticleLayout::Item,
            P::Vibration { .. } => ParticleLayout::Vibration,
            P::Trail { .. } => ParticleLayout::Trail,
            P::Shriek(_) => ParticleLayout::Shriek,
        };
        if particle_layout(self.type_id)? != actual {
            return Err(metadata_invalid(
                "metadata particle layout mismatch",
                self.type_id,
            ));
        }
        write_varint(self.type_id, out);
        match &self.payload {
            P::Simple => {}
            P::BlockState(id) => write_varint(state_id(*id)?, out),
            P::Geyser(v) | P::Color(v) => out.put_i32(*v),
            P::GeyserBase { color, value } => {
                out.put_i32(*color);
                out.put_f32(finite(*value)?);
            }
            P::Power(v) | P::SculkCharge(v) => out.put_f32(finite(*v)?),
            P::Dust { color, scale } => {
                out.put_i32(*color);
                out.put_f32(finite(*scale)?);
            }
            P::DustTransition { from, to, scale } => {
                out.put_i32(*from);
                out.put_i32(*to);
                out.put_f32(finite(*scale)?);
            }
            P::Spell { color, power } => {
                out.put_i32(*color);
                out.put_f32(finite(*power)?);
            }
            P::Item(v) => {
                template_check(v)?;
                v.write(out)?;
            }
            P::Vibration {
                source,
                arrival_ticks,
            } => {
                source.write(out)?;
                write_varint(nonnegative(*arrival_ticks, "particle arrival ticks")?, out);
            }
            P::Trail {
                target,
                color,
                duration,
            } => {
                if !target.is_finite() {
                    return Err(metadata_invalid("particle trail target", self.type_id));
                }
                for v in target.to_array() {
                    out.put_f64(v);
                }
                out.put_i32(*color);
                write_varint(nonnegative(*duration, "particle trail duration")?, out);
            }
            P::Shriek(v) => write_varint(nonnegative(*v, "particle shriek delay")?, out),
        }
        Ok(())
    }
}

/// IDs follow actual registerSerializer calls, not declaration order:
/// EntityDataSerializers.<clinit> offsets 466..727, nested 26.3 JAR
/// SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
#[derive(Clone, Debug, PartialEq)]
pub enum EntityDataValue {
    Byte(i8),
    Int(i32),
    Long(i64),
    Float(f32),
    String(String),
    Component(MetadataLiteralComponent),
    OptionalComponent(Option<MetadataLiteralComponent>),
    ItemStack(InventoryItemStack),
    Boolean(bool),
    Rotations(Vec3),
    BlockPos(BlockPos),
    OptionalBlockPos(Option<BlockPos>),
    Direction(MetadataDirection),
    OptionalLivingEntityReference(Option<Uuid>),
    BlockState(i32),
    OptionalBlockState(Option<i32>),
    Particle(MetadataParticle),
    Particles(Vec<MetadataParticle>),
    VillagerData(MetadataVillagerData),
    OptionalUnsignedInt(Option<i32>),
    Pose(MetadataPose),
    CatVariant(i32),
    CatSoundVariant(i32),
    CowVariant(i32),
    CowSoundVariant(i32),
    WolfVariant(i32),
    WolfSoundVariant(i32),
    FrogVariant(i32),
    PigVariant(i32),
    PigSoundVariant(i32),
    ChickenVariant(i32),
    ChickenSoundVariant(i32),
    ZombieNautilusVariant(i32),
    OptionalGlobalPos(Option<MetadataGlobalPos>),
    PaintingVariant(MetadataPaintingVariant),
    SnifferState(MetadataSnifferState),
    ArmadilloState(MetadataArmadilloState),
    CopperGolemState(MetadataCopperGolemState),
    WeatheringCopperState(MetadataWeatheringCopperState),
    Vector3(Vec3),
    Quaternion(Quat),
    ResolvableProfile(ResolvableProfile),
    HumanoidArm(MetadataHumanoidArm),
    DyeColor(MetadataDyeColor),
}
impl EntityDataValue {
    pub const fn serializer_id(&self) -> i32 {
        match self {
            Self::Byte(_) => 0,
            Self::Int(_) => 1,
            Self::Long(_) => 2,
            Self::Float(_) => 3,
            Self::String(_) => 4,
            Self::Component(_) => 5,
            Self::OptionalComponent(_) => 6,
            Self::ItemStack(_) => 7,
            Self::Boolean(_) => 8,
            Self::Rotations(_) => 9,
            Self::BlockPos(_) => 10,
            Self::OptionalBlockPos(_) => 11,
            Self::Direction(_) => 12,
            Self::OptionalLivingEntityReference(_) => 13,
            Self::BlockState(_) => 14,
            Self::OptionalBlockState(_) => 15,
            Self::Particle(_) => 16,
            Self::Particles(_) => 17,
            Self::VillagerData(_) => 18,
            Self::OptionalUnsignedInt(_) => 19,
            Self::Pose(_) => 20,
            Self::CatVariant(_) => 21,
            Self::CatSoundVariant(_) => 22,
            Self::CowVariant(_) => 23,
            Self::CowSoundVariant(_) => 24,
            Self::WolfVariant(_) => 25,
            Self::WolfSoundVariant(_) => 26,
            Self::FrogVariant(_) => 27,
            Self::PigVariant(_) => 28,
            Self::PigSoundVariant(_) => 29,
            Self::ChickenVariant(_) => 30,
            Self::ChickenSoundVariant(_) => 31,
            Self::ZombieNautilusVariant(_) => 32,
            Self::OptionalGlobalPos(_) => 33,
            Self::PaintingVariant(_) => 34,
            Self::SnifferState(_) => 35,
            Self::ArmadilloState(_) => 36,
            Self::CopperGolemState(_) => 37,
            Self::WeatheringCopperState(_) => 38,
            Self::Vector3(_) => 39,
            Self::Quaternion(_) => 40,
            Self::ResolvableProfile(_) => 41,
            Self::HumanoidArm(_) => 42,
            Self::DyeColor(_) => 43,
        }
    }
    pub fn read(
        serializer: i32,
        r: &mut PacketReader<'_>,
        ctx: &MetadataRegistryContext,
    ) -> ProtocolResult<Self> {
        let v = match serializer {
            0 => Self::Byte(r.read_i8()?),
            1 => Self::Int(r.read_varint()?),
            2 => Self::Long(r.read_varlong()?),
            3 => Self::Float(finite(r.read_f32()?)?),
            4 => {
                let v = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
                metadata_text(&v)?;
                Self::String(v)
            }
            5 => Self::Component(MetadataLiteralComponent::read(r)?),
            6 => Self::OptionalComponent(read_optional(r, MetadataLiteralComponent::read)?),
            7 => {
                let v = InventoryItemStack::read(r)?;
                validate_metadata_stack(&v)?;
                Self::ItemStack(v)
            }
            8 => Self::Boolean(r.read_bool()?),
            9 => Self::Rotations(point3(r.read_vec3()?)?),
            10 => Self::BlockPos(r.read_block_pos()?),
            11 => Self::OptionalBlockPos(read_optional(r, |r| r.read_block_pos())?),
            12 => Self::Direction(MetadataDirection::read(r)?),
            13 => Self::OptionalLivingEntityReference(read_optional(r, |r| r.read_uuid())?),
            14 => Self::BlockState(state_id(r.read_varint()?)?),
            15 => {
                let n = r.read_varint()?;
                Self::OptionalBlockState(if n == 0 { None } else { Some(state_id(n)?) })
            }
            16 => Self::Particle(MetadataParticle::read(r)?),
            17 => {
                let n = nonnegative(r.read_varint()?, "metadata particle list count")? as usize;
                if n > MAX_METADATA_PARTICLES {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: n,
                        max: MAX_METADATA_PARTICLES,
                    });
                }
                let mut parts = Vec::with_capacity(n);
                for _ in 0..n {
                    parts.push(MetadataParticle::read(r)?);
                }
                Self::Particles(parts)
            }
            18 => Self::VillagerData(MetadataVillagerData::read(r)?),
            19 => {
                let wire = r.read_varint()?;
                let value = wire.wrapping_sub(1);
                Self::OptionalUnsignedInt(if wire == 0 {
                    None
                } else {
                    Some(nonnegative(value, "optional unsigned int")?)
                })
            }
            20 => Self::Pose(MetadataPose::read(r)?),
            21 => Self::CatVariant(ctx.check(MetadataRegistry::CatVariant, r.read_varint()?)?),
            22 => Self::CatSoundVariant(
                ctx.check(MetadataRegistry::CatSoundVariant, r.read_varint()?)?,
            ),
            23 => Self::CowVariant(ctx.check(MetadataRegistry::CowVariant, r.read_varint()?)?),
            24 => Self::CowSoundVariant(
                ctx.check(MetadataRegistry::CowSoundVariant, r.read_varint()?)?,
            ),
            25 => Self::WolfVariant(ctx.check(MetadataRegistry::WolfVariant, r.read_varint()?)?),
            26 => Self::WolfSoundVariant(
                ctx.check(MetadataRegistry::WolfSoundVariant, r.read_varint()?)?,
            ),
            27 => Self::FrogVariant(ctx.check(MetadataRegistry::FrogVariant, r.read_varint()?)?),
            28 => Self::PigVariant(ctx.check(MetadataRegistry::PigVariant, r.read_varint()?)?),
            29 => Self::PigSoundVariant(
                ctx.check(MetadataRegistry::PigSoundVariant, r.read_varint()?)?,
            ),
            30 => {
                Self::ChickenVariant(ctx.check(MetadataRegistry::ChickenVariant, r.read_varint()?)?)
            }
            31 => Self::ChickenSoundVariant(
                ctx.check(MetadataRegistry::ChickenSoundVariant, r.read_varint()?)?,
            ),
            32 => Self::ZombieNautilusVariant(
                ctx.check(MetadataRegistry::ZombieNautilusVariant, r.read_varint()?)?,
            ),
            33 => Self::OptionalGlobalPos(read_optional(r, MetadataGlobalPos::read)?),
            34 => Self::PaintingVariant(MetadataPaintingVariant::read(r, ctx)?),
            35 => Self::SnifferState(MetadataSnifferState::read(r)?),
            36 => Self::ArmadilloState(MetadataArmadilloState::read(r)?),
            37 => Self::CopperGolemState(MetadataCopperGolemState::read(r)?),
            38 => Self::WeatheringCopperState(MetadataWeatheringCopperState::read(r)?),
            39 => Self::Vector3(point3(r.read_vec3()?)?),
            40 => Self::Quaternion(quat(r.read_quat()?)?),
            41 => Self::ResolvableProfile(ResolvableProfile::read(r)?),
            42 => Self::HumanoidArm(MetadataHumanoidArm::read(r)?),
            43 => Self::DyeColor(MetadataDyeColor::read(r)?),
            invalid => return Err(metadata_invalid("unknown EntityDataSerializer", invalid)),
        };
        Ok(v)
    }
    fn write(&self, out: &mut BytesMut, ctx: &MetadataRegistryContext) -> ProtocolResult<()> {
        match self {
            Self::Byte(v) => out.put_i8(*v),
            Self::Int(v) => write_varint(*v, out),
            Self::Long(v) => PacketWriter::new(out).write_varlong(*v),
            Self::Float(v) => out.put_f32(finite(*v)?),
            Self::String(v) => {
                metadata_text(v)?;
                PacketWriter::new(out).write_string(v, DEFAULT_MAX_STRING_CHARS)?;
            }
            Self::Component(v) => v.write(out)?,
            Self::OptionalComponent(v) => {
                write_optional(out, v.as_ref(), MetadataLiteralComponent::write)?
            }
            Self::ItemStack(v) => {
                validate_metadata_stack(v)?;
                v.write(out)?;
            }
            Self::Boolean(v) => out.put_u8(u8::from(*v)),
            Self::Rotations(v) | Self::Vector3(v) => PacketWriter::new(out).write_vec3(point3(*v)?),
            Self::BlockPos(v) => out.put_i64(checked_pos(*v)?.pack()),
            Self::OptionalBlockPos(v) => write_optional(out, v.as_ref(), |p, o| {
                o.put_i64(checked_pos(*p)?.pack());
                Ok(())
            })?,
            Self::Direction(v) => v.write(out),
            Self::OptionalLivingEntityReference(v) => write_optional(out, v.as_ref(), |v, o| {
                o.extend_from_slice(v.as_bytes());
                Ok(())
            })?,
            Self::BlockState(v) => write_varint(state_id(*v)?, out),
            Self::OptionalBlockState(v) => {
                let id = match v {
                    None => 0,
                    Some(id) => {
                        let id = state_id(*id)?;
                        if id == 0 {
                            return Err(metadata_invalid("optional block state zero sentinel", id));
                        }
                        id
                    }
                };
                write_varint(id, out);
            }
            Self::Particle(v) => v.write(out)?,
            Self::Particles(v) => {
                if v.len() > MAX_METADATA_PARTICLES {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: v.len(),
                        max: MAX_METADATA_PARTICLES,
                    });
                }
                write_varint(v.len() as i32, out);
                for p in v {
                    p.write(out)?;
                }
            }
            Self::VillagerData(v) => v.write(out)?,
            Self::OptionalUnsignedInt(v) => write_varint(
                match v {
                    None => 0,
                    Some(a) => nonnegative(*a, "optional unsigned int")?.wrapping_add(1),
                },
                out,
            ),
            Self::Pose(v) => v.write(out),
            Self::CatVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::CatVariant, *id)?, out)
            }
            Self::CatSoundVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::CatSoundVariant, *id)?, out)
            }
            Self::CowVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::CowVariant, *id)?, out)
            }
            Self::CowSoundVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::CowSoundVariant, *id)?, out)
            }
            Self::WolfVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::WolfVariant, *id)?, out)
            }
            Self::WolfSoundVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::WolfSoundVariant, *id)?, out)
            }
            Self::FrogVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::FrogVariant, *id)?, out)
            }
            Self::PigVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::PigVariant, *id)?, out)
            }
            Self::PigSoundVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::PigSoundVariant, *id)?, out)
            }
            Self::ChickenVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::ChickenVariant, *id)?, out)
            }
            Self::ChickenSoundVariant(id) => {
                write_varint(ctx.check(MetadataRegistry::ChickenSoundVariant, *id)?, out)
            }
            Self::ZombieNautilusVariant(id) => write_varint(
                ctx.check(MetadataRegistry::ZombieNautilusVariant, *id)?,
                out,
            ),
            Self::OptionalGlobalPos(v) => {
                write_optional(out, v.as_ref(), MetadataGlobalPos::write)?
            }
            Self::PaintingVariant(v) => v.write(out, ctx)?,
            Self::SnifferState(v) => v.write(out),
            Self::ArmadilloState(v) => v.write(out),
            Self::CopperGolemState(v) => v.write(out),
            Self::WeatheringCopperState(v) => v.write(out),
            Self::Quaternion(v) => PacketWriter::new(out).write_quat(quat(*v)?),
            Self::ResolvableProfile(v) => v.write(out)?,
            Self::HumanoidArm(v) => v.write(out),
            Self::DyeColor(v) => v.write(out),
        }
        Ok(())
    }
}
fn validate_metadata_stack(v: &InventoryItemStack) -> ProtocolResult<()> {
    match v {
        InventoryItemStack::Present { item_id, .. }
            if registries::item::by_id(*item_id).is_none() =>
        {
            Err(metadata_invalid("unknown metadata item", *item_id))
        }
        InventoryItemStack::Present { .. } | InventoryItemStack::Empty => Ok(()),
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct EntityDataEntry {
    pub index: u8,
    pub value: EntityDataValue,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SetEntityDataTyped {
    pub entity_id: i32,
    pub entries: Vec<EntityDataEntry>,
}
impl SetEntityDataTyped {
    /// Full body, not a streaming prefix; 255 terminates, not an index.
    pub fn decode_body(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::decode_with_context(reader, &MetadataRegistryContext::default())
    }
    pub fn decode_with_context(
        reader: &mut PacketReader<'_>,
        ctx: &MetadataRegistryContext,
    ) -> ProtocolResult<Self> {
        if reader.remaining() > MAX_METADATA_BODY {
            return Err(ProtocolError::LengthExceedsLimit {
                len: reader.remaining(),
                max: MAX_METADATA_BODY,
            });
        }
        let entity_id = nonnegative(reader.read_varint()?, "metadata entity")?;
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        loop {
            let index = reader.read_u8()?;
            if index == 255 {
                break;
            }
            if !seen.insert(index) {
                return Err(metadata_invalid(
                    "duplicate entity data index",
                    index.into(),
                ));
            }
            let serializer = reader.read_varint()?;
            let value = EntityDataValue::read(serializer, reader, ctx)?;
            entries.push(EntityDataEntry { index, value });
        }
        if !reader.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id: Self::PACKET_ID,
                remaining: reader.remaining(),
            });
        }
        Ok(Self { entity_id, entries })
    }
    pub fn encode_body(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_with_context(out, &MetadataRegistryContext::default())
    }
    pub fn encode_with_context(
        &self,
        out: &mut BytesMut,
        ctx: &MetadataRegistryContext,
    ) -> ProtocolResult<()> {
        if self.entries.len() > 255 {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.entries.len(),
                max: 255,
            });
        }
        let mut temp = BytesMut::new();
        write_varint(nonnegative(self.entity_id, "metadata entity")?, &mut temp);
        let mut seen = BTreeSet::new();
        for entry in &self.entries {
            if entry.index == 255 || !seen.insert(entry.index) {
                return Err(metadata_invalid(
                    "invalid or duplicate entity data index",
                    entry.index.into(),
                ));
            }
            temp.put_u8(entry.index);
            write_varint(entry.value.serializer_id(), &mut temp);
            entry.value.write(&mut temp, ctx)?;
            if temp.len() >= MAX_METADATA_BODY {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: temp.len() + 1,
                    max: MAX_METADATA_BODY,
                });
            }
        }
        temp.put_u8(255);
        out.extend_from_slice(&temp);
        Ok(())
    }
}
impl ClientboundPacket for SetEntityDataTyped {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_ENTITY_DATA;
    fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(out)
    }
}

#[cfg(test)]
mod set_entity_data_typed_tests {
    use super::*;
    use crate::generated::blocks;
    use crate::packets::inventory::{
        DataComponentPatch, PlayerModelType, PlayerSkinPatch, ProfileProperty,
        ResolvableProfileData,
    };

    const ALL_DYNAMIC_REGISTRIES: [MetadataRegistry; 13] = [
        MetadataRegistry::CatVariant,
        MetadataRegistry::CatSoundVariant,
        MetadataRegistry::CowVariant,
        MetadataRegistry::CowSoundVariant,
        MetadataRegistry::WolfVariant,
        MetadataRegistry::WolfSoundVariant,
        MetadataRegistry::FrogVariant,
        MetadataRegistry::PigVariant,
        MetadataRegistry::PigSoundVariant,
        MetadataRegistry::ChickenVariant,
        MetadataRegistry::ChickenSoundVariant,
        MetadataRegistry::ZombieNautilusVariant,
        MetadataRegistry::PaintingVariant,
    ];

    fn full_registry_context() -> MetadataRegistryContext {
        let mut entries = BTreeMap::new();
        for reg in ALL_DYNAMIC_REGISTRIES {
            let mut ids = BTreeSet::new();
            ids.insert(0);
            ids.insert(1);
            ids.insert(2);
            entries.insert(reg, ids);
        }
        MetadataRegistryContext::new(entries).expect("valid contiguous metadata registry context")
    }

    fn particle_id(name: &str) -> i32 {
        registries::particle_type::by_name(name)
            .unwrap_or_else(|| panic!("missing 26.3 particle_type {name}"))
    }

    fn stone_item_id() -> i32 {
        registries::item::by_name("minecraft:stone").expect("missing 26.3 item minecraft:stone")
    }

    fn roundtrip_packet(
        packet: &SetEntityDataTyped,
        ctx: &MetadataRegistryContext,
    ) -> (BytesMut, SetEntityDataTyped) {
        let mut wire = BytesMut::new();
        packet
            .encode_with_context(&mut wire, ctx)
            .expect("encode SetEntityDataTyped");
        let mut reader = PacketReader::new(&wire);
        let decoded = SetEntityDataTyped::decode_with_context(&mut reader, ctx)
            .expect("decode SetEntityDataTyped");
        assert!(reader.is_empty(), "reader must consume full packet body");
        assert_eq!(
            &decoded, packet,
            "decoded SetEntityDataTyped must match original"
        );

        let mut reencoded = BytesMut::new();
        decoded
            .encode_with_context(&mut reencoded, ctx)
            .expect("canonical re-encode SetEntityDataTyped");
        assert_eq!(reencoded, wire, "re-encoded bytes must be canonical");
        (wire, decoded)
    }

    fn sample_item_stack_template() -> ItemStackTemplate {
        ItemStackTemplate {
            item_id: stone_item_id(),
            count: 3,
            patch: DataComponentPatch::default(),
        }
    }

    fn sample_all_44_values() -> Vec<(i32, EntityDataValue)> {
        let stone_state = blocks::STONE;
        assert_ne!(stone_state, 0, "stone state must be non-zero");

        let sample_uuid = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let sample_item = InventoryItemStack::Present {
            count: 7,
            item_id: stone_item_id(),
            patch: DataComponentPatch::default(),
        };
        let simple_particle = MetadataParticle {
            type_id: particle_id("minecraft:flame"),
            payload: MetadataParticlePayload::Simple,
        };
        let geyser_particle = MetadataParticle {
            type_id: particle_id("minecraft:geyser"),
            payload: MetadataParticlePayload::Geyser(0x1122_3344),
        };
        let villager_type = registries::villager_type::ALL[0].1;
        let profession = registries::villager_profession::ALL[0].1;
        let overworld = Identifier::minecraft("overworld").expect("overworld id");
        let painting_asset = Identifier::minecraft("kebab").expect("painting asset id");
        let body_tex = Identifier::minecraft("entity/player/slim/alex").expect("skin tex");
        let profile = ResolvableProfile {
            data: ResolvableProfileData::Static {
                id: sample_uuid,
                name: "Steve".to_owned(),
                properties: vec![ProfileProperty {
                    name: "textures".to_owned(),
                    value: "e30=".to_owned(),
                    signature: Some("sig123".to_owned()),
                }],
            },
            skin_patch: PlayerSkinPatch {
                body: Some(body_tex),
                cape: None,
                elytra: None,
                model: Some(PlayerModelType::Slim),
            },
        };

        vec![
            (0, EntityDataValue::Byte(-42)),
            (1, EntityDataValue::Int(300_123)),
            (2, EntityDataValue::Long(-987_654_321_012)),
            (3, EntityDataValue::Float(12.25)),
            (4, EntityDataValue::String("arrow-ent-data".to_owned())),
            (
                5,
                EntityDataValue::Component(MetadataLiteralComponent("Hello 26.3".to_owned())),
            ),
            (
                6,
                EntityDataValue::OptionalComponent(Some(MetadataLiteralComponent(
                    "Optional title".to_owned(),
                ))),
            ),
            (7, EntityDataValue::ItemStack(sample_item)),
            (8, EntityDataValue::Boolean(true)),
            (9, EntityDataValue::Rotations(Vec3::new(15.0, -30.5, 45.25))),
            (10, EntityDataValue::BlockPos(BlockPos::new(12, 64, -34))),
            (
                11,
                EntityDataValue::OptionalBlockPos(Some(BlockPos::new(-100, 128, 256))),
            ),
            (12, EntityDataValue::Direction(MetadataDirection::East)),
            (
                13,
                EntityDataValue::OptionalLivingEntityReference(Some(sample_uuid)),
            ),
            (14, EntityDataValue::BlockState(stone_state)),
            (15, EntityDataValue::OptionalBlockState(Some(stone_state))),
            (16, EntityDataValue::Particle(simple_particle.clone())),
            (
                17,
                EntityDataValue::Particles(vec![simple_particle, geyser_particle]),
            ),
            (
                18,
                EntityDataValue::VillagerData(MetadataVillagerData {
                    villager_type,
                    profession,
                    level: 5,
                }),
            ),
            (19, EntityDataValue::OptionalUnsignedInt(Some(42))),
            (20, EntityDataValue::Pose(MetadataPose::Inhaling)),
            (21, EntityDataValue::CatVariant(1)),
            (22, EntityDataValue::CatSoundVariant(2)),
            (23, EntityDataValue::CowVariant(0)),
            (24, EntityDataValue::CowSoundVariant(1)),
            (25, EntityDataValue::WolfVariant(2)),
            (26, EntityDataValue::WolfSoundVariant(0)),
            (27, EntityDataValue::FrogVariant(1)),
            (28, EntityDataValue::PigVariant(2)),
            (29, EntityDataValue::PigSoundVariant(0)),
            (30, EntityDataValue::ChickenVariant(1)),
            (31, EntityDataValue::ChickenSoundVariant(2)),
            (32, EntityDataValue::ZombieNautilusVariant(1)),
            (
                33,
                EntityDataValue::OptionalGlobalPos(Some(MetadataGlobalPos {
                    dimension: overworld,
                    pos: BlockPos::new(1, 70, -2),
                })),
            ),
            (
                34,
                EntityDataValue::PaintingVariant(MetadataPaintingVariant::Direct {
                    width: 2,
                    height: 1,
                    asset_id: painting_asset,
                    title: Some(MetadataLiteralComponent("Kebab".to_owned())),
                    author: Some(MetadataLiteralComponent("Kristoffer".to_owned())),
                }),
            ),
            (
                35,
                EntityDataValue::SnifferState(MetadataSnifferState::Rising),
            ),
            (
                36,
                EntityDataValue::ArmadilloState(MetadataArmadilloState::Unrolling),
            ),
            (
                37,
                EntityDataValue::CopperGolemState(MetadataCopperGolemState::DroppingNoItem),
            ),
            (
                38,
                EntityDataValue::WeatheringCopperState(MetadataWeatheringCopperState::Oxidized),
            ),
            (39, EntityDataValue::Vector3(Vec3::new(1.5, -2.25, 3.75))),
            (
                40,
                EntityDataValue::Quaternion(Quat::from_xyzw(0.25, -0.5, 0.5, 0.661_437_8)),
            ),
            (41, EntityDataValue::ResolvableProfile(profile)),
            (42, EntityDataValue::HumanoidArm(MetadataHumanoidArm::Right)),
            (43, EntityDataValue::DyeColor(MetadataDyeColor::Black)),
        ]
    }

    #[test]
    fn all_44_entity_data_serializers_roundtrip() {
        let ctx = full_registry_context();
        let samples = sample_all_44_values();
        assert_eq!(samples.len(), 44, "must cover all 44 serializers 0..=43");

        let mut entries = Vec::with_capacity(samples.len());
        for (expected_id, value) in samples {
            assert_eq!(
                value.serializer_id(),
                expected_id,
                "serializer ID mismatch for index {expected_id}"
            );
            entries.push(EntityDataEntry {
                index: u8::try_from(expected_id).expect("index fits in u8"),
                value,
            });
        }

        let packet = SetEntityDataTyped {
            entity_id: 4096,
            entries,
        };
        roundtrip_packet(&packet, &ctx);

        // Also roundtrip None/Empty/Dynamic/minimum-enum branches for optional and union serializers.
        let empty_profile = ResolvableProfile::partial(Some("Alex".to_owned()), None, Vec::new());
        let alternate_packet = SetEntityDataTyped {
            entity_id: 7,
            entries: vec![
                EntityDataEntry {
                    index: 0,
                    value: EntityDataValue::OptionalComponent(None),
                },
                EntityDataEntry {
                    index: 1,
                    value: EntityDataValue::ItemStack(InventoryItemStack::Empty),
                },
                EntityDataEntry {
                    index: 2,
                    value: EntityDataValue::OptionalBlockPos(None),
                },
                EntityDataEntry {
                    index: 3,
                    value: EntityDataValue::OptionalLivingEntityReference(None),
                },
                EntityDataEntry {
                    index: 4,
                    value: EntityDataValue::OptionalGlobalPos(None),
                },
                EntityDataEntry {
                    index: 5,
                    value: EntityDataValue::Particles(Vec::new()),
                },
                EntityDataEntry {
                    index: 6,
                    value: EntityDataValue::ResolvableProfile(empty_profile),
                },
                EntityDataEntry {
                    index: 7,
                    value: EntityDataValue::Direction(MetadataDirection::Down),
                },
                EntityDataEntry {
                    index: 8,
                    value: EntityDataValue::Pose(MetadataPose::Standing),
                },
                EntityDataEntry {
                    index: 9,
                    value: EntityDataValue::SnifferState(MetadataSnifferState::Idling),
                },
                EntityDataEntry {
                    index: 10,
                    value: EntityDataValue::ArmadilloState(MetadataArmadilloState::Idle),
                },
                EntityDataEntry {
                    index: 11,
                    value: EntityDataValue::CopperGolemState(MetadataCopperGolemState::Idle),
                },
                EntityDataEntry {
                    index: 12,
                    value: EntityDataValue::WeatheringCopperState(
                        MetadataWeatheringCopperState::Unaffected,
                    ),
                },
                EntityDataEntry {
                    index: 13,
                    value: EntityDataValue::HumanoidArm(MetadataHumanoidArm::Left),
                },
                EntityDataEntry {
                    index: 14,
                    value: EntityDataValue::DyeColor(MetadataDyeColor::White),
                },
            ],
        };
        roundtrip_packet(&alternate_packet, &MetadataRegistryContext::default());

        // Unknown serializer IDs (44 and -1) must fail closed on decode.
        for bad_serializer in [-1, 44] {
            let mut raw = BytesMut::new();
            write_varint(1, &mut raw);
            raw.put_u8(0);
            write_varint(bad_serializer, &mut raw);
            raw.put_u8(255);
            let mut r = PacketReader::new(&raw);
            assert!(
                SetEntityDataTyped::decode_with_context(&mut r, &ctx).is_err(),
                "serializer {bad_serializer} must fail closed"
            );
        }
    }

    #[test]
    fn optional_block_state_none_some_nonzero_and_reject_some_zero() {
        let ctx = MetadataRegistryContext::default();
        let stone = blocks::STONE;
        assert_ne!(stone, 0);

        let none_pkt = SetEntityDataTyped {
            entity_id: 10,
            entries: vec![EntityDataEntry {
                index: 1,
                value: EntityDataValue::OptionalBlockState(None),
            }],
        };
        let (none_wire, _) = roundtrip_packet(&none_pkt, &ctx);
        // entity_id=10 (1B), index=1 (1B), serializer=15 (1B), state=0 (1B), terminator=0xFF (1B)
        assert_eq!(&none_wire[..], &[10, 1, 15, 0, 255]);

        let some_pkt = SetEntityDataTyped {
            entity_id: 10,
            entries: vec![EntityDataEntry {
                index: 1,
                value: EntityDataValue::OptionalBlockState(Some(stone)),
            }],
        };
        let (some_wire, _) = roundtrip_packet(&some_pkt, &ctx);
        let mut expected = BytesMut::new();
        write_varint(10, &mut expected);
        expected.put_u8(1);
        write_varint(15, &mut expected);
        write_varint(stone, &mut expected);
        expected.put_u8(255);
        assert_eq!(some_wire, expected);

        // Some(0) is ambiguous with wire sentinel 0 (None) and MUST be rejected on encode.
        let zero_pkt = SetEntityDataTyped {
            entity_id: 10,
            entries: vec![EntityDataEntry {
                index: 1,
                value: EntityDataValue::OptionalBlockState(Some(0)),
            }],
        };
        let mut buf = BytesMut::new();
        assert!(
            zero_pkt.encode_body(&mut buf).is_err(),
            "OptionalBlockState(Some(0)) must be rejected"
        );
        assert!(buf.is_empty(), "failed encode must not write partial bytes");

        // Unknown block state ID must be rejected on both encode and decode.
        let invalid_state = blocks::BLOCK_STATE_COUNT as i32;
        let bad_pkt = SetEntityDataTyped {
            entity_id: 10,
            entries: vec![EntityDataEntry {
                index: 1,
                value: EntityDataValue::OptionalBlockState(Some(invalid_state)),
            }],
        };
        assert!(bad_pkt.encode_body(&mut buf).is_err());

        let mut bad_wire = BytesMut::new();
        write_varint(10, &mut bad_wire);
        bad_wire.put_u8(1);
        write_varint(15, &mut bad_wire);
        write_varint(invalid_state, &mut bad_wire);
        bad_wire.put_u8(255);
        let mut r = PacketReader::new(&bad_wire);
        assert!(SetEntityDataTyped::decode_body(&mut r).is_err());
    }

    #[test]
    fn optional_unsigned_int_none_zero_and_i32_max() {
        let ctx = MetadataRegistryContext::default();

        // None -> wire VarInt 0
        let none_pkt = SetEntityDataTyped {
            entity_id: 5,
            entries: vec![EntityDataEntry {
                index: 2,
                value: EntityDataValue::OptionalUnsignedInt(None),
            }],
        };
        let (none_wire, _) = roundtrip_packet(&none_pkt, &ctx);
        assert_eq!(&none_wire[..], &[5, 2, 19, 0, 255]);

        // Some(0) -> wire VarInt 1
        let zero_pkt = SetEntityDataTyped {
            entity_id: 5,
            entries: vec![EntityDataEntry {
                index: 2,
                value: EntityDataValue::OptionalUnsignedInt(Some(0)),
            }],
        };
        let (zero_wire, _) = roundtrip_packet(&zero_pkt, &ctx);
        assert_eq!(&zero_wire[..], &[5, 2, 19, 1, 255]);

        // Some(i32::MAX) -> wire VarInt i32::MAX.wrapping_add(1) == i32::MIN (0x8000_0000)
        let max_pkt = SetEntityDataTyped {
            entity_id: 5,
            entries: vec![EntityDataEntry {
                index: 2,
                value: EntityDataValue::OptionalUnsignedInt(Some(i32::MAX)),
            }],
        };
        let (max_wire, _) = roundtrip_packet(&max_pkt, &ctx);
        assert_eq!(
            &max_wire[..],
            &[5, 2, 19, 0x80, 0x80, 0x80, 0x80, 0x08, 255]
        );

        // Negative values must be rejected on encode.
        let neg_pkt = SetEntityDataTyped {
            entity_id: 5,
            entries: vec![EntityDataEntry {
                index: 2,
                value: EntityDataValue::OptionalUnsignedInt(Some(-1)),
            }],
        };
        let mut buf = BytesMut::new();
        assert!(neg_pkt.encode_body(&mut buf).is_err());

        // Wire values in i32::MIN+1..=-1 decode to negative (wire - 1) and must be rejected.
        for bad_wire_val in [-1_i32, -2, i32::MIN + 1] {
            let mut raw = BytesMut::new();
            write_varint(5, &mut raw);
            raw.put_u8(2);
            write_varint(19, &mut raw);
            write_varint(bad_wire_val, &mut raw);
            raw.put_u8(255);
            let mut r = PacketReader::new(&raw);
            assert!(
                SetEntityDataTyped::decode_body(&mut r).is_err(),
                "wire value {bad_wire_val} must be rejected for OptionalUnsignedInt"
            );
        }
    }

    #[test]
    fn metadata_registry_context_fail_closed_and_painting_variant_direct_and_reference() {
        let empty_ctx = MetadataRegistryContext::default();
        let full_ctx = full_registry_context();

        // Non-contiguous context IDs must be rejected on construction.
        let mut bad_map = BTreeMap::new();
        let mut sparse = BTreeSet::new();
        sparse.insert(0);
        sparse.insert(2);
        bad_map.insert(MetadataRegistry::CatVariant, sparse);
        assert!(MetadataRegistryContext::new(bad_map).is_err());

        // All 12 dynamic registry variant serializers (21..=32) + PaintingVariant::Reference
        // must fail closed on both encode and decode when context is missing or ID is out of range.
        let registry_bound_values = vec![
            EntityDataValue::CatVariant(0),
            EntityDataValue::CatSoundVariant(0),
            EntityDataValue::CowVariant(0),
            EntityDataValue::CowSoundVariant(0),
            EntityDataValue::WolfVariant(0),
            EntityDataValue::WolfSoundVariant(0),
            EntityDataValue::FrogVariant(0),
            EntityDataValue::PigVariant(0),
            EntityDataValue::PigSoundVariant(0),
            EntityDataValue::ChickenVariant(0),
            EntityDataValue::ChickenSoundVariant(0),
            EntityDataValue::ZombieNautilusVariant(0),
            EntityDataValue::PaintingVariant(MetadataPaintingVariant::Reference(1)),
        ];

        for value in registry_bound_values {
            let pkt = SetEntityDataTyped {
                entity_id: 99,
                entries: vec![EntityDataEntry { index: 0, value }],
            };

            // Encode without context must fail closed.
            let mut empty_out = BytesMut::new();
            assert!(
                pkt.encode_with_context(&mut empty_out, &empty_ctx).is_err(),
                "missing context must reject encode for {:?}",
                pkt.entries[0].value
            );

            // Roundtrip with populated context succeeds.
            let (wire, _) = roundtrip_packet(&pkt, &full_ctx);

            // Decode of valid wire bytes without context must fail closed.
            let mut r = PacketReader::new(&wire);
            assert!(
                SetEntityDataTyped::decode_with_context(&mut r, &empty_ctx).is_err(),
                "missing context must reject decode for {:?}",
                pkt.entries[0].value
            );
        }

        // Out-of-bounds holder ID (3 not in {0,1,2}) fails even with populated context.
        let oob_ref = SetEntityDataTyped {
            entity_id: 99,
            entries: vec![EntityDataEntry {
                index: 0,
                value: EntityDataValue::PaintingVariant(MetadataPaintingVariant::Reference(3)),
            }],
        };
        let mut out = BytesMut::new();
        assert!(oob_ref.encode_with_context(&mut out, &full_ctx).is_err());

        // PaintingVariant::Reference(1) encodes holder tag = id + 1 = 2.
        let ref_pkt = SetEntityDataTyped {
            entity_id: 99,
            entries: vec![EntityDataEntry {
                index: 4,
                value: EntityDataValue::PaintingVariant(MetadataPaintingVariant::Reference(1)),
            }],
        };
        let (ref_wire, _) = roundtrip_packet(&ref_pkt, &full_ctx);
        assert_eq!(&ref_wire[..], &[99, 4, 34, 2, 255]);

        // PaintingVariant::Direct roundtrips WITHOUT registry context (both with and without title/author).
        let direct_full = SetEntityDataTyped {
            entity_id: 99,
            entries: vec![EntityDataEntry {
                index: 4,
                value: EntityDataValue::PaintingVariant(MetadataPaintingVariant::Direct {
                    width: 4,
                    height: 3,
                    asset_id: Identifier::minecraft("donkey_kong").expect("asset id"),
                    title: Some(MetadataLiteralComponent("Donkey Kong".to_owned())),
                    author: Some(MetadataLiteralComponent("Kristoffer".to_owned())),
                }),
            }],
        };
        let (direct_wire, _) = roundtrip_packet(&direct_full, &empty_ctx);
        assert_eq!(direct_wire[0], 99);
        assert_eq!(direct_wire[1], 4);
        assert_eq!(direct_wire[2], 34);
        assert_eq!(
            direct_wire[3], 0,
            "Direct PaintingVariant must start with holder tag 0"
        );

        let direct_minimal = SetEntityDataTyped {
            entity_id: 99,
            entries: vec![EntityDataEntry {
                index: 5,
                value: EntityDataValue::PaintingVariant(MetadataPaintingVariant::Direct {
                    width: 1,
                    height: 1,
                    asset_id: Identifier::minecraft("alban").expect("asset id"),
                    title: None,
                    author: None,
                }),
            }],
        };
        roundtrip_packet(&direct_minimal, &empty_ctx);

        // Invalid Direct PaintingVariant dimensions (<= 0) must be rejected.
        let bad_dims = SetEntityDataTyped {
            entity_id: 99,
            entries: vec![EntityDataEntry {
                index: 5,
                value: EntityDataValue::PaintingVariant(MetadataPaintingVariant::Direct {
                    width: 0,
                    height: 2,
                    asset_id: Identifier::minecraft("alban").expect("asset id"),
                    title: None,
                    author: None,
                }),
            }],
        };
        assert!(bad_dims.encode_with_context(&mut out, &empty_ctx).is_err());
    }

    #[test]
    fn all_13_complex_particle_layouts_and_all_128_particles_roundtrip() {
        let ctx = MetadataRegistryContext::default();
        let stone = blocks::STONE;
        let item_tpl = sample_item_stack_template();

        // Exercise ALL 22 complex particles across all 13 ParticleOption layouts,
        // including both PositionSource variants (0=block, 1=entity) for Vibration.
        let complex_cases: Vec<(&str, MetadataParticlePayload)> = vec![
            // 1. BlockState (5)
            (
                "minecraft:block",
                MetadataParticlePayload::BlockState(stone),
            ),
            (
                "minecraft:block_marker",
                MetadataParticlePayload::BlockState(stone),
            ),
            (
                "minecraft:falling_dust",
                MetadataParticlePayload::BlockState(stone),
            ),
            (
                "minecraft:dust_pillar",
                MetadataParticlePayload::BlockState(stone),
            ),
            (
                "minecraft:block_crumble",
                MetadataParticlePayload::BlockState(stone),
            ),
            // 2. Geyser (26.3, 2)
            (
                "minecraft:geyser",
                MetadataParticlePayload::Geyser(0x00FF_AA11),
            ),
            (
                "minecraft:geyser_plume",
                MetadataParticlePayload::Geyser(-123_456),
            ),
            // 3. GeyserBase (26.3, 2)
            (
                "minecraft:geyser_base",
                MetadataParticlePayload::GeyserBase {
                    color: 0x1234_5678,
                    value: 0.75,
                },
            ),
            (
                "minecraft:geyser_poof",
                MetadataParticlePayload::GeyserBase {
                    color: -1,
                    value: 1.5,
                },
            ),
            // 4. Power (1)
            (
                "minecraft:dragon_breath",
                MetadataParticlePayload::Power(2.25),
            ),
            // 5. Dust (1)
            (
                "minecraft:dust",
                MetadataParticlePayload::Dust {
                    color: 0x00FF_0000,
                    scale: 1.25,
                },
            ),
            // 6. DustTransition (1)
            (
                "minecraft:dust_color_transition",
                MetadataParticlePayload::DustTransition {
                    from: 0x00FF_0000,
                    to: 0x0000_00FF,
                    scale: 0.5,
                },
            ),
            // 7. ColorParticleOption (3)
            (
                "minecraft:entity_effect",
                MetadataParticlePayload::Color(0x7F11_2233),
            ),
            (
                "minecraft:tinted_leaves",
                MetadataParticlePayload::Color(0x0022_8822),
            ),
            (
                "minecraft:flash",
                MetadataParticlePayload::Color(0x7FFF_FFFF),
            ),
            // 8. SpellParticleOption (2)
            (
                "minecraft:effect",
                MetadataParticlePayload::Spell {
                    color: 0x00AA_BBCC,
                    power: 0.875,
                },
            ),
            (
                "minecraft:instant_effect",
                MetadataParticlePayload::Spell {
                    color: 0x0033_6699,
                    power: 1.5,
                },
            ),
            // 9. SculkCharge (1)
            (
                "minecraft:sculk_charge",
                MetadataParticlePayload::SculkCharge(0.5),
            ),
            // 10. Item (1)
            ("minecraft:item", MetadataParticlePayload::Item(item_tpl)),
            // 11. Vibration (1) — BOTH PositionSource tag 0 (Block) and tag 1 (Entity)
            (
                "minecraft:vibration",
                MetadataParticlePayload::Vibration {
                    source: MetadataPositionSource::Block(BlockPos::new(8, 64, -8)),
                    arrival_ticks: 20,
                },
            ),
            (
                "minecraft:vibration",
                MetadataParticlePayload::Vibration {
                    source: MetadataPositionSource::Entity {
                        entity_id: 77,
                        y_offset: 1.62,
                    },
                    arrival_ticks: 15,
                },
            ),
            // 12. Trail (1)
            (
                "minecraft:trail",
                MetadataParticlePayload::Trail {
                    target: DVec3::new(10.5, 65.25, -20.75),
                    color: 0x00EE_AA44,
                    duration: 30,
                },
            ),
            // 13. Shriek (1)
            ("minecraft:shriek", MetadataParticlePayload::Shriek(12)),
        ];

        let mut covered_complex_ids = BTreeSet::new();
        let mut all_complex_particles = Vec::with_capacity(complex_cases.len());
        for (name, payload) in complex_cases {
            let id = particle_id(name);
            covered_complex_ids.insert(id);
            let particle = MetadataParticle {
                type_id: id,
                payload,
            };
            let pkt = SetEntityDataTyped {
                entity_id: 200,
                entries: vec![EntityDataEntry {
                    index: 0,
                    value: EntityDataValue::Particle(particle.clone()),
                }],
            };
            roundtrip_packet(&pkt, &ctx);
            all_complex_particles.push(particle);
        }
        assert_eq!(
            covered_complex_ids.len(),
            22,
            "all 22 complex particle_type entries must be exercised"
        );

        // Also roundtrip all 23 complex samples together via EntityDataValue::Particles (serializer 17).
        let list_pkt = SetEntityDataTyped {
            entity_id: 201,
            entries: vec![EntityDataEntry {
                index: 1,
                value: EntityDataValue::Particles(all_complex_particles),
            }],
        };
        roundtrip_packet(&list_pkt, &ctx);

        // Verify exact PositionSource discriminant bytes: 0=block, 1=entity, reject 2.
        let vib_id = particle_id("minecraft:vibration");
        let vib_block_pkt = SetEntityDataTyped {
            entity_id: 1,
            entries: vec![EntityDataEntry {
                index: 0,
                value: EntityDataValue::Particle(MetadataParticle {
                    type_id: vib_id,
                    payload: MetadataParticlePayload::Vibration {
                        source: MetadataPositionSource::Block(BlockPos::new(0, 0, 0)),
                        arrival_ticks: 5,
                    },
                }),
            }],
        };
        let (vib_block_wire, _) = roundtrip_packet(&vib_block_pkt, &ctx);
        let mut r = PacketReader::new(&vib_block_wire);
        assert_eq!(r.read_varint().expect("eid"), 1);
        assert_eq!(r.read_u8().expect("idx"), 0);
        assert_eq!(r.read_varint().expect("ser"), 16);
        assert_eq!(r.read_varint().expect("pid"), vib_id);
        assert_eq!(r.read_varint().expect("block pos source tag"), 0);

        let vib_ent_pkt = SetEntityDataTyped {
            entity_id: 1,
            entries: vec![EntityDataEntry {
                index: 0,
                value: EntityDataValue::Particle(MetadataParticle {
                    type_id: vib_id,
                    payload: MetadataParticlePayload::Vibration {
                        source: MetadataPositionSource::Entity {
                            entity_id: 9,
                            y_offset: 0.5,
                        },
                        arrival_ticks: 5,
                    },
                }),
            }],
        };
        let (vib_ent_wire, _) = roundtrip_packet(&vib_ent_pkt, &ctx);
        let mut r = PacketReader::new(&vib_ent_wire);
        assert_eq!(r.read_varint().expect("eid"), 1);
        assert_eq!(r.read_u8().expect("idx"), 0);
        assert_eq!(r.read_varint().expect("ser"), 16);
        assert_eq!(r.read_varint().expect("pid"), vib_id);
        assert_eq!(r.read_varint().expect("entity pos source tag"), 1);

        // Invalid PositionSource tag 2 must fail closed.
        let mut bad_pos_src = BytesMut::new();
        write_varint(1, &mut bad_pos_src);
        bad_pos_src.put_u8(0);
        write_varint(16, &mut bad_pos_src);
        write_varint(vib_id, &mut bad_pos_src);
        write_varint(2, &mut bad_pos_src);
        bad_pos_src.put_u8(255);
        let mut r = PacketReader::new(&bad_pos_src);
        assert!(SetEntityDataTyped::decode_body(&mut r).is_err());

        // Layout mismatch (e.g. geyser particle paired with Simple payload) must fail on encode.
        let mismatched = SetEntityDataTyped {
            entity_id: 1,
            entries: vec![EntityDataEntry {
                index: 0,
                value: EntityDataValue::Particle(MetadataParticle {
                    type_id: particle_id("minecraft:geyser"),
                    payload: MetadataParticlePayload::Simple,
                }),
            }],
        };
        let mut out = BytesMut::new();
        assert!(mismatched.encode_body(&mut out).is_err());

        // Verify all 128 registered 26.3 particles (106 Simple + 22 Complex = 128) resolve and
        // every single SimpleParticleType roundtrips cleanly.
        assert_eq!(registries::particle_type::ALL.len(), 128);
        let mut simple_count = 0usize;
        for &(_name, id) in registries::particle_type::ALL {
            if covered_complex_ids.contains(&id) {
                continue;
            }
            let pkt = SetEntityDataTyped {
                entity_id: 300,
                entries: vec![EntityDataEntry {
                    index: 0,
                    value: EntityDataValue::Particle(MetadataParticle {
                        type_id: id,
                        payload: MetadataParticlePayload::Simple,
                    }),
                }],
            };
            roundtrip_packet(&pkt, &ctx);
            simple_count += 1;
        }
        assert_eq!(simple_count, 106, "106 simple + 22 complex = 128 particles");
    }

    #[test]
    fn set_entity_data_typed_rejects_duplicate_and_terminator_indices() {
        // 1. Duplicate index rejected on encode.
        let dup_pkt = SetEntityDataTyped {
            entity_id: 12,
            entries: vec![
                EntityDataEntry {
                    index: 3,
                    value: EntityDataValue::Byte(1),
                },
                EntityDataEntry {
                    index: 3,
                    value: EntityDataValue::Byte(2),
                },
            ],
        };
        let mut out = BytesMut::new();
        assert!(
            dup_pkt.encode_body(&mut out).is_err(),
            "duplicate metadata index must be rejected on encode"
        );
        assert!(out.is_empty());

        // 2. Duplicate index rejected on decode.
        let mut dup_wire = BytesMut::new();
        write_varint(12, &mut dup_wire);
        dup_wire.put_u8(3);
        write_varint(0, &mut dup_wire);
        dup_wire.put_i8(1);
        dup_wire.put_u8(3);
        write_varint(0, &mut dup_wire);
        dup_wire.put_i8(2);
        dup_wire.put_u8(255);
        let mut r = PacketReader::new(&dup_wire);
        assert!(
            SetEntityDataTyped::decode_body(&mut r).is_err(),
            "duplicate metadata index must be rejected on decode"
        );

        // 3. Index 255 (wire terminator) rejected on encode.
        let term_pkt = SetEntityDataTyped {
            entity_id: 12,
            entries: vec![EntityDataEntry {
                index: 255,
                value: EntityDataValue::Byte(0),
            }],
        };
        assert!(
            term_pkt.encode_body(&mut out).is_err(),
            "index 255 must be rejected on encode"
        );
        assert!(out.is_empty());

        // 4. Bytes trailing after 255 terminator rejected on decode.
        let mut trailing_wire = BytesMut::new();
        write_varint(12, &mut trailing_wire);
        trailing_wire.put_u8(255);
        trailing_wire.put_u8(0);
        let mut r = PacketReader::new(&trailing_wire);
        assert!(
            SetEntityDataTyped::decode_body(&mut r).is_err(),
            "trailing bytes after 255 terminator must be rejected"
        );

        // 5. Missing 255 terminator (EOF) rejected on decode.
        let mut unterminated_wire = BytesMut::new();
        write_varint(12, &mut unterminated_wire);
        unterminated_wire.put_u8(0);
        write_varint(0, &mut unterminated_wire);
        unterminated_wire.put_i8(7);
        let mut r = PacketReader::new(&unterminated_wire);
        assert!(
            SetEntityDataTyped::decode_body(&mut r).is_err(),
            "unterminated metadata stream must be rejected"
        );

        // 6. Rich compound NBT Component (tag 10 instead of literal StringTag 8) fails closed.
        let mut rich_comp_wire = BytesMut::new();
        write_varint(12, &mut rich_comp_wire);
        rich_comp_wire.put_u8(2);
        write_varint(5, &mut rich_comp_wire); // serializer 5 = Component
        rich_comp_wire.put_u8(10); // TAG_Compound
        rich_comp_wire.put_u8(0); // TAG_End
        rich_comp_wire.put_u8(255);
        let mut r = PacketReader::new(&rich_comp_wire);
        assert!(
            SetEntityDataTyped::decode_body(&mut r).is_err(),
            "rich compound Component must fail closed"
        );

        // 7. Non-finite float / quaternion rejected on encode.
        let nan_pkt = SetEntityDataTyped {
            entity_id: 12,
            entries: vec![EntityDataEntry {
                index: 0,
                value: EntityDataValue::Float(f32::NAN),
            }],
        };
        assert!(nan_pkt.encode_body(&mut out).is_err());
    }
}
