//! Inventory, container, equipment, interaction, and `DataComponentPatch` wire codecs
//! verified against Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
//!
//! Verified via `javap -c` against `server-26.3.jar` and `reports/{packets,registries}.json`:
//! - All 7 container packets use `FriendlyByteBuf.readContainerId`/`writeContainerId` (`VarInt`).
//! - `ClientboundSetHeldSlotPacket` (107): `VarInt(slot)`.
//! - `ServerboundSetCarriedItemPacket` (54): `i16(slot)`.
//! - `ClientboundSetEquipmentPacket` (104): `VarInt(entityId)`, continuation-bit `EquipmentSlot` (`0..=7`) + `ItemStack`.
//! - `ServerboundContainerClickPacket` (18): `VarInt(containerId)`, `VarInt(stateId)`, `i16(slotNum)`,
//!   `i8(buttonNum)`, `ContainerInput` (`VarInt 0..=6`), `Map<i16, HashedStack>` (max 128), `HashedStack(carriedItem)`.
//! - `ServerboundUseItemPacket` (67): `InteractionHand (VarInt)`, `sequence (VarInt)`, `yRot (f32)`, `xRot (f32)`.
//! - `ServerboundInteractPacket` (26): `entityId (VarInt)`, `InteractionHand (VarInt)`, `location (LpVec3)`, `usingSecondaryAction (bool)`.
//! - `ServerboundAttackPacket` (1): `entityId (VarInt)`.
//! - `ItemStack.OPTIONAL_STREAM_CODEC`: `count (VarInt)`; if `> 0`: `item_id (VarInt)`, `DataComponentPatch`.
//! - `ItemStackTemplate.STREAM_CODEC`: `item_id (VarInt)`, `count (VarInt)`, `DataComponentPatch`.
//! - `HashedStack.STREAM_CODEC`: `bool present`; if true: `item_id (VarInt)`, `count (VarInt)`,
//!   `added_hashes: Map<VarInt, i32> (max 256)`, `removed: Set<VarInt> (max 256)`.
//! - `ResolvableProfile.STREAM_CODEC`: `Either<GameProfile (true), Partial (false)>` + `PlayerSkin$Patch`
//!   (`Option<Identifier> body/cape/elytra`, `Option<PlayerModelType (bool: true=Slim, false=Wide)>`).
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use bytes::{BufMut, Bytes, BytesMut};
use glam::DVec3;
use uuid::Uuid;

use crate::generated::packet_ids::play;
use crate::generated::registries::data_component_type;
use crate::nbt::{NbtCompound,NbtTag};
use crate::packets::play::InteractionHand;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, BlockPos, Identifier, PacketReader, PacketWriter, ProtocolError,
    ProtocolResult, write_varint,
};

const MAX_PATCH: usize = 256;
const MAX_LIST: usize = 4096;
const MAX_LORE: usize = 256;
const MAX_CHANGED_SLOTS: usize = 128;
const MAX_PROPERTIES: usize = 16;
const MAX_PROPERTY_NAME: usize = 64;
const MAX_PROPERTY_SIGNATURE: usize = 1024;
const MAX_NBT_BYTES: usize = 2 * 1024 * 1024;
const MAX_INVENTORY_BODY: usize = 8 * 1024 * 1024;
const MAX_NBT_DEPTH: usize = 64;
const MAX_NBT_NODES: usize = 262_144;

/// Verified Minecraft 26.3 `minecraft:data_component_type` protocol registry IDs.
pub mod component_ids {
    use super::data_component_type;

    pub const CUSTOM_DATA: i32 = data_component_type::CUSTOM_DATA;
    pub const MAX_STACK_SIZE: i32 = data_component_type::MAX_STACK_SIZE;
    pub const UNBREAKABLE: i32 = data_component_type::UNBREAKABLE;
    pub const CUSTOM_NAME: i32 = data_component_type::CUSTOM_NAME;
    pub const ITEM_NAME: i32 = data_component_type::ITEM_NAME;
    pub const ITEM_MODEL: i32 = data_component_type::ITEM_MODEL;
    pub const LORE: i32 = data_component_type::LORE;
    pub const ENCHANTMENTS: i32 = data_component_type::ENCHANTMENTS;
    pub const CUSTOM_MODEL_DATA: i32 = data_component_type::CUSTOM_MODEL_DATA;
    pub const TOOLTIP_DISPLAY: i32 = data_component_type::TOOLTIP_DISPLAY;
    pub const ENCHANTMENT_GLINT_OVERRIDE: i32 = data_component_type::ENCHANTMENT_GLINT_OVERRIDE;
    pub const TOOL: i32 = data_component_type::TOOL;
    pub const EQUIPPABLE: i32 = data_component_type::EQUIPPABLE;
    pub const DYED_COLOR: i32 = data_component_type::DYED_COLOR;
    pub const PROFILE: i32 = data_component_type::PROFILE;
    // Exact protocol 777 report IDs; report-free build fallback exposes only the original fifteen.
    pub const MAX_DAMAGE: i32 = 2;
    pub const DAMAGE: i32 = 3;
    pub const USE_EFFECTS: i32 = 5;
    pub const MINIMUM_ATTACK_CHARGE: i32 = 7;
    pub const DAMAGE_TYPE: i32 = 8;
    pub const RARITY: i32 = 12;
    pub const CAN_PLACE_ON: i32 = 14;
    pub const CAN_BREAK: i32 = 15;
    pub const ATTRIBUTE_MODIFIERS: i32 = 16;
    pub const REPAIR_COST: i32 = 19;
    pub const CREATIVE_SLOT_LOCK: i32 = 20;
    pub const INTANGIBLE_PROJECTILE: i32 = 22;
    pub const FOOD: i32 = 23;
    pub const CONSUMABLE: i32 = 24;
    pub const USE_REMAINDER: i32 = 25;
    pub const USE_COOLDOWN: i32 = 26;
    pub const DAMAGE_RESISTANT: i32 = 27;
    pub const WEAPON: i32 = 29;
    pub const ATTACK_RANGE: i32 = 30;
    pub const ENCHANTABLE: i32 = 31;
    pub const REPAIRABLE: i32 = 33;
    pub const GLIDER: i32 = 34;
    pub const TOOLTIP_STYLE: i32 = 35;
    pub const DEATH_PROTECTION: i32 = 36;
    pub const BLOCKS_ATTACKS: i32 = 37;
    pub const PIERCING_WEAPON: i32 = 38;
    pub const KINETIC_WEAPON: i32 = 39;
    pub const ATTACK_ANIMATION: i32 = 40;
    pub const INTERACT_ANIMATION: i32 = 41;
    pub const ADDITIONAL_TRADE_COST: i32 = 42;
    pub const BLOCK_TRANSFORMER: i32 = 43;
    pub const VILLAGER_FOOD: i32 = 44;
    pub const STORED_ENCHANTMENTS: i32 = 45;
    pub const DYE: i32 = 46;
    pub const MAP_ID: i32 = 48;
    pub const MAP_DECORATIONS: i32 = 49;
    pub const MAP_POST_PROCESSING: i32 = 50;
    pub const CHARGED_PROJECTILES: i32 = 51;
    pub const BUNDLE_CONTENTS: i32 = 52;
    pub const POTION_CONTENTS: i32 = 53;
    pub const POTION_DURATION_SCALE: i32 = 54;
    pub const SUSPICIOUS_STEW_EFFECTS: i32 = 55;
    pub const WRITABLE_BOOK_CONTENT: i32 = 56;
    pub const WRITTEN_BOOK_CONTENT: i32 = 57;
    pub const TRIM: i32 = 58;
    pub const DEBUG_STICK_STATE: i32 = 59;
    pub const ENTITY_DATA: i32 = 60;
    pub const BUCKET_ENTITY_DATA: i32 = 61;
    pub const BLOCK_ENTITY_DATA: i32 = 62;
    pub const INSTRUMENT: i32 = 63;
    pub const PROVIDES_TRIM_MATERIAL: i32 = 64;
    pub const OMINOUS_BOTTLE_AMPLIFIER: i32 = 65;
    pub const JUKEBOX_PLAYABLE: i32 = 66;
    pub const PROVIDES_BANNER_PATTERNS: i32 = 67;
    pub const RECIPES: i32 = 68;
    pub const LODESTONE_TRACKER: i32 = 69;
    pub const FIREWORK_EXPLOSION: i32 = 70;
    pub const FIREWORKS: i32 = 71;
    pub const NOTE_BLOCK_SOUND: i32 = 73;
    pub const BANNER_PATTERNS: i32 = 74;
    pub const BASE_COLOR: i32 = 75;
    pub const POT_DECORATIONS: i32 = 76;
    pub const CONTAINER: i32 = 77;
    pub const BLOCK_STATE: i32 = 78;
    pub const BEES: i32 = 79;
    pub const SULFUR_CUBE_CONTENT: i32 = 80;
    pub const LOCK: i32 = 81;
    pub const CONTAINER_LOOT: i32 = 82;
    pub const BREAK_SOUND: i32 = 83;
    pub const COMPOSTABLE: i32 = 84;
    pub const COOKING_FUEL: i32 = 85;
    pub const BREWING_FUEL: i32 = 86;
    pub const MOB_VISIBILITY: i32 = 87;
    pub const VILLAGER_VARIANT: i32 = 88;
    pub const WOLF_VARIANT: i32 = 89;
    pub const WOLF_SOUND_VARIANT: i32 = 90;
    pub const WOLF_COLLAR: i32 = 91;
    pub const FOX_VARIANT: i32 = 92;
    pub const SALMON_SIZE: i32 = 93;
    pub const PARROT_VARIANT: i32 = 94;
    pub const TROPICAL_FISH_PATTERN: i32 = 95;
    pub const TROPICAL_FISH_BASE_COLOR: i32 = 96;
    pub const TROPICAL_FISH_PATTERN_COLOR: i32 = 97;
    pub const MOOSHROOM_VARIANT: i32 = 98;
    pub const RABBIT_VARIANT: i32 = 99;
    pub const PIG_VARIANT: i32 = 100;
    pub const PIG_SOUND_VARIANT: i32 = 101;
    pub const COW_VARIANT: i32 = 102;
    pub const COW_SOUND_VARIANT: i32 = 103;
    pub const CHICKEN_VARIANT: i32 = 104;
    pub const CHICKEN_SOUND_VARIANT: i32 = 105;
    pub const ZOMBIE_NAUTILUS_VARIANT: i32 = 106;
    pub const FROG_VARIANT: i32 = 107;
    pub const HORSE_VARIANT: i32 = 108;
    pub const PAINTING_VARIANT: i32 = 109;
    pub const LLAMA_VARIANT: i32 = 110;
    pub const AXOLOTL_VARIANT: i32 = 111;
    pub const CAT_VARIANT: i32 = 112;
    pub const CAT_SOUND_VARIANT: i32 = 113;
    pub const CAT_COLLAR: i32 = 114;
    pub const SHEEP_COLOR: i32 = 115;
    pub const SHULKER_COLOR: i32 = 116;
    pub const PROVIDES_POTTERY_PATTERN: i32 = 117;
    pub const SIGN_TEXT_FRONT: i32 = 118;
    pub const SIGN_TEXT_BACK: i32 = 119;
    pub const WAXED: i32 = 120;
    pub const CUSHION_COLOR: i32 = 121;
}

fn invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}

fn check_body_budget(n: usize) -> ProtocolResult<()> {
    if n > MAX_INVENTORY_BODY {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: MAX_INVENTORY_BODY,
        })
    } else {
        Ok(())
    }
}

fn ensure_append(out: &BytesMut, n: usize) -> ProtocolResult<()> {
    let total = out
        .len()
        .checked_add(n)
        .ok_or(ProtocolError::LengthExceedsLimit {
            len: usize::MAX,
            max: MAX_INVENTORY_BODY,
        })?;
    check_body_budget(total)
}

fn nonnegative(v: i32, field: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(invalid(field, v)) } else { Ok(v) }
}

fn positive(v: i32, field: &'static str) -> ProtocolResult<i32> {
    if v <= 0 { Err(invalid(field, v)) } else { Ok(v) }
}

fn finite(f: f32, field: &'static str) -> ProtocolResult<f32> {
    if f.is_finite() {
        Ok(f)
    } else {
        Err(invalid(field, f.to_bits() as i32))
    }
}

fn read_nonnegative(r: &mut PacketReader<'_>, field: &'static str) -> ProtocolResult<i32> {
    nonnegative(r.read_varint()?, field)
}

fn read_len(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = r.read_varint()?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let len = n as usize;
    if len > max {
        return Err(ProtocolError::LengthExceedsLimit { len, max });
    }
    Ok(len)
}

fn put_nonnegative(out: &mut BytesMut, v: i32, field: &'static str) -> ProtocolResult<()> {
    write_varint(nonnegative(v, field)?, out);
    Ok(())
}

fn put_len(out: &mut BytesMut, n: usize, max: usize) -> ProtocolResult<()> {
    if n > max || n > i32::MAX as usize {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    write_varint(n as i32, out);
    Ok(())
}

fn put_string(out: &mut BytesMut, s: &str, max_chars: usize) -> ProtocolResult<()> {
    ensure_append(out, s.len().saturating_add(5))?;
    PacketWriter::new(out).write_string(s, max_chars)
}

fn put_float(out: &mut BytesMut, f: f32, field: &'static str) -> ProtocolResult<()> {
    out.put_u32(finite(f, field)?.to_bits());
    Ok(())
}

fn put_opt<T>(
    out: &mut BytesMut,
    value: Option<&T>,
    f: impl FnOnce(&mut BytesMut, &T) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    out.put_u8(u8::from(value.is_some()));
    if let Some(v) = value {
        f(out, v)?;
    }
    Ok(())
}

fn read_vec<'a, T>(
    r: &mut PacketReader<'a>,
    max: usize,
    mut f: impl FnMut(&mut PacketReader<'a>) -> ProtocolResult<T>,
) -> ProtocolResult<Vec<T>> {
    let n = read_len(r, max)?;
    let mut values = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        values.push(f(r)?);
    }
    Ok(values)
}

fn put_vec<T>(
    out: &mut BytesMut,
    values: &[T],
    max: usize,
    mut f: impl FnMut(&mut BytesMut, &T) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    put_len(out, values.len(), max)?;
    for v in values {
        f(out, v)?;
        check_body_budget(out.len())?;
    }
    Ok(())
}

fn unique_ids(ids: impl IntoIterator<Item = i32>, field: &'static str) -> ProtocolResult<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        nonnegative(id, field)?;
        if !seen.insert(id) {
            return Err(invalid(field, id));
        }
    }
    Ok(())
}

fn atomic_write(
    out: &mut BytesMut,
    f: impl FnOnce(&mut BytesMut) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut tmp)?;
    check_body_budget(tmp.len())?;
    out.extend_from_slice(&tmp);
    Ok(())
}

fn finish_reader(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: r.remaining(),
        })
    }
}

/// Structurally validated, lossless anonymous Network-NBT payload.
///
/// Preserves Java modified UTF-8 bytes verbatim and enforces bounded depth/node/byte limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkNbt(Bytes);

impl NetworkNbt {
    pub fn from_unnamed_bytes(bytes: Bytes) -> ProtocolResult<Self> {
        if bytes.len() > MAX_NBT_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: bytes.len(),
                max: MAX_NBT_BYTES,
            });
        }
        let mut r = PacketReader::new(&bytes);
        scan_nbt(&mut r)?;
        if !r.is_empty() {
            return Err(ProtocolError::Nbt("trailing bytes in NetworkNbt".into()));
        }
        Ok(Self(bytes))
    }

    pub fn from_nbt_tag(tag: &NbtTag) -> ProtocolResult<Self> {
        let mut buf = BytesMut::new();
        tag.encode_network(&mut buf)?;
        Self::from_unnamed_bytes(buf.freeze())
    }

    pub fn to_nbt_tag(&self) -> ProtocolResult<NbtTag> {
        let mut r = PacketReader::new(&self.0);
        let tag = NbtTag::decode_network(&mut r)?;
        if !r.is_empty() {
            return Err(ProtocolError::Nbt("trailing bytes in NetworkNbt".into()));
        }
        Ok(tag)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    pub fn root_type(&self) -> u8 {
        self.0[0]
    }

    fn check_root(&self, root: NbtRoot) -> ProtocolResult<()> {
        let actual = self.root_type();
        let ok = match root {
            NbtRoot::Compound => actual == 10,
            NbtRoot::Text => matches!(actual, 8..=10),
        };
        if ok {
            Ok(())
        } else {
            Err(invalid("NetworkNbt root tag", i32::from(actual)))
        }
    }

    fn write(&self, out: &mut BytesMut, root: NbtRoot) -> ProtocolResult<()> {
        self.check_root(root)?;
        ensure_append(out, self.as_bytes().len())?;
        out.extend_from_slice(self.as_bytes());
        Ok(())
    }

    fn read(r: &mut PacketReader<'_>, root: NbtRoot) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        scan_nbt(r)?;
        let consumed = before.len() - r.remaining();
        let value = Self(Bytes::copy_from_slice(&before[..consumed]));
        value.check_root(root)?;
        Ok(value)
    }
}

#[derive(Clone, Copy)]
enum NbtRoot {
    Compound,
    Text,
}

fn scan_nbt(r: &mut PacketReader<'_>) -> ProtocolResult<()> {
    let start_rem = r.remaining();
    let kind = r.read_u8()?;
    let mut nodes_left = MAX_NBT_NODES;
    scan_nbt_payload(r, kind, 0, start_rem, &mut nodes_left)
}

fn nbt_limit(r: &PacketReader<'_>, start_rem: usize) -> ProtocolResult<()> {
    let consumed = start_rem - r.remaining();
    if consumed > MAX_NBT_BYTES {
        Err(ProtocolError::LengthExceedsLimit {
            len: consumed,
            max: MAX_NBT_BYTES,
        })
    } else {
        Ok(())
    }
}

fn nbt_string(r: &mut PacketReader<'_>) -> ProtocolResult<()> {
    let n = usize::from(r.read_u16()?);
    r.read_bytes(n)?;
    Ok(())
}

fn nbt_count(r: &mut PacketReader<'_>, cap: usize) -> ProtocolResult<usize> {
    let n = nonnegative(r.read_i32()?, "NBT count")? as usize;
    if n > cap {
        Err(ProtocolError::LengthExceedsLimit { len: n, max: cap })
    } else {
        Ok(n)
    }
}

fn scan_nbt_payload(
    r: &mut PacketReader<'_>,
    kind: u8,
    depth: usize,
    start_rem: usize,
    nodes_left: &mut usize,
) -> ProtocolResult<()> {
    if depth > MAX_NBT_DEPTH || *nodes_left == 0 {
        return Err(ProtocolError::Nbt("NBT depth/node limit exceeded".into()));
    }
    *nodes_left -= 1;
    nbt_limit(r, start_rem)?;
    match kind {
        1 => {
            r.read_bytes(1)?;
        }
        2 => {
            r.read_bytes(2)?;
        }
        3 | 5 => {
            r.read_bytes(4)?;
        }
        4 | 6 => {
            r.read_bytes(8)?;
        }
        7 | 11 | 12 => {
            let width = match kind {
                7 => 1,
                11 => 4,
                _ => 8,
            };
            let n = nbt_count(r, MAX_NBT_BYTES / width)?;
            r.read_bytes(n * width)?;
        }
        8 => nbt_string(r)?,
        9 => {
            let child = r.read_u8()?;
            let n = nbt_count(r, *nodes_left)?;
            if child > 12 || (child == 0 && n != 0) {
                return Err(invalid("NBT list element tag", i32::from(child)));
            }
            for _ in 0..n {
                scan_nbt_payload(r, child, depth + 1, start_rem, nodes_left)?;
            }
        }
        10 => loop {
            let child = r.read_u8()?;
            if child == 0 {
                break;
            }
            if child > 12 {
                return Err(invalid("NBT compound child tag", i32::from(child)));
            }
            nbt_string(r)?;
            scan_nbt_payload(r, child, depth + 1, start_rem, nodes_left)?;
        },
        _ => return Err(invalid("NBT tag type", i32::from(kind))),
    }
    nbt_limit(r, start_rem)
}

/// Registry-backed `HolderSet` (`ByteBufCodecs.holderSet`: `0` = tag `Identifier`, `n + 1` = `n` direct registry IDs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderSet {
    Tag(Identifier),
    Direct(Vec<i32>),
}

impl HolderSet {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Tag(tag) => {
                write_varint(0, out);
                tag.write(out)
            }
            Self::Direct(ids) => {
                unique_ids(ids.iter().copied(), "HolderSet ID")?;
                if ids.len() > MAX_LIST {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: ids.len(),
                        max: MAX_LIST,
                    });
                }
                write_varint(ids.len() as i32 + 1, out);
                for &id in ids {
                    put_nonnegative(out, id, "HolderSet ID")?;
                }
                Ok(())
            }
        }
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let marker = read_nonnegative(r, "HolderSet marker")? as usize;
        if marker == 0 {
            return Ok(Self::Tag(r.read_identifier()?));
        }
        let n = marker - 1;
        if n > MAX_LIST {
            return Err(ProtocolError::LengthExceedsLimit {
                len: n,
                max: MAX_LIST,
            });
        }
        let mut ids = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            ids.push(read_nonnegative(r, "HolderSet ID")?);
        }
        unique_ids(ids.iter().copied(), "HolderSet ID")?;
        Ok(Self::Direct(ids))
    }
}

/// `Holder<SoundEvent>` (`SoundEvent.STREAM_CODEC`: `0` = inline `(Identifier, Option<f32>)`, `n + 1` = registry ID `n`).
#[derive(Debug, Clone, PartialEq)]
pub enum SoundHolder {
    Registry(i32),
    Inline {
        name: Identifier,
        fixed_range: Option<f32>,
    },
}

impl SoundHolder {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Registry(id) => {
                let v = nonnegative(*id, "SoundEvent ID")?
                    .checked_add(1)
                    .ok_or_else(|| invalid("SoundEvent ID overflow", *id))?;
                write_varint(v, out);
                Ok(())
            }
            Self::Inline { name, fixed_range } => {
                write_varint(0, out);
                name.write(out)?;
                put_opt(out, fixed_range.as_ref(), |w, f| {
                    put_float(w, *f, "SoundEvent fixed_range")
                })
            }
        }
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let marker = read_nonnegative(r, "SoundEvent holder")?;
        if marker == 0 {
            let name = r.read_identifier()?;
            let fixed_range = r.read_option(|r| finite(r.read_f32()?, "SoundEvent fixed_range"))?;
            Ok(Self::Inline { name, fixed_range })
        } else {
            Ok(Self::Registry(marker - 1))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CustomModelData {
    pub floats: Vec<f32>,
    pub flags: Vec<bool>,
    pub strings: Vec<String>,
    pub colors: Vec<i32>,
}

impl CustomModelData {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_vec(out, &self.floats, MAX_LIST, |w, f| {
            put_float(w, *f, "CustomModelData float")
        })?;
        put_vec(out, &self.flags, MAX_LIST, |w, b| {
            w.put_u8(u8::from(*b));
            Ok(())
        })?;
        put_vec(out, &self.strings, MAX_LIST, |w, s| {
            put_string(w, s, DEFAULT_MAX_STRING_CHARS)
        })?;
        put_vec(out, &self.colors, MAX_LIST, |w, c| {
            w.put_i32(*c);
            Ok(())
        })
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            floats: read_vec(r, MAX_LIST, |r| {
                finite(r.read_f32()?, "CustomModelData float")
            })?,
            flags: read_vec(r, MAX_LIST, PacketReader::read_bool)?,
            strings: read_vec(r, MAX_LIST, |r| r.read_string(DEFAULT_MAX_STRING_CHARS))?,
            colors: read_vec(r, MAX_LIST, PacketReader::read_i32)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooltipDisplay {
    pub hide_tooltip: bool,
    pub hidden_components: Vec<i32>,
}

impl TooltipDisplay {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        unique_ids(
            self.hidden_components.iter().copied(),
            "hidden component ID",
        )?;
        out.put_u8(u8::from(self.hide_tooltip));
        put_vec(out, &self.hidden_components, MAX_PATCH, |w, id| {
            put_nonnegative(w, *id, "hidden component ID")
        })
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let hide_tooltip = r.read_bool()?;
        let hidden_components = read_vec(r, MAX_PATCH, |r| {
            read_nonnegative(r, "hidden component ID")
        })?;
        unique_ids(hidden_components.iter().copied(), "hidden component ID")?;
        Ok(Self {
            hide_tooltip,
            hidden_components,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolRule {
    pub blocks: HolderSet,
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub rules: Vec<ToolRule>,
    pub default_mining_speed: f32,
    pub damage_per_block: i32,
    pub can_destroy_blocks_in_creative: bool,
}

impl Tool {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_vec(out, &self.rules, MAX_LIST, |w, rule| {
            rule.blocks.write(w)?;
            put_opt(w, rule.speed.as_ref(), |w, f| {
                put_float(w, *f, "ToolRule speed")
            })?;
            put_opt(w, rule.correct_for_drops.as_ref(), |w, b| {
                w.put_u8(u8::from(*b));
                Ok(())
            })
        })?;
        put_float(out, self.default_mining_speed, "Tool default_mining_speed")?;
        put_nonnegative(out, self.damage_per_block, "Tool damage_per_block")?;
        out.put_u8(u8::from(self.can_destroy_blocks_in_creative));
        Ok(())
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            rules: read_vec(r, MAX_LIST, |r| {
                Ok(ToolRule {
                    blocks: HolderSet::read(r)?,
                    speed: r.read_option(|r| finite(r.read_f32()?, "ToolRule speed"))?,
                    correct_for_drops: r.read_option(PacketReader::read_bool)?,
                })
            })?,
            default_mining_speed: finite(r.read_f32()?, "Tool default_mining_speed")?,
            damage_per_block: read_nonnegative(r, "Tool damage_per_block")?,
            can_destroy_blocks_in_creative: r.read_bool()?,
        })
    }
}

/// Verified against 26.3 `Equippable.STREAM_CODEC` (11 fields) & `EquipmentSlot` (`0..=7`).
#[derive(Debug, Clone, PartialEq)]
pub struct Equippable {
    pub slot: i32,
    pub equip_sound: SoundHolder,
    pub asset_id: Option<Identifier>,
    pub camera_overlay: Option<Identifier>,
    pub allowed_entities: Option<HolderSet>,
    pub dispensable: bool,
    pub swappable: bool,
    pub damage_on_hurt: bool,
    pub equip_on_interact: bool,
    pub can_be_sheared: bool,
    pub shearing_sound: SoundHolder,
}

impl Equippable {
    fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if !(0..=7).contains(&self.slot) {
            return Err(invalid("EquipmentSlot", self.slot));
        }
        write_varint(self.slot, out);
        self.equip_sound.write(out)?;
        put_opt(out, self.asset_id.as_ref(), |w, x| x.write(w))?;
        put_opt(out, self.camera_overlay.as_ref(), |w, x| x.write(w))?;
        put_opt(out, self.allowed_entities.as_ref(), |w, x| x.write(w))?;
        for value in [
            self.dispensable,
            self.swappable,
            self.damage_on_hurt,
            self.equip_on_interact,
            self.can_be_sheared,
        ] {
            out.put_u8(u8::from(value));
        }
        self.shearing_sound.write(out)
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let slot = r.read_varint()?;
        if !(0..=7).contains(&slot) {
            return Err(invalid("EquipmentSlot", slot));
        }
        Ok(Self {
            slot,
            equip_sound: SoundHolder::read(r)?,
            asset_id: r.read_option(PacketReader::read_identifier)?,
            camera_overlay: r.read_option(PacketReader::read_identifier)?,
            allowed_entities: r.read_option(HolderSet::read)?,
            dispensable: r.read_bool()?,
            swappable: r.read_bool()?,
            damage_on_hurt: r.read_bool()?,
            equip_on_interact: r.read_bool()?,
            can_be_sheared: r.read_bool()?,
            shearing_sound: SoundHolder::read(r)?,
        })
    }
}

/// Property entry in `ByteBufCodecs.GAME_PROFILE_PROPERTIES` (`ByteBufCodecs$35`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

fn write_properties(out: &mut BytesMut, props: &[ProfileProperty]) -> ProtocolResult<()> {
    put_vec(out, props, MAX_PROPERTIES, |w, p| {
        put_string(w, &p.name, MAX_PROPERTY_NAME)?;
        put_string(w, &p.value, DEFAULT_MAX_STRING_CHARS)?;
        put_opt(w, p.signature.as_ref(), |w, s| {
            put_string(w, s, MAX_PROPERTY_SIGNATURE)
        })
    })
}

fn read_properties(r: &mut PacketReader<'_>) -> ProtocolResult<Vec<ProfileProperty>> {
    read_vec(r, MAX_PROPERTIES, |r| {
        Ok(ProfileProperty {
            name: r.read_string(MAX_PROPERTY_NAME)?,
            value: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
            signature: r.read_option(|r| r.read_string(MAX_PROPERTY_SIGNATURE))?,
        })
    })
}

/// Verified against 26.3 `PlayerModelType.STREAM_CODEC`: `bool` (`true = Slim`, `false = Wide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerModelType {
    Slim,
    Wide,
}

impl PlayerModelType {
    fn write(self, out: &mut BytesMut) {
        out.put_u8(u8::from(matches!(self, Self::Slim)));
    }

    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(if r.read_bool()? {
            Self::Slim
        } else {
            Self::Wide
        })
    }
}

/// Verified against 26.3 `PlayerSkin$Patch.STREAM_CODEC`:
/// 4 optional fields: `body`, `cape`, `elytra` (`ClientAsset$ResourceTexture = Identifier`),
/// `model` (`PlayerModelType`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlayerSkinPatch {
    pub body: Option<Identifier>,
    pub cape: Option<Identifier>,
    pub elytra: Option<Identifier>,
    pub model: Option<PlayerModelType>,
}

impl PlayerSkinPatch {
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_opt(out, self.body.as_ref(), |w, id| id.write(w))?;
        put_opt(out, self.cape.as_ref(), |w, id| id.write(w))?;
        put_opt(out, self.elytra.as_ref(), |w, id| id.write(w))?;
        put_opt(out, self.model.as_ref(), |w, m| {
            m.write(w);
            Ok(())
        })
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            body: r.read_option(PacketReader::read_identifier)?,
            cape: r.read_option(PacketReader::read_identifier)?,
            elytra: r.read_option(PacketReader::read_identifier)?,
            model: r.read_option(PlayerModelType::read)?,
        })
    }
}

/// Inner `Either<GameProfile, ResolvableProfile$Partial>` in 26.3 `ResolvableProfile.STREAM_CODEC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvableProfileData {
    /// Left branch (`bool == true`, `ByteBufCodecs.GAME_PROFILE`): complete `GameProfile`.
    Static {
        id: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
    },
    /// Right branch (`bool == false`, `ResolvableProfile$Partial.STREAM_CODEC`): partial/dynamic lookup.
    Dynamic {
        name: Option<String>,
        id: Option<Uuid>,
        properties: Vec<ProfileProperty>,
    },
}

/// Verified against 26.3 `ResolvableProfile.STREAM_CODEC`:
/// `ByteBufCodecs.either(GAME_PROFILE, Partial.STREAM_CODEC)` followed by `PlayerSkin$Patch.STREAM_CODEC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvableProfile {
    pub data: ResolvableProfileData,
    pub skin_patch: PlayerSkinPatch,
}

impl ResolvableProfile {
    /// Constructs a partial/dynamic profile with empty `skin_patch`.
    pub fn partial(
        name: Option<String>,
        id: Option<Uuid>,
        properties: Vec<ProfileProperty>,
    ) -> Self {
        Self {
            data: ResolvableProfileData::Dynamic {
                name,
                id,
                properties,
            },
            skin_patch: PlayerSkinPatch::default(),
        }
    }

    /// Constructs a static complete `GameProfile` with empty `skin_patch`.
    pub fn static_profile(id: Uuid, name: String, properties: Vec<ProfileProperty>) -> Self {
        Self {
            data: ResolvableProfileData::Static {
                id,
                name,
                properties,
            },
            skin_patch: PlayerSkinPatch::default(),
        }
    }

    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match &self.data {
            ResolvableProfileData::Static {
                id,
                name,
                properties,
            } => {
                out.put_u8(1); // Either.left (GAME_PROFILE)
                out.extend_from_slice(id.as_bytes());
                put_string(out, name, 16)?;
                write_properties(out, properties)?;
            }
            ResolvableProfileData::Dynamic {
                name,
                id,
                properties,
            } => {
                out.put_u8(0); // Either.right (ResolvableProfile$Partial)
                put_opt(out, name.as_ref(), |w, n| put_string(w, n, 16))?;
                put_opt(out, id.as_ref(), |w, u| {
                    w.extend_from_slice(u.as_bytes());
                    Ok(())
                })?;
                write_properties(out, properties)?;
            }
        }
        self.skin_patch.write(out)
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let data = if r.read_bool()? {
            let id = r.read_uuid()?;
            let name = r.read_string(16)?;
            let properties = read_properties(r)?;
            ResolvableProfileData::Static {
                id,
                name,
                properties,
            }
        } else {
            let name = r.read_option(|r| r.read_string(16))?;
            let id = r.read_option(PacketReader::read_uuid)?;
            let properties = read_properties(r)?;
            ResolvableProfileData::Dynamic {
                name,
                id,
                properties,
            }
        };
        let skin_patch = PlayerSkinPatch::read(r)?;
        Ok(Self { data, skin_patch })
    }
}

// Additional concrete MC 26.3 codecs from named server STREAM_CODEC bytecode.

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum ItemRarity { Common=0, Uncommon=1, Rare=2, Epic=3 }
impl ItemRarity{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Common),1=>Ok(Self::Uncommon),2=>Ok(Self::Rare),3=>Ok(Self::Epic),v=>Err(invalid("ItemRarity",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum DyeColor { White=0, Orange=1, Magenta=2, LightBlue=3, Yellow=4, Lime=5, Pink=6, Gray=7, LightGray=8, Cyan=9, Purple=10, Blue=11, Brown=12, Green=13, Red=14, Black=15 }
impl DyeColor{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::White),1=>Ok(Self::Orange),2=>Ok(Self::Magenta),3=>Ok(Self::LightBlue),4=>Ok(Self::Yellow),5=>Ok(Self::Lime),6=>Ok(Self::Pink),7=>Ok(Self::Gray),8=>Ok(Self::LightGray),9=>Ok(Self::Cyan),10=>Ok(Self::Purple),11=>Ok(Self::Blue),12=>Ok(Self::Brown),13=>Ok(Self::Green),14=>Ok(Self::Red),15=>Ok(Self::Black),v=>Err(invalid("DyeColor",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum SwingAnimationType { None=0, Whack=1, Stab=2 }
impl SwingAnimationType{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::None),1=>Ok(Self::Whack),2=>Ok(Self::Stab),v=>Err(invalid("SwingAnimationType",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum MapPostProcessing { Lock=0, Scale=1 }
impl MapPostProcessing{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Lock),1=>Ok(Self::Scale),v=>Err(invalid("MapPostProcessing",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum FireworkShape { SmallBall=0, LargeBall=1, Star=2, Creeper=3, Burst=4 }
impl FireworkShape{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::SmallBall),1=>Ok(Self::LargeBall),2=>Ok(Self::Star),3=>Ok(Self::Creeper),4=>Ok(Self::Burst),v=>Err(invalid("FireworkShape",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum FoxVariant { Red=0, Snow=1 }
impl FoxVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Red),1=>Ok(Self::Snow),v=>Err(invalid("FoxVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum SalmonSize { Small=0, Medium=1, Large=2 }
impl SalmonSize{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Small),1=>Ok(Self::Medium),2=>Ok(Self::Large),v=>Err(invalid("SalmonSize",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum ParrotVariant { RedBlue=0, Blue=1, Green=2, YellowBlue=3, Gray=4 }
impl ParrotVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::RedBlue),1=>Ok(Self::Blue),2=>Ok(Self::Green),3=>Ok(Self::YellowBlue),4=>Ok(Self::Gray),v=>Err(invalid("ParrotVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum TropicalFishPattern { Kob=0, Sunstreak=256, Snooper=512, Dasher=768, Brinely=1024, Spotty=1280, Flopper=1, Stripey=257, Glitter=513, Blockfish=769, Betty=1025, Clayfish=1281 }
impl TropicalFishPattern{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Kob),256=>Ok(Self::Sunstreak),512=>Ok(Self::Snooper),768=>Ok(Self::Dasher),1024=>Ok(Self::Brinely),1280=>Ok(Self::Spotty),1=>Ok(Self::Flopper),257=>Ok(Self::Stripey),513=>Ok(Self::Glitter),769=>Ok(Self::Blockfish),1025=>Ok(Self::Betty),1281=>Ok(Self::Clayfish),v=>Err(invalid("TropicalFishPattern",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum MooshroomVariant { Red=0, Brown=1 }
impl MooshroomVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Red),1=>Ok(Self::Brown),v=>Err(invalid("MooshroomVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum RabbitVariant { Brown=0, White=1, Black=2, WhiteSplotched=3, Gold=4, Salt=5, Evil=99 }
impl RabbitVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Brown),1=>Ok(Self::White),2=>Ok(Self::Black),3=>Ok(Self::WhiteSplotched),4=>Ok(Self::Gold),5=>Ok(Self::Salt),99=>Ok(Self::Evil),v=>Err(invalid("RabbitVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum HorseVariant { White=0, Creamy=1, Chestnut=2, Brown=3, Black=4, Gray=5, DarkBrown=6 }
impl HorseVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::White),1=>Ok(Self::Creamy),2=>Ok(Self::Chestnut),3=>Ok(Self::Brown),4=>Ok(Self::Black),5=>Ok(Self::Gray),6=>Ok(Self::DarkBrown),v=>Err(invalid("HorseVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum LlamaVariant { Creamy=0, White=1, Brown=2, Gray=3 }
impl LlamaVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Creamy),1=>Ok(Self::White),2=>Ok(Self::Brown),3=>Ok(Self::Gray),v=>Err(invalid("LlamaVariant",v))}}
}


/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum AxolotlVariant { Lucy=0, Wild=1, Gold=2, Cyan=3, Blue=4 }
impl AxolotlVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Lucy),1=>Ok(Self::Wild),2=>Ok(Self::Gold),3=>Ok(Self::Cyan),4=>Ok(Self::Blue),v=>Err(invalid("AxolotlVariant",v))}}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct DamageTypeRef(i32);
impl DamageTypeRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"DamageTypeRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"DamageTypeRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct MobEffectRef(i32);
impl MobEffectRef{
    pub fn new(id:i32)->ProtocolResult<Self>{
        // Contiguous static registry in pinned 26.3 registries.json (0..=39).
        if !(0..=39).contains(&id){return Err(invalid("MobEffectRef",id));}Ok(Self(id))
    }
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"MobEffectRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PotionRef(i32);
impl PotionRef{
    pub fn new(id:i32)->ProtocolResult<Self>{
        // Contiguous static registry in pinned 26.3 registries.json (0..=45).
        if !(0..=45).contains(&id){return Err(invalid("PotionRef",id));}Ok(Self(id))
    }
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"PotionRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct VillagerTypeRef(i32);
impl VillagerTypeRef{
    pub fn new(id:i32)->ProtocolResult<Self>{
        // Contiguous static registry in pinned 26.3 registries.json (0..=6).
        if !(0..=6).contains(&id){return Err(invalid("VillagerTypeRef",id));}Ok(Self(id))
    }
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"VillagerTypeRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct WolfVariantRef(i32);
impl WolfVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"WolfVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"WolfVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct WolfSoundVariantRef(i32);
impl WolfSoundVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"WolfSoundVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"WolfSoundVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PigVariantRef(i32);
impl PigVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"PigVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"PigVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PigSoundVariantRef(i32);
impl PigSoundVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"PigSoundVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"PigSoundVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CowVariantRef(i32);
impl CowVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"CowVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"CowVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CowSoundVariantRef(i32);
impl CowSoundVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"CowSoundVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"CowSoundVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ChickenVariantRef(i32);
impl ChickenVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"ChickenVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"ChickenVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ChickenSoundVariantRef(i32);
impl ChickenSoundVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"ChickenSoundVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"ChickenSoundVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ZombieNautilusVariantRef(i32);
impl ZombieNautilusVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"ZombieNautilusVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"ZombieNautilusVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct FrogVariantRef(i32);
impl FrogVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"FrogVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"FrogVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CatVariantRef(i32);
impl CatVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"CatVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"CatVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CatSoundVariantRef(i32);
impl CatSoundVariantRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"CatSoundVariantRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"CatSoundVariantRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PotteryPatternRef(i32);
impl PotteryPatternRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"PotteryPatternRef")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"PotteryPatternRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct EntityTypeRef(i32);
impl EntityTypeRef{
    pub fn new(id:i32)->ProtocolResult<Self>{
        // Contiguous static registry in pinned 26.3 registries.json (0..=160).
        if !(0..=160).contains(&id){return Err(invalid("EntityTypeRef",id));}Ok(Self(id))
    }
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"EntityTypeRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct BlockEntityTypeRef(i32);
impl BlockEntityTypeRef{
    pub fn new(id:i32)->ProtocolResult<Self>{
        // Contiguous static registry in pinned 26.3 registries.json (0..=48).
        if !(0..=48).contains(&id){return Err(invalid("BlockEntityTypeRef",id));}Ok(Self(id))
    }
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"BlockEntityTypeRef")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}


#[derive(Debug,Clone,PartialEq)]
pub struct UseEffects{
    pub can_sprint:bool,
    pub interact_vibrations:bool,
    pub speed_multiplier:f32,
}
impl UseEffects{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        out.put_u8(u8::from(self.can_sprint));
        out.put_u8(u8::from(self.interact_vibrations));
        put_float(out,self.speed_multiplier,"UseEffects.speed_multiplier")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            can_sprint:r.read_bool()?,
            interact_vibrations:r.read_bool()?,
            speed_multiplier:finite(r.read_f32()?,"UseEffects.speed_multiplier")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct FoodProperties{
    pub nutrition:i32,
    pub saturation:f32,
    pub can_always_eat:bool,
}
impl FoodProperties{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_nonnegative(out,self.nutrition,"FoodProperties.nutrition")?;
        put_float(out,self.saturation,"FoodProperties.saturation")?;
        out.put_u8(u8::from(self.can_always_eat));
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            nutrition:read_nonnegative(r,"FoodProperties.nutrition")?,
            saturation:finite(r.read_f32()?,"FoodProperties.saturation")?,
            can_always_eat:r.read_bool()?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct UseCooldown{
    pub seconds:f32,
    pub cooldown_group:Option<Identifier>,
}
impl UseCooldown{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_float(out,self.seconds,"UseCooldown.seconds")?;
        put_opt(out,self.cooldown_group.as_ref(),|w,v|v.write(w))?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            seconds:finite(r.read_f32()?,"UseCooldown.seconds")?,
            cooldown_group:r.read_option(PacketReader::read_identifier)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct Weapon{
    pub item_damage_per_attack:i32,
    pub disable_blocking_for_seconds:f32,
}
impl Weapon{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_nonnegative(out,self.item_damage_per_attack,"Weapon.item_damage_per_attack")?;
        put_float(out,self.disable_blocking_for_seconds,"Weapon.disable_blocking_for_seconds")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            item_damage_per_attack:read_nonnegative(r,"Weapon.item_damage_per_attack")?,
            disable_blocking_for_seconds:finite(r.read_f32()?,"Weapon.disable_blocking_for_seconds")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct AttackRange{
    pub min_reach:f32,
    pub max_reach:f32,
    pub min_creative_reach:f32,
    pub max_creative_reach:f32,
    pub hitbox_margin:f32,
    pub mob_factor:f32,
}
impl AttackRange{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_float(out,self.min_reach,"AttackRange.min_reach")?;
        put_float(out,self.max_reach,"AttackRange.max_reach")?;
        put_float(out,self.min_creative_reach,"AttackRange.min_creative_reach")?;
        put_float(out,self.max_creative_reach,"AttackRange.max_creative_reach")?;
        put_float(out,self.hitbox_margin,"AttackRange.hitbox_margin")?;
        put_float(out,self.mob_factor,"AttackRange.mob_factor")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            min_reach:finite(r.read_f32()?,"AttackRange.min_reach")?,
            max_reach:finite(r.read_f32()?,"AttackRange.max_reach")?,
            min_creative_reach:finite(r.read_f32()?,"AttackRange.min_creative_reach")?,
            max_creative_reach:finite(r.read_f32()?,"AttackRange.max_creative_reach")?,
            hitbox_margin:finite(r.read_f32()?,"AttackRange.hitbox_margin")?,
            mob_factor:finite(r.read_f32()?,"AttackRange.mob_factor")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct DamageReduction{
    pub horizontal_blocking_angle:f32,
    pub damage_type:Option<HolderSet>,
    pub base:f32,
    pub factor:f32,
}
impl DamageReduction{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_float(out,self.horizontal_blocking_angle,"DamageReduction.horizontal_blocking_angle")?;
        put_opt(out,self.damage_type.as_ref(),|w,v|v.write(w))?;
        put_float(out,self.base,"DamageReduction.base")?;
        put_float(out,self.factor,"DamageReduction.factor")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            horizontal_blocking_angle:finite(r.read_f32()?,"DamageReduction.horizontal_blocking_angle")?,
            damage_type:r.read_option(HolderSet::read)?,
            base:finite(r.read_f32()?,"DamageReduction.base")?,
            factor:finite(r.read_f32()?,"DamageReduction.factor")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct ItemDamageFunction{
    pub threshold:f32,
    pub base:f32,
    pub factor:f32,
}
impl ItemDamageFunction{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_float(out,self.threshold,"ItemDamageFunction.threshold")?;
        put_float(out,self.base,"ItemDamageFunction.base")?;
        put_float(out,self.factor,"ItemDamageFunction.factor")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            threshold:finite(r.read_f32()?,"ItemDamageFunction.threshold")?,
            base:finite(r.read_f32()?,"ItemDamageFunction.base")?,
            factor:finite(r.read_f32()?,"ItemDamageFunction.factor")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct BlocksAttacks{
    pub block_delay_seconds:f32,
    pub disable_cooldown_scale:f32,
    pub damage_reductions:Vec<DamageReduction>,
    pub item_damage:ItemDamageFunction,
    pub bypassed_by:Option<HolderSet>,
    pub block_sound:Option<SoundHolder>,
    pub disable_sound:Option<SoundHolder>,
}
impl BlocksAttacks{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_float(out,self.block_delay_seconds,"BlocksAttacks.block_delay_seconds")?;
        put_float(out,self.disable_cooldown_scale,"BlocksAttacks.disable_cooldown_scale")?;
        put_vec(out,&self.damage_reductions,MAX_LIST,|w,v|v.write(w))?;
        self.item_damage.write(out)?;
        put_opt(out,self.bypassed_by.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.block_sound.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.disable_sound.as_ref(),|w,v|v.write(w))?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            block_delay_seconds:finite(r.read_f32()?,"BlocksAttacks.block_delay_seconds")?,
            disable_cooldown_scale:finite(r.read_f32()?,"BlocksAttacks.disable_cooldown_scale")?,
            damage_reductions:read_vec(r,MAX_LIST,DamageReduction::read)?,
            item_damage:ItemDamageFunction::read(r)?,
            bypassed_by:r.read_option(HolderSet::read)?,
            block_sound:r.read_option(SoundHolder::read)?,
            disable_sound:r.read_option(SoundHolder::read)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct PiercingWeapon{
    pub deals_knockback:bool,
    pub dismounts:bool,
    pub sound:Option<SoundHolder>,
    pub hit_sound:Option<SoundHolder>,
}
impl PiercingWeapon{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        out.put_u8(u8::from(self.deals_knockback));
        out.put_u8(u8::from(self.dismounts));
        put_opt(out,self.sound.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.hit_sound.as_ref(),|w,v|v.write(w))?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            deals_knockback:r.read_bool()?,
            dismounts:r.read_bool()?,
            sound:r.read_option(SoundHolder::read)?,
            hit_sound:r.read_option(SoundHolder::read)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct KineticCondition{
    pub max_duration_ticks:i32,
    pub min_speed:f32,
    pub min_relative_speed:f32,
}
impl KineticCondition{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_nonnegative(out,self.max_duration_ticks,"KineticCondition.max_duration_ticks")?;
        put_float(out,self.min_speed,"KineticCondition.min_speed")?;
        put_float(out,self.min_relative_speed,"KineticCondition.min_relative_speed")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            max_duration_ticks:read_nonnegative(r,"KineticCondition.max_duration_ticks")?,
            min_speed:finite(r.read_f32()?,"KineticCondition.min_speed")?,
            min_relative_speed:finite(r.read_f32()?,"KineticCondition.min_relative_speed")?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct KineticWeapon{
    pub contact_cooldown_ticks:i32,
    pub delay_ticks:i32,
    pub dismount_conditions:Option<KineticCondition>,
    pub knockback_conditions:Option<KineticCondition>,
    pub damage_conditions:Option<KineticCondition>,
    pub forward_movement:f32,
    pub damage_multiplier:f32,
    pub sound:Option<SoundHolder>,
    pub hit_sound:Option<SoundHolder>,
}
impl KineticWeapon{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_nonnegative(out,self.contact_cooldown_ticks,"KineticWeapon.contact_cooldown_ticks")?;
        put_nonnegative(out,self.delay_ticks,"KineticWeapon.delay_ticks")?;
        put_opt(out,self.dismount_conditions.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.knockback_conditions.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.damage_conditions.as_ref(),|w,v|v.write(w))?;
        put_float(out,self.forward_movement,"KineticWeapon.forward_movement")?;
        put_float(out,self.damage_multiplier,"KineticWeapon.damage_multiplier")?;
        put_opt(out,self.sound.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.hit_sound.as_ref(),|w,v|v.write(w))?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            contact_cooldown_ticks:read_nonnegative(r,"KineticWeapon.contact_cooldown_ticks")?,
            delay_ticks:read_nonnegative(r,"KineticWeapon.delay_ticks")?,
            dismount_conditions:r.read_option(KineticCondition::read)?,
            knockback_conditions:r.read_option(KineticCondition::read)?,
            damage_conditions:r.read_option(KineticCondition::read)?,
            forward_movement:finite(r.read_f32()?,"KineticWeapon.forward_movement")?,
            damage_multiplier:finite(r.read_f32()?,"KineticWeapon.damage_multiplier")?,
            sound:r.read_option(SoundHolder::read)?,
            hit_sound:r.read_option(SoundHolder::read)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct SwingAnimation{
    pub animation:SwingAnimationType,
    pub duration:i32,
}
impl SwingAnimation{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.animation.write(out)?;
        put_nonnegative(out,self.duration,"SwingAnimation.duration")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            animation:SwingAnimationType::read(r)?,
            duration:read_nonnegative(r,"SwingAnimation.duration")?,
    })}
}


fn write_enchantments(out:&mut BytesMut,entries:&[(i32,i32)])->ProtocolResult<()>{
    unique_ids(entries.iter().map(|&(id,_)|id),"enchantment ID")?;
    put_vec(out,entries,MAX_PATCH,|w,&(id,level)|{put_nonnegative(w,id,"enchantment ID")?;put_nonnegative(w,level,"enchantment level")})
}
fn read_enchantments(r:&mut PacketReader<'_>)->ProtocolResult<Vec<(i32,i32)>>{
    let entries=read_vec(r,MAX_PATCH,|r|Ok((read_nonnegative(r,"enchantment ID")?,read_nonnegative(r,"enchantment level")?)))?;
    unique_ids(entries.iter().map(|&(id,_)|id),"enchantment ID")?;Ok(entries)
}


#[derive(Debug,Clone,PartialEq)]
pub struct StewEffect{
    pub effect:MobEffectRef,
    pub duration:i32,
}
impl StewEffect{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.effect.write(out)?;
        write_varint(self.duration,out);
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            effect:MobEffectRef::read(r)?,
            duration:r.read_varint()?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct MobEffectDetails{
    pub amplifier:i32,pub duration:i32,pub ambient:bool,pub show_particles:bool,pub show_icon:bool,pub hidden_effect:Option<Box<MobEffectDetails>>,
}
impl MobEffectDetails{
    fn write_at(&self,out:&mut BytesMut,depth:usize)->ProtocolResult<()>{
        check_component_depth(depth)?;put_nonnegative(out,self.amplifier,"effect amplifier")?;write_varint(self.duration,out);
        for b in [self.ambient,self.show_particles,self.show_icon]{out.put_u8(u8::from(b));}
        put_opt(out,self.hidden_effect.as_deref(),|w,v|v.write_at(w,depth+1))
    }
    fn read_at(r:&mut PacketReader<'_>,depth:usize)->ProtocolResult<Self>{
        check_component_depth(depth)?;
        Ok(Self{amplifier:read_nonnegative(r,"effect amplifier")?,duration:r.read_varint()?,ambient:r.read_bool()?,show_particles:r.read_bool()?,show_icon:r.read_bool()?,hidden_effect:r.read_option(|r|Self::read_at(r,depth+1).map(Box::new))?})
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct PotionEffect{pub effect:MobEffectRef,pub details:MobEffectDetails}
impl PotionEffect{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.effect.write(out)?;self.details.write_at(out,0)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{effect:MobEffectRef::read(r)?,details:MobEffectDetails::read_at(r,0)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct PotionContents{pub potion:Option<PotionRef>,pub custom_color:Option<i32>,pub custom_effects:Vec<PotionEffect>,pub custom_name:Option<String>}
impl PotionContents{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_opt(out,self.potion.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.custom_color.as_ref(),|w,v|{w.put_i32(*v);Ok(())})?;
        put_vec(out,&self.custom_effects,MAX_LIST,|w,v|v.write(w))?;
        put_opt(out,self.custom_name.as_ref(),|w,v|put_string(w,v,DEFAULT_MAX_STRING_CHARS))
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{potion:r.read_option(PotionRef::read)?,custom_color:r.read_option(PacketReader::read_i32)?,custom_effects:read_vec(r,MAX_LIST,PotionEffect::read)?,custom_name:r.read_option(|r|r.read_string(DEFAULT_MAX_STRING_CHARS))?})}
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct FilterableString{pub raw:String,pub filtered:Option<String>}
impl FilterableString{
    fn write(&self,out:&mut BytesMut,max:usize)->ProtocolResult<()>{put_string(out,&self.raw,max)?;put_opt(out,self.filtered.as_ref(),|w,v|put_string(w,v,max))}
    fn read(r:&mut PacketReader<'_>,max:usize)->ProtocolResult<Self>{Ok(Self{raw:r.read_string(max)?,filtered:r.read_option(|r|r.read_string(max))?})}
}


#[derive(Debug,Clone,PartialEq,Eq)]
pub struct EntityData{pub kind:EntityTypeRef,pub tag:NetworkNbt}
impl EntityData{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.kind.write(out)?;self.tag.write(out,NbtRoot::Compound)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{kind:EntityTypeRef::read(r)?,tag:NetworkNbt::read(r,NbtRoot::Compound)?})}
}


#[derive(Debug,Clone,PartialEq,Eq)]
pub struct BlockEntityData{pub kind:BlockEntityTypeRef,pub tag:NetworkNbt}
impl BlockEntityData{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.kind.write(out)?;self.tag.write(out,NbtRoot::Compound)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{kind:BlockEntityTypeRef::read(r)?,tag:NetworkNbt::read(r,NbtRoot::Compound)?})}
}


#[derive(Debug,Clone,PartialEq)]
pub struct FireworkExplosion{pub shape:FireworkShape,pub colors:Vec<i32>,pub fade_colors:Vec<i32>,pub has_trail:bool,pub has_twinkle:bool}
impl FireworkExplosion{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.shape.write(out)?;put_vec(out,&self.colors,MAX_LIST,|w,v|{w.put_i32(*v);Ok(())})?;put_vec(out,&self.fade_colors,MAX_LIST,|w,v|{w.put_i32(*v);Ok(())})?;out.put_u8(u8::from(self.has_trail));out.put_u8(u8::from(self.has_twinkle));Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{shape:FireworkShape::read(r)?,colors:read_vec(r,MAX_LIST,PacketReader::read_i32)?,fade_colors:read_vec(r,MAX_LIST,PacketReader::read_i32)?,has_trail:r.read_bool()?,has_twinkle:r.read_bool()?})}
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct GlobalPos{pub dimension:Identifier,pub pos:BlockPos}
impl GlobalPos{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        if BlockPos::unpack(self.pos.pack())!=self.pos{return Err(invalid("global position outside packed coordinate range",0));}
        self.dimension.write(out)?;self.pos.write(out);Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{dimension:r.read_identifier()?,pos:r.read_block_pos()?})}
}
#[derive(Debug,Clone,PartialEq)]
pub enum RegistryHolder<T>{Reference(i32),Direct(T)}
impl<T> RegistryHolder<T>{
    fn write_with(&self,out:&mut BytesMut,direct:impl FnOnce(&T,&mut BytesMut)->ProtocolResult<()>)->ProtocolResult<()>{
        match self{
            Self::Reference(id)=>{let n=nonnegative(*id,"holder ID")?.checked_add(1).ok_or_else(||invalid("holder ID",*id))?;write_varint(n,out);Ok(())}
            Self::Direct(v)=>{write_varint(0,out);direct(v,out)}
        }
    }
    fn read_with(r:&mut PacketReader<'_>,direct:impl FnOnce(&mut PacketReader<'_>)->ProtocolResult<T>)->ProtocolResult<Self>{
        let n=read_nonnegative(r,"holder discriminator")?;if n==0{Ok(Self::Direct(direct(r)?))}else{Ok(Self::Reference(n-1))}
    }
}


#[derive(Debug,Clone,PartialEq)]
pub struct Fireworks{
    pub flight_duration:i32,
    pub explosions:Vec<FireworkExplosion>,
}
impl Fireworks{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        write_varint(self.flight_duration,out);
        put_vec(out,&self.explosions,256,|w,v|v.write(w))?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            flight_duration:r.read_varint()?,
            explosions:read_vec(r,256,FireworkExplosion::read)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct LodestoneTracker{
    pub target:Option<GlobalPos>,
    pub tracked:bool,
}
impl LodestoneTracker{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_opt(out,self.target.as_ref(),|w,v|v.write(w))?;
        out.put_u8(u8::from(self.tracked));
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            target:r.read_option(GlobalPos::read)?,
            tracked:r.read_bool()?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct BannerPattern{
    pub asset_id:Identifier,
    pub translation_key:String,
}
impl BannerPattern{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.asset_id.write(out)?;
        put_string(out,&self.translation_key,DEFAULT_MAX_STRING_CHARS)?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            asset_id:r.read_identifier()?,
            translation_key:r.read_string(DEFAULT_MAX_STRING_CHARS)?,
    })}
}


#[derive(Debug,Clone,PartialEq)]
pub struct BannerPatternLayer{pub pattern:RegistryHolder<BannerPattern>,pub color:DyeColor}
impl BannerPatternLayer{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.pattern.write_with(out,BannerPattern::write)?;self.color.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{pattern:RegistryHolder::read_with(r,BannerPattern::read)?,color:DyeColor::read(r)?})}
}
fn write_block_states(out:&mut BytesMut,v:&BTreeMap<String,String>)->ProtocolResult<()>{
    put_len(out,v.len(),MAX_LIST)?;
    for (key,value) in v{put_string(out,key,DEFAULT_MAX_STRING_CHARS)?;put_string(out,value,DEFAULT_MAX_STRING_CHARS)?;}
    Ok(())
}
fn read_block_states(r:&mut PacketReader<'_>)->ProtocolResult<BTreeMap<String,String>>{
    let count=read_len(r,MAX_LIST)?;let mut v=BTreeMap::new();
    for _ in 0..count{let key=r.read_string(DEFAULT_MAX_STRING_CHARS)?;let value=r.read_string(DEFAULT_MAX_STRING_CHARS)?;if v.insert(key,value).is_some(){return Err(invalid("duplicate block state property",1));}}
    Ok(v)
}
const MAX_COMPONENT_DEPTH:usize=32;
fn check_component_depth(depth:usize)->ProtocolResult<()>{
    if depth>MAX_COMPONENT_DEPTH{Err(ProtocolError::LengthExceedsLimit{len:depth,max:MAX_COMPONENT_DEPTH})}else{Ok(())}
}
#[derive(Debug,Clone,PartialEq)]
pub struct PotDecorations{pub back:Option<ItemStackTemplate>,pub left:Option<ItemStackTemplate>,pub right:Option<ItemStackTemplate>,pub front:Option<ItemStackTemplate>}
impl PotDecorations{
    fn write_at(&self,out:&mut BytesMut,depth:usize)->ProtocolResult<()>{
        for value in [&self.back,&self.left,&self.right,&self.front]{put_opt(out,value.as_ref(),|w,v|v.write_at(w,depth+1))?;}Ok(())
    }
    fn read_at(r:&mut PacketReader<'_>,depth:usize)->ProtocolResult<Self>{Ok(Self{back:r.read_option(|r|ItemStackTemplate::read_at(r,depth+1))?,left:r.read_option(|r|ItemStackTemplate::read_at(r,depth+1))?,right:r.read_option(|r|ItemStackTemplate::read_at(r,depth+1))?,front:r.read_option(|r|ItemStackTemplate::read_at(r,depth+1))?})}
}


#[derive(Debug,Clone,PartialEq)]
pub struct MobVisibility{
    pub targeting_entity_types:HolderSet,
    pub visibility:f32,
}
impl MobVisibility{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.targeting_entity_types.write(out)?;
        put_float(out,self.visibility,"MobVisibility.visibility")?;
        Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{
            targeting_entity_types:HolderSet::read(r)?,
            visibility:finite(r.read_f32()?,"MobVisibility.visibility")?,
    })}
}

/// Unit.CODEC is MapCodec.unitCodec, with no explicit stream codec for the
/// intangible_projectile registration. NbtOps.emptyMap is an empty compound.
fn write_intangible_projectile(out:&mut BytesMut)->ProtocolResult<()>{
    ensure_append(out,2)?;out.extend_from_slice(&[10,0]);Ok(())
}
fn read_intangible_projectile(r:&mut PacketReader<'_>)->ProtocolResult<()>{
    // Exact Unit.CODEC encoding: the compound tag immediately ends.
    // Reject a nonempty compound before allocating/parsing arbitrary NBT.
    let root=r.read_u8()?;if root!=10{return Err(invalid("unit compound root",i32::from(root)));}
    let end=r.read_u8()?;if end!=0{return Err(invalid("unit compound end",i32::from(end)));}
    Ok(())
}

/// Persistent Recipe.KEY_CODEC.listOf() via registry-aware DFU NBT, a list of
/// resource-location strings, not a VarInt-prefixed string vector.
fn write_recipe_keys(out:&mut BytesMut,keys:&[Identifier])->ProtocolResult<()>{
    if keys.len()>MAX_LIST{return Err(ProtocolError::LengthExceedsLimit{len:keys.len(),max:MAX_LIST});}
    // NBT list header: root tag, element tag, signed i32 element count.
    out.put_u8(9);out.put_u8(if keys.is_empty(){0}else{8});out.put_i32(keys.len() as i32);
    let before=out.len();
    for key in keys{
        JavaString::from_text(key.as_str()).write_nbt(out)?;
        if out.len()-before>MAX_NBT_BYTES{return Err(ProtocolError::LengthExceedsLimit{len:out.len()-before,max:MAX_NBT_BYTES});}
    }
    Ok(())
}
fn read_recipe_keys(r:&mut PacketReader<'_>)->ProtocolResult<Vec<Identifier>>{
    // Decode the homogeneous list directly. No generic NbtTag value or
    // semantically incompatible list members need to be allocated.
    let root=r.read_u8()?;if root!=9{return Err(invalid("recipe list root",i32::from(root)));}
    let element=r.read_u8()?;let len=nbt_count(r,MAX_LIST)?;
    if (len>0&&element!=8)||(len==0&&element>12){return Err(invalid("recipe list element",i32::from(element)));}
    let before=r.remaining();let mut keys=Vec::with_capacity(len);
    for _ in 0..len{
        let key=JavaString::read_nbt(r)?.to_scalar_string()?;
        keys.push(Identifier::parse(&key)?);
        if before-r.remaining()>MAX_NBT_BYTES{return Err(ProtocolError::LengthExceedsLimit{len:before-r.remaining(),max:MAX_NBT_BYTES});}
    }
    Ok(keys)
}
/// SeededContainerLoot.CODEC via fromCodecWithRegistries: loot_table resource
/// key, optional seed Long default zero. No generic NBT component value.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct SeededContainerLoot{pub loot_table:Identifier,pub seed:i64}
impl SeededContainerLoot{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        let mut c=NbtCompound::new();c.insert("loot_table",NbtTag::String(self.loot_table.as_str().to_owned()));
        if self.seed!=0{c.insert("seed",NbtTag::Long(self.seed));}
        NetworkNbt::from_nbt_tag(&NbtTag::Compound(c))?.write(out,NbtRoot::Compound)
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let NbtTag::Compound(c)=NetworkNbt::read(r,NbtRoot::Compound)?.to_nbt_tag()? else{return Err(ProtocolError::Nbt("expected container loot compound".into()));};
        if c.entries().iter().any(|(key,_)|key!="loot_table"&&key!="seed"){return Err(ProtocolError::Nbt("unexpected container loot field".into()));}
        let loot_table=Identifier::parse(c.get_str("loot_table").ok_or_else(||ProtocolError::Nbt("missing loot_table".into()))?)?;
        let seed=match c.get("seed"){None=>0,Some(NbtTag::Long(v))=>*v,Some(NbtTag::Int(v))=>i64::from(*v),Some(NbtTag::Short(v))=>i64::from(*v),Some(NbtTag::Byte(v))=>i64::from(*v),Some(_)=>return Err(ProtocolError::Nbt("invalid seed numeric tag".into()))};
        Ok(Self{loot_table,seed})
    }
}

/// Exact fixed registry IDs from consume_effect_type report and Java Type
/// registration. Full nested effect codecs; no unknown unframed branch skip.
#[derive(Debug,Clone,PartialEq)]
pub enum ConsumeEffect{
    ApplyEffects{effects:Vec<PotionEffect>,probability:f32},
    RemoveEffects(HolderSet),ClearAllEffects,
    TeleportRandomly{diameter:f32,directional_particles:bool},PlaySound(SoundHolder),
}
impl ConsumeEffect{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        match self{
            Self::ApplyEffects{effects,probability}=>{
                if !(0.0..=1.0).contains(probability){return Err(invalid("consume effect probability",probability.to_bits() as i32));}
                write_varint(0,out);put_vec(out,effects,MAX_LIST,|w,v|v.write(w))?;put_float(out,*probability,"consume effect probability")
            }
            Self::RemoveEffects(v)=>{write_varint(1,out);v.write(out)}
            Self::ClearAllEffects=>{write_varint(2,out);Ok(())}
            Self::TeleportRandomly{diameter,directional_particles}=>{
                if *diameter<=0.0{return Err(invalid("teleport diameter",diameter.to_bits() as i32));}
                write_varint(3,out);put_float(out,*diameter,"teleport diameter")?;out.put_u8(u8::from(*directional_particles));Ok(())
            }
            Self::PlaySound(v)=>{write_varint(4,out);v.write(out)}
        }
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        Ok(match r.read_varint()?{
            0=>{let effects=read_vec(r,MAX_LIST,PotionEffect::read)?;let probability=finite(r.read_f32()?,"consume effect probability")?;
                if !(0.0..=1.0).contains(&probability){return Err(invalid("consume effect probability",probability.to_bits() as i32));}
                Self::ApplyEffects{effects,probability}}
            1=>Self::RemoveEffects(HolderSet::read(r)?),2=>Self::ClearAllEffects,
            3=>{let diameter=finite(r.read_f32()?,"teleport diameter")?;if diameter<=0.0{return Err(invalid("teleport diameter",diameter.to_bits() as i32));}Self::TeleportRandomly{diameter,directional_particles:r.read_bool()?}}
            4=>Self::PlaySound(SoundHolder::read(r)?),v=>return Err(invalid("consume effect type",v)),
        })
    }
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum ItemUseAnimation{None=0,Eat=1,Drink=2,Block=3,Bow=4,Trident=5,Crossbow=6,Spyglass=7,TootHorn=8,Brush=9,Bundle=10,Spear=11}
impl ItemUseAnimation{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::None),1=>Ok(Self::Eat),2=>Ok(Self::Drink),3=>Ok(Self::Block),4=>Ok(Self::Bow),5=>Ok(Self::Trident),6=>Ok(Self::Crossbow),7=>Ok(Self::Spyglass),8=>Ok(Self::TootHorn),9=>Ok(Self::Brush),10=>Ok(Self::Bundle),11=>Ok(Self::Spear),v=>Err(invalid("item use animation",v))}}
}
#[derive(Debug,Clone,PartialEq)]
pub struct Consumable{pub consume_seconds:f32,pub animation:ItemUseAnimation,pub sound:SoundHolder,pub has_consume_particles:bool,pub on_consume_effects:Vec<ConsumeEffect>}
impl Consumable{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_float(out,self.consume_seconds,"consume seconds")?;self.animation.write(out)?;self.sound.write(out)?;out.put_u8(u8::from(self.has_consume_particles));put_vec(out,&self.on_consume_effects,MAX_LIST,|w,v|v.write(w))}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{consume_seconds:finite(r.read_f32()?,"consume seconds")?,animation:ItemUseAnimation::read(r)?,sound:SoundHolder::read(r)?,has_consume_particles:r.read_bool()?,on_consume_effects:read_vec(r,MAX_LIST,ConsumeEffect::read)?})}
}

/// The bee occupant is structured: exact entity-type+compound subvalue,
/// followed by two tick VarInts, not a generic compound for the whole list.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct BeeOccupant{pub entity_data:EntityData,pub ticks_in_hive:i32,pub min_ticks_in_hive:i32}
impl BeeOccupant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.entity_data.write(out)?;write_varint(self.ticks_in_hive,out);write_varint(self.min_ticks_in_hive,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{entity_data:EntityData::read(r)?,ticks_in_hive:r.read_varint()?,min_ticks_in_hive:r.read_varint()?})}
}
/// Resolvable provider codecs use Either(true=constant,false=resource key).
/// Constant int is fixed big-endian INT, not VarInt. Provider execution and
/// name resolution is a separate engine concern.
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum ResolvableInt{Constant(i32),Reference(Identifier)}
impl ResolvableInt{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{match self{Self::Constant(v)=>{out.put_u8(1);out.put_i32(*v);Ok(())},Self::Reference(id)=>{out.put_u8(0);id.write(out)}}}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{if r.read_bool()?{Ok(Self::Constant(r.read_i32()?))}else{Ok(Self::Reference(r.read_identifier()?))}}
}
#[derive(Debug,Clone,PartialEq)]
pub enum ResolvableFloat{Constant(f32),Reference(Identifier)}
impl ResolvableFloat{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{match self{Self::Constant(v)=>{out.put_u8(1);put_float(out,*v,"resolvable float")},Self::Reference(id)=>{out.put_u8(0);id.write(out)}}}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{if r.read_bool()?{Ok(Self::Constant(finite(r.read_f32()?,"resolvable float")?))}else{Ok(Self::Reference(r.read_identifier()?))}}
}
#[derive(Debug,Clone,PartialEq)]
pub struct CookingFuel{pub burn_time:ResolvableInt,pub speed_multiplier:ResolvableFloat}
impl CookingFuel{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.burn_time.write(out)?;self.speed_multiplier.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{burn_time:ResolvableInt::read(r)?,speed_multiplier:ResolvableFloat::read(r)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct BrewingFuel{pub uses:ResolvableInt,pub speed_multiplier:ResolvableFloat}
impl BrewingFuel{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.uses.write(out)?;self.speed_multiplier.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{uses:ResolvableInt::read(r)?,speed_multiplier:ResolvableFloat::read(r)?})}
}

/// BlockTransformer is holderRegistry, not its DIRECT_CODEC list of rules.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct BlockTransformerRef(i32);
impl BlockTransformerRef{
    pub fn new(id:i32)->ProtocolResult<Self>{Ok(Self(nonnegative(id,"block transformer registry ID")?))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{put_nonnegative(out,self.0,"block transformer registry ID")}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}
/// DebugStickState persistent dispatched map with a block resource key and
/// actual property name, encoded via DFU NBT. Verify the property against the
/// generated official block-state table (fallback only admits known states).
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct DebugStickState{pub properties:BTreeMap<Identifier,String>}
impl DebugStickState{
    fn validate(&self)->ProtocolResult<()>{
        if self.properties.len()>MAX_LIST{return Err(ProtocolError::LengthExceedsLimit{len:self.properties.len(),max:MAX_LIST});}
        for (block,property) in &self.properties{
            let state=crate::generated::default_state_id(block.as_str()).ok_or_else(||ProtocolError::Nbt(format!("unknown debug stick block {}",block.as_str())))?;
            if crate::generated::block_state_property(state,property).is_none(){return Err(ProtocolError::Nbt(format!("unknown debug stick property {property}")));}
        }
        Ok(())
    }
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.validate()?;
        let mut c=NbtCompound::new();
        for (block,property) in &self.properties{c.insert(block.as_str(),NbtTag::String(property.clone()));}
        NetworkNbt::from_nbt_tag(&NbtTag::Compound(c))?.write(out,NbtRoot::Compound)
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let NbtTag::Compound(c)=NetworkNbt::read(r,NbtRoot::Compound)?.to_nbt_tag()? else{return Err(ProtocolError::Nbt("expected debug stick map".into()));};
        let mut properties=BTreeMap::new();
        for (block,property) in c.entries(){
            let NbtTag::String(property)=property else{return Err(ProtocolError::Nbt("expected debug stick property name".into()));};
            let key=Identifier::parse(block)?;
            if properties.insert(key,property.clone()).is_some(){return Err(ProtocolError::Nbt("duplicate debug stick block".into()));}
        }
        let value=Self{properties};value.validate()?;Ok(value)
    }
}
/// Java String key in DFU's NBT map. UTF-16 units retain unpaired surrogates
/// and supplementary characters exactly; NBT uses modified UTF-8, unlike
/// normal protocol UTF-8 strings.
#[derive(Debug,Clone,PartialEq,Eq,PartialOrd,Ord)]
pub struct JavaString(pub Vec<u16>);
impl JavaString{
    pub fn from_text(s:&str)->Self{Self(s.encode_utf16().collect())}
    fn write_nbt(&self,out:&mut BytesMut)->ProtocolResult<()>{
        let count=self.0.iter().try_fold(0usize,|n,&u|n.checked_add(if u!=0&&u<0x80{1}else if u<0x800{2}else{3})).ok_or_else(||ProtocolError::Nbt("MUTF length overflow".into()))?;
        if count>u16::MAX as usize{return Err(ProtocolError::LengthExceedsLimit{len:count,max:u16::MAX as usize});}
        ensure_append(out,count+2)?;out.put_u16(count as u16);
        for &u in &self.0{
            if u!=0&&u<0x80{out.put_u8(u as u8);}
            else if u<0x800{out.put_u8(0xc0|(u>>6) as u8);out.put_u8(0x80|(u&63) as u8);}
            else{out.put_u8(0xe0|(u>>12) as u8);out.put_u8(0x80|((u>>6)&63) as u8);out.put_u8(0x80|(u&63) as u8);}
        }
        Ok(())
    }
    fn read_nbt(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let n=r.read_u16()? as usize;let bytes=r.read_bytes(n)?;
        let mut units=Vec::with_capacity(n);let mut i=0;
        while i<n{
            let b=bytes[i];i+=1;
            let u=if (1..=0x7f).contains(&b){u16::from(b)}
            else if (0xc0..=0xdf).contains(&b){
                if i>=n||bytes[i]&0xc0!=0x80{return Err(ProtocolError::Nbt("malformed MUTF pair".into()));}
                let u=(u16::from(b&31)<<6)|u16::from(bytes[i]&63);i+=1;
                if u!=0&&u<0x80{return Err(ProtocolError::Nbt("noncanonical MUTF pair".into()));}u
            }else if (0xe0..=0xef).contains(&b){
                if i+1>=n||bytes[i]&0xc0!=0x80||bytes[i+1]&0xc0!=0x80{return Err(ProtocolError::Nbt("malformed MUTF triple".into()));}
                let u=(u16::from(b&15)<<12)|(u16::from(bytes[i]&63)<<6)|u16::from(bytes[i+1]&63);i+=2;
                if u<0x800{return Err(ProtocolError::Nbt("noncanonical MUTF triple".into()));}u
            }else{return Err(ProtocolError::Nbt("invalid MUTF lead".into()));};
            units.push(u);
        }
        Ok(Self(units))
    }
    fn to_scalar_string(&self)->ProtocolResult<String>{String::from_utf16(&self.0).map_err(|_|ProtocolError::Nbt("invalid Unicode resource key".into()))}
}
#[derive(Debug,Clone,PartialEq)]
pub struct MapDecoration{pub kind:Identifier,pub x:f64,pub z:f64,pub rotation:f32}
#[derive(Debug,Clone,PartialEq)]
pub struct MapDecorations{pub entries:BTreeMap<JavaString,MapDecoration>}
impl MapDecorations{
    // MapDecorations.CODEC is an unbounded String->Entry map. Entry has
    // registry holder by name, DOUBLE x/z and FLOAT rotation. The typed wire
    // implementation uses actual NBT tags rather than retaining a raw blob.
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        if self.entries.len()>MAX_LIST{return Err(ProtocolError::LengthExceedsLimit{len:self.entries.len(),max:MAX_LIST});}
        out.put_u8(10);
        for (key,v) in &self.entries{
            if !v.x.is_finite()||!v.z.is_finite()||!v.rotation.is_finite(){return Err(ProtocolError::Nbt("non-finite map decoration".into()));}
            out.put_u8(10);key.write_nbt(out)?;
            out.put_u8(8);JavaString::from_text("type").write_nbt(out)?;JavaString::from_text(v.kind.as_str()).write_nbt(out)?;
            out.put_u8(6);JavaString::from_text("x").write_nbt(out)?;out.put_f64(v.x);
            out.put_u8(6);JavaString::from_text("z").write_nbt(out)?;out.put_f64(v.z);
            out.put_u8(5);JavaString::from_text("rotation").write_nbt(out)?;out.put_f32(v.rotation);
            out.put_u8(0);
            if out.len()>MAX_NBT_BYTES{return Err(ProtocolError::LengthExceedsLimit{len:out.len(),max:MAX_NBT_BYTES});}
        }
        out.put_u8(0);Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        // Bounded scan isolates exactly one compound, then typed parsing.
        let nbt=NetworkNbt::read(r,NbtRoot::Compound)?;
        let mut input=PacketReader::new(nbt.as_bytes());input.read_u8()?;
        let mut entries=BTreeMap::new();
        loop{
            let kind=input.read_u8()?;if kind==0{break;}
            if kind!=10{return Err(ProtocolError::Nbt("expected map decoration entry".into()));}
            if entries.len()>=MAX_LIST{return Err(ProtocolError::LengthExceedsLimit{len:entries.len()+1,max:MAX_LIST});}
            let key=JavaString::read_nbt(&mut input)?;
            let (mut typ,mut x,mut z,mut rotation)=(None,None,None,None);
            loop{
                let kind=input.read_u8()?;if kind==0{break;}
                let field=JavaString::read_nbt(&mut input)?.to_scalar_string()?;
                match (kind,field.as_str()){
                    (8,"type") if typ.is_none()=>typ=Some(Identifier::parse(&JavaString::read_nbt(&mut input)?.to_scalar_string()?)?),
                    (6,"x") if x.is_none()=>x=Some(input.read_f64()?),
                    (6,"z") if z.is_none()=>z=Some(input.read_f64()?),
                    (5,"rotation") if rotation.is_none()=>rotation=Some(input.read_f32()?),
                    _=>return Err(ProtocolError::Nbt("unexpected or duplicate map decoration field".into())),
                }
            }
            let value=MapDecoration{kind:typ.ok_or_else(||ProtocolError::Nbt("missing map decoration type".into()))?,x:x.ok_or_else(||ProtocolError::Nbt("missing map decoration x".into()))?,z:z.ok_or_else(||ProtocolError::Nbt("missing map decoration z".into()))?,rotation:rotation.ok_or_else(||ProtocolError::Nbt("missing map decoration rotation".into()))?};
            if !value.x.is_finite()||!value.z.is_finite()||!value.rotation.is_finite(){return Err(ProtocolError::Nbt("non-finite map decoration".into()));}
            if entries.insert(key,value).is_some(){return Err(ProtocolError::Nbt("duplicate map decoration key".into()));}
        }
        if !input.is_empty(){return Err(ProtocolError::Nbt("trailing map decoration bytes".into()));}
        Ok(Self{entries})
    }
}

// ComponentSerialization is DFU NBT, not a UTF-8 JSON string or a binary
// discriminator. This tag tree is only a transport intermediate for typed
// decoders. Arbitrary NBT is exposed only where an actual schema contains a
// tag (custom click payload / NbtPredicate), not for Component itself.
#[derive(Debug,Clone,PartialEq)]
pub enum DfuNbt{
    Byte(i8),Short(i16),Int(i32),Long(i64),Float(f32),Double(f64),
    ByteArray(Vec<i8>),String(JavaString),List(Vec<DfuNbt>),
    Compound(BTreeMap<JavaString,DfuNbt>),IntArray(Vec<i32>),LongArray(Vec<i64>),
}
type DfuFields=BTreeMap<JavaString,DfuNbt>;
const MAX_RICH_DEPTH:usize=32;
const MAX_RICH_NODES:usize=65536;
fn rich_err(s:impl Into<String>)->ProtocolError{ProtocolError::Nbt(s.into())}
fn rich_depth(n:usize)->ProtocolResult<()>{
    if n>MAX_RICH_DEPTH{Err(rich_err("rich component depth limit"))}else{Ok(())}
}
impl DfuNbt{
    fn kind(&self)->u8{
        match self{Self::Byte(_)=>1,Self::Short(_)=>2,Self::Int(_)=>3,Self::Long(_)=>4,Self::Float(_)=>5,Self::Double(_)=>6,Self::ByteArray(_)=>7,Self::String(_)=>8,Self::List(_)=>9,Self::Compound(_)=>10,Self::IntArray(_)=>11,Self::LongArray(_)=>12}
    }
    fn write_value(&self,out:&mut BytesMut,depth:usize,budget:&mut usize)->ProtocolResult<()>{
        out.put_u8(self.kind());self.write_body(out,depth,budget)
    }
    fn write_body(&self,out:&mut BytesMut,depth:usize,budget:&mut usize)->ProtocolResult<()>{
        rich_depth(depth)?;
        *budget=budget.checked_sub(1).ok_or_else(||rich_err("DFU node limit"))?;
        match self{
            Self::Byte(v)=>out.put_i8(*v),Self::Short(v)=>out.put_i16(*v),Self::Int(v)=>out.put_i32(*v),Self::Long(v)=>out.put_i64(*v),
            Self::Float(v)=>out.put_f32(*v),Self::Double(v)=>out.put_f64(*v),
            Self::String(v)=>v.write_nbt(out)?,
            Self::ByteArray(v)=>{if v.len()>MAX_NBT_BYTES{return Err(rich_err("DFU byte array limit"));}out.put_i32(v.len() as i32);for b in v{out.put_i8(*b);}},
            Self::IntArray(v)=>{if v.len()>MAX_NBT_BYTES/4{return Err(rich_err("DFU int array limit"));}out.put_i32(v.len() as i32);for b in v{out.put_i32(*b);}},
            Self::LongArray(v)=>{if v.len()>MAX_NBT_BYTES/8{return Err(rich_err("DFU long array limit"));}out.put_i32(v.len() as i32);for b in v{out.put_i64(*b);}},
            Self::Compound(v)=>{
                if v.len()>MAX_LIST{return Err(rich_err("DFU compound field limit"));}
                for (k,v) in v{out.put_u8(v.kind());k.write_nbt(out)?;v.write_body(out,depth+1,budget)?;}
                out.put_u8(0);
            }
            Self::List(v)=>{
                if v.len()>MAX_LIST{return Err(rich_err("DFU list limit"));}
                let first=v.first().map_or(0,DfuNbt::kind);
                let kind=if v.iter().all(|x|x.kind()==first){first}else{10};
                out.put_u8(kind);out.put_i32(v.len() as i32);
                for x in v{
                    // 26.3 ListTag.wrapIfNeeded: compound encoding wraps
                    // non-compounds and compounds with a single empty key.
                    let wrap=kind==10&&(!matches!(x,Self::Compound(_))||matches!(x,Self::Compound(c) if c.len()==1&&c.contains_key(&JavaString(Vec::new()))));
                    if wrap{
                        rich_depth(depth+1)?;*budget=budget.checked_sub(1).ok_or_else(||rich_err("DFU node limit"))?;
                        out.put_u8(x.kind());out.put_u16(0);x.write_body(out,depth+2,budget)?;out.put_u8(0);
                    }else{x.write_body(out,depth+1,budget)?;}
                }
            }
        }
        if out.len()>MAX_INVENTORY_BODY{return Err(rich_err("DFU output limit"));}
        Ok(())
    }
    fn read_body(r:&mut PacketReader<'_>,kind:u8,depth:usize,budget:&mut usize)->ProtocolResult<Self>{
        rich_depth(depth)?;
        *budget=budget.checked_sub(1).ok_or_else(||rich_err("DFU node limit"))?;
        Ok(match kind{
            1=>Self::Byte(r.read_i8()?),2=>Self::Short(r.read_i16()?),3=>Self::Int(r.read_i32()?),4=>Self::Long(r.read_i64()?),
            5=>Self::Float(r.read_f32()?),6=>Self::Double(r.read_f64()?),
            7=>{let n=nbt_count(r,MAX_NBT_BYTES)?;Self::ByteArray(r.read_bytes(n)?.iter().map(|&v|v as i8).collect())},
            8=>Self::String(JavaString::read_nbt(r)?),
            9=>{
                let tag=r.read_u8()?;let n=nbt_count(r,MAX_LIST)?;
                if tag>12||(tag==0&&n!=0){return Err(rich_err("DFU list tag"));}
                let mut v=Vec::with_capacity(n);
                for _ in 0..n{
                    let mut x=Self::read_body(r,tag,depth+1,budget)?;
                    let inner=match &mut x{
                        Self::Compound(c) if tag==10&&c.len()==1=>c.remove(&JavaString(Vec::new())),
                        _=>None,
                    };
                    if let Some(inner)=inner{x=inner;}
                    v.push(x);
                }
                Self::List(v)
            }
            10=>{
                let mut v=BTreeMap::new();
                loop{
                    let tag=r.read_u8()?;if tag==0{break;}
                    if v.len()>=MAX_LIST{return Err(rich_err("DFU compound field limit"));}
                    let key=JavaString::read_nbt(r)?;let value=Self::read_body(r,tag,depth+1,budget)?;
                    if v.insert(key,value).is_some(){return Err(rich_err("duplicate DFU compound key"));}
                }
                Self::Compound(v)
            }
            11=>{let n=nbt_count(r,MAX_NBT_BYTES/4)?;let mut v=Vec::with_capacity(n);for _ in 0..n{v.push(r.read_i32()?);}Self::IntArray(v)}
            12=>{let n=nbt_count(r,MAX_NBT_BYTES/8)?;let mut v=Vec::with_capacity(n);for _ in 0..n{v.push(r.read_i64()?);}Self::LongArray(v)}
            other=>return Err(invalid("DFU NBT tag",i32::from(other))),
        })
    }
    fn bounded_clone(&self)->ProtocolResult<Self>{let mut budget=MAX_RICH_NODES;self.clone_at(0,&mut budget)}
    fn clone_at(&self,depth:usize,budget:&mut usize)->ProtocolResult<Self>{
        rich_depth(depth)?;*budget=budget.checked_sub(1).ok_or_else(||rich_err("DFU node limit"))?;
        Ok(match self{
            Self::List(v)=>{if v.len()>MAX_LIST{return Err(rich_err("DFU list clone limit"));}Self::List(v.iter().map(|x|x.clone_at(depth+1,budget)).collect::<ProtocolResult<Vec<_>>>()?)}
            Self::Compound(v)=>{if v.len()>MAX_LIST{return Err(rich_err("DFU compound clone limit"));}Self::Compound(v.iter().map(|(k,x)|Ok((k.clone(),x.clone_at(depth+1,budget)?))).collect::<ProtocolResult<DfuFields>>()?)}
            Self::ByteArray(v)=>{if v.len()>MAX_NBT_BYTES{return Err(rich_err("DFU byte array clone limit"));}Self::ByteArray(v.clone())}
            Self::IntArray(v)=>{if v.len()>MAX_NBT_BYTES/4{return Err(rich_err("DFU int array clone limit"));}Self::IntArray(v.clone())}
            Self::LongArray(v)=>{if v.len()>MAX_NBT_BYTES/8{return Err(rich_err("DFU long array clone limit"));}Self::LongArray(v.clone())}
            Self::String(v)=>{if v.0.len()>u16::MAX as usize{return Err(rich_err("DFU string clone limit"));}Self::String(v.clone())}
            Self::Byte(n)=>Self::Byte(*n),Self::Short(n)=>Self::Short(*n),Self::Int(n)=>Self::Int(*n),Self::Long(n)=>Self::Long(*n),Self::Float(n)=>Self::Float(*n),Self::Double(n)=>Self::Double(*n),
        })
    }
    fn write_network(&self,out:&mut BytesMut)->ProtocolResult<()>{
        let mut tmp=BytesMut::new();let mut budget=MAX_RICH_NODES;self.write_value(&mut tmp,0,&mut budget)?;
        if tmp.len()>MAX_NBT_BYTES{return Err(ProtocolError::LengthExceedsLimit{len:tmp.len(),max:MAX_NBT_BYTES});}
        ensure_append(out,tmp.len())?;out.extend_from_slice(&tmp);Ok(())
    }
    fn read_network(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let before=r.remaining_slice();scan_nbt(r)?;
        let n=before.len()-r.remaining();let mut rr=PacketReader::new(&before[..n]);let tag=rr.read_u8()?;
        let mut budget=MAX_RICH_NODES;let v=Self::read_body(&mut rr,tag,0,&mut budget)?;
        if !rr.is_empty(){return Err(rich_err("DFU NBT trailing bytes"));}
        Ok(v)
    }
    fn string(s:&str)->Self{Self::String(JavaString::from_text(s))}
    fn into_string(self)->ProtocolResult<JavaString>{
        if let Self::String(s)=self{Ok(s)}else{Err(rich_err("expected DFU string"))}
    }
    fn into_scalar(self)->ProtocolResult<String>{self.into_string()?.to_scalar_string()}
    fn into_id(self)->ProtocolResult<Identifier>{Identifier::parse(&self.into_scalar()?)}
    fn into_map(self)->ProtocolResult<DfuFields>{if let Self::Compound(m)=self{Ok(m)}else{Err(rich_err("expected DFU compound"))}}
    fn into_list(self)->ProtocolResult<Vec<DfuNbt>>{
        // Array tags may encode DFU numeric lists. Check length before
        // expanding packed elements into allocated semantic enum nodes.
        if let Self::List(v)=self{if v.len()>MAX_LIST{return Err(rich_err("DFU list limit"));}Ok(v)}
        else if let Self::ByteArray(v)=self{if v.len()>MAX_LIST{return Err(rich_err("DFU byte list limit"));}Ok(v.into_iter().map(Self::Byte).collect())}
        else if let Self::IntArray(v)=self{if v.len()>MAX_LIST{return Err(rich_err("DFU int list limit"));}Ok(v.into_iter().map(Self::Int).collect())}
        else if let Self::LongArray(v)=self{if v.len()>MAX_LIST{return Err(rich_err("DFU long list limit"));}Ok(v.into_iter().map(Self::Long).collect())}
        else{Err(rich_err("expected DFU list"))}
    }
    fn into_bool(self)->ProtocolResult<bool>{
        if let Self::Byte(0)=self{Ok(false)}else if let Self::Byte(1)=self{Ok(true)}else{Err(rich_err("expected strict DFU boolean"))}
    }
    fn into_int(self)->ProtocolResult<i32>{
        if let Self::Byte(v)=self{Ok(i32::from(v))}
        else if let Self::Short(v)=self{Ok(i32::from(v))}
        else if let Self::Int(v)=self{Ok(v)}
        else if let Self::Long(v)=self{i32::try_from(v).map_err(|_|rich_err("DFU int overflow"))}
        else{Err(rich_err("expected DFU integer"))}
    }
    fn into_float(self)->ProtocolResult<f32>{
        let v=if let Self::Byte(v)=self{v as f32}
        else if let Self::Short(v)=self{v as f32}
        else if let Self::Int(v)=self{v as f32}
        else if let Self::Long(v)=self{v as f32}
        else if let Self::Float(v)=self{v}
        else if let Self::Double(v)=self{v as f32}
        else{return Err(rich_err("expected DFU float"))};finite(v,"DFU float")
    }
}
fn put_field(m:&mut DfuFields,key:&str,v:DfuNbt){m.insert(JavaString::from_text(key),v);}
fn take_field(m:&mut DfuFields,key:&str)->Option<DfuNbt>{m.remove(&JavaString::from_text(key))}
fn required_field(m:&mut DfuFields,key:&str)->ProtocolResult<DfuNbt>{take_field(m,key).ok_or_else(||rich_err(format!("missing DFU field {key}")))}
fn has_field(m:&DfuFields,key:&str)->bool{m.contains_key(&JavaString::from_text(key))}
fn strict_fields(m:&DfuFields)->ProtocolResult<()>{if m.is_empty(){Ok(())}else{Err(rich_err("unsupported or extra DFU field"))}}
fn dstring(m:&mut DfuFields,key:&str)->ProtocolResult<JavaString>{required_field(m,key)?.into_string()}
fn did(m:&mut DfuFields,key:&str)->ProtocolResult<Identifier>{required_field(m,key)?.into_id()}
fn dbool(m:&mut DfuFields,key:&str)->ProtocolResult<Option<bool>>{take_field(m,key).map(DfuNbt::into_bool).transpose()}
fn optional_component(m:&mut DfuFields,key:&str,depth:usize)->ProtocolResult<Option<Box<TextComponent>>>{
    take_field(m,key).map(|v|TextComponent::from_dfu(v,depth+1).map(Box::new)).transpose()
}
fn set_optional_component(m:&mut DfuFields,key:&str,v:Option<&TextComponent>,depth:usize)->ProtocolResult<()>{
    if let Some(v)=v{put_field(m,key,v.to_dfu(depth+1)?);}Ok(())
}

#[derive(Debug,Clone,PartialEq,Eq)]
pub enum TextColor{Named(String),Rgb(u32)}
impl TextColor{
    fn from_name(s:String)->ProtocolResult<Self>{
        if let Some(hex)=s.strip_prefix('#'){
            if hex.is_empty()||hex.len()>6||!hex.bytes().all(|v|v.is_ascii_hexdigit()){return Err(rich_err("invalid text color"));}
            return Ok(Self::Rgb(u32::from_str_radix(hex,16).map_err(|_|rich_err("invalid text color"))?));
        }
        if ["black","dark_blue","dark_green","dark_aqua","dark_red","dark_purple","gold","gray","dark_gray","blue","green","aqua","red","light_purple","yellow","white"].contains(&s.as_str()){Ok(Self::Named(s))}else{Err(rich_err("unknown named color"))}
    }
    fn to_value(&self)->ProtocolResult<DfuNbt>{
        match self{
            Self::Named(s)=>{Self::from_name(s.clone())?;Ok(DfuNbt::string(s))},
            Self::Rgb(rgb)=>{if *rgb>0xffffff{return Err(rich_err("RGB range"));}Ok(DfuNbt::string(&format!("#{rgb:06X}")))}
        }
    }
}
#[derive(Debug,Clone,PartialEq)]
pub enum TextClick{
    OpenUrl(String),RunCommand(JavaString),SuggestCommand(JavaString),ChangePage(i32),
    CopyToClipboard(JavaString),Custom{id:Identifier,payload:Option<DfuNbt>},
}
#[derive(Debug,Clone,PartialEq)]
pub enum TextHover{
    ShowText(Box<TextComponent>),
    ShowEntity{entity:Identifier,uuid:Uuid,name:Option<Box<TextComponent>>},
    ShowItem(HoverItem),
}
#[derive(Debug,Clone,PartialEq)]
pub struct HoverItem{
    pub item:Identifier,pub count:u8,pub components:PersistentComponentPatch,
}
#[derive(Debug,Clone,PartialEq,Default)]
pub struct TextStyle{
    pub color:Option<TextColor>,pub shadow_color:Option<i32>,pub bold:Option<bool>,pub italic:Option<bool>,
    pub underlined:Option<bool>,pub strikethrough:Option<bool>,pub obfuscated:Option<bool>,
    pub click_event:Option<TextClick>,pub hover_event:Option<TextHover>,pub insertion:Option<JavaString>,pub font:Option<Identifier>,
}
#[derive(Debug,Clone,PartialEq)]
pub enum TextArgument{
    String(JavaString),Byte(i8),Short(i16),Int(i32),Long(i64),Float(f32),Double(f64),Component(Box<TextComponent>),
}
#[derive(Debug,Clone,PartialEq)]
pub enum TextContent{
    Literal(JavaString),Translatable{key:JavaString,fallback:Option<JavaString>,with:Vec<TextArgument>},
    Keybind(JavaString),Score{name:JavaString,objective:JavaString},
    Selector{selector:JavaString,separator:Option<Box<TextComponent>>},
    NbtStorage{path:JavaString,storage:Identifier,interpret:bool,plain:bool,separator:Option<Box<TextComponent>>},
    AtlasSprite{atlas:Identifier,sprite:Identifier,fallback:Option<Box<TextComponent>>},
}
#[derive(Debug,Clone,PartialEq)]
pub struct TextComponent{pub content:TextContent,pub style:TextStyle,pub extra:Vec<TextComponent>}
impl TextArgument{
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt>{
        Ok(match self{
            Self::String(v)=>DfuNbt::String(v.clone()),Self::Byte(v)=>DfuNbt::Byte(*v),Self::Short(v)=>DfuNbt::Short(*v),
            Self::Int(v)=>DfuNbt::Int(*v),Self::Long(v)=>DfuNbt::Long(*v),Self::Float(v)=>DfuNbt::Float(finite(*v,"translation argument")?),
            Self::Double(v)=>{if !v.is_finite(){return Err(rich_err("translation double"));}DfuNbt::Double(*v)},
            // ComponentSerialization may collapse literal content to an
            // identical primitive string; preserve semantic value.
            Self::Component(v)=>v.to_dfu(depth+1)?,
        })
    }
    fn from_dfu(value:DfuNbt,depth:usize)->ProtocolResult<Self>{
        if let DfuNbt::String(v)=value{Ok(Self::String(v))}
        else if let DfuNbt::Byte(v)=value{Ok(Self::Byte(v))}
        else if let DfuNbt::Short(v)=value{Ok(Self::Short(v))}
        else if let DfuNbt::Int(v)=value{Ok(Self::Int(v))}
        else if let DfuNbt::Long(v)=value{Ok(Self::Long(v))}
        else if let DfuNbt::Float(v)=value{Ok(Self::Float(finite(v,"translation argument")?))}
        else if let DfuNbt::Double(v)=value{if !v.is_finite(){return Err(rich_err("translation double"));}Ok(Self::Double(v))}
        else if let DfuNbt::Compound(v)=value{Ok(Self::Component(Box::new(TextComponent::from_dfu(DfuNbt::Compound(v),depth+1)?)))}
        else if let DfuNbt::List(v)=value{Ok(Self::Component(Box::new(TextComponent::from_dfu(DfuNbt::List(v),depth+1)?)))}
        else{Err(rich_err("non-component translation argument array"))}
    }
}
fn simple_selector(s:&JavaString)->ProtocolResult<()>{
    let s=s.to_scalar_string()?;
    if ["@a","@e","@n","@p","@r","@s"].contains(&s.as_str()){Ok(())}else{Err(rich_err("selector syntax needs native Brigadier compilation"))}
}
fn simple_nbt_path(s:&JavaString)->ProtocolResult<()>{
    let s=s.to_scalar_string()?;
    if !s.is_empty()&&s.split('.').all(|k|!k.is_empty()&&k.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b'-')){Ok(())}
    else{Err(rich_err("NBT path syntax needs native Brigadier compilation"))}
}
impl TextComponent{
    pub fn literal(s:&str)->Self{Self{content:TextContent::Literal(JavaString::from_text(s)),style:TextStyle::default(),extra:Vec::new()}}
    pub fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.to_dfu(0)?.write_network(out)}
    pub fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::from_dfu(DfuNbt::read_network(r)?,0)}
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt>{
        rich_depth(depth)?;
        if self.extra.len()>MAX_LIST{return Err(rich_err("text extra limit"));}
        if let (true,TextContent::Literal(v))=(self.style==TextStyle::default()&&self.extra.is_empty(),&self.content){
            return Ok(DfuNbt::String(v.clone()));
        }
        let mut m=BTreeMap::new();
        match &self.content{
            TextContent::Literal(v)=>put_field(&mut m,"text",DfuNbt::String(v.clone())),
            TextContent::Translatable{key,fallback,with}=>{
                put_field(&mut m,"translate",DfuNbt::String(key.clone()));
                if let Some(v)=fallback{put_field(&mut m,"fallback",DfuNbt::String(v.clone()));}
                if with.len()>MAX_LIST{return Err(rich_err("translation args limit"));}
                if !with.is_empty(){put_field(&mut m,"with",DfuNbt::List(with.iter().map(|v|v.to_dfu(depth+1)).collect::<ProtocolResult<Vec<_>>>()?));}
            }
            TextContent::Keybind(v)=>put_field(&mut m,"keybind",DfuNbt::String(v.clone())),
            TextContent::Score{name,objective}=>{
                let mut score=BTreeMap::new();put_field(&mut score,"name",DfuNbt::String(name.clone()));put_field(&mut score,"objective",DfuNbt::String(objective.clone()));put_field(&mut m,"score",DfuNbt::Compound(score));
            }
            TextContent::Selector{selector,separator}=>{
                simple_selector(selector)?;put_field(&mut m,"selector",DfuNbt::String(selector.clone()));set_optional_component(&mut m,"separator",separator.as_deref(),depth)?;
            }
            TextContent::NbtStorage{path,storage,interpret,plain,separator}=>{
                simple_nbt_path(path)?;put_field(&mut m,"nbt",DfuNbt::String(path.clone()));put_field(&mut m,"storage",DfuNbt::string(storage.as_str()));
                if *interpret{put_field(&mut m,"interpret",DfuNbt::Byte(1));}
                if *plain{put_field(&mut m,"plain",DfuNbt::Byte(1));}
                set_optional_component(&mut m,"separator",separator.as_deref(),depth)?;
            }
            TextContent::AtlasSprite{atlas,sprite,fallback}=>{
                put_field(&mut m,"object",DfuNbt::string("atlas"));if atlas.as_str()!="minecraft:blocks"{put_field(&mut m,"atlas",DfuNbt::string(atlas.as_str()));}
                put_field(&mut m,"sprite",DfuNbt::string(sprite.as_str()));set_optional_component(&mut m,"fallback",fallback.as_deref(),depth)?;
            }
        }
        self.style.to_fields(&mut m,depth)?;
        if !self.extra.is_empty(){put_field(&mut m,"extra",DfuNbt::List(self.extra.iter().map(|v|v.to_dfu(depth+1)).collect::<ProtocolResult<Vec<_>>>()?));}
        Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(value:DfuNbt,depth:usize)->ProtocolResult<Self>{
        rich_depth(depth)?;
        let mut m=if let DfuNbt::String(v)=value{
            return Ok(Self{content:TextContent::Literal(v),style:TextStyle::default(),extra:Vec::new()});
        }else if let DfuNbt::List(v)=value{
            if v.is_empty()||v.len()>MAX_LIST{return Err(rich_err("component list size"));}
            let mut i=v.into_iter();let mut first=Self::from_dfu(i.next().ok_or_else(||rich_err("empty component list"))?,depth+1)?;
            for v in i{if first.extra.len()>=MAX_LIST{return Err(rich_err("component list extra limit"));}first.extra.push(Self::from_dfu(v,depth+1)?);}
            return Ok(first);
        }else if let DfuNbt::Compound(m)=value{
            m
        }else{
            return Err(rich_err("invalid rich component root"));
        };
        let style=TextStyle::from_fields(&mut m,depth)?;
        let extra=if let Some(v)=take_field(&mut m,"extra"){
            let values=v.into_list()?;
            if values.is_empty()||values.len()>MAX_LIST{return Err(rich_err("component extra limit"));}
            values.into_iter().map(|v|Self::from_dfu(v,depth+1)).collect::<ProtocolResult<Vec<_>>>()?
        }else{Vec::new()};
        let explicit=take_field(&mut m,"type").map(DfuNbt::into_scalar).transpose()?;
        let mut present=Vec::new();
        for (field,ty) in [("text","text"),("translate","translatable"),("keybind","keybind"),("score","score"),("selector","selector"),("nbt","nbt"),("object","object")]{if has_field(&m,field){present.push(ty);}}
        if present.len()!=1{return Err(rich_err("ambiguous or unsupported component content"));}
        if explicit.as_deref().is_some_and(|ty|ty!=present[0]){return Err(rich_err("component type disagrees with content"));}
        let content=match present[0]{
            "text"=>TextContent::Literal(dstring(&mut m,"text")?),
            "translatable"=>{
                let key=dstring(&mut m,"translate")?;let fallback=take_field(&mut m,"fallback").map(DfuNbt::into_string).transpose()?;
                let with=if let Some(v)=take_field(&mut m,"with"){let v=v.into_list()?;if v.len()>MAX_LIST{return Err(rich_err("translation args limit"));}v.into_iter().map(|v|TextArgument::from_dfu(v,depth+1)).collect::<ProtocolResult<Vec<_>>>()?}else{Vec::new()};
                TextContent::Translatable{key,fallback,with}
            }
            "keybind"=>TextContent::Keybind(dstring(&mut m,"keybind")?),
            "score"=>{let mut score=required_field(&mut m,"score")?.into_map()?;let name=dstring(&mut score,"name")?;let objective=dstring(&mut score,"objective")?;strict_fields(&score)?;TextContent::Score{name,objective}}
            "selector"=>{let selector=dstring(&mut m,"selector")?;simple_selector(&selector)?;let separator=optional_component(&mut m,"separator",depth)?;TextContent::Selector{selector,separator}}
            "nbt"=>{
                let path=dstring(&mut m,"nbt")?;simple_nbt_path(&path)?;
                if has_field(&m,"block")||has_field(&m,"entity"){return Err(rich_err("compiled NBT source requires native coordinate/selector codec"));}
                let storage=did(&mut m,"storage")?;
                if take_field(&mut m,"source").map(DfuNbt::into_scalar).transpose()?.is_some_and(|source|source!="storage"){return Err(rich_err("NBT source mismatch"));}
                let interpret=dbool(&mut m,"interpret")?.unwrap_or(false);let plain=dbool(&mut m,"plain")?.unwrap_or(false);
                TextContent::NbtStorage{path,storage,interpret,plain,separator:optional_component(&mut m,"separator",depth)?}
            }
            "object"=>{
                let kind=required_field(&mut m,"object")?.into_scalar()?;
                if kind!="atlas"{return Err(rich_err("unsupported object profile codec"));}
                let atlas=take_field(&mut m,"atlas").map(DfuNbt::into_id).transpose()?.unwrap_or(Identifier::minecraft("blocks")?);
                let sprite=did(&mut m,"sprite")?;TextContent::AtlasSprite{atlas,sprite,fallback:optional_component(&mut m,"fallback",depth)?}
            }
            _=>return Err(rich_err("unknown component content")),
        };
        strict_fields(&m)?;Ok(Self{content,style,extra})
    }
}
fn parse_shadow(v:DfuNbt)->ProtocolResult<i32>{
    if let DfuNbt::List(values)=v{
        if values.len()!=4{return Err(rich_err("ARGB vector length"));}
        let c=values.into_iter().map(DfuNbt::into_float).collect::<ProtocolResult<Vec<_>>>()?;
        if c.iter().any(|v|!(0.0..=1.0).contains(v)){return Err(rich_err("ARGB vector range"));}
        let channel=|v:f32|((v*255.0).floor() as u32)&255;
        Ok(((channel(c[3])<<24)|(channel(c[0])<<16)|(channel(c[1])<<8)|channel(c[2])) as i32)
    }else{v.into_int()}
}
impl TextStyle{
    fn to_fields(&self,m:&mut DfuFields,depth:usize)->ProtocolResult<()>{
        if let Some(v)=&self.color{put_field(m,"color",v.to_value()?);}
        if let Some(v)=self.shadow_color{put_field(m,"shadow_color",DfuNbt::Int(v));}
        for (key,value) in [("bold",self.bold),("italic",self.italic),("underlined",self.underlined),("strikethrough",self.strikethrough),("obfuscated",self.obfuscated)]{
            if let Some(v)=value{put_field(m,key,DfuNbt::Byte(i8::from(v)));}
        }
        if let Some(v)=&self.click_event{put_field(m,"click_event",v.to_dfu()?);}
        if let Some(v)=&self.hover_event{put_field(m,"hover_event",v.to_dfu(depth+1)?);}
        if let Some(v)=&self.insertion{put_field(m,"insertion",DfuNbt::String(v.clone()));}
        if let Some(v)=&self.font{put_field(m,"font",DfuNbt::string(v.as_str()));}
        Ok(())
    }
    fn from_fields(m:&mut DfuFields,depth:usize)->ProtocolResult<Self>{
        Ok(Self{
            color:take_field(m,"color").map(|v|TextColor::from_name(v.into_scalar()?)).transpose()?,
            shadow_color:take_field(m,"shadow_color").map(parse_shadow).transpose()?,
            bold:dbool(m,"bold")?,italic:dbool(m,"italic")?,underlined:dbool(m,"underlined")?,strikethrough:dbool(m,"strikethrough")?,obfuscated:dbool(m,"obfuscated")?,
            click_event:take_field(m,"click_event").map(TextClick::from_dfu).transpose()?,
            hover_event:take_field(m,"hover_event").map(|v|TextHover::from_dfu(v,depth+1)).transpose()?,
            insertion:take_field(m,"insertion").map(DfuNbt::into_string).transpose()?,
            font:take_field(m,"font").map(DfuNbt::into_id).transpose()?,
        })
    }
}
fn check_url(url:&str)->ProtocolResult<()>{
    let Some((scheme,rest))=url.split_once("://")else{return Err(rich_err("unsupported URL scheme"));};
    if !["http","https"].contains(&scheme.to_ascii_lowercase().as_str())||rest.is_empty()||!url.is_ascii(){return Err(rich_err("invalid/unverified URI"));}
    let authority=rest.split(['/','?','#']).next().unwrap_or("");
    if authority.is_empty()||authority.contains('@'){return Err(rich_err("unsupported URI authority"));}
    let port=if let Some(bracket)=authority.strip_prefix('['){
        let (host,suffix)=bracket.split_once(']').ok_or_else(||rich_err("invalid IPv6 URI"))?;
        host.parse::<std::net::Ipv6Addr>().map_err(|_|rich_err("invalid IPv6 URI"))?;
        if suffix.is_empty(){None}else{Some(suffix.strip_prefix(':').ok_or_else(||rich_err("invalid IPv6 URI port"))?)}
    }else{
        let (host,port)=authority.split_once(':').map_or((authority,None),|(h,p)|(h,Some(p)));
        if host.is_empty()||host.split('.').any(|p|p.is_empty()||p.starts_with('-')||p.ends_with('-')||!p.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-')){
            return Err(rich_err("unsupported URI hostname"));
        }
        port
    };
    if port.is_some_and(|port|port.is_empty()||port.parse::<u16>().ok().is_none_or(|p|p==0)){return Err(rich_err("invalid URI port"));}
    if rest.matches('#').count()>1{return Err(rich_err("invalid URI fragment"));}
    let bytes=rest.as_bytes();let mut i=0;
    while i<bytes.len(){
        let b=bytes[i];
        if b==b'%'{
            if i+2>=bytes.len()||!bytes[i+1].is_ascii_hexdigit()||!bytes[i+2].is_ascii_hexdigit(){return Err(rich_err("invalid URI percent escape"));}
            i+=3;continue;
        }
        if !b.is_ascii_alphanumeric()&&!b"-._~:/?#[]!$&'()*+,;=".contains(&b){return Err(rich_err("unsupported URI character"));}
        i+=1;
    }
    Ok(())
}
fn check_chat_string(v:&JavaString)->ProtocolResult<()>{
    if v.0.len()>DEFAULT_MAX_STRING_CHARS||v.0.iter().any(|&v|v<32||v==127){return Err(rich_err("invalid click command string"));}
    Ok(())
}
impl TextClick{
    fn to_dfu(&self)->ProtocolResult<DfuNbt>{
        let mut m=BTreeMap::new();
        let action=match self{
            Self::OpenUrl(url)=>{check_url(url)?;put_field(&mut m,"url",DfuNbt::string(url));"open_url"}
            Self::RunCommand(v)=>{check_chat_string(v)?;put_field(&mut m,"command",DfuNbt::String(v.clone()));"run_command"}
            Self::SuggestCommand(v)=>{check_chat_string(v)?;put_field(&mut m,"command",DfuNbt::String(v.clone()));"suggest_command"}
            Self::ChangePage(page)=>{positive(*page,"click page")?;put_field(&mut m,"page",DfuNbt::Int(*page));"change_page"}
            Self::CopyToClipboard(v)=>{put_field(&mut m,"value",DfuNbt::String(v.clone()));"copy_to_clipboard"}
            Self::Custom{id,payload}=>{put_field(&mut m,"id",DfuNbt::string(id.as_str()));if let Some(v)=payload{put_field(&mut m,"payload",v.bounded_clone()?);}"custom"}
        };
        put_field(&mut m,"action",DfuNbt::string(action));Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt)->ProtocolResult<Self>{
        let mut m=v.into_map()?;let action=required_field(&mut m,"action")?.into_scalar()?;
        let out=match action.as_str(){
            "open_url"=>{let url=required_field(&mut m,"url")?.into_scalar()?;check_url(&url)?;Self::OpenUrl(url)},
            "run_command"=>{let v=dstring(&mut m,"command")?;check_chat_string(&v)?;Self::RunCommand(v)},
            "suggest_command"=>{let v=dstring(&mut m,"command")?;check_chat_string(&v)?;Self::SuggestCommand(v)},
            "change_page"=>Self::ChangePage(positive(required_field(&mut m,"page")?.into_int()?,"click page")?),
            "copy_to_clipboard"=>Self::CopyToClipboard(dstring(&mut m,"value")?),
            "custom"=>Self::Custom{id:did(&mut m,"id")?,payload:take_field(&mut m,"payload")},
            "open_file"=>return Err(rich_err("Java disallows open_file from server")),
            "show_dialog"=>return Err(rich_err("show_dialog needs registry-aware Dialog.CODEC")),
            _=>return Err(rich_err("unsupported click event")),
        };
        strict_fields(&m)?;Ok(out)
    }
}
fn uuid_to_dfu(u:Uuid)->DfuNbt{
    let bytes=u.as_bytes();DfuNbt::IntArray((0..4).map(|i|i32::from_be_bytes([bytes[4*i],bytes[4*i+1],bytes[4*i+2],bytes[4*i+3]])).collect())
}
fn uuid_from_dfu(v:DfuNbt)->ProtocolResult<Uuid>{
    if let DfuNbt::IntArray(v)=v{
        if v.len()!=4{return Err(rich_err("invalid UUID tag"));}
        let mut bytes=[0;16];for (i,n) in v.into_iter().enumerate(){bytes[4*i..4*i+4].copy_from_slice(&n.to_be_bytes());}Ok(Uuid::from_bytes(bytes))
    }else if let DfuNbt::String(v)=v{
        Uuid::parse_str(&v.to_scalar_string()?).map_err(|_|rich_err("invalid UUID"))
    }else{
        Err(rich_err("invalid UUID tag"))
    }
}
impl TextHover{
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt>{
        rich_depth(depth)?;let mut m=BTreeMap::new();
        let action=match self{
            Self::ShowText(v)=>{put_field(&mut m,"value",v.to_dfu(depth+1)?);"show_text"}
            Self::ShowEntity{entity,uuid,name}=>{
                if crate::generated::registries::entity_type::by_name(entity.as_str()).is_none(){return Err(rich_err("unknown hover entity ID"));}
                put_field(&mut m,"id",DfuNbt::string(entity.as_str()));put_field(&mut m,"uuid",uuid_to_dfu(*uuid));set_optional_component(&mut m,"name",name.as_deref(),depth)?;"show_entity"
            }
            Self::ShowItem(v)=>{v.to_fields(&mut m,depth+1)?;"show_item"}
        };
        put_field(&mut m,"action",DfuNbt::string(action));Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt,depth:usize)->ProtocolResult<Self>{
        rich_depth(depth)?;let mut m=v.into_map()?;let action=required_field(&mut m,"action")?.into_scalar()?;
        let out=match action.as_str(){
            "show_text"=>Self::ShowText(Box::new(TextComponent::from_dfu(required_field(&mut m,"value")?,depth+1)?)),
            "show_entity"=>{
                let entity=did(&mut m,"id")?;
                if crate::generated::registries::entity_type::by_name(entity.as_str()).is_none(){return Err(rich_err("unknown hover entity ID"));}
                let uuid=uuid_from_dfu(required_field(&mut m,"uuid")?)?;
                Self::ShowEntity{entity,uuid,name:optional_component(&mut m,"name",depth)?}
            }
            "show_item"=>Self::ShowItem(HoverItem::from_fields(&mut m,depth+1)?),
            _=>return Err(rich_err("unsupported hover event")),
        };strict_fields(&m)?;Ok(out)
    }
}
// Verified subset of persistent DFU component value codecs used by show_item
// and exact ItemPredicate. Never use binary STREAM_CODEC bytes as DFU NBT.
#[derive(Debug,Clone,PartialEq)]
pub enum PersistentComponentValue{
    MaxStackSize(i32),MaxDamage(i32),Damage(i32),Unbreakable,
    CustomName(Box<TextComponent>),ItemName(Box<TextComponent>),Lore(Vec<TextComponent>),
    ItemModel(Identifier),EnchantmentGlintOverride(bool),RepairCost(i32),
}
#[derive(Debug,Clone,PartialEq,Default)]
pub struct PersistentComponentPatch{pub values:Vec<PersistentComponentValue>,pub removed:Vec<Identifier>}
impl PersistentComponentValue{
    fn key(&self)->&'static str{
        match self{Self::MaxStackSize(_)=>"minecraft:max_stack_size",Self::MaxDamage(_)=>"minecraft:max_damage",Self::Damage(_)=>"minecraft:damage",Self::Unbreakable=>"minecraft:unbreakable",Self::CustomName(_)=>"minecraft:custom_name",Self::ItemName(_)=>"minecraft:item_name",Self::Lore(_)=>"minecraft:lore",Self::ItemModel(_)=>"minecraft:item_model",Self::EnchantmentGlintOverride(_)=>"minecraft:enchantment_glint_override",Self::RepairCost(_)=>"minecraft:repair_cost"}
    }
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt>{
        rich_depth(depth)?;
        Ok(match self{
            Self::MaxStackSize(v)=>{if !(1..=99).contains(v){return Err(invalid("max stack size",*v));}DfuNbt::Int(*v)}
            Self::MaxDamage(v)=>DfuNbt::Int(positive(*v,"max damage")?),Self::Damage(v)=>DfuNbt::Int(nonnegative(*v,"damage")?),
            Self::RepairCost(v)=>DfuNbt::Int(nonnegative(*v,"repair cost")?),
            Self::Unbreakable=>DfuNbt::Compound(BTreeMap::new()),
            Self::CustomName(v)|Self::ItemName(v)=>v.to_dfu(depth+1)?,
            Self::Lore(v)=>{if v.len()>MAX_LORE{return Err(rich_err("lore length"));}DfuNbt::List(v.iter().map(|v|v.to_dfu(depth+1)).collect::<ProtocolResult<Vec<_>>>()?)}
            Self::ItemModel(v)=>DfuNbt::string(v.as_str()),Self::EnchantmentGlintOverride(v)=>DfuNbt::Byte(i8::from(*v)),
        })
    }
    fn from_dfu(key:&Identifier,v:DfuNbt,depth:usize)->ProtocolResult<Self>{
        rich_depth(depth)?;
        Ok(match key.as_str(){
            "minecraft:max_stack_size"=>{let v=v.into_int()?;if !(1..=99).contains(&v){return Err(invalid("max stack size",v));}Self::MaxStackSize(v)}
            "minecraft:max_damage"=>Self::MaxDamage(positive(v.into_int()?,"max damage")?),
            "minecraft:damage"=>Self::Damage(nonnegative(v.into_int()?,"damage")?),
            "minecraft:repair_cost"=>Self::RepairCost(nonnegative(v.into_int()?,"repair cost")?),
            "minecraft:unbreakable"=>{strict_fields(&v.into_map()?)?;Self::Unbreakable}
            "minecraft:custom_name"=>Self::CustomName(Box::new(TextComponent::from_dfu(v,depth+1)?)),
            "minecraft:item_name"=>Self::ItemName(Box::new(TextComponent::from_dfu(v,depth+1)?)),
            "minecraft:lore"=>{let values=v.into_list()?;if values.len()>MAX_LORE{return Err(rich_err("lore length"));}Self::Lore(values.into_iter().map(|v|TextComponent::from_dfu(v,depth+1)).collect::<ProtocolResult<Vec<_>>>()?)}
            "minecraft:item_model"=>Self::ItemModel(v.into_id()?),
            "minecraft:enchantment_glint_override"=>Self::EnchantmentGlintOverride(v.into_bool()?),
            _=>return Err(rich_err(format!("unverified persistent component {}",key.as_str()))),
        })
    }
}
impl PersistentComponentPatch{
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt>{Self::fields_to_dfu(&self.values,&self.removed,depth)}
    fn fields_to_dfu(values:&[PersistentComponentValue],removed:&[Identifier],depth:usize)->ProtocolResult<DfuNbt>{
        rich_depth(depth)?;
        if values.len()+removed.len()>MAX_PATCH{return Err(rich_err("persistent patch limit"));}
        let mut seen=BTreeSet::new();let mut m=BTreeMap::new();
        for v in values{if !seen.insert(v.key().to_owned()){return Err(rich_err("duplicate persistent component"));}put_field(&mut m,v.key(),v.to_dfu(depth+1)?);}
        for id in removed{
            let key=id.as_str();
            if !known_persistent_key(key)||!seen.insert(key.to_owned()){return Err(rich_err("unknown/duplicate persistent component removal"));}
            put_field(&mut m,&format!("!{key}"),DfuNbt::Compound(BTreeMap::new()));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt,depth:usize)->ProtocolResult<Self>{
        rich_depth(depth)?;let m=v.into_map()?;if m.len()>MAX_PATCH{return Err(rich_err("persistent patch limit"));}
        let mut out=Self::default();let mut seen=BTreeSet::new();
        for (key,value) in m{
            let key=key.to_scalar_string()?;
            let (remove,key)=key.strip_prefix('!').map_or((false,key.as_str()),|k|(true,k));
            let id=Identifier::parse(key)?;
            if !seen.insert(id.as_str().to_owned()){return Err(rich_err("duplicate persistent component"));}
            if remove{
                if !known_persistent_key(id.as_str()){return Err(rich_err("unverified persistent component removal"));}
                strict_fields(&value.into_map()?)?;out.removed.push(id);
            }else{out.values.push(PersistentComponentValue::from_dfu(&id,value,depth+1)?);}
        }
        Ok(out)
    }
}
fn known_persistent_key(s:&str)->bool{["minecraft:max_stack_size","minecraft:max_damage","minecraft:damage","minecraft:unbreakable","minecraft:custom_name","minecraft:item_name","minecraft:lore","minecraft:item_model","minecraft:enchantment_glint_override","minecraft:repair_cost"].contains(&s)}
impl HoverItem{
    fn to_fields(&self,m:&mut DfuFields,depth:usize)->ProtocolResult<()>{
        if !(1..=99).contains(&self.count)||crate::generated::registries::item::by_name(self.item.as_str()).is_none(){return Err(rich_err("invalid hover item id/count"));}
        put_field(m,"id",DfuNbt::string(self.item.as_str()));
        if self.count!=1{put_field(m,"count",DfuNbt::Int(i32::from(self.count)));}
        if !self.components.values.is_empty()||!self.components.removed.is_empty(){put_field(m,"components",self.components.to_dfu(depth+1)?);}
        Ok(())
    }
    fn from_fields(m:&mut DfuFields,depth:usize)->ProtocolResult<Self>{
        let item=did(m,"id")?;let count=take_field(m,"count").map(DfuNbt::into_int).transpose()?.unwrap_or(1);
        if !(1..=99).contains(&count)||crate::generated::registries::item::by_name(item.as_str()).is_none(){return Err(rich_err("invalid hover item id/count"));}
        let components=take_field(m,"components").map(|v|PersistentComponentPatch::from_dfu(v,depth+1)).transpose()?.unwrap_or_default();
        Ok(Self{item,count:count as u8,components})
    }
}

#[derive(Debug,Clone,PartialEq)]
pub struct FilterableComponent{pub raw:TextComponent,pub filtered:Option<TextComponent>}
impl FilterableComponent{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.raw.write(out)?;put_opt(out,self.filtered.as_ref(),|w,v|v.write(w))}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{raw:TextComponent::read(r)?,filtered:r.read_option(TextComponent::read)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct WrittenBookContent{
    pub title:FilterableString,pub author:String,pub generation:u8,pub pages:Vec<FilterableComponent>,pub resolved:bool,
}
impl WrittenBookContent{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        if self.generation>3{return Err(invalid("book generation",i32::from(self.generation)));}
        self.title.write(out,32)?;put_string(out,&self.author,DEFAULT_MAX_STRING_CHARS)?;
        write_varint(i32::from(self.generation),out);
        put_vec(out,&self.pages,MAX_LIST,|w,v|v.write(w))?;out.put_u8(u8::from(self.resolved));Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let title=FilterableString::read(r,32)?;let author=r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let generation=r.read_varint()?;if !(0..=3).contains(&generation){return Err(invalid("book generation",generation));}
        Ok(Self{title,author,generation:generation as u8,pages:read_vec(r,MAX_LIST,FilterableComponent::read)?,resolved:r.read_bool()?})
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct TrimMaterial{pub palette_id:Identifier,pub description:TextComponent}
impl TrimMaterial{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.palette_id.write(out)?;self.description.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{palette_id:r.read_identifier()?,description:TextComponent::read(r)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct TrimPattern{pub asset_id:Identifier,pub description:TextComponent,pub decal:bool}
impl TrimPattern{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.asset_id.write(out)?;self.description.write(out)?;out.put_u8(u8::from(self.decal));Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{asset_id:r.read_identifier()?,description:TextComponent::read(r)?,decal:r.read_bool()?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct ArmorTrim{pub material:RegistryHolder<TrimMaterial>,pub pattern:RegistryHolder<TrimPattern>}
impl ArmorTrim{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.material.write_with(out,TrimMaterial::write)?;self.pattern.write_with(out,TrimPattern::write)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{material:RegistryHolder::read_with(r,TrimMaterial::read)?,pattern:RegistryHolder::read_with(r,TrimPattern::read)?})}
}
/// Instrument.STREAM_CODEC DIRECT_STREAM_CODEC has a fourth field
/// durabilityDamage (VarInt) before the text description. InstrumentComponent
/// maps this holder directly, not an Either<ResourceKey>.
#[derive(Debug,Clone,PartialEq)]
pub struct Instrument{pub sound_event:SoundHolder,pub use_duration:f32,pub range:f32,pub durability_damage:i32,pub description:TextComponent}
impl Instrument{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        self.sound_event.write(out)?;put_float(out,self.use_duration,"instrument use duration")?;put_float(out,self.range,"instrument range")?;
        put_nonnegative(out,self.durability_damage,"instrument durability damage")?;self.description.write(out)
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{sound_event:SoundHolder::read(r)?,use_duration:finite(r.read_f32()?,"instrument use duration")?,range:finite(r.read_f32()?,"instrument range")?,durability_damage:read_nonnegative(r,"instrument durability damage")?,description:TextComponent::read(r)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct JukeboxSong{pub sound_event:SoundHolder,pub description:TextComponent,pub length_in_seconds:f32,pub comparator_output:i32}
impl JukeboxSong{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        if !(0..=15).contains(&self.comparator_output){return Err(invalid("jukebox comparator output",self.comparator_output));}
        self.sound_event.write(out)?;self.description.write(out)?;put_float(out,self.length_in_seconds,"jukebox song length")?;
        write_varint(self.comparator_output,out);Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let sound_event=SoundHolder::read(r)?;let description=TextComponent::read(r)?;let length_in_seconds=finite(r.read_f32()?,"jukebox song length")?;
        let comparator_output=r.read_varint()?;if !(0..=15).contains(&comparator_output){return Err(invalid("jukebox comparator output",comparator_output));}
        Ok(Self{sound_event,description,length_in_seconds,comparator_output})
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct PaintingVariant{pub width:i32,pub height:i32,pub asset_id:Identifier,pub title:Option<TextComponent>,pub author:Option<TextComponent>}
impl PaintingVariant{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        write_varint(positive(self.width,"painting width")?,out);write_varint(positive(self.height,"painting height")?,out);self.asset_id.write(out)?;
        // Trusted optional Component serializers have the same Boolean +
        // DFU-NBT wire shape; Arrow retains its local bounded parser policy.
        put_opt(out,self.title.as_ref(),|w,v|v.write(w))?;put_opt(out,self.author.as_ref(),|w,v|v.write(w))
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        Ok(Self{width:positive(r.read_varint()?,"painting width")?,height:positive(r.read_varint()?,"painting height")?,asset_id:r.read_identifier()?,title:r.read_option(TextComponent::read)?,author:r.read_option(TextComponent::read)?})
    }
}
/// Fixed 4 unprefixed Components, optional fixed 4 filtered Components,
/// DyeColor idMapper, glowing flag. Optional filtered list is not four
/// independent optionals nor a length-prefixed vector.
#[derive(Debug,Clone,PartialEq)]
pub struct SignText{pub messages:[TextComponent;4],pub filtered_messages:Option<[TextComponent;4]>,pub color:DyeColor,pub has_glowing_text:bool}
impl SignText{
    fn read_four(r:&mut PacketReader<'_>)->ProtocolResult<[TextComponent;4]>{
        Ok([TextComponent::read(r)?,TextComponent::read(r)?,TextComponent::read(r)?,TextComponent::read(r)?])
    }
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        for v in &self.messages{v.write(out)?;}
        put_opt(out,self.filtered_messages.as_ref(),|w,values|{for v in values{v.write(w)?;}Ok(())})?;
        self.color.write(out)?;out.put_u8(u8::from(self.has_glowing_text));Ok(())
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{messages:Self::read_four(r)?,filtered_messages:r.read_option(Self::read_four)?,color:DyeColor::read(r)?,has_glowing_text:r.read_bool()?})}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum AttributeOperation{AddValue=0,AddMultipliedBase=1,AddMultipliedTotal=2}
impl AttributeOperation{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::AddValue),1=>Ok(Self::AddMultipliedBase),2=>Ok(Self::AddMultipliedTotal),n=>Err(invalid("attribute operation",n))}}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
#[repr(i32)]
pub enum EquipmentSlotGroup{Any=0,MainHand=1,OffHand=2,Hand=3,Feet=4,Legs=5,Chest=6,Head=7,Armor=8,Body=9,Saddle=10}
impl EquipmentSlotGroup{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(*self as i32,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{match r.read_varint()?{0=>Ok(Self::Any),1=>Ok(Self::MainHand),2=>Ok(Self::OffHand),3=>Ok(Self::Hand),4=>Ok(Self::Feet),5=>Ok(Self::Legs),6=>Ok(Self::Chest),7=>Ok(Self::Head),8=>Ok(Self::Armor),9=>Ok(Self::Body),10=>Ok(Self::Saddle),n=>Err(invalid("equipment slot group",n))}}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct AttributeRef(i32);
impl AttributeRef{
    pub fn new(id:i32)->ProtocolResult<Self>{if !(0..=39).contains(&id){return Err(invalid("attribute registry ID",id));}Ok(Self(id))}
    pub fn id(self)->i32{self.0}
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{write_varint(self.0,out);Ok(())}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::new(r.read_varint()?)}
}
#[derive(Debug,Clone,PartialEq)]
pub struct AttributeModifier{pub id:Identifier,pub amount:f64,pub operation:AttributeOperation}
impl AttributeModifier{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{if !self.amount.is_finite(){return Err(rich_err("nonfinite attribute amount"));}self.id.write(out)?;out.put_f64(self.amount);self.operation.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{let id=r.read_identifier()?;let amount=r.read_f64()?;if !amount.is_finite(){return Err(rich_err("nonfinite attribute amount"));}Ok(Self{id,amount,operation:AttributeOperation::read(r)?})}
}
#[derive(Debug,Clone,PartialEq)]
pub enum AttributeDisplay{Default,Hidden,Override(Box<TextComponent>)}
impl AttributeDisplay{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        match self{Self::Default=>{write_varint(0,out);Ok(())},Self::Hidden=>{write_varint(1,out);Ok(())},Self::Override(v)=>{write_varint(2,out);v.write(out)}}
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        match r.read_varint()?{0=>Ok(Self::Default),1=>Ok(Self::Hidden),2=>Ok(Self::Override(Box::new(TextComponent::read(r)?))),n=>Err(invalid("attribute display type",n))}
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct AttributeModifierEntry{pub attribute:AttributeRef,pub modifier:AttributeModifier,pub slot:EquipmentSlotGroup,pub display:AttributeDisplay}
impl AttributeModifierEntry{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.attribute.write(out)?;self.modifier.write(out)?;self.slot.write(out)?;self.display.write(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self{attribute:AttributeRef::read(r)?,modifier:AttributeModifier::read(r)?,slot:EquipmentSlotGroup::read(r)?,display:AttributeDisplay::read(r)?})}
}

/// Actual MinMaxBounds.Ints persistent form: exact number or optional
/// min/max map; swapped bounds rejected. Absence of both means ANY.
#[derive(Debug,Clone,Copy,PartialEq,Eq,Default)]
pub struct IntBounds{pub min:Option<i32>,pub max:Option<i32>}
impl IntBounds{
    fn validate(&self)->ProtocolResult<()>{if matches!((self.min,self.max),(Some(a),Some(b)) if a>b){Err(rich_err("swapped integer bounds"))}else{Ok(())}}
    fn to_dfu(self)->ProtocolResult<DfuNbt>{
        self.validate()?;
        if let Some(a)=self.min.filter(|a|self.max==Some(*a)){return Ok(DfuNbt::Int(a));}
        let mut m=BTreeMap::new();if let Some(v)=self.min{put_field(&mut m,"min",DfuNbt::Int(v));}
        if let Some(v)=self.max{put_field(&mut m,"max",DfuNbt::Int(v));}Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt)->ProtocolResult<Self>{
        let result=if let DfuNbt::Compound(mut m)=v{
            let min=take_field(&mut m,"min").map(DfuNbt::into_int).transpose()?;let max=take_field(&mut m,"max").map(DfuNbt::into_int).transpose()?;strict_fields(&m)?;Self{min,max}
        }else{let v=v.into_int()?;Self{min:Some(v),max:Some(v)}};
        result.validate()?;Ok(result)
    }
}
#[derive(Debug,Clone,Copy,PartialEq,Default)]
pub struct DoubleBounds{pub min:Option<f64>,pub max:Option<f64>}
fn dfu_double(v:DfuNbt)->ProtocolResult<f64>{
    let v=if let DfuNbt::Byte(n)=v{f64::from(n)}
    else if let DfuNbt::Short(n)=v{f64::from(n)}
    else if let DfuNbt::Int(n)=v{f64::from(n)}
    else if let DfuNbt::Long(n)=v{n as f64}
    else if let DfuNbt::Float(n)=v{f64::from(n)}
    else if let DfuNbt::Double(n)=v{n}
    else{return Err(rich_err("expected DFU double"))};
    if v.is_finite(){Ok(v)}else{Err(rich_err("nonfinite DFU double"))}
}
impl DoubleBounds{
    fn validate(&self)->ProtocolResult<()>{if self.min.is_some_and(|v|!v.is_finite())||self.max.is_some_and(|v|!v.is_finite())||matches!((self.min,self.max),(Some(a),Some(b)) if a>b){Err(rich_err("invalid double bounds"))}else{Ok(())}}
    fn to_dfu(self)->ProtocolResult<DfuNbt>{
        self.validate()?;
        if let Some(a)=self.min.filter(|a|self.max==Some(*a)){return Ok(DfuNbt::Double(a));}
        let mut m=BTreeMap::new();if let Some(v)=self.min{put_field(&mut m,"min",DfuNbt::Double(v));}
        if let Some(v)=self.max{put_field(&mut m,"max",DfuNbt::Double(v));}Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt)->ProtocolResult<Self>{
        let result=if let DfuNbt::Compound(mut m)=v{
            let min=take_field(&mut m,"min").map(dfu_double).transpose()?;let max=take_field(&mut m,"max").map(dfu_double).transpose()?;strict_fields(&m)?;Self{min,max}
        }else{let v=dfu_double(v)?;Self{min:Some(v),max:Some(v)}};
        result.validate()?;Ok(result)
    }
}
fn take_bounds(m:&mut DfuFields,key:&str)->ProtocolResult<IntBounds>{Ok(take_field(m,key).map(IntBounds::from_dfu).transpose()?.unwrap_or_default())}
fn put_bounds(m:&mut DfuFields,key:&str,v:&IntBounds)->ProtocolResult<()>{if *v!=IntBounds::default(){put_field(m,key,v.to_dfu()?);}Ok(())}
/// Persistent registry HolderSet by resource name or tag. Direct inline
/// registry definitions intentionally fail closed: without registry context
/// they cannot be resolved/validated. Never invent numeric IDs from names.
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum NamedHolderSet{Tag(Identifier),Direct(Vec<Identifier>)}
impl NamedHolderSet{
    fn to_dfu(&self)->ProtocolResult<DfuNbt>{
        match self{
            Self::Tag(id)=>Ok(DfuNbt::string(&format!("#{}",id.as_str()))),
            Self::Direct(ids)=>{
                if ids.len()>MAX_LIST{return Err(rich_err("holder set limit"));}
                let mut seen=BTreeSet::new();for id in ids{if !seen.insert(id){return Err(rich_err("duplicate holder"));}}
                if let [id]=ids.as_slice(){Ok(DfuNbt::string(id.as_str()))}else{Ok(DfuNbt::List(ids.iter().map(|id|DfuNbt::string(id.as_str())).collect()))}
            }
        }
    }
    fn from_dfu(v:DfuNbt)->ProtocolResult<Self>{
        if let DfuNbt::String(v)=v{
            let s=v.to_scalar_string()?;
            if let Some(tag)=s.strip_prefix('#'){Ok(Self::Tag(Identifier::parse(tag)?))}else{Ok(Self::Direct(vec![Identifier::parse(&s)?]))}
        }else{
            let values=v.into_list()?;
            if values.len()>MAX_LIST{return Err(rich_err("holder set limit"));}
            let mut seen=BTreeSet::new();let mut ids=Vec::with_capacity(values.len());
            for v in values{let id=v.into_id()?;if !seen.insert(id.clone()){return Err(rich_err("duplicate holder"));}ids.push(id);}
            Ok(Self::Direct(ids))
        }
    }
}
fn take_named(m:&mut DfuFields,k:&str)->ProtocolResult<Option<NamedHolderSet>>{take_field(m,k).map(NamedHolderSet::from_dfu).transpose()}
fn put_named(m:&mut DfuFields,k:&str,v:Option<&NamedHolderSet>)->ProtocolResult<()>{if let Some(v)=v{put_field(m,k,v.to_dfu()?);}Ok(())}

fn snbt_quote(s:&JavaString,out:&mut String)->ProtocolResult<()>{
    let s=s.to_scalar_string()?;out.push('"');
    for c in s.chars(){
        match c{'"'|'\\'=>{out.push('\\');out.push(c);},c if c.is_control()=>return Err(rich_err("unsupported SNBT control string")),c=>out.push(c)}
    }
    out.push('"');Ok(())
}
fn snbt_encode(v:&DfuNbt,out:&mut String,d:usize,budget:&mut usize)->ProtocolResult<()>{
    rich_depth(d)?;*budget=budget.checked_sub(1).ok_or_else(||rich_err("SNBT node limit"))?;
    match v{
        DfuNbt::Byte(n)=>out.push_str(&format!("{n}b")),DfuNbt::Short(n)=>out.push_str(&format!("{n}s")),DfuNbt::Int(n)=>out.push_str(&n.to_string()),
        DfuNbt::Long(n)=>out.push_str(&format!("{n}L")),
        DfuNbt::Float(n)=>{if !n.is_finite(){return Err(rich_err("nonfinite SNBT float"));}out.push_str(&format!("{n}f"));},
        DfuNbt::Double(n)=>{if !n.is_finite(){return Err(rich_err("nonfinite SNBT double"));}out.push_str(&format!("{n}d"));},
        DfuNbt::String(v)=>snbt_quote(v,out)?,
        DfuNbt::List(values)=>{
            if values.len()>MAX_LIST{return Err(rich_err("SNBT list limit"));}
            out.push('[');for (i,v) in values.iter().enumerate(){if i!=0{out.push(',');}snbt_encode(v,out,d+1,budget)?;}out.push(']');
        }
        DfuNbt::Compound(m)=>{
            if m.len()>MAX_LIST{return Err(rich_err("SNBT compound limit"));}
            out.push('{');for (i,(k,v)) in m.iter().enumerate(){if i!=0{out.push(',');}snbt_quote(k,out)?;out.push(':');snbt_encode(v,out,d+1,budget)?;}out.push('}');
        }
        DfuNbt::ByteArray(v)=>{if v.len()>MAX_LIST{return Err(rich_err("SNBT byte array limit"));}out.push_str("[B;");for(i,n)in v.iter().enumerate(){if i!=0{out.push(',');}out.push_str(&format!("{n}b"));}out.push(']');}
        DfuNbt::IntArray(v)=>{if v.len()>MAX_LIST{return Err(rich_err("SNBT int array limit"));}out.push_str("[I;");for(i,n)in v.iter().enumerate(){if i!=0{out.push(',');}out.push_str(&n.to_string());}out.push(']');}
        DfuNbt::LongArray(v)=>{if v.len()>MAX_LIST{return Err(rich_err("SNBT long array limit"));}out.push_str("[L;");for(i,n)in v.iter().enumerate(){if i!=0{out.push(',');}out.push_str(&format!("{n}L"));}out.push(']');}
    }
    if out.len()>MAX_NBT_BYTES{return Err(rich_err("SNBT byte limit"));}
    Ok(())
}
struct SnbtParser<'a>{s:&'a str,at:usize,budget:usize}
impl<'a> SnbtParser<'a>{
    fn rest(&self)->&'a str{&self.s[self.at..]}
    fn peek(&self)->Option<char>{self.rest().chars().next()}
    fn bump(&mut self)->Option<char>{let c=self.peek()?;self.at+=c.len_utf8();Some(c)}
    fn space(&mut self){while self.peek().is_some_and(char::is_whitespace){self.bump();}}
    fn eat(&mut self,c:char)->bool{self.space();if self.peek()==Some(c){self.bump();true}else{false}}
    fn require(&mut self,c:char)->ProtocolResult<()>{if self.eat(c){Ok(())}else{Err(rich_err(format!("expected SNBT {c}")))}}
    fn quoted(&mut self)->ProtocolResult<String>{
        let quote=self.bump().ok_or_else(||rich_err("missing SNBT quote"))?;let mut s=String::new();
        loop{let c=self.bump().ok_or_else(||rich_err("unterminated SNBT string"))?;
            if c==quote{return Ok(s);}
            if c=='\\'{let e=self.bump().ok_or_else(||rich_err("SNBT escape truncated"))?;if e!=quote&&e!='\\'{return Err(rich_err("unsupported SNBT escape"));}s.push(e);}
            else{if c.is_control(){return Err(rich_err("unsupported SNBT control character"));}s.push(c);}
        }
    }
    fn bare(&mut self)->ProtocolResult<String>{
        self.space();let start=self.at;
        while self.peek().is_some_and(|c|c.is_ascii_alphanumeric()||matches!(c,'_'|'-'|'+'|'.')){self.bump();}
        if start==self.at{return Err(rich_err("unsupported SNBT token"));}
        Ok(self.s[start..self.at].to_owned())
    }
    fn string(&mut self)->ProtocolResult<String>{
        self.space();if matches!(self.peek(),Some('"'|'\'')){self.quoted()}else{self.bare()}
    }
    fn value(&mut self,d:usize)->ProtocolResult<DfuNbt>{
        rich_depth(d)?;self.budget=self.budget.checked_sub(1).ok_or_else(||rich_err("SNBT node limit"))?;
        self.space();
        match self.peek(){
            Some('{')=>{
                self.bump();let mut m=BTreeMap::new();
                if !self.eat('}'){
                    loop{
                        if m.len()>=MAX_LIST{return Err(rich_err("SNBT compound limit"));}
                        let key=JavaString::from_text(&self.string()?);self.require(':')?;let v=self.value(d+1)?;
                        if m.insert(key,v).is_some(){return Err(rich_err("duplicate SNBT key"));}
                        if self.eat('}'){break;}self.require(',')?;
                    }
                }
                Ok(DfuNbt::Compound(m))
            }
            Some('[')=>{
                self.bump();self.space();
                let saved=self.at;
                let array=match self.peek(){Some('B'|'b'|'I'|'i'|'L'|'l')=>{let k=self.bump().unwrap_or(' ');if self.eat(';'){Some(k.to_ascii_uppercase())}else{self.at=saved;None}},_=>None};
                let mut v=Vec::new();
                if !self.eat(']'){
                    loop{if v.len()>=MAX_LIST{return Err(rich_err("SNBT list limit"));}v.push(self.value(d+1)?);if self.eat(']'){break;}self.require(',')?;}
                }
                if let Some(kind)=array{
                    match kind{
                        'B'=>Ok(DfuNbt::ByteArray(v.into_iter().map(|v|if let DfuNbt::Byte(n)=v{Ok(n)}else{Err(rich_err("expected SNBT byte array value"))}).collect::<ProtocolResult<Vec<_>>>()?)),
                        'I'=>Ok(DfuNbt::IntArray(v.into_iter().map(|v|if let DfuNbt::Int(n)=v{Ok(n)}else{Err(rich_err("expected SNBT int array value"))}).collect::<ProtocolResult<Vec<_>>>()?)),
                        'L'=>Ok(DfuNbt::LongArray(v.into_iter().map(|v|if let DfuNbt::Long(n)=v{Ok(n)}else{Err(rich_err("expected SNBT long array value"))}).collect::<ProtocolResult<Vec<_>>>()?)),
                        _=>Err(rich_err("unknown SNBT array type")),
                    }
                }else{Ok(DfuNbt::List(v))}
            }
            Some('"'|'\'')=>Ok(DfuNbt::String(JavaString::from_text(&self.quoted()?))),
            Some(_)=>{
                let token=self.bare()?;
                parse_snbt_atom(&token)
            }
            None=>Err(rich_err("truncated SNBT")),
        }
    }
}
fn parse_snbt_atom(s:&str)->ProtocolResult<DfuNbt>{
    if s=="true"{return Ok(DfuNbt::Byte(1));}
    if s=="false"{return Ok(DfuNbt::Byte(0));}
    if let Ok(v)=s.parse::<i32>(){return Ok(DfuNbt::Int(v));}
    if let Some(last)=s.chars().last(){
        let base=&s[..s.len()-last.len_utf8()];
        match last.to_ascii_lowercase(){
            'b'=>{if let Ok(v)=base.parse::<i8>(){return Ok(DfuNbt::Byte(v));}},
            's'=>{if let Ok(v)=base.parse::<i16>(){return Ok(DfuNbt::Short(v));}},
            'l'=>{if let Ok(v)=base.parse::<i64>(){return Ok(DfuNbt::Long(v));}},
            'f'=>{if let Ok(v)=base.parse::<f32>(){return Ok(DfuNbt::Float(finite(v,"SNBT float")?));}},
            'd'=>{if let Ok(v)=base.parse::<f64>(){if !v.is_finite(){return Err(rich_err("nonfinite SNBT double"));}return Ok(DfuNbt::Double(v));}},
            _=>{}
        }
    }
    let double=if s.contains('.')||s.contains('e')||s.contains('E'){s.parse::<f64>().ok()}else{None};
    if let Some(v)=double{if !v.is_finite(){return Err(rich_err("nonfinite SNBT double"));}return Ok(DfuNbt::Double(v));}
    // Ordinary unquoted strings are an actual SNBT form. Reject tokens
    // beginning with number/special sign when numeric conversion failed,
    // instead of silently converting an unsupported numeric suffix to text.
    if s.starts_with(|c:char|c.is_ascii_digit()||matches!(c,'+'|'-'|'.')){return Err(rich_err("unsupported SNBT numeric syntax"));}
    Ok(DfuNbt::String(JavaString::from_text(s)))
}
fn snbt_to_dfu(s:&JavaString)->ProtocolResult<DfuNbt>{
    let s=s.to_scalar_string()?;if s.len()>MAX_NBT_BYTES{return Err(rich_err("SNBT input limit"));}
    let mut p=SnbtParser{s:&s,at:0,budget:MAX_RICH_NODES};let v=p.value(0)?;p.space();
    if p.at!=s.len(){return Err(rich_err("trailing SNBT input"));}
    Ok(v)
}
/// NbtPredicate genuinely contains a compound tag. Retains a typed tree, not
/// raw encoded bytes. Persistent flattened SNBT supports bounded canonical
/// scalar/array/list/compound forms; unsupported grammar fails closed.
#[derive(Debug,Clone,PartialEq)]
pub struct ComponentNbtPredicate{pub tag:BTreeMap<JavaString,DfuNbt>}
impl ComponentNbtPredicate{
    fn to_dfu(&self)->ProtocolResult<DfuNbt>{
        if self.tag.len()>MAX_LIST{return Err(rich_err("NBT predicate field limit"));}
        let mut budget=MAX_RICH_NODES;Ok(DfuNbt::Compound(self.tag.iter().map(|(k,v)|Ok((k.clone(),v.clone_at(1,&mut budget)?))).collect::<ProtocolResult<DfuFields>>()?))
    }
    fn from_dfu(v:DfuNbt)->ProtocolResult<Self>{Ok(Self{tag:v.into_map()?})}
    fn to_persistent(&self)->ProtocolResult<DfuNbt>{
        let mut out=String::new();let mut budget=MAX_RICH_NODES;
        snbt_encode(&self.to_dfu()?,&mut out,0,&mut budget)?;
        Ok(DfuNbt::string(&out))
    }
    fn from_persistent(v:DfuNbt)->ProtocolResult<Self>{
        if let DfuNbt::String(s)=v{Self::from_dfu(snbt_to_dfu(&s)?)}else{Self::from_dfu(v)}
    }
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.to_dfu()?.write_network(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::from_dfu(DfuNbt::read_network(r)?)}
}
/// Concrete DFU codecs for collection predicate parameters. This trait is
/// implemented by actual structured predicate types; it does not defer
/// missing node semantics to a caller-supplied decoder.
trait PredicateDfu:Sized{
    fn to_predicate(&self,depth:usize)->ProtocolResult<DfuNbt>;
    fn from_predicate(v:DfuNbt,depth:usize)->ProtocolResult<Self>;
}
#[derive(Debug,Clone,PartialEq)]
pub struct CountEntry<P>{pub test:P,pub count:IntBounds}
#[derive(Debug,Clone,PartialEq)]
pub struct CollectionPredicate<P>{pub contains:Option<Vec<P>>,pub counts:Option<Vec<CountEntry<P>>>,pub size:Option<IntBounds>}
impl<P> CollectionPredicate<P>{
    fn to_dfu(&self,depth:usize)->ProtocolResult<DfuNbt> where P:PredicateDfu{
        rich_depth(depth)?;let mut m=BTreeMap::new();
        if let Some(values)=&self.contains{
            if values.len()>MAX_LIST{return Err(rich_err("predicate collection contains limit"));}
            put_field(&mut m,"contains",DfuNbt::List(values.iter().map(|v|v.to_predicate(depth+1)).collect::<ProtocolResult<Vec<_>>>()?));
        }
        if let Some(values)=&self.counts{
            if values.len()>MAX_LIST{return Err(rich_err("predicate counts limit"));}
            let mut entries=Vec::with_capacity(values.len());
            for v in values{
                let mut e=BTreeMap::new();put_field(&mut e,"test",v.test.to_predicate(depth+1)?);put_field(&mut e,"count",v.count.to_dfu()?);entries.push(DfuNbt::Compound(e));
            }
            put_field(&mut m,"count",DfuNbt::List(entries));
        }
        if let Some(v)=self.size{put_field(&mut m,"size",v.to_dfu()?);}Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(v:DfuNbt,depth:usize)->ProtocolResult<Self> where P:PredicateDfu{
        rich_depth(depth)?;let mut m=v.into_map()?;
        let contains=take_field(&mut m,"contains").map(|v|{
            let values=v.into_list()?;if values.len()>MAX_LIST{return Err(rich_err("predicate contains limit"));}
            values.into_iter().map(|v|P::from_predicate(v,depth+1)).collect::<ProtocolResult<Vec<_>>>()
        }).transpose()?;
        let counts=take_field(&mut m,"count").map(|v|{
            let values=v.into_list()?;if values.len()>MAX_LIST{return Err(rich_err("predicate counts limit"));}
            values.into_iter().map(|v|{let mut e=v.into_map()?;let test=P::from_predicate(required_field(&mut e,"test")?,depth+1)?;let count=IntBounds::from_dfu(required_field(&mut e,"count")?)?;strict_fields(&e)?;Ok(CountEntry{test,count})}).collect::<ProtocolResult<Vec<_>>>()
        }).transpose()?;
        let size=take_field(&mut m,"size").map(IntBounds::from_dfu).transpose()?;strict_fields(&m)?;Ok(Self{contains,counts,size})
    }
}
fn put_collection<P:PredicateDfu>(m:&mut DfuFields,k:&str,v:Option<&CollectionPredicate<P>>,d:usize)->ProtocolResult<()>{if let Some(v)=v{put_field(m,k,v.to_dfu(d+1)?);}Ok(())}
fn take_collection<P:PredicateDfu>(m:&mut DfuFields,k:&str,d:usize)->ProtocolResult<Option<CollectionPredicate<P>>>{take_field(m,k).map(|v|CollectionPredicate::from_dfu(v,d+1)).transpose()}
#[derive(Debug,Clone,PartialEq)]
pub struct EnchantmentPredicate{pub enchantments:Option<NamedHolderSet>,pub levels:IntBounds}
impl PredicateDfu for EnchantmentPredicate{
    fn to_predicate(&self,_d:usize)->ProtocolResult<DfuNbt>{let mut m=BTreeMap::new();put_named(&mut m,"enchantments",self.enchantments.as_ref())?;put_bounds(&mut m,"levels",&self.levels)?;Ok(DfuNbt::Compound(m))}
    fn from_predicate(v:DfuNbt,_d:usize)->ProtocolResult<Self>{let mut m=v.into_map()?;let enchantments=take_named(&mut m,"enchantments")?;let levels=take_bounds(&mut m,"levels")?;strict_fields(&m)?;Ok(Self{enchantments,levels})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct MobEffectPredicateEntry{pub amplifier:IntBounds,pub duration:IntBounds,pub ambient:Option<bool>,pub visible:Option<bool>}
#[derive(Debug,Clone,PartialEq)]
pub struct MobEffectsPredicate{pub effects:BTreeMap<Identifier,MobEffectPredicateEntry>}
impl PredicateDfu for MobEffectsPredicate{
    fn to_predicate(&self,_d:usize)->ProtocolResult<DfuNbt>{
        let mut m=BTreeMap::new();
        for (id,v) in &self.effects{let mut e=BTreeMap::new();put_bounds(&mut e,"amplifier",&v.amplifier)?;put_bounds(&mut e,"duration",&v.duration)?;if let Some(n)=v.ambient{put_field(&mut e,"ambient",DfuNbt::Byte(i8::from(n)));}
            if let Some(n)=v.visible{put_field(&mut e,"visible",DfuNbt::Byte(i8::from(n)));}put_field(&mut m,id.as_str(),DfuNbt::Compound(e));}
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v:DfuNbt,_d:usize)->ProtocolResult<Self>{
        let mut effects=BTreeMap::new();for (id,v) in v.into_map()?{
            let id=Identifier::parse(&id.to_scalar_string()?)?;let mut m=v.into_map()?;
            let value=MobEffectPredicateEntry{amplifier:take_bounds(&mut m,"amplifier")?,duration:take_bounds(&mut m,"duration")?,ambient:dbool(&mut m,"ambient")?,visible:dbool(&mut m,"visible")?};strict_fields(&m)?;
            if effects.insert(id,value).is_some(){return Err(rich_err("duplicate mob effect predicate"));}
        }Ok(Self{effects})
    }
}
fn firework_shape_name(v:FireworkShape)->&'static str{match v{FireworkShape::SmallBall=>"small_ball",FireworkShape::LargeBall=>"large_ball",FireworkShape::Star=>"star",FireworkShape::Creeper=>"creeper",FireworkShape::Burst=>"burst"}}
fn parse_firework_shape(s:&str)->ProtocolResult<FireworkShape>{match s{"small_ball"=>Ok(FireworkShape::SmallBall),"large_ball"=>Ok(FireworkShape::LargeBall),"star"=>Ok(FireworkShape::Star),"creeper"=>Ok(FireworkShape::Creeper),"burst"=>Ok(FireworkShape::Burst),_=>Err(rich_err("unknown firework shape"))}}
#[derive(Debug,Clone,PartialEq)]
pub struct FireworkPredicate{pub shape:Option<FireworkShape>,pub twinkle:Option<bool>,pub trail:Option<bool>}
impl PredicateDfu for FireworkPredicate{
    fn to_predicate(&self,_d:usize)->ProtocolResult<DfuNbt>{let mut m=BTreeMap::new();if let Some(v)=self.shape{put_field(&mut m,"shape",DfuNbt::string(firework_shape_name(v)));}
        if let Some(v)=self.twinkle{put_field(&mut m,"has_twinkle",DfuNbt::Byte(i8::from(v)));}
        if let Some(v)=self.trail{put_field(&mut m,"has_trail",DfuNbt::Byte(i8::from(v)));}Ok(DfuNbt::Compound(m))}
    fn from_predicate(v:DfuNbt,_d:usize)->ProtocolResult<Self>{let mut m=v.into_map()?;let shape=take_field(&mut m,"shape").map(|v|parse_firework_shape(&v.into_scalar()?)).transpose()?;let twinkle=dbool(&mut m,"has_twinkle")?;let trail=dbool(&mut m,"has_trail")?;strict_fields(&m)?;Ok(Self{shape,twinkle,trail})}
}
#[derive(Debug,Clone,PartialEq)]
pub struct WritablePagePredicate(pub JavaString);
impl PredicateDfu for WritablePagePredicate{
    fn to_predicate(&self,_d:usize)->ProtocolResult<DfuNbt>{Ok(DfuNbt::String(self.0.clone()))}
    fn from_predicate(v:DfuNbt,_d:usize)->ProtocolResult<Self>{Ok(Self(v.into_string()?))}
}
#[derive(Debug,Clone,PartialEq)]
pub struct WrittenPagePredicate(pub TextComponent);
impl PredicateDfu for WrittenPagePredicate{
    fn to_predicate(&self,d:usize)->ProtocolResult<DfuNbt>{self.0.to_dfu(d+1)}
    fn from_predicate(v:DfuNbt,d:usize)->ProtocolResult<Self>{Ok(Self(TextComponent::from_dfu(v,d+1)?))}
}
fn attr_op_name(v:AttributeOperation)->&'static str{match v{AttributeOperation::AddValue=>"add_value",AttributeOperation::AddMultipliedBase=>"add_multiplied_base",AttributeOperation::AddMultipliedTotal=>"add_multiplied_total"}}
fn attr_op_parse(s:&str)->ProtocolResult<AttributeOperation>{match s{"add_value"=>Ok(AttributeOperation::AddValue),"add_multiplied_base"=>Ok(AttributeOperation::AddMultipliedBase),"add_multiplied_total"=>Ok(AttributeOperation::AddMultipliedTotal),_=>Err(rich_err("unknown attribute operation"))}}
fn slot_group_name(v:EquipmentSlotGroup)->&'static str{match v{EquipmentSlotGroup::Any=>"any",EquipmentSlotGroup::MainHand=>"mainhand",EquipmentSlotGroup::OffHand=>"offhand",EquipmentSlotGroup::Hand=>"hand",EquipmentSlotGroup::Feet=>"feet",EquipmentSlotGroup::Legs=>"legs",EquipmentSlotGroup::Chest=>"chest",EquipmentSlotGroup::Head=>"head",EquipmentSlotGroup::Armor=>"armor",EquipmentSlotGroup::Body=>"body",EquipmentSlotGroup::Saddle=>"saddle"}}
fn slot_group_parse(s:&str)->ProtocolResult<EquipmentSlotGroup>{match s{"any"=>Ok(EquipmentSlotGroup::Any),"mainhand"=>Ok(EquipmentSlotGroup::MainHand),"offhand"=>Ok(EquipmentSlotGroup::OffHand),"hand"=>Ok(EquipmentSlotGroup::Hand),"feet"=>Ok(EquipmentSlotGroup::Feet),"legs"=>Ok(EquipmentSlotGroup::Legs),"chest"=>Ok(EquipmentSlotGroup::Chest),"head"=>Ok(EquipmentSlotGroup::Head),"armor"=>Ok(EquipmentSlotGroup::Armor),"body"=>Ok(EquipmentSlotGroup::Body),"saddle"=>Ok(EquipmentSlotGroup::Saddle),_=>Err(rich_err("unknown slot group"))}}
#[derive(Debug,Clone,PartialEq)]
pub struct AttributeEntryPredicate{pub attribute:Option<NamedHolderSet>,pub id:Option<Identifier>,pub amount:DoubleBounds,pub operation:Option<AttributeOperation>,pub slot:Option<EquipmentSlotGroup>}
impl PredicateDfu for AttributeEntryPredicate{
    fn to_predicate(&self,_d:usize)->ProtocolResult<DfuNbt>{
        let mut m=BTreeMap::new();put_named(&mut m,"attribute",self.attribute.as_ref())?;
        if let Some(v)=&self.id{put_field(&mut m,"id",DfuNbt::string(v.as_str()));}
        if self.amount!=DoubleBounds::default(){put_field(&mut m,"amount",self.amount.to_dfu()?);}
        if let Some(v)=self.operation{put_field(&mut m,"operation",DfuNbt::string(attr_op_name(v)));}
        if let Some(v)=self.slot{put_field(&mut m,"slot",DfuNbt::string(slot_group_name(v)));}Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v:DfuNbt,_d:usize)->ProtocolResult<Self>{
        let mut m=v.into_map()?;let result=Self{attribute:take_named(&mut m,"attribute")?,id:take_field(&mut m,"id").map(DfuNbt::into_id).transpose()?,
            amount:take_field(&mut m,"amount").map(DoubleBounds::from_dfu).transpose()?.unwrap_or_default(),
            operation:take_field(&mut m,"operation").map(|v|attr_op_parse(&v.into_scalar()?)).transpose()?,
            slot:take_field(&mut m,"slot").map(|v|slot_group_parse(&v.into_scalar()?)).transpose()?};
        strict_fields(&m)?;Ok(result)
    }
}
/// Actual 15 data_component_predicate_type registrations plus AnyValue presence
/// predicates on all 122 data_component_type registrations (`DataComponentPredicate.Type`:
/// `Either<DataComponentPredicate.Type, DataComponentType>`). Registry names
/// remain resource names, not substituted numeric IDs or opaque compound payloads.
#[derive(Debug,Clone,PartialEq)]
pub enum ComponentPredicate{
    Damage{durability:IntBounds,damage:IntBounds},
    Enchantments(Vec<EnchantmentPredicate>),StoredEnchantments(Vec<EnchantmentPredicate>),
    PotionContents{potions:Option<NamedHolderSet>,effects:Option<CollectionPredicate<MobEffectsPredicate>>},
    CustomData(ComponentNbtPredicate),
    Container{items:Option<CollectionPredicate<ItemPredicate>>},
    BundleContents{items:Option<CollectionPredicate<ItemPredicate>>},
    FireworkExplosion(FireworkPredicate),
    Fireworks{explosions:Option<CollectionPredicate<FireworkPredicate>>,flight_duration:IntBounds},
    WritableBookContent{pages:Option<CollectionPredicate<WritablePagePredicate>>},
    WrittenBookContent{pages:Option<CollectionPredicate<WrittenPagePredicate>>,author:Option<JavaString>,title:Option<JavaString>,generation:IntBounds,resolved:Option<bool>},
    AttributeModifiers{modifiers:Option<CollectionPredicate<AttributeEntryPredicate>>},
    Trim{material:Option<NamedHolderSet>,pattern:Option<NamedHolderSet>},
    JukeboxPlayable{song:Option<NamedHolderSet>},VillagerVariant(NamedHolderSet),
    AnyValue(i32),
}
impl ComponentPredicate{
    pub fn id(&self)->i32{match self{
        Self::Damage{..}=>0,Self::Enchantments(_)=>1,Self::StoredEnchantments(_)=>2,Self::PotionContents{..}=>3,Self::CustomData(_)=>4,
        Self::Container{..}=>5,Self::BundleContents{..}=>6,Self::FireworkExplosion(_)=>7,Self::Fireworks{..}=>8,Self::WritableBookContent{..}=>9,
        Self::WrittenBookContent{..}=>10,Self::AttributeModifiers{..}=>11,Self::Trim{..}=>12,Self::JukeboxPlayable{..}=>13,Self::VillagerVariant(_)=>14,
        Self::AnyValue(id)=>*id,
    }}
    pub fn is_any_value(&self)->bool{matches!(self,Self::AnyValue(_))}
    fn dedup_key(&self)->ProtocolResult<(bool,i32)>{
        match self{
            Self::AnyValue(id)=>{
                if !(0..=121).contains(id){return Err(invalid("data component type",*id));}
                Ok((true,*id))
            }
            _=>Ok((false,self.id())),
        }
    }
    fn name(&self)->ProtocolResult<&'static str>{
        match self{
            Self::AnyValue(id)=>DATA_COMPONENT_TYPE_NAMES.get(*id as usize).copied().ok_or_else(||invalid("data component type",*id)),
            _=>Ok(PREDICATE_NAMES[self.id() as usize]),
        }
    }
    fn to_dfu(&self,d:usize)->ProtocolResult<DfuNbt>{
        rich_depth(d)?;let mut m=BTreeMap::new();
        match self{
            Self::Damage{durability,damage}=>{put_bounds(&mut m,"durability",durability)?;put_bounds(&mut m,"damage",damage)?;}
            Self::Enchantments(v)|Self::StoredEnchantments(v)=>{if v.len()>MAX_LIST{return Err(rich_err("enchantment predicate limit"));}return Ok(DfuNbt::List(v.iter().map(|x|x.to_predicate(d+1)).collect::<ProtocolResult<Vec<_>>>()?));}
            Self::PotionContents{potions,effects}=>{put_named(&mut m,"potions",potions.as_ref())?;put_collection(&mut m,"effects",effects.as_ref(),d)?;}
            Self::CustomData(v)=>return v.to_persistent(),
            Self::Container{items}|Self::BundleContents{items}=>put_collection(&mut m,"items",items.as_ref(),d)?,
            Self::FireworkExplosion(v)=>return v.to_predicate(d+1),
            Self::Fireworks{explosions,flight_duration}=>{put_collection(&mut m,"explosions",explosions.as_ref(),d)?;put_bounds(&mut m,"flight_duration",flight_duration)?;}
            Self::WritableBookContent{pages}=>put_collection(&mut m,"pages",pages.as_ref(),d)?,
            Self::WrittenBookContent{pages,author,title,generation,resolved}=>{
                put_collection(&mut m,"pages",pages.as_ref(),d)?;if let Some(v)=author{put_field(&mut m,"author",DfuNbt::String(v.clone()));}
                if let Some(v)=title{put_field(&mut m,"title",DfuNbt::String(v.clone()));}put_bounds(&mut m,"generation",generation)?;
                if let Some(v)=resolved{put_field(&mut m,"resolved",DfuNbt::Byte(i8::from(*v)));}
            }
            Self::AttributeModifiers{modifiers}=>put_collection(&mut m,"modifiers",modifiers.as_ref(),d)?,
            Self::Trim{material,pattern}=>{put_named(&mut m,"material",material.as_ref())?;put_named(&mut m,"pattern",pattern.as_ref())?;}
            Self::JukeboxPlayable{song}=>put_named(&mut m,"song",song.as_ref())?,
            Self::VillagerVariant(v)=>return v.to_dfu(),
            Self::AnyValue(id)=>{if !(0..=121).contains(id){return Err(invalid("data component type",*id));}}
        };Ok(DfuNbt::Compound(m))
    }
    fn from_dfu(id:i32,v:DfuNbt,d:usize)->ProtocolResult<Self>{
        rich_depth(d)?;
        if id==1||id==2{
            let values=v.into_list()?;if values.len()>MAX_LIST{return Err(rich_err("enchantment predicate limit"));}
            let values=values.into_iter().map(|v|EnchantmentPredicate::from_predicate(v,d+1)).collect::<ProtocolResult<Vec<_>>>()?;
            return Ok(if id==1{Self::Enchantments(values)}else{Self::StoredEnchantments(values)});
        }
        if id==4{return Ok(Self::CustomData(ComponentNbtPredicate::from_persistent(v)?));}
        if id==7{return Ok(Self::FireworkExplosion(FireworkPredicate::from_predicate(v,d+1)?));}
        if id==14{return Ok(Self::VillagerVariant(NamedHolderSet::from_dfu(v)?));}
        let mut m=v.into_map()?;
        let out=match id{
            0=>Self::Damage{durability:take_bounds(&mut m,"durability")?,damage:take_bounds(&mut m,"damage")?},
            3=>Self::PotionContents{potions:take_named(&mut m,"potions")?,effects:take_collection(&mut m,"effects",d)?},
            5=>Self::Container{items:take_collection(&mut m,"items",d)?},6=>Self::BundleContents{items:take_collection(&mut m,"items",d)?},
            8=>Self::Fireworks{explosions:take_collection(&mut m,"explosions",d)?,flight_duration:take_bounds(&mut m,"flight_duration")?},
            9=>Self::WritableBookContent{pages:take_collection(&mut m,"pages",d)?},
            10=>Self::WrittenBookContent{pages:take_collection(&mut m,"pages",d)?,author:take_field(&mut m,"author").map(DfuNbt::into_string).transpose()?,title:take_field(&mut m,"title").map(DfuNbt::into_string).transpose()?,generation:take_bounds(&mut m,"generation")?,resolved:dbool(&mut m,"resolved")?},
            11=>Self::AttributeModifiers{modifiers:take_collection(&mut m,"modifiers",d)?},
            12=>Self::Trim{material:take_named(&mut m,"material")?,pattern:take_named(&mut m,"pattern")?},
            13=>Self::JukeboxPlayable{song:take_named(&mut m,"song")?},
            n=>return Err(invalid("data component predicate type",n)),
        };strict_fields(&m)?;Ok(out)
    }
    fn from_any_value_dfu(id:i32,v:DfuNbt,d:usize)->ProtocolResult<Self>{
        rich_depth(d)?;
        if !(0..=121).contains(&id){return Err(invalid("data component type",id));}
        let m=v.into_map()?;strict_fields(&m)?;Ok(Self::AnyValue(id))
    }
    fn write_at(&self,out:&mut BytesMut,d:usize)->ProtocolResult<()>{
        match self{
            Self::AnyValue(id)=>{
                if !(0..=121).contains(id){return Err(invalid("data component type",*id));}
                out.put_u8(0);write_varint(*id,out);DfuNbt::Compound(BTreeMap::new()).write_network(out)
            }
            _=>{out.put_u8(1);write_varint(self.id(),out);self.to_dfu(d+1)?.write_network(out)}
        }
    }
    fn read_at(r:&mut PacketReader<'_>,d:usize)->ProtocolResult<Self>{
        if r.read_bool()?{
            let id=r.read_varint()?;if !(0..=14).contains(&id){return Err(invalid("data component predicate type",id));}
            Self::from_dfu(id,DfuNbt::read_network(r)?,d+1)
        }else{
            let id=r.read_varint()?;if !(0..=121).contains(&id){return Err(invalid("data component type",id));}
            Self::from_any_value_dfu(id,DfuNbt::read_network(r)?,d+1)
        }
    }
}
fn unique_predicate_keys(predicates:&[ComponentPredicate],field:&'static str)->ProtocolResult<()>{
    let mut seen=BTreeSet::new();
    for p in predicates{
        let key=p.dedup_key()?;
        if !seen.insert(key){return Err(invalid(field,key.1));}
    }
    Ok(())
}
const PREDICATE_NAMES:[&str;15]=["minecraft:damage","minecraft:enchantments","minecraft:stored_enchantments","minecraft:potion_contents","minecraft:custom_data","minecraft:container","minecraft:bundle_contents","minecraft:firework_explosion","minecraft:fireworks","minecraft:writable_book_content","minecraft:written_book_content","minecraft:attribute_modifiers","minecraft:trim","minecraft:jukebox_playable","minecraft:villager/variant"];
const DATA_COMPONENT_TYPE_NAMES:[&str;122]=[
    "minecraft:custom_data","minecraft:max_stack_size","minecraft:max_damage","minecraft:damage","minecraft:unbreakable",
    "minecraft:use_effects","minecraft:custom_name","minecraft:minimum_attack_charge","minecraft:damage_type","minecraft:item_name",
    "minecraft:item_model","minecraft:lore","minecraft:rarity","minecraft:enchantments","minecraft:can_place_on",
    "minecraft:can_break","minecraft:attribute_modifiers","minecraft:custom_model_data","minecraft:tooltip_display","minecraft:repair_cost",
    "minecraft:creative_slot_lock","minecraft:enchantment_glint_override","minecraft:intangible_projectile","minecraft:food","minecraft:consumable",
    "minecraft:use_remainder","minecraft:use_cooldown","minecraft:damage_resistant","minecraft:tool","minecraft:weapon",
    "minecraft:attack_range","minecraft:enchantable","minecraft:equippable","minecraft:repairable","minecraft:glider",
    "minecraft:tooltip_style","minecraft:death_protection","minecraft:blocks_attacks","minecraft:piercing_weapon","minecraft:kinetic_weapon",
    "minecraft:attack_animation","minecraft:interact_animation","minecraft:additional_trade_cost","minecraft:block_transformer","minecraft:villager_food",
    "minecraft:stored_enchantments","minecraft:dye","minecraft:dyed_color","minecraft:map_id","minecraft:map_decorations",
    "minecraft:map_post_processing","minecraft:charged_projectiles","minecraft:bundle_contents","minecraft:potion_contents","minecraft:potion_duration_scale",
    "minecraft:suspicious_stew_effects","minecraft:writable_book_content","minecraft:written_book_content","minecraft:trim","minecraft:debug_stick_state",
    "minecraft:entity_data","minecraft:bucket_entity_data","minecraft:block_entity_data","minecraft:instrument","minecraft:provides_trim_material",
    "minecraft:ominous_bottle_amplifier","minecraft:jukebox_playable","minecraft:provides_banner_patterns","minecraft:recipes","minecraft:lodestone_tracker",
    "minecraft:firework_explosion","minecraft:fireworks","minecraft:profile","minecraft:note_block_sound","minecraft:banner_patterns",
    "minecraft:base_color","minecraft:pot_decorations","minecraft:container","minecraft:block_state","minecraft:bees",
    "minecraft:sulfur_cube_content","minecraft:lock","minecraft:container_loot","minecraft:break_sound","minecraft:compostable",
    "minecraft:cooking_fuel","minecraft:brewing_fuel","minecraft:mob_visibility","minecraft:villager/variant","minecraft:wolf/variant",
    "minecraft:wolf/sound_variant","minecraft:wolf/collar","minecraft:fox/variant","minecraft:salmon/size","minecraft:parrot/variant",
    "minecraft:tropical_fish/pattern","minecraft:tropical_fish/base_color","minecraft:tropical_fish/pattern_color","minecraft:mooshroom/variant","minecraft:rabbit/variant",
    "minecraft:pig/variant","minecraft:pig/sound_variant","minecraft:cow/variant","minecraft:cow/sound_variant","minecraft:chicken/variant",
    "minecraft:chicken/sound_variant","minecraft:zombie_nautilus/variant","minecraft:frog/variant","minecraft:horse/variant","minecraft:painting/variant",
    "minecraft:llama/variant","minecraft:axolotl/variant","minecraft:cat/variant","minecraft:cat/sound_variant","minecraft:cat/collar",
    "minecraft:sheep/color","minecraft:shulker/color","minecraft:provides_pottery_pattern","minecraft:sign_text_front","minecraft:sign_text_back",
    "minecraft:waxed","minecraft:cushion/color",
];
#[derive(Debug,Clone,PartialEq,Default)]
pub struct DataComponentMatchers{pub exact:DataComponentExactPredicate,pub partial:Vec<ComponentPredicate>}
impl DataComponentMatchers{
    fn write_at(&self,out:&mut BytesMut,d:usize)->ProtocolResult<()>{
        check_component_depth(d)?;unique_ids(self.exact.components.iter().map(DataComponent::id),"exact predicate components")?;
        put_vec(out,&self.exact.components,MAX_PATCH,|w,v|{write_varint(v.id(),w);v.write_payload_at(w,d+1)})?;
        unique_predicate_keys(&self.partial,"partial predicate IDs")?;
        put_vec(out,&self.partial,64,|w,v|v.write_at(w,d+1))
    }
    fn read_at(r:&mut PacketReader<'_>,d:usize)->ProtocolResult<Self>{
        check_component_depth(d)?;
        let components=read_vec(r,MAX_PATCH,|r|{let id=read_nonnegative(r,"exact predicate component ID")?;DataComponent::read_payload_at(id,r,d+1)})?;
        unique_ids(components.iter().map(DataComponent::id),"exact predicate components")?;
        let partial=read_vec(r,64,|r|ComponentPredicate::read_at(r,d+1))?;
        unique_predicate_keys(&partial,"partial predicate IDs")?;
        Ok(Self{exact:DataComponentExactPredicate{components},partial})
    }
}
/// Persistent ItemPredicate has semantic data-matchers, not a binary DCP
/// shoved into a compound. Exact persistent value subset uses
/// PersistentComponentValue, disallowing tombstones in exact predicates.
#[derive(Debug,Clone,PartialEq,Default)]
pub struct ItemPredicate{pub items:Option<NamedHolderSet>,pub count:IntBounds,pub components:Vec<PersistentComponentValue>,pub predicates:Vec<ComponentPredicate>}
impl PredicateDfu for ItemPredicate{
    fn to_predicate(&self,d:usize)->ProtocolResult<DfuNbt>{
        rich_depth(d)?;let mut m=BTreeMap::new();put_named(&mut m,"items",self.items.as_ref())?;put_bounds(&mut m,"count",&self.count)?;
        if !self.components.is_empty(){
            put_field(&mut m,"components",PersistentComponentPatch::fields_to_dfu(&self.components,&[],d+1)?);
        }
        if !self.predicates.is_empty(){
            unique_predicate_keys(&self.predicates,"persistent predicate IDs")?;
            let mut pm=BTreeMap::new();let mut seen_names=BTreeSet::new();
            for p in &self.predicates{
                let name=p.name()?;
                if !seen_names.insert(name){return Err(rich_err("duplicate persistent predicate name"));}
                put_field(&mut pm,name,p.to_dfu(d+1)?);
            }
            put_field(&mut m,"predicates",DfuNbt::Compound(pm));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v:DfuNbt,d:usize)->ProtocolResult<Self>{
        rich_depth(d)?;let mut m=v.into_map()?;
        let items=take_named(&mut m,"items")?;let count=take_bounds(&mut m,"count")?;
        let components=if let Some(v)=take_field(&mut m,"components"){
            let patch=PersistentComponentPatch::from_dfu(v,d+1)?;
            if !patch.removed.is_empty(){return Err(rich_err("removal in exact item predicate"));}patch.values
        }else{Vec::new()};
        let mut predicates=Vec::new();
        if let Some(v)=take_field(&mut m,"predicates"){
            let fields=v.into_map()?;
            for (key,v) in fields{
                let key=Identifier::parse(&key.to_scalar_string()?)?;
                if let Some(id)=PREDICATE_NAMES.iter().position(|&name|name==key.as_str()){
                    predicates.push(ComponentPredicate::from_dfu(id as i32,v,d+1)?);
                }else if let Some(id)=DATA_COMPONENT_TYPE_NAMES.iter().position(|&name|name==key.as_str()){
                    predicates.push(ComponentPredicate::from_any_value_dfu(id as i32,v,d+1)?);
                }else{
                    return Err(rich_err("unknown persistent component predicate"));
                }
            }
            unique_predicate_keys(&predicates,"persistent predicate IDs")?;
        }
        strict_fields(&m)?;Ok(Self{items,count,components,predicates})
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct LockCode(pub ItemPredicate);
impl LockCode{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.0.to_predicate(0)?.write_network(out)}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Ok(Self(ItemPredicate::from_predicate(DfuNbt::read_network(r)?,0)?))}
}
/// StatePropertiesPredicate.PropertyMatcher: string name and Either
/// (true exact string, false optional minimum + maximum strings).
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum PropertyValueMatcher{Exact(String),Range{min:Option<String>,max:Option<String>}}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PropertyMatcher{pub name:String,pub value:PropertyValueMatcher}
impl PropertyMatcher{
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        put_string(out,&self.name,DEFAULT_MAX_STRING_CHARS)?;
        match &self.value{
            PropertyValueMatcher::Exact(v)=>{out.put_u8(1);put_string(out,v,DEFAULT_MAX_STRING_CHARS)}
            PropertyValueMatcher::Range{min,max}=>{out.put_u8(0);put_opt(out,min.as_ref(),|w,v|put_string(w,v,DEFAULT_MAX_STRING_CHARS))?;put_opt(out,max.as_ref(),|w,v|put_string(w,v,DEFAULT_MAX_STRING_CHARS))}
        }
    }
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let name=r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let value=if r.read_bool()?{PropertyValueMatcher::Exact(r.read_string(DEFAULT_MAX_STRING_CHARS)?)}else{PropertyValueMatcher::Range{min:r.read_option(|r|r.read_string(DEFAULT_MAX_STRING_CHARS))?,max:r.read_option(|r|r.read_string(DEFAULT_MAX_STRING_CHARS))?}};
        Ok(Self{name,value})
    }
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct StatePropertiesPredicate{pub properties:Vec<PropertyMatcher>}
impl StatePropertiesPredicate{
    fn validate(&self)->ProtocolResult<()>{
        let mut seen=BTreeSet::new();for v in &self.properties{if v.name.is_empty()||!seen.insert(v.name.as_str()){return Err(rich_err("empty/duplicate state property"));}}Ok(())
    }
    fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.validate()?;put_vec(out,&self.properties,MAX_LIST,|w,v|v.write(w))}
    fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{let v=Self{properties:read_vec(r,MAX_LIST,PropertyMatcher::read)?};v.validate()?;Ok(v)}
}
#[derive(Debug,Clone,PartialEq)]
pub struct BlockPredicate{pub blocks:Option<HolderSet>,pub state:Option<StatePropertiesPredicate>,pub nbt:Option<ComponentNbtPredicate>,pub components:DataComponentMatchers}
impl BlockPredicate{
    fn write_at(&self,out:&mut BytesMut,d:usize)->ProtocolResult<()>{
        check_component_depth(d)?;
        put_opt(out,self.blocks.as_ref(),|w,v|v.write(w))?;put_opt(out,self.state.as_ref(),|w,v|v.write(w))?;
        put_opt(out,self.nbt.as_ref(),|w,v|v.write(w))?;self.components.write_at(out,d+1)
    }
    fn read_at(r:&mut PacketReader<'_>,d:usize)->ProtocolResult<Self>{
        check_component_depth(d)?;Ok(Self{blocks:r.read_option(HolderSet::read)?,state:r.read_option(StatePropertiesPredicate::read)?,nbt:r.read_option(ComponentNbtPredicate::read)?,components:DataComponentMatchers::read_at(r,d+1)?})
    }
}
#[derive(Debug,Clone,PartialEq)]
pub struct AdventureModePredicate{pub predicates:Vec<BlockPredicate>}
impl AdventureModePredicate{
    fn write_at(&self,out:&mut BytesMut,d:usize)->ProtocolResult<()>{check_component_depth(d)?;put_vec(out,&self.predicates,MAX_LIST,|w,v|v.write_at(w,d+1))}
    fn read_at(r:&mut PacketReader<'_>,d:usize)->ProtocolResult<Self>{check_component_depth(d)?;Ok(Self{predicates:read_vec(r,MAX_LIST,|r|BlockPredicate::read_at(r,d+1))?})}
}
/// Concrete MC 26.3 item component payloads. Unknown unframed IDs remain fatal.
#[derive(Debug, Clone, PartialEq)]
pub enum DataComponent {
    CustomData(NetworkNbt),
    MaxStackSize(i32),
    CustomName(NetworkNbt),
    ItemName(NetworkNbt),
    ItemModel(Identifier),
    Lore(Vec<NetworkNbt>),
    Enchantments(Vec<(i32, i32)>),
    Unbreakable,
    CustomModelData(CustomModelData),
    TooltipDisplay(TooltipDisplay),
    EnchantmentGlintOverride(bool),
    Tool(Tool),
    Equippable(Equippable),
    DyedColor(i32),
    Profile(ResolvableProfile),
    MaxDamage(i32),
    Damage(i32),
    UseEffects(UseEffects),
    MinimumAttackCharge(f32),
    DamageType(DamageTypeRef),
    Rarity(ItemRarity),
    RepairCost(i32),
    CreativeSlotLock,
    Food(FoodProperties),
    UseRemainder(Box<ItemStackTemplate>),
    UseCooldown(UseCooldown),
    DamageResistant(HolderSet),
    Weapon(Weapon),
    AttackRange(AttackRange),
    Enchantable(i32),
    Repairable(HolderSet),
    Glider,
    TooltipStyle(Identifier),
    BlocksAttacks(BlocksAttacks),
    PiercingWeapon(PiercingWeapon),
    KineticWeapon(KineticWeapon),
    AttackAnimation(SwingAnimation),
    InteractAnimation(SwingAnimation),
    AdditionalTradeCost(i32),
    VillagerFood(i32),
    StoredEnchantments(Vec<(i32,i32)>),
    Dye(DyeColor),
    MapId(i32),
    MapPostProcessing(MapPostProcessing),
    ChargedProjectiles(Vec<ItemStackTemplate>),
    BundleContents(Vec<ItemStackTemplate>),
    PotionContents(PotionContents),
    PotionDurationScale(f32),
    SuspiciousStewEffects(Vec<StewEffect>),
    WritableBookContent(Vec<FilterableString>),
    EntityData(EntityData),
    BucketEntityData(NetworkNbt),
    BlockEntityData(BlockEntityData),
    OminousBottleAmplifier(u8),
    ProvidesBannerPatterns(HolderSet),
    LodestoneTracker(LodestoneTracker),
    FireworkExplosion(FireworkExplosion),
    Fireworks(Fireworks),
    NoteBlockSound(Identifier),
    BannerPatterns(Vec<BannerPatternLayer>),
    BaseColor(DyeColor),
    PotDecorations(PotDecorations),
    Container(Vec<Option<ItemStackTemplate>>),
    BlockState(BTreeMap<String,String>),
    SulfurCubeContent(Box<ItemStackTemplate>),
    BreakSound(SoundHolder),
    MobVisibility(MobVisibility),
    VillagerVariant(VillagerTypeRef),
    WolfVariant(WolfVariantRef),
    WolfSoundVariant(WolfSoundVariantRef),
    WolfCollar(DyeColor),
    FoxVariant(FoxVariant),
    SalmonSize(SalmonSize),
    ParrotVariant(ParrotVariant),
    TropicalFishPattern(TropicalFishPattern),
    TropicalFishBaseColor(DyeColor),
    TropicalFishPatternColor(DyeColor),
    MooshroomVariant(MooshroomVariant),
    RabbitVariant(RabbitVariant),
    PigVariant(PigVariantRef),
    PigSoundVariant(PigSoundVariantRef),
    CowVariant(CowVariantRef),
    CowSoundVariant(CowSoundVariantRef),
    ChickenVariant(ChickenVariantRef),
    ChickenSoundVariant(ChickenSoundVariantRef),
    ZombieNautilusVariant(ZombieNautilusVariantRef),
    FrogVariant(FrogVariantRef),
    HorseVariant(HorseVariant),
    LlamaVariant(LlamaVariant),
    AxolotlVariant(AxolotlVariant),
    CatVariant(CatVariantRef),
    CatSoundVariant(CatSoundVariantRef),
    CatCollar(DyeColor),
    SheepColor(DyeColor),
    ShulkerColor(DyeColor),
    ProvidesPotteryPattern(PotteryPatternRef),
    Waxed,
    CushionColor(DyeColor),
    IntangibleProjectile,
    Consumable(Consumable),
    DeathProtection(Vec<ConsumeEffect>),
    Recipes(Vec<Identifier>),
    Bees(Vec<BeeOccupant>),
    ContainerLoot(SeededContainerLoot),
    Compostable(ResolvableInt),
    CookingFuel(CookingFuel),
    BrewingFuel(BrewingFuel),
    BlockTransformer(BlockTransformerRef),
    DebugStickState(DebugStickState),
    MapDecorations(MapDecorations),
    AttributeModifiers(Vec<AttributeModifierEntry>),
    WrittenBookContent(WrittenBookContent),
    Trim(ArmorTrim),
    Instrument(RegistryHolder<Instrument>),
    ProvidesTrimMaterial(RegistryHolder<TrimMaterial>),
    JukeboxPlayable(RegistryHolder<JukeboxSong>),
    PaintingVariant(RegistryHolder<PaintingVariant>),
    SignTextFront(SignText),
    SignTextBack(SignText),
    CanPlaceOn(AdventureModePredicate),
    CanBreak(AdventureModePredicate),
    Lock(LockCode),
}

impl DataComponent {
    pub fn id(&self) -> i32 {
        use component_ids::*;
        match self {
            Self::IntangibleProjectile => INTANGIBLE_PROJECTILE,
            Self::Consumable(_) => CONSUMABLE,
            Self::DeathProtection(_) => DEATH_PROTECTION,
            Self::Recipes(_) => RECIPES,
            Self::Bees(_) => BEES,
            Self::ContainerLoot(_) => CONTAINER_LOOT,
            Self::Compostable(_) => COMPOSTABLE,
            Self::CookingFuel(_) => COOKING_FUEL,
            Self::BrewingFuel(_) => BREWING_FUEL,
            Self::BlockTransformer(_) => BLOCK_TRANSFORMER,
            Self::DebugStickState(_) => DEBUG_STICK_STATE,
            Self::MapDecorations(_) => MAP_DECORATIONS,
            Self::AttributeModifiers(_) => ATTRIBUTE_MODIFIERS,
            Self::WrittenBookContent(_) => WRITTEN_BOOK_CONTENT,
            Self::Trim(_) => TRIM,
            Self::Instrument(_) => INSTRUMENT,
            Self::ProvidesTrimMaterial(_) => PROVIDES_TRIM_MATERIAL,
            Self::JukeboxPlayable(_) => JUKEBOX_PLAYABLE,
            Self::PaintingVariant(_) => PAINTING_VARIANT,
            Self::SignTextFront(_) => SIGN_TEXT_FRONT,
            Self::SignTextBack(_) => SIGN_TEXT_BACK,
            Self::CanPlaceOn(_) => CAN_PLACE_ON,
            Self::CanBreak(_) => CAN_BREAK,
            Self::Lock(_) => LOCK,
            Self::CustomData(_) => CUSTOM_DATA,
            Self::MaxStackSize(_) => MAX_STACK_SIZE,
            Self::CustomName(_) => CUSTOM_NAME,
            Self::ItemName(_) => ITEM_NAME,
            Self::ItemModel(_) => ITEM_MODEL,
            Self::Lore(_) => LORE,
            Self::Enchantments(_) => ENCHANTMENTS,
            Self::Unbreakable => UNBREAKABLE,
            Self::CustomModelData(_) => CUSTOM_MODEL_DATA,
            Self::TooltipDisplay(_) => TOOLTIP_DISPLAY,
            Self::EnchantmentGlintOverride(_) => ENCHANTMENT_GLINT_OVERRIDE,
            Self::Tool(_) => TOOL,
            Self::Equippable(_) => EQUIPPABLE,
            Self::DyedColor(_) => DYED_COLOR,
            Self::Profile(_) => PROFILE,
            Self::MaxDamage(_) => MAX_DAMAGE,
            Self::Damage(_) => DAMAGE,
            Self::UseEffects(_) => USE_EFFECTS,
            Self::MinimumAttackCharge(_) => MINIMUM_ATTACK_CHARGE,
            Self::DamageType(_) => DAMAGE_TYPE,
            Self::Rarity(_) => RARITY,
            Self::RepairCost(_) => REPAIR_COST,
            Self::CreativeSlotLock => CREATIVE_SLOT_LOCK,
            Self::Food(_) => FOOD,
            Self::UseRemainder(_) => USE_REMAINDER,
            Self::UseCooldown(_) => USE_COOLDOWN,
            Self::DamageResistant(_) => DAMAGE_RESISTANT,
            Self::Weapon(_) => WEAPON,
            Self::AttackRange(_) => ATTACK_RANGE,
            Self::Enchantable(_) => ENCHANTABLE,
            Self::Repairable(_) => REPAIRABLE,
            Self::Glider => GLIDER,
            Self::TooltipStyle(_) => TOOLTIP_STYLE,
            Self::BlocksAttacks(_) => BLOCKS_ATTACKS,
            Self::PiercingWeapon(_) => PIERCING_WEAPON,
            Self::KineticWeapon(_) => KINETIC_WEAPON,
            Self::AttackAnimation(_) => ATTACK_ANIMATION,
            Self::InteractAnimation(_) => INTERACT_ANIMATION,
            Self::AdditionalTradeCost(_) => ADDITIONAL_TRADE_COST,
            Self::VillagerFood(_) => VILLAGER_FOOD,
            Self::StoredEnchantments(_) => STORED_ENCHANTMENTS,
            Self::Dye(_) => DYE,
            Self::MapId(_) => MAP_ID,
            Self::MapPostProcessing(_) => MAP_POST_PROCESSING,
            Self::ChargedProjectiles(_) => CHARGED_PROJECTILES,
            Self::BundleContents(_) => BUNDLE_CONTENTS,
            Self::PotionContents(_) => POTION_CONTENTS,
            Self::PotionDurationScale(_) => POTION_DURATION_SCALE,
            Self::SuspiciousStewEffects(_) => SUSPICIOUS_STEW_EFFECTS,
            Self::WritableBookContent(_) => WRITABLE_BOOK_CONTENT,
            Self::EntityData(_) => ENTITY_DATA,
            Self::BucketEntityData(_) => BUCKET_ENTITY_DATA,
            Self::BlockEntityData(_) => BLOCK_ENTITY_DATA,
            Self::OminousBottleAmplifier(_) => OMINOUS_BOTTLE_AMPLIFIER,
            Self::ProvidesBannerPatterns(_) => PROVIDES_BANNER_PATTERNS,
            Self::LodestoneTracker(_) => LODESTONE_TRACKER,
            Self::FireworkExplosion(_) => FIREWORK_EXPLOSION,
            Self::Fireworks(_) => FIREWORKS,
            Self::NoteBlockSound(_) => NOTE_BLOCK_SOUND,
            Self::BannerPatterns(_) => BANNER_PATTERNS,
            Self::BaseColor(_) => BASE_COLOR,
            Self::PotDecorations(_) => POT_DECORATIONS,
            Self::Container(_) => CONTAINER,
            Self::BlockState(_) => BLOCK_STATE,
            Self::SulfurCubeContent(_) => SULFUR_CUBE_CONTENT,
            Self::BreakSound(_) => BREAK_SOUND,
            Self::MobVisibility(_) => MOB_VISIBILITY,
            Self::VillagerVariant(_) => VILLAGER_VARIANT,
            Self::WolfVariant(_) => WOLF_VARIANT,
            Self::WolfSoundVariant(_) => WOLF_SOUND_VARIANT,
            Self::WolfCollar(_) => WOLF_COLLAR,
            Self::FoxVariant(_) => FOX_VARIANT,
            Self::SalmonSize(_) => SALMON_SIZE,
            Self::ParrotVariant(_) => PARROT_VARIANT,
            Self::TropicalFishPattern(_) => TROPICAL_FISH_PATTERN,
            Self::TropicalFishBaseColor(_) => TROPICAL_FISH_BASE_COLOR,
            Self::TropicalFishPatternColor(_) => TROPICAL_FISH_PATTERN_COLOR,
            Self::MooshroomVariant(_) => MOOSHROOM_VARIANT,
            Self::RabbitVariant(_) => RABBIT_VARIANT,
            Self::PigVariant(_) => PIG_VARIANT,
            Self::PigSoundVariant(_) => PIG_SOUND_VARIANT,
            Self::CowVariant(_) => COW_VARIANT,
            Self::CowSoundVariant(_) => COW_SOUND_VARIANT,
            Self::ChickenVariant(_) => CHICKEN_VARIANT,
            Self::ChickenSoundVariant(_) => CHICKEN_SOUND_VARIANT,
            Self::ZombieNautilusVariant(_) => ZOMBIE_NAUTILUS_VARIANT,
            Self::FrogVariant(_) => FROG_VARIANT,
            Self::HorseVariant(_) => HORSE_VARIANT,
            Self::LlamaVariant(_) => LLAMA_VARIANT,
            Self::AxolotlVariant(_) => AXOLOTL_VARIANT,
            Self::CatVariant(_) => CAT_VARIANT,
            Self::CatSoundVariant(_) => CAT_SOUND_VARIANT,
            Self::CatCollar(_) => CAT_COLLAR,
            Self::SheepColor(_) => SHEEP_COLOR,
            Self::ShulkerColor(_) => SHULKER_COLOR,
            Self::ProvidesPotteryPattern(_) => PROVIDES_POTTERY_PATTERN,
            Self::Waxed => WAXED,
            Self::CushionColor(_) => CUSHION_COLOR,
        }
    }

    pub fn write_payload(&self,out:&mut BytesMut)->ProtocolResult<()>{atomic_write(out,|w|self.write_payload_at(w,0))}
    fn write_payload_at(&self,out:&mut BytesMut,depth:usize)->ProtocolResult<()>{
        check_component_depth(depth)?;
        match self {
            Self::IntangibleProjectile => write_intangible_projectile(out),
            Self::Consumable(v) => v.write(out),
            Self::DeathProtection(v) => put_vec(out,v,MAX_LIST,|w,v|v.write(w)),
            Self::Recipes(v) => write_recipe_keys(out,v),
            Self::Bees(v) => put_vec(out,v,MAX_LIST,|w,v|v.write(w)),
            Self::ContainerLoot(v) => v.write(out),
            Self::Compostable(v) => v.write(out),
            Self::CookingFuel(v) => v.write(out),
            Self::BrewingFuel(v) => v.write(out),
            Self::BlockTransformer(v) => v.write(out),
            Self::DebugStickState(v) => v.write(out),
            Self::MapDecorations(v) => v.write(out),
            Self::AttributeModifiers(v) => put_vec(out,v,MAX_LIST,|w,v|v.write(w)),
            Self::WrittenBookContent(v) => v.write(out),
            Self::Trim(v) => v.write(out),
            Self::Instrument(v) => v.write_with(out,Instrument::write),
            Self::ProvidesTrimMaterial(v) => v.write_with(out,TrimMaterial::write),
            Self::JukeboxPlayable(v) => v.write_with(out,JukeboxSong::write),
            Self::PaintingVariant(v) => v.write_with(out,PaintingVariant::write),
            Self::SignTextFront(v) => v.write(out),
            Self::SignTextBack(v) => v.write(out),
            Self::CanPlaceOn(v) => v.write_at(out,depth+1),
            Self::CanBreak(v) => v.write_at(out,depth+1),
            Self::Lock(v) => v.write(out),
            Self::CustomData(nbt) => nbt.write(out, NbtRoot::Compound),
            Self::MaxStackSize(n) => {
                write_varint(positive(*n, "max_stack_size")?, out);
                Ok(())
            }
            Self::CustomName(nbt) | Self::ItemName(nbt) => nbt.write(out, NbtRoot::Text),
            Self::ItemModel(id) => id.write(out),
            Self::Lore(lines) => put_vec(out, lines, MAX_LORE, |w, n| n.write(w, NbtRoot::Text)),
            Self::Enchantments(entries) => {
                unique_ids(entries.iter().map(|&(id, _)| id), "enchantment ID")?;
                put_vec(out, entries, MAX_PATCH, |w, &(id, level)| {
                    put_nonnegative(w, id, "enchantment ID")?;
                    put_nonnegative(w, level, "enchantment level")
                })
            }
            Self::Unbreakable => Ok(()),
            Self::CustomModelData(data) => data.write(out),
            Self::TooltipDisplay(data) => data.write(out),
            Self::EnchantmentGlintOverride(b) => {
                out.put_u8(u8::from(*b));
                Ok(())
            }
            Self::Tool(tool) => tool.write(out),
            Self::Equippable(eq) => eq.write(out),
            Self::DyedColor(color) => {
                out.put_i32(*color);
                Ok(())
            }
            Self::Profile(profile) => profile.write(out),
            Self::MaxDamage(v) => {write_varint(positive(*v,"MaxDamage")?,out);Ok(())},
            Self::Damage(v) => put_nonnegative(out,*v,"Damage"),
            Self::UseEffects(v) => v.write(out),
            Self::MinimumAttackCharge(v) => put_float(out,*v,"MinimumAttackCharge"),
            Self::DamageType(v) => v.write(out),
            Self::Rarity(v) => v.write(out),
            Self::RepairCost(v) => put_nonnegative(out,*v,"RepairCost"),
            Self::CreativeSlotLock => Ok(()),
            Self::Food(v) => v.write(out),
            Self::UseRemainder(v) => v.write_at(out,depth+1),
            Self::UseCooldown(v) => v.write(out),
            Self::DamageResistant(v) => v.write(out),
            Self::Weapon(v) => v.write(out),
            Self::AttackRange(v) => v.write(out),
            Self::Enchantable(v) => {write_varint(positive(*v,"Enchantable")?,out);Ok(())},
            Self::Repairable(v) => v.write(out),
            Self::Glider => Ok(()),
            Self::TooltipStyle(v) => v.write(out),
            Self::BlocksAttacks(v) => v.write(out),
            Self::PiercingWeapon(v) => v.write(out),
            Self::KineticWeapon(v) => v.write(out),
            Self::AttackAnimation(v) => v.write(out),
            Self::InteractAnimation(v) => v.write(out),
            Self::AdditionalTradeCost(v) => {write_varint(*v,out);Ok(())},
            Self::VillagerFood(v) => put_nonnegative(out,*v,"VillagerFood"),
            Self::StoredEnchantments(v) => write_enchantments(out,v),
            Self::Dye(v) => v.write(out),
            Self::MapId(v) => {write_varint(*v,out);Ok(())},
            Self::MapPostProcessing(v) => v.write(out),
            Self::ChargedProjectiles(v) => put_vec(out,v,1024,|w,v|v.write_at(w,depth+1)),
            Self::BundleContents(v) => put_vec(out,v,MAX_LIST,|w,v|v.write_at(w,depth+1)),
            Self::PotionContents(v) => v.write(out),
            Self::PotionDurationScale(v) => put_float(out,*v,"PotionDurationScale"),
            Self::SuspiciousStewEffects(v) => put_vec(out,v,MAX_LIST,|w,e|e.write(w)),
            Self::WritableBookContent(v) => put_vec(out,v,100,|w,p|p.write(w,1024)),
            Self::EntityData(v) => v.write(out),
            Self::BucketEntityData(v) => v.write(out,NbtRoot::Compound),
            Self::BlockEntityData(v) => v.write(out),
            Self::OminousBottleAmplifier(v) => {if *v>4{return Err(invalid("ominous bottle amplifier",i32::from(*v)));}write_varint(i32::from(*v),out);Ok(())},
            Self::ProvidesBannerPatterns(v) => v.write(out),
            Self::LodestoneTracker(v) => v.write(out),
            Self::FireworkExplosion(v) => v.write(out),
            Self::Fireworks(v) => v.write(out),
            Self::NoteBlockSound(v) => v.write(out),
            Self::BannerPatterns(v) => put_vec(out,v,MAX_LIST,|w,v|v.write(w)),
            Self::BaseColor(v) => v.write(out),
            Self::PotDecorations(v) => v.write_at(out,depth),
            Self::Container(v) => put_vec(out,v,256,|w,v|put_opt(w,v.as_ref(),|w,v|v.write_at(w,depth+1))),
            Self::BlockState(v) => write_block_states(out,v),
            Self::SulfurCubeContent(v) => v.write_at(out,depth+1),
            Self::BreakSound(v) => v.write(out),
            Self::MobVisibility(v) => v.write(out),
            Self::VillagerVariant(v) => v.write(out),
            Self::WolfVariant(v) => v.write(out),
            Self::WolfSoundVariant(v) => v.write(out),
            Self::WolfCollar(v) => v.write(out),
            Self::FoxVariant(v) => v.write(out),
            Self::SalmonSize(v) => v.write(out),
            Self::ParrotVariant(v) => v.write(out),
            Self::TropicalFishPattern(v) => v.write(out),
            Self::TropicalFishBaseColor(v) => v.write(out),
            Self::TropicalFishPatternColor(v) => v.write(out),
            Self::MooshroomVariant(v) => v.write(out),
            Self::RabbitVariant(v) => v.write(out),
            Self::PigVariant(v) => v.write(out),
            Self::PigSoundVariant(v) => v.write(out),
            Self::CowVariant(v) => v.write(out),
            Self::CowSoundVariant(v) => v.write(out),
            Self::ChickenVariant(v) => v.write(out),
            Self::ChickenSoundVariant(v) => v.write(out),
            Self::ZombieNautilusVariant(v) => v.write(out),
            Self::FrogVariant(v) => v.write(out),
            Self::HorseVariant(v) => v.write(out),
            Self::LlamaVariant(v) => v.write(out),
            Self::AxolotlVariant(v) => v.write(out),
            Self::CatVariant(v) => v.write(out),
            Self::CatSoundVariant(v) => v.write(out),
            Self::CatCollar(v) => v.write(out),
            Self::SheepColor(v) => v.write(out),
            Self::ShulkerColor(v) => v.write(out),
            Self::ProvidesPotteryPattern(v) => v.write(out),
            Self::Waxed => Ok(()),
            Self::CushionColor(v) => v.write(out),
        }
    }

    pub fn read_payload(id:i32,r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let before=r.remaining();let component=Self::read_payload_at(id,r,0)?;
        check_body_budget(before-r.remaining())?;Ok(component)
    }
    fn read_payload_at(id:i32,r:&mut PacketReader<'_>,depth:usize)->ProtocolResult<Self>{
        check_component_depth(depth)?;
        use component_ids::*;
        Ok(match id {
            INTANGIBLE_PROJECTILE => {read_intangible_projectile(r)?;Self::IntangibleProjectile},
            CONSUMABLE => Self::Consumable(Consumable::read(r)?),
            DEATH_PROTECTION => Self::DeathProtection(read_vec(r,MAX_LIST,ConsumeEffect::read)?),
            RECIPES => Self::Recipes(read_recipe_keys(r)?),
            BEES => Self::Bees(read_vec(r,MAX_LIST,BeeOccupant::read)?),
            CONTAINER_LOOT => Self::ContainerLoot(SeededContainerLoot::read(r)?),
            COMPOSTABLE => Self::Compostable(ResolvableInt::read(r)?),
            COOKING_FUEL => Self::CookingFuel(CookingFuel::read(r)?),
            BREWING_FUEL => Self::BrewingFuel(BrewingFuel::read(r)?),
            BLOCK_TRANSFORMER => Self::BlockTransformer(BlockTransformerRef::read(r)?),
            DEBUG_STICK_STATE => Self::DebugStickState(DebugStickState::read(r)?),
            MAP_DECORATIONS => Self::MapDecorations(MapDecorations::read(r)?),
            ATTRIBUTE_MODIFIERS => Self::AttributeModifiers(read_vec(r,MAX_LIST,AttributeModifierEntry::read)?),
            WRITTEN_BOOK_CONTENT => Self::WrittenBookContent(WrittenBookContent::read(r)?),
            TRIM => Self::Trim(ArmorTrim::read(r)?),
            INSTRUMENT => Self::Instrument(RegistryHolder::read_with(r,Instrument::read)?),
            PROVIDES_TRIM_MATERIAL => Self::ProvidesTrimMaterial(RegistryHolder::read_with(r,TrimMaterial::read)?),
            JUKEBOX_PLAYABLE => Self::JukeboxPlayable(RegistryHolder::read_with(r,JukeboxSong::read)?),
            PAINTING_VARIANT => Self::PaintingVariant(RegistryHolder::read_with(r,PaintingVariant::read)?),
            SIGN_TEXT_FRONT => Self::SignTextFront(SignText::read(r)?),
            SIGN_TEXT_BACK => Self::SignTextBack(SignText::read(r)?),
            CAN_PLACE_ON => Self::CanPlaceOn(AdventureModePredicate::read_at(r,depth+1)?),
            CAN_BREAK => Self::CanBreak(AdventureModePredicate::read_at(r,depth+1)?),
            LOCK => Self::Lock(LockCode::read(r)?),
            CUSTOM_DATA => Self::CustomData(NetworkNbt::read(r, NbtRoot::Compound)?),
            MAX_STACK_SIZE => Self::MaxStackSize(positive(r.read_varint()?, "max_stack_size")?),
            CUSTOM_NAME => Self::CustomName(NetworkNbt::read(r, NbtRoot::Text)?),
            ITEM_NAME => Self::ItemName(NetworkNbt::read(r, NbtRoot::Text)?),
            ITEM_MODEL => Self::ItemModel(r.read_identifier()?),
            LORE => Self::Lore(read_vec(r, MAX_LORE, |r| {
                NetworkNbt::read(r, NbtRoot::Text)
            })?),
            ENCHANTMENTS => {
                let entries = read_vec(r, MAX_PATCH, |r| {
                    Ok((
                        read_nonnegative(r, "enchantment ID")?,
                        read_nonnegative(r, "enchantment level")?,
                    ))
                })?;
                unique_ids(entries.iter().map(|&(id, _)| id), "enchantment ID")?;
                Self::Enchantments(entries)
            }
            UNBREAKABLE => Self::Unbreakable,
            CUSTOM_MODEL_DATA => Self::CustomModelData(CustomModelData::read(r)?),
            TOOLTIP_DISPLAY => Self::TooltipDisplay(TooltipDisplay::read(r)?),
            ENCHANTMENT_GLINT_OVERRIDE => Self::EnchantmentGlintOverride(r.read_bool()?),
            TOOL => Self::Tool(Tool::read(r)?),
            EQUIPPABLE => Self::Equippable(Equippable::read(r)?),
            DYED_COLOR => Self::DyedColor(r.read_i32()?),
            PROFILE => Self::Profile(ResolvableProfile::read(r)?),
            MAX_DAMAGE => Self::MaxDamage(positive(r.read_varint()?,"MaxDamage")?),
            DAMAGE => Self::Damage(read_nonnegative(r,"Damage")?),
            USE_EFFECTS => Self::UseEffects(UseEffects::read(r)?),
            MINIMUM_ATTACK_CHARGE => Self::MinimumAttackCharge(finite(r.read_f32()?,"MinimumAttackCharge")?),
            DAMAGE_TYPE => Self::DamageType(DamageTypeRef::read(r)?),
            RARITY => Self::Rarity(ItemRarity::read(r)?),
            REPAIR_COST => Self::RepairCost(read_nonnegative(r,"RepairCost")?),
            CREATIVE_SLOT_LOCK => Self::CreativeSlotLock,
            FOOD => Self::Food(FoodProperties::read(r)?),
            USE_REMAINDER => Self::UseRemainder(Box::new(ItemStackTemplate::read_at(r,depth+1)?)),
            USE_COOLDOWN => Self::UseCooldown(UseCooldown::read(r)?),
            DAMAGE_RESISTANT => Self::DamageResistant(HolderSet::read(r)?),
            WEAPON => Self::Weapon(Weapon::read(r)?),
            ATTACK_RANGE => Self::AttackRange(AttackRange::read(r)?),
            ENCHANTABLE => Self::Enchantable(positive(r.read_varint()?,"Enchantable")?),
            REPAIRABLE => Self::Repairable(HolderSet::read(r)?),
            GLIDER => Self::Glider,
            TOOLTIP_STYLE => Self::TooltipStyle(r.read_identifier()?),
            BLOCKS_ATTACKS => Self::BlocksAttacks(BlocksAttacks::read(r)?),
            PIERCING_WEAPON => Self::PiercingWeapon(PiercingWeapon::read(r)?),
            KINETIC_WEAPON => Self::KineticWeapon(KineticWeapon::read(r)?),
            ATTACK_ANIMATION => Self::AttackAnimation(SwingAnimation::read(r)?),
            INTERACT_ANIMATION => Self::InteractAnimation(SwingAnimation::read(r)?),
            ADDITIONAL_TRADE_COST => Self::AdditionalTradeCost(r.read_varint()?),
            VILLAGER_FOOD => Self::VillagerFood(read_nonnegative(r,"VillagerFood")?),
            STORED_ENCHANTMENTS => Self::StoredEnchantments(read_enchantments(r)?),
            DYE => Self::Dye(DyeColor::read(r)?),
            MAP_ID => Self::MapId(r.read_varint()?),
            MAP_POST_PROCESSING => Self::MapPostProcessing(MapPostProcessing::read(r)?),
            CHARGED_PROJECTILES => Self::ChargedProjectiles(read_vec(r,1024,|r|ItemStackTemplate::read_at(r,depth+1))?),
            BUNDLE_CONTENTS => Self::BundleContents(read_vec(r,MAX_LIST,|r|ItemStackTemplate::read_at(r,depth+1))?),
            POTION_CONTENTS => Self::PotionContents(PotionContents::read(r)?),
            POTION_DURATION_SCALE => Self::PotionDurationScale(finite(r.read_f32()?,"PotionDurationScale")?),
            SUSPICIOUS_STEW_EFFECTS => Self::SuspiciousStewEffects(read_vec(r,MAX_LIST,StewEffect::read)?),
            WRITABLE_BOOK_CONTENT => Self::WritableBookContent(read_vec(r,100,|r|FilterableString::read(r,1024))?),
            ENTITY_DATA => Self::EntityData(EntityData::read(r)?),
            BUCKET_ENTITY_DATA => Self::BucketEntityData(NetworkNbt::read(r,NbtRoot::Compound)?),
            BLOCK_ENTITY_DATA => Self::BlockEntityData(BlockEntityData::read(r)?),
            OMINOUS_BOTTLE_AMPLIFIER => Self::OminousBottleAmplifier({let n=r.read_varint()?;if !(0..=4).contains(&n){return Err(invalid("ominous bottle amplifier",n));}n as u8}),
            PROVIDES_BANNER_PATTERNS => Self::ProvidesBannerPatterns(HolderSet::read(r)?),
            LODESTONE_TRACKER => Self::LodestoneTracker(LodestoneTracker::read(r)?),
            FIREWORK_EXPLOSION => Self::FireworkExplosion(FireworkExplosion::read(r)?),
            FIREWORKS => Self::Fireworks(Fireworks::read(r)?),
            NOTE_BLOCK_SOUND => Self::NoteBlockSound(r.read_identifier()?),
            BANNER_PATTERNS => Self::BannerPatterns(read_vec(r,MAX_LIST,BannerPatternLayer::read)?),
            BASE_COLOR => Self::BaseColor(DyeColor::read(r)?),
            POT_DECORATIONS => Self::PotDecorations(PotDecorations::read_at(r,depth)?),
            CONTAINER => Self::Container(read_vec(r,256,|r|r.read_option(|r|ItemStackTemplate::read_at(r,depth+1)))?),
            BLOCK_STATE => Self::BlockState(read_block_states(r)?),
            SULFUR_CUBE_CONTENT => Self::SulfurCubeContent(Box::new(ItemStackTemplate::read_at(r,depth+1)?)),
            BREAK_SOUND => Self::BreakSound(SoundHolder::read(r)?),
            MOB_VISIBILITY => Self::MobVisibility(MobVisibility::read(r)?),
            VILLAGER_VARIANT => Self::VillagerVariant(VillagerTypeRef::read(r)?),
            WOLF_VARIANT => Self::WolfVariant(WolfVariantRef::read(r)?),
            WOLF_SOUND_VARIANT => Self::WolfSoundVariant(WolfSoundVariantRef::read(r)?),
            WOLF_COLLAR => Self::WolfCollar(DyeColor::read(r)?),
            FOX_VARIANT => Self::FoxVariant(FoxVariant::read(r)?),
            SALMON_SIZE => Self::SalmonSize(SalmonSize::read(r)?),
            PARROT_VARIANT => Self::ParrotVariant(ParrotVariant::read(r)?),
            TROPICAL_FISH_PATTERN => Self::TropicalFishPattern(TropicalFishPattern::read(r)?),
            TROPICAL_FISH_BASE_COLOR => Self::TropicalFishBaseColor(DyeColor::read(r)?),
            TROPICAL_FISH_PATTERN_COLOR => Self::TropicalFishPatternColor(DyeColor::read(r)?),
            MOOSHROOM_VARIANT => Self::MooshroomVariant(MooshroomVariant::read(r)?),
            RABBIT_VARIANT => Self::RabbitVariant(RabbitVariant::read(r)?),
            PIG_VARIANT => Self::PigVariant(PigVariantRef::read(r)?),
            PIG_SOUND_VARIANT => Self::PigSoundVariant(PigSoundVariantRef::read(r)?),
            COW_VARIANT => Self::CowVariant(CowVariantRef::read(r)?),
            COW_SOUND_VARIANT => Self::CowSoundVariant(CowSoundVariantRef::read(r)?),
            CHICKEN_VARIANT => Self::ChickenVariant(ChickenVariantRef::read(r)?),
            CHICKEN_SOUND_VARIANT => Self::ChickenSoundVariant(ChickenSoundVariantRef::read(r)?),
            ZOMBIE_NAUTILUS_VARIANT => Self::ZombieNautilusVariant(ZombieNautilusVariantRef::read(r)?),
            FROG_VARIANT => Self::FrogVariant(FrogVariantRef::read(r)?),
            HORSE_VARIANT => Self::HorseVariant(HorseVariant::read(r)?),
            LLAMA_VARIANT => Self::LlamaVariant(LlamaVariant::read(r)?),
            AXOLOTL_VARIANT => Self::AxolotlVariant(AxolotlVariant::read(r)?),
            CAT_VARIANT => Self::CatVariant(CatVariantRef::read(r)?),
            CAT_SOUND_VARIANT => Self::CatSoundVariant(CatSoundVariantRef::read(r)?),
            CAT_COLLAR => Self::CatCollar(DyeColor::read(r)?),
            SHEEP_COLOR => Self::SheepColor(DyeColor::read(r)?),
            SHULKER_COLOR => Self::ShulkerColor(DyeColor::read(r)?),
            PROVIDES_POTTERY_PATTERN => Self::ProvidesPotteryPattern(PotteryPatternRef::read(r)?),
            WAXED => Self::Waxed,
            CUSHION_COLOR => Self::CushionColor(DyeColor::read(r)?),
            other => return Err(invalid("unsupported DataComponentType", other)),
        })
    }
    pub fn write_typed(&self,out:&mut BytesMut)->ProtocolResult<()>{
        atomic_write(out,|w|{write_varint(self.id(),w);self.write_payload_at(w,0)})
    }
    pub fn read_typed(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        Self::read_payload(read_nonnegative(r,"typed component ID")?,r)
    }
    pub fn decode_typed_exact(body:&[u8])->ProtocolResult<Self>{
        check_body_budget(body.len())?;let mut r=PacketReader::new(body);
        let component=Self::read_typed(&mut r)?;finish_reader(&r,-1)?;Ok(component)
    }

}


/// Java TypedDataComponent: the enum already ties the type ID to its concrete value.
pub type TypedDataComponent = DataComponent;
/// DataComponentExactPredicate.STREAM_CODEC is a list of typed components.
#[derive(Debug,Clone,PartialEq,Default)]
pub struct DataComponentExactPredicate{pub components:Vec<TypedDataComponent>}
impl DataComponentExactPredicate{
    pub fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{
        unique_ids(self.components.iter().map(DataComponent::id),"predicate component id")?;
        atomic_write(out,|w|put_vec(w,&self.components,MAX_PATCH,|w,v|v.write_typed(w)))
    }
    pub fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{
        let components=read_vec(r,MAX_PATCH,DataComponent::read_typed)?;
        unique_ids(components.iter().map(DataComponent::id),"predicate component id")?;Ok(Self{components})
    }
}
/// Verified against 26.3 `DataComponentPatch.STREAM_CODEC` (`DataComponentPatch$3`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DataComponentPatch {
    pub added: Vec<DataComponent>,
    pub removed: Vec<i32>,
}

impl DataComponentPatch {
    fn validate(&self) -> ProtocolResult<()> {
        if self.added.len() > MAX_PATCH {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.added.len(),
                max: MAX_PATCH,
            });
        }
        if self.removed.len() > MAX_PATCH {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.removed.len(),
                max: MAX_PATCH,
            });
        }
        for id in self.added.iter().map(DataComponent::id).chain(self.removed.iter().copied()){
            if !(0..=121).contains(&id){return Err(invalid("26.3 data component ID",id));}
        }
        unique_ids(
            self.added
                .iter()
                .map(DataComponent::id)
                .chain(self.removed.iter().copied()),
            "duplicate/overlapping component ID",
        )
    }

    pub fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.write_at(out,0)}
    fn write_at(&self,out:&mut BytesMut,depth:usize)->ProtocolResult<()>{
        check_component_depth(depth)?;self.validate()?;
        put_len(out, self.added.len(), MAX_PATCH)?;
        put_len(out, self.removed.len(), MAX_PATCH)?;
        for component in &self.added {
            write_varint(component.id(), out);
            component.write_payload_at(out,depth)?;
            check_body_budget(out.len())?;
        }
        for &id in &self.removed {
            put_nonnegative(out, id, "removed component ID")?;
        }
        Ok(())
    }

    pub fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::read_at(r,0)}
    fn read_at(r:&mut PacketReader<'_>,depth:usize)->ProtocolResult<Self>{
        check_component_depth(depth)?;let before=r.remaining();let added_len = read_len(r, MAX_PATCH)?;
        let removed_len = read_len(r, MAX_PATCH)?;
        let mut added = Vec::with_capacity(added_len);
        let mut removed = Vec::with_capacity(removed_len);
        let mut seen = BTreeSet::new();
        for _ in 0..added_len {
            let id = read_nonnegative(r, "added component ID")?;
            if !seen.insert(id) {
                return Err(invalid("duplicate component ID", id));
            }
            added.push(DataComponent::read_payload_at(id,r,depth)?);
            check_body_budget(before-r.remaining())?;
        }
        for _ in 0..removed_len {
            let id = read_nonnegative(r, "removed component ID")?;
            if id>121{return Err(invalid("26.3 data component ID",id));}
            if !seen.insert(id) {
                return Err(invalid("overlapping component ID", id));
            }
            removed.push(id);
        }
        Ok(Self { added, removed })
    }

    pub fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(out, |w| self.write(w))
    }

    pub fn decode_exact(body: &[u8]) -> ProtocolResult<Self> {
        check_body_budget(body.len())?;
        let mut r = PacketReader::new(body);
        let value = Self::read(&mut r)?;
        finish_reader(&r, -1)?;
        Ok(value)
    }
}

/// Verified against 26.3 `ItemStack.OPTIONAL_STREAM_CODEC` (`ItemStack$1`).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ItemStack {
    #[default]
    Empty,
    Present {
        count: i32,
        item_id: i32,
        patch: DataComponentPatch,
    },
}

impl ItemStack {
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Empty => {
                write_varint(0, out);
                Ok(())
            }
            Self::Present {
                count,
                item_id,
                patch,
            } => {
                write_varint(positive(*count, "item count")?, out);
                put_nonnegative(out, *item_id, "item ID")?;
                patch.write(out)
            }
        }
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let count = read_nonnegative(r, "item count")?;
        if count == 0 {
            return Ok(Self::Empty);
        }
        Ok(Self::Present {
            count,
            item_id: read_nonnegative(r, "item ID")?,
            patch: DataComponentPatch::read(r)?,
        })
    }

    pub fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(out, |w| self.write(w))
    }

    pub fn decode_exact(body: &[u8]) -> ProtocolResult<Self> {
        check_body_budget(body.len())?;
        let mut r = PacketReader::new(body);
        let value = Self::read(&mut r)?;
        finish_reader(&r, -1)?;
        Ok(value)
    }
}

/// Verified against 26.3 `ItemStackTemplate.STREAM_CODEC` (used by `Advancement` `DisplayInfo.icon`):
/// **`item_id (VarInt)` FIRST, `count (VarInt)` SECOND, `DataComponentPatch` THIRD**.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemStackTemplate {
    pub item_id: i32,
    pub count: i32,
    pub patch: DataComponentPatch,
}

impl ItemStackTemplate {
    pub fn write(&self,out:&mut BytesMut)->ProtocolResult<()>{self.write_at(out,0)}
    fn write_at(&self,out:&mut BytesMut,depth:usize)->ProtocolResult<()>{
        check_component_depth(depth)?;
        put_nonnegative(out, self.item_id, "ItemStackTemplate item ID")?;
        write_varint(positive(self.count, "ItemStackTemplate count")?, out);
        self.patch.write_at(out,depth)
    }

    pub fn read(r:&mut PacketReader<'_>)->ProtocolResult<Self>{Self::read_at(r,0)}
    fn read_at(r:&mut PacketReader<'_>,depth:usize)->ProtocolResult<Self>{
        check_component_depth(depth)?;
        let item_id = read_nonnegative(r, "ItemStackTemplate item ID")?;
        let count = positive(r.read_varint()?, "ItemStackTemplate count")?;
        let patch = DataComponentPatch::read_at(r,depth)?;
        Ok(Self {
            item_id,
            count,
            patch,
        })
    }
}

// Client packet lengths/IDs need a stricter width check than the shared
// permissive read_varint; do not change unrelated S2C component codecs.
fn c2s_nonnegative(r:&mut PacketReader<'_>,field:&'static str)->ProtocolResult<i32>{
    nonnegative(super::chat_commands::strict_c2s_varint(r)?,field)
}
fn c2s_vec<'a,T>(
    r:&mut PacketReader<'a>,max:usize,
    mut read:impl FnMut(&mut PacketReader<'a>)->ProtocolResult<T>,
)->ProtocolResult<Vec<T>>{
    let n=super::chat_commands::strict_c2s_varint(r)?;
    if n<0{return Err(ProtocolError::NegativeLength(n));}
    let n=n as usize;
    if n>max{return Err(ProtocolError::LengthExceedsLimit{len:n,max});}
    // Each entry in these C2S lists consumes at least one byte.
    if n>r.remaining(){return Err(ProtocolError::UnexpectedEof{needed:n,remaining:r.remaining()});}
    let mut out=Vec::with_capacity(n);
    for _ in 0..n{out.push(read(r)?);}
    Ok(out)
}
fn hashed_item_id(id:i32)->ProtocolResult<i32>{
    // Actual holderRegistry(ITEM) membership. Generated table comes from
    // the pinned official registry report rather than guessed numeric IDs.
    if crate::generated::registries::item::by_id(id).is_none(){return Err(invalid("hashed item ID",id));}
    Ok(id)
}
fn hashed_component_id(id:i32)->ProtocolResult<i32>{
    if data_component_type::by_id(id).is_none(){return Err(invalid("hashed component ID",id));}
    Ok(id)
}
fn validate_hashed_components(added:&[(i32,i32)],removed:&[i32])->ProtocolResult<()>{
    for entries in [added.len(),removed.len()]{
        if entries>MAX_PATCH{return Err(ProtocolError::LengthExceedsLimit{len:entries,max:MAX_PATCH});}
    }
    // Exact registry membership and one operation per component; a
    // duplicate/overlap is not an authoritative client patch.
    let ids=added.iter().map(|&(id,_)|id).chain(removed.iter().copied());
    let mut seen=BTreeSet::new();
    for id in ids{
        hashed_component_id(id)?;
        if !seen.insert(id){return Err(invalid("hashed component ID",id));}
    }
    Ok(())
}

/// Verified against 26.3 `HashedStack.STREAM_CODEC` and `HashedPatchMap.STREAM_CODEC`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HashedStack {
    #[default]
    Empty,
    Present {
        item_id: i32,
        count: i32,
        added_hashes: Vec<(i32, i32)>,
        removed: Vec<i32>,
    },
}

impl HashedStack {
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Empty => {
                out.put_u8(0);
                Ok(())
            }
            Self::Present {
                item_id,
                count,
                added_hashes,
                removed,
            } => {
                hashed_item_id(*item_id)?;
                positive(*count,"hashed item count")?;
                validate_hashed_components(added_hashes,removed)?;
                out.put_u8(1);
                write_varint(*item_id,out);
                write_varint(*count,out);
                put_vec(out, added_hashes, MAX_PATCH, |w, &(id, hash)| {
                    put_nonnegative(w, id, "hashed component ID")?;
                    w.put_i32(hash);
                    Ok(())
                })?;
                put_vec(out, removed, MAX_PATCH, |w, id| {
                    put_nonnegative(w, *id, "hashed removed ID")
                })
            }
        }
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        if !r.read_bool()? {
            return Ok(Self::Empty);
        }
        let item_id = hashed_item_id(super::chat_commands::strict_c2s_varint(r)?)?;
        let count = positive(super::chat_commands::strict_c2s_varint(r)?, "hashed item count")?;
        let added_hashes = c2s_vec(r, MAX_PATCH, |r| {
            Ok((hashed_component_id(super::chat_commands::strict_c2s_varint(r)?)?, r.read_i32()?))
        })?;
        let removed = c2s_vec(r, MAX_PATCH, |r| hashed_component_id(super::chat_commands::strict_c2s_varint(r)?))?;
        validate_hashed_components(&added_hashes,&removed)?;
        Ok(Self::Present {
            item_id,
            count,
            added_hashes,
            removed,
        })
    }

    pub fn encode(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(out, |w| self.write(w))
    }

    pub fn decode_exact(body: &[u8]) -> ProtocolResult<Self> {
        check_body_budget(body.len())?;
        let mut r = PacketReader::new(body);
        let value = Self::read(&mut r)?;
        finish_reader(&r, -1)?;
        Ok(value)
    }
}

fn hotbar(slot: i32) -> ProtocolResult<i32> {
    if (0..=8).contains(&slot) {
        Ok(slot)
    } else {
        Err(invalid("hotbar slot", slot))
    }
}

fn equipment_slot(slot: u8) -> ProtocolResult<u8> {
    // Verified against 26.3 `EquipmentSlot`: MAINHAND=0..=HEAD=5, BODY=6, SADDLE=7.
    if slot <= 7 {
        Ok(slot)
    } else {
        Err(invalid("EquipmentSlot", i32::from(slot)))
    }
}

// ---------------------------------------------------------------------------
// S2C Inventory & Equipment Packets
// ---------------------------------------------------------------------------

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
                out.put_u8(slot | if i + 1 < self.equipment.len() { 0x80 } else { 0 });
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

fn validate_changed_slots(slots: &[ChangedSlot]) -> ProtocolResult<()> {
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
        let container_id = super::chat_commands::strict_c2s_varint(r)?;
        let state_id = c2s_nonnegative(r, "state ID")?;
        let slot = r.read_i16()?;
        let button = r.read_i8()?;
        let click_type = ClickType::try_from(super::chat_commands::strict_c2s_varint(r)?)?;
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
            container_id: super::chat_commands::strict_c2s_varint(r)?,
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
        let yaw=finite(self.yaw,"UseItem yaw")?;
        let pitch=finite(self.pitch,"UseItem pitch")?;
        let mut w=PacketWriter::new(buf);
        w.write_varint(self.hand as i32);
        w.write_varint(self.sequence);
        w.write_f32(yaw);
        w.write_f32(pitch);
        Ok(())
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            hand: InteractionHand::try_from(super::chat_commands::strict_c2s_varint(r)?)?,
            sequence: super::chat_commands::strict_c2s_varint(r)?,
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
fn read_c2s_lp_vec3(r:&mut PacketReader<'_>)->ProtocolResult<DVec3>{
    let before=r.remaining_slice();
    let mut probe=PacketReader::new(before);
    let header=probe.read_u8()?;
    if header!=0{
        probe.read_bytes(5)?;
        if header&4!=0{super::chat_commands::strict_c2s_varint(&mut probe)?;}
    }
    let n=before.len()-probe.remaining();
    let mut exact=PacketReader::new(r.read_bytes(n)?);
    let location=exact.read_lp_vec3()?;
    finish_reader(&exact,play::serverbound::INTERACT)?;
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
        let hand = InteractionHand::try_from(super::chat_commands::strict_c2s_varint(r)?)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Identifier {
        Identifier::parse(s).unwrap()
    }

    fn nbt(b: &'static [u8]) -> NetworkNbt {
        NetworkNbt::from_unnamed_bytes(Bytes::from_static(b)).unwrap()
    }

    fn text() -> NetworkNbt {
        nbt(&[8, 0, 2, b'h', b'i'])
    }

    fn compound() -> NetworkNbt {
        nbt(&[10, 3, 0, 1, b'x', 0, 0, 0, 7, 0])
    }

    fn all_components() -> Vec<DataComponent> {
        vec![
            DataComponent::CustomData(compound()),
            DataComponent::MaxStackSize(64),
            DataComponent::CustomName(text()),
            DataComponent::ItemName(text()),
            DataComponent::ItemModel(id("minecraft:custom/model")),
            DataComponent::Lore(vec![text(), nbt(&[9, 8, 0, 0, 0, 1, 0, 1, b'z'])]),
            DataComponent::Enchantments(vec![(1, 3), (128, 5)]),
            DataComponent::Unbreakable,
            DataComponent::CustomModelData(CustomModelData {
                floats: vec![1.5, -2.0],
                flags: vec![true, false],
                strings: vec!["hello".into(), "노래".into()],
                colors: vec![0x0012_3456, -1],
            }),
            DataComponent::TooltipDisplay(TooltipDisplay {
                hide_tooltip: true,
                hidden_components: vec![4, 6, 72],
            }),
            DataComponent::EnchantmentGlintOverride(false),
            DataComponent::Tool(Tool {
                rules: vec![
                    ToolRule {
                        blocks: HolderSet::Tag(id("minecraft:mineable/pickaxe")),
                        speed: Some(4.0),
                        correct_for_drops: Some(true),
                    },
                    ToolRule {
                        blocks: HolderSet::Direct(vec![2, 129]),
                        speed: None,
                        correct_for_drops: Some(false),
                    },
                    ToolRule {
                        blocks: HolderSet::Direct(vec![]),
                        speed: Some(0.5),
                        correct_for_drops: None,
                    },
                ],
                default_mining_speed: 1.0,
                damage_per_block: 1,
                can_destroy_blocks_in_creative: false,
            }),
            DataComponent::Equippable(Equippable {
                slot: 5,
                equip_sound: SoundHolder::Registry(0),
                asset_id: Some(id("minecraft:diamond")),
                camera_overlay: None,
                allowed_entities: Some(HolderSet::Direct(vec![10, 20])),
                dispensable: true,
                swappable: false,
                damage_on_hurt: true,
                equip_on_interact: false,
                can_be_sheared: true,
                shearing_sound: SoundHolder::Inline {
                    name: id("minecraft:entity.sheep.shear"),
                    fixed_range: Some(16.0),
                },
            }),
            DataComponent::DyedColor(0x12_3456),
            DataComponent::Profile(ResolvableProfile {
                data: ResolvableProfileData::Dynamic {
                    name: Some("TestPlayer".into()),
                    id: Some(Uuid::from_u128(1)),
                    properties: vec![
                        ProfileProperty {
                            name: "textures".into(),
                            value: "opaque".into(),
                            signature: Some("opaque-signature".into()),
                        },
                        ProfileProperty {
                            name: "p".into(),
                            value: "v".into(),
                            signature: None,
                        },
                    ],
                },
                skin_patch: PlayerSkinPatch {
                    body: Some(id("minecraft:entity/player/wide/steve")),
                    cape: None,
                    elytra: None,
                    model: Some(PlayerModelType::Slim),
                },
            }),
        ]
    }

    fn stack() -> ItemStack {
        ItemStack::Present {
            count: 17,
            item_id: 300,
            patch: DataComponentPatch {
                added: all_components(),
                removed: vec![8, 95],
            },
        }
    }

    fn hashed() -> HashedStack {
        HashedStack::Present {
            item_id: 300,
            count: 17,
            added_hashes: vec![(0, -1), (72, 0x1234_5678)],
            removed: vec![4, 8],
        }
    }

    #[test]
    fn all_fifteen_components_and_static_dynamic_profile_roundtrip() {
        let components = all_components();
        assert_eq!(
            components.iter().map(DataComponent::id).collect::<Vec<_>>(),
            vec![0, 1, 6, 9, 10, 11, 13, 4, 17, 18, 21, 28, 32, 47, 72]
        );
        for component in components {
            let patch = DataComponentPatch {
                added: vec![component],
                removed: vec![120],
            };
            let mut body = BytesMut::new();
            patch.encode(&mut body).unwrap();
            assert_eq!(DataComponentPatch::decode_exact(&body).unwrap(), patch);
        }
        // Static GameProfile branch (`Either.left`) + Wide skin model (`false`)
        let static_prof = ResolvableProfile {
            data: ResolvableProfileData::Static {
                id: Uuid::from_u128(42),
                name: "Steve".into(),
                properties: vec![],
            },
            skin_patch: PlayerSkinPatch {
                body: None,
                cape: Some(id("minecraft:cape/test")),
                elytra: None,
                model: Some(PlayerModelType::Wide),
            },
        };
        let mut pb = BytesMut::new();
        static_prof.write(&mut pb).unwrap();
        assert_eq!(pb[0], 1); // Left branch
        assert_eq!(
            ResolvableProfile::read(&mut PacketReader::new(&pb)).unwrap(),
            static_prof
        );

        for item in [ItemStack::Empty, stack()] {
            let mut body = BytesMut::new();
            item.encode(&mut body).unwrap();
            assert_eq!(ItemStack::decode_exact(&body).unwrap(), item);
        }

        // ItemStackTemplate order: item_id first, count second, patch third.
        let tmpl = ItemStackTemplate {
            item_id: 5,
            count: 3,
            patch: DataComponentPatch::default(),
        };
        let mut tb = BytesMut::new();
        tmpl.write(&mut tb).unwrap();
        assert_eq!(&tb[..], &[5, 3, 0, 0]);
        assert_eq!(
            ItemStackTemplate::read(&mut PacketReader::new(&tb)).unwrap(),
            tmpl
        );
    }

    #[test]
    fn clientbound_and_serverbound_inventory_and_interaction_packets() {
        assert_eq!(OpenScreen::PACKET_ID, 60);
        assert_eq!(ContainerSetContent::PACKET_ID, 18);
        assert_eq!(ContainerSetSlot::PACKET_ID, 20);
        assert_eq!(ContainerSetData::PACKET_ID, 19);
        assert_eq!(ContainerCloseS2C::PACKET_ID, 17);
        assert_eq!(SetHeldSlot::PACKET_ID, 107);
        assert_eq!(SetEquipment::PACKET_ID, 104);
        assert_eq!(ContainerClickC2S::PACKET_ID, 18);
        assert_eq!(ContainerCloseC2S::PACKET_ID, 19);
        assert_eq!(SetCarriedItemC2S::PACKET_ID, 54);
        assert_eq!(UseItem::PACKET_ID, 67);
        assert_eq!(Interact::PACKET_ID, 26);
        assert_eq!(Attack::PACKET_ID, 1);

        let mut buf = BytesMut::new();
        let os = OpenScreen {
            container_id: 300,
            menu_type: 4,
            title: text(),
        };
        os.encode(&mut buf).unwrap();
        assert_eq!(
            OpenScreen::decode_body(&mut PacketReader::new(&buf)).unwrap(),
            os
        );

        buf.clear();
        let csc = ContainerSetContent {
            container_id: 300,
            state_id: 129,
            items: vec![ItemStack::Empty, stack()],
            carried_item: stack(),
        };
        csc.encode(&mut buf).unwrap();
        assert_eq!(
            ContainerSetContent::decode_body(&mut PacketReader::new(&buf)).unwrap(),
            csc
        );

        buf.clear();
        let css = ContainerSetSlot {
            container_id: -1,
            state_id: 7,
            slot: -1,
            item: ItemStack::Empty,
        };
        css.encode(&mut buf).unwrap();
        assert_eq!(
            ContainerSetSlot::decode_body(&mut PacketReader::new(&buf)).unwrap(),
            css
        );

        buf.clear();
        let eq = SetEquipment {
            entity_id: 1,
            equipment: vec![
                EquipmentEntry {
                    slot: 0,
                    item: ItemStack::Empty,
                },
                EquipmentEntry {
                    slot: 7,
                    item: ItemStack::Empty,
                },
            ],
        };
        eq.encode(&mut buf).unwrap();
        assert_eq!(&buf[..], &[1, 0x80, 0, 7, 0]);
        assert_eq!(
            SetEquipment::decode_body(&mut PacketReader::new(&buf)).unwrap(),
            eq
        );

        buf.clear();
        let click = ContainerClickC2S {
            container_id: 300,
            state_id: 129,
            slot: -999,
            button: -1,
            click_type: ClickType::Pickup,
            changed_slots: vec![
                ChangedSlot {
                    slot: 1,
                    stack: hashed(),
                },
                ChangedSlot {
                    slot: 2,
                    stack: HashedStack::Empty,
                },
            ],
            carried_item: hashed(),
        };
        click.encode_body(&mut buf).unwrap();
        assert_eq!(
            ContainerClickC2S::decode(&mut PacketReader::new(&buf)).unwrap(),
            click
        );

        buf.clear();
        let ui = UseItem {
            hand: InteractionHand::OffHand,
            sequence: 7,
            yaw: 90.0,
            pitch: -15.0,
        };
        ui.encode_body(&mut buf).unwrap();
        assert_eq!(UseItem::decode(&mut PacketReader::new(&buf)).unwrap(), ui);

        buf.clear();
        let inter = Interact {
            entity_id: 55,
            hand: InteractionHand::MainHand,
            location: DVec3::ZERO,
            using_secondary_action: true,
        };
        inter.encode_body(&mut buf).unwrap();
        assert_eq!(
            Interact::decode(&mut PacketReader::new(&buf)).unwrap(),
            inter
        );

        buf.clear();
        let atk = Attack { entity_id: 55 };
        atk.encode_body(&mut buf).unwrap();
        assert_eq!(Attack::decode(&mut PacketReader::new(&buf)).unwrap(), atk);
    }

    fn all_122_components() -> Vec<DataComponent> {
        let tmpl = ItemStackTemplate {
            item_id: 1,
            count: 2,
            patch: DataComponentPatch::default(),
        };
        let txt = TextComponent::literal("hello");
        let sound = SoundHolder::Registry(0);
        let holder_set = HolderSet::Tag(id("minecraft:planks"));
        let mut block_state = BTreeMap::new();
        block_state.insert("facing".into(), "north".into());
        let mut debug_props = BTreeMap::new();
        debug_props.insert(id("minecraft:light"), "level".into());
        let mut map_decs = BTreeMap::new();
        map_decs.insert(
            JavaString::from_text("home"),
            MapDecoration {
                kind: id("minecraft:frame"),
                x: 12.5,
                z: -4.25,
                rotation: 90.0,
            },
        );
        let mut nbt_pred_map = BTreeMap::new();
        nbt_pred_map.insert(JavaString::from_text("flag"), DfuNbt::Int(7));
        let effect = PotionEffect {
            effect: MobEffectRef::new(1).unwrap(),
            details: MobEffectDetails {
                amplifier: 0,
                duration: 200,
                ambient: false,
                show_particles: true,
                show_icon: true,
                hidden_effect: None,
            },
        };
        let firework = FireworkExplosion {
            shape: FireworkShape::Star,
            colors: vec![0x00FF_0000],
            fade_colors: vec![0x0000_00FF],
            has_trail: true,
            has_twinkle: false,
        };
        let block_pred = BlockPredicate {
            blocks: Some(HolderSet::Direct(vec![1, 2])),
            state: Some(StatePropertiesPredicate {
                properties: vec![PropertyMatcher {
                    name: "level".into(),
                    value: PropertyValueMatcher::Exact("15".into()),
                }],
            }),
            nbt: Some(ComponentNbtPredicate { tag: nbt_pred_map }),
            components: DataComponentMatchers {
                exact: DataComponentExactPredicate {
                    components: vec![DataComponent::MaxStackSize(16)],
                },
                partial: vec![
                    ComponentPredicate::Damage {
                        durability: IntBounds {
                            min: Some(1),
                            max: Some(10),
                        },
                        damage: IntBounds::default(),
                    },
                    ComponentPredicate::AnyValue(0),
                ],
            },
        };
        let lock_pred = ItemPredicate {
            items: Some(NamedHolderSet::Direct(vec![id("minecraft:tripwire_hook")])),
            count: IntBounds {
                min: Some(1),
                max: Some(1),
            },
            components: vec![PersistentComponentValue::Damage(3)],
            predicates: vec![
                ComponentPredicate::AnyValue(component_ids::CUSTOM_NAME),
                ComponentPredicate::Damage {
                    durability: IntBounds {
                        min: Some(1),
                        max: None,
                    },
                    damage: IntBounds::default(),
                },
            ],
        };
        let mut list = all_components();
        list.extend(vec![
            DataComponent::MaxDamage(250),
            DataComponent::Damage(12),
            DataComponent::UseEffects(UseEffects {
                can_sprint: true,
                interact_vibrations: false,
                speed_multiplier: 0.75,
            }),
            DataComponent::MinimumAttackCharge(0.5),
            DataComponent::DamageType(DamageTypeRef::new(0).unwrap()),
            DataComponent::Rarity(ItemRarity::Rare),
            DataComponent::CanPlaceOn(AdventureModePredicate {
                predicates: vec![block_pred.clone()],
            }),
            DataComponent::CanBreak(AdventureModePredicate {
                predicates: vec![block_pred],
            }),
            DataComponent::AttributeModifiers(vec![AttributeModifierEntry {
                attribute: AttributeRef::new(0).unwrap(),
                modifier: AttributeModifier {
                    id: id("minecraft:base_attack_damage"),
                    amount: 6.0,
                    operation: AttributeOperation::AddValue,
                },
                slot: EquipmentSlotGroup::MainHand,
                display: AttributeDisplay::Override(Box::new(txt.clone())),
            }]),
            DataComponent::RepairCost(3),
            DataComponent::CreativeSlotLock,
            DataComponent::IntangibleProjectile,
            DataComponent::Food(FoodProperties {
                nutrition: 4,
                saturation: 2.4,
                can_always_eat: true,
            }),
            DataComponent::Consumable(Consumable {
                consume_seconds: 1.6,
                animation: ItemUseAnimation::Eat,
                sound: sound.clone(),
                has_consume_particles: true,
                on_consume_effects: vec![ConsumeEffect::ClearAllEffects],
            }),
            DataComponent::UseRemainder(Box::new(tmpl.clone())),
            DataComponent::UseCooldown(UseCooldown {
                seconds: 2.5,
                cooldown_group: Some(id("minecraft:pearl")),
            }),
            DataComponent::DamageResistant(holder_set.clone()),
            DataComponent::Weapon(Weapon {
                item_damage_per_attack: 1,
                disable_blocking_for_seconds: 5.0,
            }),
            DataComponent::AttackRange(AttackRange {
                min_reach: 0.0,
                max_reach: 3.0,
                min_creative_reach: 0.0,
                max_creative_reach: 5.0,
                hitbox_margin: 0.3,
                mob_factor: 1.0,
            }),
            DataComponent::Enchantable(15),
            DataComponent::Repairable(holder_set.clone()),
            DataComponent::Glider,
            DataComponent::TooltipStyle(id("minecraft:custom")),
            DataComponent::DeathProtection(vec![ConsumeEffect::ApplyEffects {
                effects: vec![effect.clone()],
                probability: 1.0,
            }]),
            DataComponent::BlocksAttacks(BlocksAttacks {
                block_delay_seconds: 0.25,
                disable_cooldown_scale: 1.0,
                damage_reductions: vec![DamageReduction {
                    horizontal_blocking_angle: 90.0,
                    damage_type: Some(holder_set.clone()),
                    base: 0.0,
                    factor: 1.0,
                }],
                item_damage: ItemDamageFunction {
                    threshold: 3.0,
                    base: 1.0,
                    factor: 1.0,
                },
                bypassed_by: None,
                block_sound: Some(sound.clone()),
                disable_sound: None,
            }),
            DataComponent::PiercingWeapon(PiercingWeapon {
                deals_knockback: true,
                dismounts: false,
                sound: Some(sound.clone()),
                hit_sound: None,
            }),
            DataComponent::KineticWeapon(KineticWeapon {
                contact_cooldown_ticks: 10,
                delay_ticks: 2,
                dismount_conditions: Some(KineticCondition {
                    max_duration_ticks: 20,
                    min_speed: 1.0,
                    min_relative_speed: 0.5,
                }),
                knockback_conditions: None,
                damage_conditions: None,
                forward_movement: 0.2,
                damage_multiplier: 1.5,
                sound: None,
                hit_sound: Some(sound.clone()),
            }),
            DataComponent::AttackAnimation(SwingAnimation {
                animation: SwingAnimationType::Whack,
                duration: 6,
            }),
            DataComponent::InteractAnimation(SwingAnimation {
                animation: SwingAnimationType::Stab,
                duration: 4,
            }),
            DataComponent::AdditionalTradeCost(-2),
            DataComponent::BlockTransformer(BlockTransformerRef::new(0).unwrap()),
            DataComponent::VillagerFood(3),
            DataComponent::StoredEnchantments(vec![(2, 4)]),
            DataComponent::Dye(DyeColor::Cyan),
            DataComponent::MapId(42),
            DataComponent::MapDecorations(MapDecorations { entries: map_decs }),
            DataComponent::MapPostProcessing(MapPostProcessing::Scale),
            DataComponent::ChargedProjectiles(vec![tmpl.clone()]),
            DataComponent::BundleContents(vec![tmpl.clone()]),
            DataComponent::PotionContents(PotionContents {
                potion: Some(PotionRef::new(0).unwrap()),
                custom_color: Some(0x0011_2233),
                custom_effects: vec![effect],
                custom_name: Some("brew".into()),
            }),
            DataComponent::PotionDurationScale(0.5),
            DataComponent::SuspiciousStewEffects(vec![StewEffect {
                effect: MobEffectRef::new(1).unwrap(),
                duration: 160,
            }]),
            DataComponent::WritableBookContent(vec![FilterableString {
                raw: "page1".into(),
                filtered: None,
            }]),
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: FilterableString {
                    raw: "Book".into(),
                    filtered: None,
                },
                author: "Alex".into(),
                generation: 1,
                pages: vec![FilterableComponent {
                    raw: txt.clone(),
                    filtered: Some(txt.clone()),
                }],
                resolved: true,
            }),
            DataComponent::Trim(ArmorTrim {
                material: RegistryHolder::Direct(TrimMaterial {
                    palette_id: id("minecraft:amethyst"),
                    description: txt.clone(),
                }),
                pattern: RegistryHolder::Direct(TrimPattern {
                    asset_id: id("minecraft:coast"),
                    description: txt.clone(),
                    decal: false,
                }),
            }),
            DataComponent::DebugStickState(DebugStickState {
                properties: debug_props,
            }),
            DataComponent::EntityData(EntityData {
                kind: EntityTypeRef::new(1).unwrap(),
                tag: compound(),
            }),
            DataComponent::BucketEntityData(compound()),
            DataComponent::BlockEntityData(BlockEntityData {
                kind: BlockEntityTypeRef::new(1).unwrap(),
                tag: compound(),
            }),
            DataComponent::Instrument(RegistryHolder::Direct(Instrument {
                sound_event: sound.clone(),
                use_duration: 7.0,
                range: 256.0,
                durability_damage: 1,
                description: txt.clone(),
            })),
            DataComponent::ProvidesTrimMaterial(RegistryHolder::Reference(2)),
            DataComponent::OminousBottleAmplifier(4),
            DataComponent::JukeboxPlayable(RegistryHolder::Direct(JukeboxSong {
                sound_event: sound.clone(),
                description: txt.clone(),
                length_in_seconds: 178.0,
                comparator_output: 13,
            })),
            DataComponent::ProvidesBannerPatterns(holder_set.clone()),
            DataComponent::Recipes(vec![id("minecraft:oak_planks")]),
            DataComponent::LodestoneTracker(LodestoneTracker {
                target: Some(GlobalPos {
                    dimension: id("minecraft:overworld"),
                    pos: BlockPos::new(1, 64, -2),
                }),
                tracked: true,
            }),
            DataComponent::FireworkExplosion(firework.clone()),
            DataComponent::Fireworks(Fireworks {
                flight_duration: 2,
                explosions: vec![firework],
            }),
            DataComponent::NoteBlockSound(id("minecraft:entity.creeper.primed")),
            DataComponent::BannerPatterns(vec![BannerPatternLayer {
                pattern: RegistryHolder::Reference(0),
                color: DyeColor::Red,
            }]),
            DataComponent::BaseColor(DyeColor::Blue),
            DataComponent::PotDecorations(PotDecorations {
                back: Some(tmpl.clone()),
                left: None,
                right: None,
                front: Some(tmpl.clone()),
            }),
            DataComponent::Container(vec![Some(tmpl.clone()), None]),
            DataComponent::BlockState(block_state),
            DataComponent::Bees(vec![BeeOccupant {
                entity_data: EntityData {
                    kind: EntityTypeRef::new(1).unwrap(),
                    tag: compound(),
                },
                ticks_in_hive: 100,
                min_ticks_in_hive: 2400,
            }]),
            DataComponent::SulfurCubeContent(Box::new(tmpl)),
            DataComponent::Lock(LockCode(lock_pred)),
            DataComponent::ContainerLoot(SeededContainerLoot {
                loot_table: id("minecraft:chests/simple_dungeon"),
                seed: 12345,
            }),
            DataComponent::BreakSound(sound),
            DataComponent::Compostable(ResolvableInt::Constant(30)),
            DataComponent::CookingFuel(CookingFuel {
                burn_time: ResolvableInt::Constant(200),
                speed_multiplier: ResolvableFloat::Constant(1.0),
            }),
            DataComponent::BrewingFuel(BrewingFuel {
                uses: ResolvableInt::Reference(id("minecraft:blaze")),
                speed_multiplier: ResolvableFloat::Reference(id("minecraft:fast")),
            }),
            DataComponent::MobVisibility(MobVisibility {
                targeting_entity_types: holder_set,
                visibility: 0.5,
            }),
            DataComponent::VillagerVariant(VillagerTypeRef::new(0).unwrap()),
            DataComponent::WolfVariant(WolfVariantRef::new(0).unwrap()),
            DataComponent::WolfSoundVariant(WolfSoundVariantRef::new(0).unwrap()),
            DataComponent::WolfCollar(DyeColor::Red),
            DataComponent::FoxVariant(FoxVariant::Snow),
            DataComponent::SalmonSize(SalmonSize::Large),
            DataComponent::ParrotVariant(ParrotVariant::Blue),
            DataComponent::TropicalFishPattern(TropicalFishPattern::Betty),
            DataComponent::TropicalFishBaseColor(DyeColor::Orange),
            DataComponent::TropicalFishPatternColor(DyeColor::White),
            DataComponent::MooshroomVariant(MooshroomVariant::Brown),
            DataComponent::RabbitVariant(RabbitVariant::Evil),
            DataComponent::PigVariant(PigVariantRef::new(0).unwrap()),
            DataComponent::PigSoundVariant(PigSoundVariantRef::new(0).unwrap()),
            DataComponent::CowVariant(CowVariantRef::new(0).unwrap()),
            DataComponent::CowSoundVariant(CowSoundVariantRef::new(0).unwrap()),
            DataComponent::ChickenVariant(ChickenVariantRef::new(0).unwrap()),
            DataComponent::ChickenSoundVariant(ChickenSoundVariantRef::new(0).unwrap()),
            DataComponent::ZombieNautilusVariant(ZombieNautilusVariantRef::new(0).unwrap()),
            DataComponent::FrogVariant(FrogVariantRef::new(0).unwrap()),
            DataComponent::HorseVariant(HorseVariant::Black),
            DataComponent::PaintingVariant(RegistryHolder::Direct(PaintingVariant {
                width: 2,
                height: 1,
                asset_id: id("minecraft:kebab"),
                title: Some(txt.clone()),
                author: None,
            })),
            DataComponent::LlamaVariant(LlamaVariant::White),
            DataComponent::AxolotlVariant(AxolotlVariant::Blue),
            DataComponent::CatVariant(CatVariantRef::new(0).unwrap()),
            DataComponent::CatSoundVariant(CatSoundVariantRef::new(0).unwrap()),
            DataComponent::CatCollar(DyeColor::Lime),
            DataComponent::SheepColor(DyeColor::Pink),
            DataComponent::ShulkerColor(DyeColor::Purple),
            DataComponent::ProvidesPotteryPattern(PotteryPatternRef::new(0).unwrap()),
            DataComponent::SignTextFront(SignText {
                messages: [txt.clone(), txt.clone(), txt.clone(), txt.clone()],
                filtered_messages: Some([txt.clone(), txt.clone(), txt.clone(), txt.clone()]),
                color: DyeColor::Black,
                has_glowing_text: true,
            }),
            DataComponent::SignTextBack(SignText {
                messages: [txt.clone(), txt.clone(), txt.clone(), txt],
                filtered_messages: None,
                color: DyeColor::White,
                has_glowing_text: false,
            }),
            DataComponent::Waxed,
            DataComponent::CushionColor(DyeColor::Yellow),
        ]);
        list
    }

    #[test]
    fn all_122_data_components_wire_roundtrip() {
        let components = all_122_components();
        assert_eq!(components.len(), 122);
        let mut ids: Vec<i32> = components.iter().map(DataComponent::id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..=121).collect::<Vec<_>>());
        for component in components {
            let mut body = BytesMut::new();
            component.write_typed(&mut body).unwrap();
            let decoded = DataComponent::decode_typed_exact(&body).unwrap();
            assert_eq!(decoded, component, "component id {}", component.id());
        }
    }

    #[test]
    fn component_predicate_either_wire_bytes_and_persistent_any_value() {
        // Concrete predicate (Either.left => 0x01 + VarInt(0..=14) + DFU NBT)
        let concrete = ComponentPredicate::Damage {
            durability: IntBounds::default(),
            damage: IntBounds::default(),
        };
        let mut concrete_bytes = BytesMut::new();
        concrete.write_at(&mut concrete_bytes, 0).unwrap();
        assert_eq!(&concrete_bytes[..], &[0x01, 0x00, 0x0A, 0x00]);
        let mut r = PacketReader::new(&concrete_bytes);
        assert_eq!(ComponentPredicate::read_at(&mut r, 0).unwrap(), concrete);
        assert!(r.is_empty());

        // AnyValue presence predicate (Either.right => 0x00 + VarInt(0..=121) + DFU NBT {})
        let any_custom_data = ComponentPredicate::AnyValue(0);
        let mut any_bytes = BytesMut::new();
        any_custom_data.write_at(&mut any_bytes, 0).unwrap();
        assert_eq!(&any_bytes[..], &[0x00, 0x00, 0x0A, 0x00]);
        let mut r = PacketReader::new(&any_bytes);
        assert_eq!(
            ComponentPredicate::read_at(&mut r, 0).unwrap(),
            any_custom_data
        );
        assert!(r.is_empty());

        let any_max = ComponentPredicate::AnyValue(121);
        let mut any_max_bytes = BytesMut::new();
        any_max.write_at(&mut any_max_bytes, 0).unwrap();
        assert_eq!(&any_max_bytes[..], &[0x00, 121, 0x0A, 0x00]);
        let mut r = PacketReader::new(&any_max_bytes);
        assert_eq!(ComponentPredicate::read_at(&mut r, 0).unwrap(), any_max);
        assert!(r.is_empty());

        // Concrete(0=damage) and AnyValue(0=custom_data) share numeric id 0 but
        // have distinct (is_any_value, id) dedup keys and must NOT collide.
        let matchers = DataComponentMatchers {
            exact: DataComponentExactPredicate::default(),
            partial: vec![concrete.clone(), any_custom_data.clone(), any_max.clone()],
        };
        let mut mb = BytesMut::new();
        matchers.write_at(&mut mb, 0).unwrap();
        assert_eq!(
            &mb[..],
            &[
                0x00, // exact count = 0
                0x03, // partial count = 3
                0x01, 0x00, 0x0A, 0x00, // Concrete(0=damage) + {}
                0x00, 0x00, 0x0A, 0x00, // AnyValue(0=custom_data) + {}
                0x00, 121, 0x0A, 0x00,  // AnyValue(121=cushion/color) + {}
            ]
        );
        let mut mr = PacketReader::new(&mb);
        assert_eq!(DataComponentMatchers::read_at(&mut mr, 0).unwrap(), matchers);
        assert!(mr.is_empty());

        // Persistent DFU ItemPredicate must accept all 122 data_component_type names
        // mapped to {} (non-predicate names decode as AnyValue; predicate names that
        // also accept {} decode as Concrete when keys overlap in MC's Codec.either).
        for (cid, &name) in DATA_COMPONENT_TYPE_NAMES.iter().enumerate() {
            if PREDICATE_NAMES.contains(&name) {
                continue;
            }
            let pred = ItemPredicate {
                items: None,
                count: IntBounds::default(),
                components: Vec::new(),
                predicates: vec![ComponentPredicate::AnyValue(cid as i32)],
            };
            let dfu = pred.to_predicate(0).unwrap();
            let round = ItemPredicate::from_predicate(dfu, 0).unwrap();
            assert_eq!(round, pred, "persistent AnyValue for {name} (id {cid})");
        }
        // Duplicate (is_any_value, id) still fails closed on both branches.
        let dup_concrete = DataComponentMatchers {
            exact: DataComponentExactPredicate::default(),
            partial: vec![concrete.clone(), concrete],
        };
        assert!(dup_concrete.write_at(&mut BytesMut::new(), 0).is_err());
        let dup_any = DataComponentMatchers {
            exact: DataComponentExactPredicate::default(),
            partial: vec![any_custom_data.clone(), any_custom_data],
        };
        assert!(dup_any.write_at(&mut BytesMut::new(), 0).is_err());
    }

    #[test]
    fn component_predicate_rejects_out_of_range_ids_on_both_either_branches() {
        // Concrete branch (0x01): valid is 0..=14; 15 and -1 must fail closed.
        for bad_concrete in [&[0x01u8, 15, 0x0A, 0x00][..], &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x0A, 0x00][..]] {
            let mut r = PacketReader::new(bad_concrete);
            assert!(ComponentPredicate::read_at(&mut r, 0).is_err());
        }
        // AnyValue branch (0x00): valid is 0..=121; 122 and -1 must fail closed.
        for bad_any in [&[0x00u8, 122, 0x0A, 0x00][..], &[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x0A, 0x00][..]] {
            let mut r = PacketReader::new(bad_any);
            assert!(ComponentPredicate::read_at(&mut r, 0).is_err());
        }
        // Non-empty compound payload on AnyValue branch must fail closed.
        let non_empty_any = [0x00u8, 0x00, 0x0A, 0x01, 0x00, 0x01, b'a', 0x01, 0x00];
        assert!(ComponentPredicate::read_at(&mut PacketReader::new(&non_empty_any), 0).is_err());
        // Out-of-range AnyValue on encode must also fail closed.
        assert!(ComponentPredicate::AnyValue(-1).write_at(&mut BytesMut::new(), 0).is_err());
        assert!(ComponentPredicate::AnyValue(122).write_at(&mut BytesMut::new(), 0).is_err());
    }

    #[test]
    fn typed_data_component_ids_reject_unknown_and_negative() {
        let mut valid = BytesMut::new();
        write_varint(component_ids::UNBREAKABLE, &mut valid);
        assert_eq!(
            DataComponent::decode_typed_exact(&valid).unwrap(),
            DataComponent::Unbreakable
        );

        for unsupported in [-1, 122, i32::MAX] {
            let mut body = BytesMut::new();
            write_varint(unsupported, &mut body);
            assert!(matches!(
                DataComponent::decode_typed_exact(&body),
                Err(ProtocolError::InvalidDiscriminant { value, .. }) if value == unsupported
            ));
            assert!(matches!(
                DataComponent::read_payload(unsupported, &mut PacketReader::new(&[])),
                Err(ProtocolError::InvalidDiscriminant { value, .. }) if value == unsupported
            ));
        }
    }

    #[test]
    fn item_stack_template_recursion_respects_depth_boundary() {
        // Each parent is a real ItemStackTemplate with one USE_REMAINDER
        // component; the terminal stack has an empty patch. At most 33 parents.
        fn nested_wire(parents: usize) -> BytesMut {
            let mut wire = BytesMut::new();
            for _ in 0..parents {
                for value in [1, 1, 1, 0, component_ids::USE_REMAINDER] {
                    write_varint(value, &mut wire);
                }
            }
            for value in [1, 1, 0, 0] {
                write_varint(value, &mut wire);
            }
            wire
        }

        let at_limit = nested_wire(32);
        let mut reader = PacketReader::new(&at_limit);
        let decoded = ItemStackTemplate::read(&mut reader).unwrap();
        assert!(reader.is_empty());
        let mut child = &decoded;
        for _ in 0..32 {
            assert_eq!((child.item_id, child.count), (1, 1));
            assert!(child.patch.removed.is_empty());
            match child.patch.added.as_slice() {
                [DataComponent::UseRemainder(next)] => child = next,
                other => panic!("expected one nested remainder, got {other:?}"),
            }
        }
        assert!(child.patch.added.is_empty() && child.patch.removed.is_empty());
        let mut reencoded = BytesMut::new();
        decoded.write(&mut reencoded).unwrap();
        assert_eq!(reencoded, at_limit);

        let beyond_limit = nested_wire(33);
        assert!(matches!(
            ItemStackTemplate::read(&mut PacketReader::new(&beyond_limit)),
            Err(ProtocolError::LengthExceedsLimit { len: 33, max: 32 })
        ));
        let too_deep = ItemStackTemplate {
            item_id: 1,
            count: 1,
            patch: DataComponentPatch {
                added: vec![DataComponent::UseRemainder(Box::new(decoded))],
                removed: vec![],
            },
        };
        assert!(matches!(
            too_deep.write(&mut BytesMut::new()),
            Err(ProtocolError::LengthExceedsLimit { len: 33, max: 32 })
        ));
    }

    #[test]
    fn typed_damage_rejects_negative_varint_on_both_wire_directions() {
        for damage in [0, 42] {
            let mut body = BytesMut::new();
            write_varint(component_ids::DAMAGE, &mut body);
            write_varint(damage, &mut body);
            assert_eq!(
                DataComponent::decode_typed_exact(&body).unwrap(),
                DataComponent::Damage(damage)
            );
        }
        let mut negative = BytesMut::new();
        write_varint(component_ids::DAMAGE, &mut negative);
        write_varint(-1, &mut negative);
        assert!(matches!(
            DataComponent::decode_typed_exact(&negative),
            Err(ProtocolError::InvalidDiscriminant { value: -1, .. })
        ));
        assert!(matches!(
            DataComponent::Damage(-1).write_typed(&mut BytesMut::new()),
            Err(ProtocolError::InvalidDiscriminant { value: -1, .. })
        ));
    }

    #[test]
    fn item_text_components_reject_nontext_nbt_roots() {
        // A structurally valid anonymous TAG_Int is not a text component.
        let nontext = nbt(&[3, 0, 0, 0, 7]);
        assert_eq!(nontext.root_type(), 3);
        let valid = text();
        for (id, prefix, expected) in [
            (component_ids::CUSTOM_NAME, &[][..], DataComponent::CustomName(valid.clone())),
            (component_ids::LORE, &[1][..], DataComponent::Lore(vec![valid.clone()])),
        ] {
            let mut body = BytesMut::new();
            write_varint(id, &mut body);
            body.extend_from_slice(prefix);
            body.extend_from_slice(valid.as_bytes());
            assert_eq!(DataComponent::decode_typed_exact(&body).unwrap(), expected);

            let mut bad = BytesMut::new();
            write_varint(id, &mut bad);
            bad.extend_from_slice(prefix);
            bad.extend_from_slice(nontext.as_bytes());
            assert!(matches!(
                DataComponent::decode_typed_exact(&bad),
                Err(ProtocolError::InvalidDiscriminant { value: 3, .. })
            ));
        }
        for bad in [
            DataComponent::CustomName(nontext.clone()),
            DataComponent::Lore(vec![nontext]),
        ] {
            assert!(matches!(
                bad.write_typed(&mut BytesMut::new()),
                Err(ProtocolError::InvalidDiscriminant { value: 3, .. })
            ));
        }
    }

    #[test]
    fn container_component_enforces_256_slot_wire_limit() {
        // A complete, bounded payload with each slot encoded as absent.
        fn empty_container_wire(count: usize) -> BytesMut {
            let mut wire = BytesMut::new();
            write_varint(component_ids::CONTAINER, &mut wire);
            write_varint(count as i32, &mut wire);
            for _ in 0..count {
                wire.put_u8(0);
            }
            wire
        }

        let valid = DataComponent::Container(vec![None; 256]);
        let wire = empty_container_wire(256);
        assert_eq!(DataComponent::decode_typed_exact(&wire).unwrap(), valid);
        let mut encoded = BytesMut::new();
        valid.write_typed(&mut encoded).unwrap();
        assert_eq!(encoded, wire);

        assert!(matches!(
            DataComponent::decode_typed_exact(&empty_container_wire(257)),
            Err(ProtocolError::LengthExceedsLimit { len: 257, max: 256 })
        ));
        assert!(matches!(
            DataComponent::Container(vec![None; 257]).write_typed(&mut BytesMut::new()),
            Err(ProtocolError::LengthExceedsLimit { len: 257, max: 256 })
        ));
    }

    #[test]
    fn s11k_inventory_packet_codecs_263_exact_layout(){
        assert_eq!([Attack::PACKET_ID,ContainerClickC2S::PACKET_ID,ContainerCloseC2S::PACKET_ID,Interact::PACKET_ID,
            SetCarriedItemC2S::PACKET_ID,UseItem::PACKET_ID],[1,18,19,26,54,67]);
        assert_eq!(crate::generated::registries::item::by_id(1),Some("minecraft:stone"));
        assert_eq!(data_component_type::by_id(0),Some("minecraft:custom_data"));
        assert_eq!(data_component_type::by_id(6),Some("minecraft:custom_name"));
        let hashed=HashedStack::Present{item_id:1,count:2,added_hashes:vec![(0,-2)],removed:vec![6]};
        let click=ContainerClickC2S{container_id:300,state_id:129,slot:-999,button:-1,click_type:ClickType::QuickCraft,
            changed_slots:vec![ChangedSlot{slot:2,stack:hashed}],carried_item:HashedStack::Empty};
        let expected=[0xac,2,0x81,1,0xfc,0x19,0xff,5,1,0,2,1,1,2,1,0,0xff,0xff,0xff,0xfe,1,6,0];
        let mut wire=BytesMut::new();click.encode_body(&mut wire).unwrap();assert_eq!(wire.as_ref(),&expected);
        assert_eq!(ContainerClickC2S::decode(&mut PacketReader::new(&expected)).unwrap(),click);
        for cut in 0..expected.len(){assert!(ContainerClickC2S::decode(&mut PacketReader::new(&expected[..cut])).is_err());}
        let interact=Interact{entity_id:300,hand:InteractionHand::MainHand,location:DVec3::new(1.0,0.0,0.0),using_secondary_action:true};
        wire.clear();interact.encode_body(&mut wire).unwrap();
        // LpVec3 Java pack: scale=1, qx=32766, qy=qz=16383, low 2
        // bytes followed by big-endian high 4 bytes.
        let expected=[0xac,2,0,0xf1,0xff,0x7f,0xfe,0xff,0xff,1];
        assert_eq!(wire.as_ref(),&expected);
        assert_eq!(Interact::decode(&mut PacketReader::new(&expected)).unwrap(),interact);
        let use_item=UseItem{hand:InteractionHand::OffHand,sequence:300,yaw:1.5,pitch:-2.5};
        wire.clear();use_item.encode_body(&mut wire).unwrap();
        assert_eq!(wire.as_ref(),&[1,0xac,2,0x3f,0xc0,0,0,0xc0,0x20,0,0]);
        assert_eq!(UseItem::decode(&mut PacketReader::new(&wire)).unwrap(),use_item);
        assert!(HashedStack::decode_exact(&[1,0xfa,0x0c,1,0,0]).is_err(),"out-of-registry item 1658");
        assert!(HashedStack::decode_exact(&[1,1,2,1,122,0,0,0,0,0]).is_err(),"out-of-registry component 122");
    }
}
