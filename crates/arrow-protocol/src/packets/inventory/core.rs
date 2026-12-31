use crate::generated::registries::data_component_type;
use crate::nbt::NbtTag;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError,
    ProtocolResult, write_varint,
};
use bytes::{BufMut, Bytes, BytesMut};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) const MAX_PATCH: usize = 256;
pub(super) const MAX_LIST: usize = 4096;
pub(super) const MAX_LORE: usize = 256;
pub(super) const MAX_CHANGED_SLOTS: usize = 128;
pub(super) const MAX_PROPERTIES: usize = 16;
pub(super) const MAX_PROPERTY_NAME: usize = 64;
pub(super) const MAX_PROPERTY_SIGNATURE: usize = 1024;
pub(super) const MAX_NBT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_INVENTORY_BODY: usize = 8 * 1024 * 1024;
pub(super) const MAX_NBT_DEPTH: usize = 64;
pub(super) const MAX_NBT_NODES: usize = 262_144;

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

pub(super) fn invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}

pub(super) fn check_body_budget(n: usize) -> ProtocolResult<()> {
    if n > MAX_INVENTORY_BODY {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: MAX_INVENTORY_BODY,
        })
    } else {
        Ok(())
    }
}

pub(super) fn ensure_append(out: &BytesMut, n: usize) -> ProtocolResult<()> {
    let total = out
        .len()
        .checked_add(n)
        .ok_or(ProtocolError::LengthExceedsLimit {
            len: usize::MAX,
            max: MAX_INVENTORY_BODY,
        })?;
    check_body_budget(total)
}

pub(super) fn nonnegative(v: i32, field: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(invalid(field, v)) } else { Ok(v) }
}

pub(super) fn positive(v: i32, field: &'static str) -> ProtocolResult<i32> {
    if v <= 0 {
        Err(invalid(field, v))
    } else {
        Ok(v)
    }
}

pub(super) fn finite(f: f32, field: &'static str) -> ProtocolResult<f32> {
    if f.is_finite() {
        Ok(f)
    } else {
        Err(invalid(field, f.to_bits() as i32))
    }
}

pub(super) fn read_nonnegative(
    r: &mut PacketReader<'_>,
    field: &'static str,
) -> ProtocolResult<i32> {
    nonnegative(r.read_varint()?, field)
}

pub(super) fn read_len(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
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

pub(super) fn put_nonnegative(
    out: &mut BytesMut,
    v: i32,
    field: &'static str,
) -> ProtocolResult<()> {
    write_varint(nonnegative(v, field)?, out);
    Ok(())
}

pub(super) fn put_len(out: &mut BytesMut, n: usize, max: usize) -> ProtocolResult<()> {
    if n > max || n > i32::MAX as usize {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    write_varint(n as i32, out);
    Ok(())
}

pub(super) fn put_string(out: &mut BytesMut, s: &str, max_chars: usize) -> ProtocolResult<()> {
    ensure_append(out, s.len().saturating_add(5))?;
    PacketWriter::new(out).write_string(s, max_chars)
}

pub(super) fn put_float(out: &mut BytesMut, f: f32, field: &'static str) -> ProtocolResult<()> {
    out.put_u32(finite(f, field)?.to_bits());
    Ok(())
}

pub(super) fn put_opt<T>(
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

pub(super) fn read_vec<'a, T>(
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

pub(super) fn put_vec<T>(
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

pub(super) fn unique_ids(
    ids: impl IntoIterator<Item = i32>,
    field: &'static str,
) -> ProtocolResult<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        nonnegative(id, field)?;
        if !seen.insert(id) {
            return Err(invalid(field, id));
        }
    }
    Ok(())
}

pub(super) fn atomic_write(
    out: &mut BytesMut,
    f: impl FnOnce(&mut BytesMut) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut tmp)?;
    check_body_budget(tmp.len())?;
    out.extend_from_slice(&tmp);
    Ok(())
}

pub(super) fn finish_reader(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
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

    pub(super) fn write(&self, out: &mut BytesMut, root: NbtRoot) -> ProtocolResult<()> {
        self.check_root(root)?;
        ensure_append(out, self.as_bytes().len())?;
        out.extend_from_slice(self.as_bytes());
        Ok(())
    }

    pub(super) fn read(r: &mut PacketReader<'_>, root: NbtRoot) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        scan_nbt(r)?;
        let consumed = before.len() - r.remaining();
        let value = Self(Bytes::copy_from_slice(&before[..consumed]));
        value.check_root(root)?;
        Ok(value)
    }
}

#[derive(Clone, Copy)]
pub(super) enum NbtRoot {
    Compound,
    Text,
}

pub(super) fn scan_nbt(r: &mut PacketReader<'_>) -> ProtocolResult<()> {
    let start_rem = r.remaining();
    let kind = r.read_u8()?;
    let mut nodes_left = MAX_NBT_NODES;
    scan_nbt_payload(r, kind, 0, start_rem, &mut nodes_left)
}

pub(super) fn nbt_limit(r: &PacketReader<'_>, start_rem: usize) -> ProtocolResult<()> {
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

pub(super) fn nbt_string(r: &mut PacketReader<'_>) -> ProtocolResult<()> {
    let n = usize::from(r.read_u16()?);
    r.read_bytes(n)?;
    Ok(())
}

pub(super) fn nbt_count(r: &mut PacketReader<'_>, cap: usize) -> ProtocolResult<usize> {
    let n = nonnegative(r.read_i32()?, "NBT count")? as usize;
    if n > cap {
        Err(ProtocolError::LengthExceedsLimit { len: n, max: cap })
    } else {
        Ok(n)
    }
}

pub(super) fn scan_nbt_payload(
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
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

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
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

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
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

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        unique_ids(
            self.hidden_components.iter().copied(),
            "hidden component ID",
        )?;
        out.put_u8(u8::from(self.hide_tooltip));
        put_vec(out, &self.hidden_components, MAX_PATCH, |w, id| {
            put_nonnegative(w, *id, "hidden component ID")
        })
    }

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let hide_tooltip = r.read_bool()?;
        let hidden_components =
            read_vec(r, MAX_PATCH, |r| read_nonnegative(r, "hidden component ID"))?;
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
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

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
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

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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

pub(super) fn write_properties(
    out: &mut BytesMut,
    props: &[ProfileProperty],
) -> ProtocolResult<()> {
    put_vec(out, props, MAX_PROPERTIES, |w, p| {
        put_string(w, &p.name, MAX_PROPERTY_NAME)?;
        put_string(w, &p.value, DEFAULT_MAX_STRING_CHARS)?;
        put_opt(w, p.signature.as_ref(), |w, s| {
            put_string(w, s, MAX_PROPERTY_SIGNATURE)
        })
    })
}

pub(super) fn read_properties(r: &mut PacketReader<'_>) -> ProtocolResult<Vec<ProfileProperty>> {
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
    pub(super) fn write(self, out: &mut BytesMut) {
        out.put_u8(u8::from(matches!(self, Self::Slim)));
    }

    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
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
