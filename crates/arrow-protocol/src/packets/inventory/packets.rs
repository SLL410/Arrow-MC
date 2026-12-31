use super::*;
use crate::generated::packet_ids::play;
use crate::packets::play::InteractionHand;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{PacketReader, PacketWriter, ProtocolError, ProtocolResult, write_varint};
use bytes::{BufMut, BytesMut};
use glam::DVec3;
use std::collections::BTreeSet;

/// S2C `play/clientbound/minecraft:open_screen` (ID 60).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenScreen {
    pub container_id: i32,
    pub menu_type: i32,
    pub title: NetworkNbt,
}

impl OpenScreen {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
            menu_type: read_nonnegative(r, "menu type")?,
            title: NetworkNbt::read(r, NbtRoot::Text)?,
        })
    }
}

impl ClientboundPacket for OpenScreen {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::OPEN_SCREEN;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            write_varint(self.container_id, out);
            put_nonnegative(out, self.menu_type, "menu type")?;
            self.title.write(out, NbtRoot::Text)
        })
    }
}

/// S2C `play/clientbound/minecraft:mount_screen_open` (ID 42).
///
/// Verified against 26.3 `ClientboundMountScreenOpenPacket`:
/// `writeContainerId(VarInt)` + `writeVarInt(inventory_columns)` + `writeInt(entity_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountScreenOpen {
    pub container_id: i32,
    pub inventory_columns: i32,
    pub entity_id: i32,
}

impl MountScreenOpen {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
            inventory_columns: read_nonnegative(r, "mount inventory columns")?,
            entity_id: r.read_i32()?,
        })
    }
}

impl ClientboundPacket for MountScreenOpen {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MOUNT_SCREEN_OPEN;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            write_varint(self.container_id, out);
            put_nonnegative(out, self.inventory_columns, "mount inventory columns")?;
            out.put_i32(self.entity_id);
            Ok(())
        })
    }
}

/// S2C `play/clientbound/minecraft:container_set_content` (ID 18).
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSetContent {
    pub container_id: i32,
    pub state_id: i32,
    pub items: Vec<ItemStack>,
    pub carried_item: ItemStack,
}

impl ContainerSetContent {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
            state_id: read_nonnegative(r, "state ID")?,
            items: read_vec(r, MAX_LIST, ItemStack::read)?,
            carried_item: ItemStack::read(r)?,
        })
    }
}

impl ClientboundPacket for ContainerSetContent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CONTAINER_SET_CONTENT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            write_varint(self.container_id, out);
            put_nonnegative(out, self.state_id, "state ID")?;
            put_vec(out, &self.items, MAX_LIST, |w, stack| stack.write(w))?;
            self.carried_item.write(out)
        })
    }
}

/// S2C `play/clientbound/minecraft:container_set_slot` (ID 20).
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSetSlot {
    pub container_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub item: ItemStack,
}

impl ContainerSetSlot {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
            state_id: read_nonnegative(r, "state ID")?,
            slot: r.read_i16()?,
            item: ItemStack::read(r)?,
        })
    }
}

impl ClientboundPacket for ContainerSetSlot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CONTAINER_SET_SLOT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            write_varint(self.container_id, out);
            put_nonnegative(out, self.state_id, "state ID")?;
            out.put_i16(self.slot);
            self.item.write(out)
        })
    }
}

/// S2C `play/clientbound/minecraft:container_set_data` (ID 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerSetData {
    pub container_id: i32,
    pub property: i16,
    pub value: i16,
}

impl ContainerSetData {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
            property: r.read_i16()?,
            value: r.read_i16()?,
        })
    }
}

impl ClientboundPacket for ContainerSetData {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CONTAINER_SET_DATA;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.container_id, buf);
        buf.put_i16(self.property);
        buf.put_i16(self.value);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:container_close` (ID 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerCloseS2C {
    pub container_id: i32,
}

impl ContainerCloseS2C {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: r.read_varint()?,
        })
    }
}

impl ClientboundPacket for ContainerCloseS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CONTAINER_CLOSE;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.container_id, buf);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:set_held_slot` (ID 107).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetHeldSlot {
    pub slot: i32,
}

impl SetHeldSlot {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slot: hotbar(r.read_varint()?)?,
        })
    }
}

impl ClientboundPacket for SetHeldSlot {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_HELD_SLOT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(hotbar(self.slot)?, buf);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EquipmentEntry {
    pub slot: u8,
    pub item: ItemStack,
}

/// S2C `play/clientbound/minecraft:set_equipment` (ID 104).
#[derive(Debug, Clone, PartialEq)]
pub struct SetEquipment {
    pub entity_id: i32,
    pub equipment: Vec<EquipmentEntry>,
}

impl SetEquipment {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = read_nonnegative(r, "entity ID")?;
        let mut equipment = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            if equipment.len() >= 8 {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: equipment.len() + 1,
                    max: 8,
                });
            }
            let marker = r.read_u8()?;
            let slot = equipment_slot(marker & 0x7f)?;
            if !seen.insert(slot) {
                return Err(invalid("duplicate equipment slot", i32::from(slot)));
            }
            equipment.push(EquipmentEntry {
                slot,
                item: ItemStack::read(r)?,
            });
            if marker & 0x80 == 0 {
                break;
            }
        }
        Ok(Self {
            entity_id,
            equipment,
        })
    }
}

impl ClientboundPacket for SetEquipment {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_EQUIPMENT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            if self.equipment.is_empty() || self.equipment.len() > 8 {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: self.equipment.len(),
                    max: 8,
                });
            }
            unique_ids(
                self.equipment.iter().map(|e| i32::from(e.slot)),
                "duplicate equipment slot",
            )?;
            put_nonnegative(out, self.entity_id, "entity ID")?;
            for (i, entry) in self.equipment.iter().enumerate() {
                let slot = equipment_slot(entry.slot)?;
                out.put_u8(
                    slot | if i + 1 < self.equipment.len() {
                        0x80
                    } else {
                        0
                    },
                );
                entry.item.write(out)?;
            }
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// C2S Inventory & Interaction Packets
// ---------------------------------------------------------------------------

/// Verified against 26.3 `net.minecraft.world.inventory.ContainerInput` (`0..=6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ClickType {
    Pickup = 0,
    QuickMove = 1,
    Swap = 2,
    Clone = 3,
    Throw = 4,
    QuickCraft = 5,
    PickupAll = 6,
}

impl TryFrom<i32> for ClickType {
    type Error = ProtocolError;

    fn try_from(id: i32) -> ProtocolResult<Self> {
        match id {
            0 => Ok(Self::Pickup),
            1 => Ok(Self::QuickMove),
            2 => Ok(Self::Swap),
            3 => Ok(Self::Clone),
            4 => Ok(Self::Throw),
            5 => Ok(Self::QuickCraft),
            6 => Ok(Self::PickupAll),
            _ => Err(invalid("ContainerInput", id)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSlot {
    pub slot: i16,
    pub stack: HashedStack,
}

/// C2S `play/serverbound/minecraft:container_click` (ID 18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerClickC2S {
    pub container_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub button: i8,
    pub click_type: ClickType,
    pub changed_slots: Vec<ChangedSlot>,
    pub carried_item: HashedStack,
}

pub(super) fn validate_changed_slots(slots: &[ChangedSlot]) -> ProtocolResult<()> {
    let mut seen = BTreeSet::new();
    for s in slots {
        if !seen.insert(s.slot) {
            return Err(invalid("duplicate changed slot", i32::from(s.slot)));
        }
    }
    Ok(())
}

impl ContainerClickC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(buf, |out| {
            validate_changed_slots(&self.changed_slots)?;
            write_varint(self.container_id, out);
            put_nonnegative(out, self.state_id, "state ID")?;
            out.put_i16(self.slot);
            out.put_i8(self.button);
            write_varint(self.click_type as i32, out);
            put_vec(out, &self.changed_slots, MAX_CHANGED_SLOTS, |w, changed| {
                w.put_i16(changed.slot);
                changed.stack.write(w)
            })?;
            self.carried_item.write(out)
        })
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        check_body_budget(r.remaining())?;
        let container_id = crate::packets::chat_commands::strict_c2s_varint(r)?;
        let state_id = c2s_nonnegative(r, "state ID")?;
        let slot = r.read_i16()?;
        let button = r.read_i8()?;
        let click_type = ClickType::try_from(crate::packets::chat_commands::strict_c2s_varint(r)?)?;
        let changed_slots = c2s_vec(r, MAX_CHANGED_SLOTS, |r| {
            Ok(ChangedSlot {
                slot: r.read_i16()?,
                stack: HashedStack::read(r)?,
            })
        })?;
        validate_changed_slots(&changed_slots)?;
        let carried_item = HashedStack::read(r)?;
        Ok(Self {
            container_id,
            state_id,
            slot,
            button,
            click_type,
            changed_slots,
            carried_item,
        })
    }
}

impl ServerboundPacket for ContainerClickC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CONTAINER_CLICK;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// C2S `play/serverbound/minecraft:container_close` (ID 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerCloseC2S {
    pub container_id: i32,
}

impl ContainerCloseC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.container_id, buf);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: crate::packets::chat_commands::strict_c2s_varint(r)?,
        })
    }
}

impl ServerboundPacket for ContainerCloseC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CONTAINER_CLOSE;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// C2S `play/serverbound/minecraft:set_carried_item` (ID 54).
///
/// Verified against 26.3 `ServerboundSetCarriedItemPacket`: BE `i16(slot)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetCarriedItemC2S {
    pub slot: i32,
}

impl SetCarriedItemC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        buf.put_i16(hotbar(self.slot)? as i16);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slot: hotbar(i32::from(r.read_i16()?))?,
        })
    }
}

impl ServerboundPacket for SetCarriedItemC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_CARRIED_ITEM;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// C2S `play/serverbound/minecraft:use_item` (ID 67).
///
/// Verified against 26.3 `ServerboundUseItemPacket.STREAM_CODEC`:
/// `hand (InteractionHand VarInt)`, `sequence (VarInt)`, `y_rot (f32)`, `x_rot (f32)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UseItem {
    pub hand: InteractionHand,
    pub sequence: i32,
    pub yaw: f32,
    pub pitch: f32,
}

impl UseItem {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let yaw = finite(self.yaw, "UseItem yaw")?;
        let pitch = finite(self.pitch, "UseItem pitch")?;
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.hand as i32);
        w.write_varint(self.sequence);
        w.write_f32(yaw);
        w.write_f32(pitch);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            hand: InteractionHand::try_from(crate::packets::chat_commands::strict_c2s_varint(r)?)?,
            sequence: crate::packets::chat_commands::strict_c2s_varint(r)?,
            yaw: finite(r.read_f32()?, "UseItem yaw")?,
            pitch: finite(r.read_f32()?, "UseItem pitch")?,
        })
    }
}

impl ServerboundPacket for UseItem {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::USE_ITEM;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

// LpVec3.read: zero byte OR six packed bytes plus optional unsigned
// continuation stored as a signed VarInt bit pattern. Preflight width
// before using the shared exact decompressor, allowing all valid u32 bits.
pub(super) fn read_c2s_lp_vec3(r: &mut PacketReader<'_>) -> ProtocolResult<DVec3> {
    let before = r.remaining_slice();
    let mut probe = PacketReader::new(before);
    let header = probe.read_u8()?;
    if header != 0 {
        probe.read_bytes(5)?;
        if header & 4 != 0 {
            crate::packets::chat_commands::strict_c2s_varint(&mut probe)?;
        }
    }
    let n = before.len() - probe.remaining();
    let mut exact = PacketReader::new(r.read_bytes(n)?);
    let location = exact.read_lp_vec3()?;
    finish_reader(&exact, play::serverbound::INTERACT)?;
    Ok(location)
}

/// C2S `play/serverbound/minecraft:interact` (ID 26).
///
/// Verified against 26.3 `ServerboundInteractPacket.STREAM_CODEC` (attack was split into
/// `ServerboundAttackPacket`, ID 1):
/// `entity_id (VarInt)`, `hand (InteractionHand VarInt)`, `location (Vec3.LP_STREAM_CODEC)`,
/// `using_secondary_action (bool)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interact {
    pub entity_id: i32,
    pub hand: InteractionHand,
    pub location: DVec3,
    pub using_secondary_action: bool,
}

impl Interact {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        if !self.location.is_finite() {
            return Err(invalid("Interact location", -1));
        }
        let mut w = PacketWriter::new(buf);
        w.write_varint(nonnegative(self.entity_id, "Interact entity_id")?);
        w.write_varint(self.hand as i32);
        w.write_lp_vec3(self.location);
        w.write_bool(self.using_secondary_action);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let entity_id = c2s_nonnegative(r, "Interact entity_id")?;
        let hand = InteractionHand::try_from(crate::packets::chat_commands::strict_c2s_varint(r)?)?;
        let location = read_c2s_lp_vec3(r)?;
        if !location.is_finite() {
            return Err(invalid("Interact location", -1));
        }
        let using_secondary_action = r.read_bool()?;
        Ok(Self {
            entity_id,
            hand,
            location,
            using_secondary_action,
        })
    }
}

impl ServerboundPacket for Interact {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::INTERACT;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}

/// C2S `play/serverbound/minecraft:attack` (ID 1).
///
/// Verified against 26.3 `ServerboundAttackPacket.STREAM_CODEC`: single `VarInt(entityId)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attack {
    pub entity_id: i32,
}

impl Attack {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(buf, self.entity_id, "Attack entity_id")
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: c2s_nonnegative(r, "Attack entity_id")?,
        })
    }
}

impl ServerboundPacket for Attack {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::ATTACK;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self::decode_body(r)?;
        finish_reader(r, Self::PACKET_ID)?;
        Ok(v)
    }
}
