use super::*;
use crate::types::{PacketReader, ProtocolResult, write_varint};
use bytes::BytesMut;

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ItemRarity {
    Common = 0,
    Uncommon = 1,
    Rare = 2,
    Epic = 3,
}
impl ItemRarity {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Common),
            1 => Ok(Self::Uncommon),
            2 => Ok(Self::Rare),
            3 => Ok(Self::Epic),
            v => Err(invalid("ItemRarity", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum DyeColor {
    White = 0,
    Orange = 1,
    Magenta = 2,
    LightBlue = 3,
    Yellow = 4,
    Lime = 5,
    Pink = 6,
    Gray = 7,
    LightGray = 8,
    Cyan = 9,
    Purple = 10,
    Blue = 11,
    Brown = 12,
    Green = 13,
    Red = 14,
    Black = 15,
}
impl DyeColor {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::White),
            1 => Ok(Self::Orange),
            2 => Ok(Self::Magenta),
            3 => Ok(Self::LightBlue),
            4 => Ok(Self::Yellow),
            5 => Ok(Self::Lime),
            6 => Ok(Self::Pink),
            7 => Ok(Self::Gray),
            8 => Ok(Self::LightGray),
            9 => Ok(Self::Cyan),
            10 => Ok(Self::Purple),
            11 => Ok(Self::Blue),
            12 => Ok(Self::Brown),
            13 => Ok(Self::Green),
            14 => Ok(Self::Red),
            15 => Ok(Self::Black),
            v => Err(invalid("DyeColor", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SwingAnimationType {
    None = 0,
    Whack = 1,
    Stab = 2,
}
impl SwingAnimationType {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::None),
            1 => Ok(Self::Whack),
            2 => Ok(Self::Stab),
            v => Err(invalid("SwingAnimationType", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum MapPostProcessing {
    Lock = 0,
    Scale = 1,
}
impl MapPostProcessing {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Lock),
            1 => Ok(Self::Scale),
            v => Err(invalid("MapPostProcessing", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum FireworkShape {
    SmallBall = 0,
    LargeBall = 1,
    Star = 2,
    Creeper = 3,
    Burst = 4,
}
impl FireworkShape {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::SmallBall),
            1 => Ok(Self::LargeBall),
            2 => Ok(Self::Star),
            3 => Ok(Self::Creeper),
            4 => Ok(Self::Burst),
            v => Err(invalid("FireworkShape", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum FoxVariant {
    Red = 0,
    Snow = 1,
}
impl FoxVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Red),
            1 => Ok(Self::Snow),
            v => Err(invalid("FoxVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SalmonSize {
    Small = 0,
    Medium = 1,
    Large = 2,
}
impl SalmonSize {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Small),
            1 => Ok(Self::Medium),
            2 => Ok(Self::Large),
            v => Err(invalid("SalmonSize", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ParrotVariant {
    RedBlue = 0,
    Blue = 1,
    Green = 2,
    YellowBlue = 3,
    Gray = 4,
}
impl ParrotVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::RedBlue),
            1 => Ok(Self::Blue),
            2 => Ok(Self::Green),
            3 => Ok(Self::YellowBlue),
            4 => Ok(Self::Gray),
            v => Err(invalid("ParrotVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum TropicalFishPattern {
    Kob = 0,
    Sunstreak = 256,
    Snooper = 512,
    Dasher = 768,
    Brinely = 1024,
    Spotty = 1280,
    Flopper = 1,
    Stripey = 257,
    Glitter = 513,
    Blockfish = 769,
    Betty = 1025,
    Clayfish = 1281,
}
impl TropicalFishPattern {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Kob),
            256 => Ok(Self::Sunstreak),
            512 => Ok(Self::Snooper),
            768 => Ok(Self::Dasher),
            1024 => Ok(Self::Brinely),
            1280 => Ok(Self::Spotty),
            1 => Ok(Self::Flopper),
            257 => Ok(Self::Stripey),
            513 => Ok(Self::Glitter),
            769 => Ok(Self::Blockfish),
            1025 => Ok(Self::Betty),
            1281 => Ok(Self::Clayfish),
            v => Err(invalid("TropicalFishPattern", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum MooshroomVariant {
    Red = 0,
    Brown = 1,
}
impl MooshroomVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Red),
            1 => Ok(Self::Brown),
            v => Err(invalid("MooshroomVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RabbitVariant {
    Brown = 0,
    White = 1,
    Black = 2,
    WhiteSplotched = 3,
    Gold = 4,
    Salt = 5,
    Evil = 99,
}
impl RabbitVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Brown),
            1 => Ok(Self::White),
            2 => Ok(Self::Black),
            3 => Ok(Self::WhiteSplotched),
            4 => Ok(Self::Gold),
            5 => Ok(Self::Salt),
            99 => Ok(Self::Evil),
            v => Err(invalid("RabbitVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum HorseVariant {
    White = 0,
    Creamy = 1,
    Chestnut = 2,
    Brown = 3,
    Black = 4,
    Gray = 5,
    DarkBrown = 6,
}
impl HorseVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::White),
            1 => Ok(Self::Creamy),
            2 => Ok(Self::Chestnut),
            3 => Ok(Self::Brown),
            4 => Ok(Self::Black),
            5 => Ok(Self::Gray),
            6 => Ok(Self::DarkBrown),
            v => Err(invalid("HorseVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum LlamaVariant {
    Creamy = 0,
    White = 1,
    Brown = 2,
    Gray = 3,
}
impl LlamaVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Creamy),
            1 => Ok(Self::White),
            2 => Ok(Self::Brown),
            3 => Ok(Self::Gray),
            v => Err(invalid("LlamaVariant", v)),
        }
    }
}

/// Java idMapper IDs. Arrow rejects malformed values rather than applying Java fallback normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum AxolotlVariant {
    Lucy = 0,
    Wild = 1,
    Gold = 2,
    Cyan = 3,
    Blue = 4,
}
impl AxolotlVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Lucy),
            1 => Ok(Self::Wild),
            2 => Ok(Self::Gold),
            3 => Ok(Self::Cyan),
            4 => Ok(Self::Blue),
            v => Err(invalid("AxolotlVariant", v)),
        }
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageTypeRef(i32);
impl DamageTypeRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "DamageTypeRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "DamageTypeRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MobEffectRef(i32);
impl MobEffectRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        // Contiguous static registry in pinned 26.3 registries.json (0..=39).
        if !(0..=39).contains(&id) {
            return Err(invalid("MobEffectRef", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "MobEffectRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PotionRef(i32);
impl PotionRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        // Contiguous static registry in pinned 26.3 registries.json (0..=45).
        if !(0..=45).contains(&id) {
            return Err(invalid("PotionRef", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "PotionRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VillagerTypeRef(i32);
impl VillagerTypeRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        // Contiguous static registry in pinned 26.3 registries.json (0..=6).
        if !(0..=6).contains(&id) {
            return Err(invalid("VillagerTypeRef", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "VillagerTypeRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WolfVariantRef(i32);
impl WolfVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "WolfVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "WolfVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WolfSoundVariantRef(i32);
impl WolfSoundVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "WolfSoundVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "WolfSoundVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PigVariantRef(i32);
impl PigVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "PigVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "PigVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PigSoundVariantRef(i32);
impl PigSoundVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "PigSoundVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "PigSoundVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CowVariantRef(i32);
impl CowVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "CowVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "CowVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CowSoundVariantRef(i32);
impl CowSoundVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "CowSoundVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "CowSoundVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChickenVariantRef(i32);
impl ChickenVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "ChickenVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "ChickenVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChickenSoundVariantRef(i32);
impl ChickenSoundVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "ChickenSoundVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "ChickenSoundVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZombieNautilusVariantRef(i32);
impl ZombieNautilusVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "ZombieNautilusVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "ZombieNautilusVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrogVariantRef(i32);
impl FrogVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "FrogVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "FrogVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatVariantRef(i32);
impl CatVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "CatVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "CatVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatSoundVariantRef(i32);
impl CatSoundVariantRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "CatSoundVariantRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "CatSoundVariantRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PotteryPatternRef(i32);
impl PotteryPatternRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "PotteryPatternRef")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "PotteryPatternRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityTypeRef(i32);
impl EntityTypeRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        // Contiguous static registry in pinned 26.3 registries.json (0..=160).
        if !(0..=160).contains(&id) {
            return Err(invalid("EntityTypeRef", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "EntityTypeRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}

/// Registry-session reference. Wire ID is retained, actual registry membership
/// requires RegistryFriendlyByteBuf-equivalent context not present in PacketReader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockEntityTypeRef(i32);
impl BlockEntityTypeRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        // Contiguous static registry in pinned 26.3 registries.json (0..=48).
        if !(0..=48).contains(&id) {
            return Err(invalid("BlockEntityTypeRef", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "BlockEntityTypeRef")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}
