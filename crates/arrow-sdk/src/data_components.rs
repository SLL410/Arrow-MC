#![forbid(unsafe_code)]

//! Protocol 777 registry IDs and an SDK-local, canonical component patch format.
//!
//! DCP1 is deliberately NOT the vanilla item-stack stream codec. The supplied
//! registry establishes IDs and keys, not the nested network serializers.
//! Value kinds are SDK representation categories rather than Mojang wire types.
//! Actual 26.3 named server JAR field layouts (inner SHA-256
//! A362163EEC5D1612D520772BC16E5B39C09E3B234FDC045F56BF544284EE8AE6)
//! and 26.3 registries/components reports define the logical types below.
//! Registry references are canonical keys; inline holders are supported where
//! the corresponding direct value representation is implemented. DCP1 does not
//! resolve registry values or claim protocol-777 network serializer parity.
//! RawNbt is only for the four explicit arbitrary-NBT components. Structured
//! nested NBT is represented as a typed tag tree, not a data-component blob.
//!
//! Layout: magic[4], added_count:u32, removed_count:u32, sorted additions
//! (id:u16, tag:u8, payload), sorted removals (id:u16). Integers and float
//! bits are LE; lengths are u32 byte/element counts. Text is exact UTF-8,
//! booleans are 0/1, and identifiers use ASCII namespace:path syntax.
//! List order is preserved; map keys and component IDs must strictly increase.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const DATA_COMPONENT_COUNT: usize = 122;
pub const MAX_COMPONENT_COUNT: usize = 4096;
pub const MAX_PATCH_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RAW_NBT_BYTES: usize = 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_IDENTIFIER_BYTES: usize = 512;
pub const MAX_SLOT_GROUP_BYTES: usize = 128;
const MAGIC: &[u8; 4] = b"DCP1";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComponentValueKind {
    Unit,
    Bool,
    I32,
    F32,
    Text,
    Identifier,
    Enchantments,
    CustomModelData,
    AttributeModifiers,
    PotionContents,
    DyedColor,
    Lore,
    OpaqueNbt,
    UseEffects,
    DamageType,
    Rarity,
    AdventurePredicate,
    TooltipDisplay,
    Food,
    Consumable,
    ItemTemplate,
    UseCooldown,
    RegistrySet,
    Tool,
    Weapon,
    AttackRange,
    Equippable,
    DeathProtection,
    BlocksAttacks,
    PiercingWeapon,
    KineticWeapon,
    SwingAnimation,
    RegistryRef,
    VillagerFood,
    DyeColor,
    MapDecorations,
    MapPostProcessing,
    ItemTemplates,
    StewEffects,
    WritableBook,
    WrittenBook,
    ArmorTrim,
    DebugStick,
    Instrument,
    TrimMaterial,
    JukeboxSong,
    ResourceList,
    LodestoneTracker,
    FireworkExplosion,
    Fireworks,
    Profile,
    BannerPatterns,
    PotDecorations,
    Container,
    BlockProperties,
    Bees,
    ItemPredicate,
    ContainerLoot,
    Sound,
    Compostable,
    CookingFuel,
    BrewingFuel,
    MobVisibility,
    FoxVariant,
    SalmonSize,
    ParrotVariant,
    TropicalFishPattern,
    MooshroomVariant,
    RabbitVariant,
    HorseVariant,
    LlamaVariant,
    AxolotlVariant,
    PotteryPattern,
    SignText,
}

// The registry is a single source of truth. Numeric lookup indexes a const
// array; key lookup is bounded literal dispatch without allocation or scans.
macro_rules! component_registry {
    ($($variant:ident = $id:literal, $key:literal, $kind:ident;)*) => {
        #[repr(u16)]
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
        pub enum DataComponentId {
            $($variant = $id,)*
        }

        impl DataComponentId {
            pub const ALL: [Self; DATA_COMPONENT_COUNT] = [$(Self::$variant,)*];
            pub fn from_protocol_id(id: u16) -> Option<Self> {
                Self::ALL.get(usize::from(id)).copied()
            }
            pub fn from_key(key: &str) -> Option<Self> {
                let local = key.strip_prefix("minecraft:").unwrap_or(key);
                if local.len() > 64 {
                    return None;
                }
                match local {
                    $($key => Some(Self::$variant),)*
                    _ => None,
                }
            }
            pub const fn protocol_id(self) -> u16 { self as u16 }
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => concat!("minecraft:", $key),)* }
            }
            pub const fn value_kind(self) -> ComponentValueKind {
                match self { $(Self::$variant => ComponentValueKind::$kind,)* }
            }
        }
    };
}
component_registry! {
    CustomData = 0, "custom_data", OpaqueNbt;
    MaxStackSize = 1, "max_stack_size", I32;
    MaxDamage = 2, "max_damage", I32;
    Damage = 3, "damage", I32;
    Unbreakable = 4, "unbreakable", Unit;
    UseEffects = 5, "use_effects", UseEffects;
    CustomName = 6, "custom_name", Text;
    MinimumAttackCharge = 7, "minimum_attack_charge", F32;
    DamageType = 8, "damage_type", DamageType;
    ItemName = 9, "item_name", Text;
    ItemModel = 10, "item_model", Identifier;
    Lore = 11, "lore", Lore;
    Rarity = 12, "rarity", Rarity;
    Enchantments = 13, "enchantments", Enchantments;
    CanPlaceOn = 14, "can_place_on", AdventurePredicate;
    CanBreak = 15, "can_break", AdventurePredicate;
    AttributeModifiers = 16, "attribute_modifiers", AttributeModifiers;
    CustomModelData = 17, "custom_model_data", CustomModelData;
    TooltipDisplay = 18, "tooltip_display", TooltipDisplay;
    RepairCost = 19, "repair_cost", I32;
    CreativeSlotLock = 20, "creative_slot_lock", Unit;
    EnchantmentGlintOverride = 21, "enchantment_glint_override", Bool;
    IntangibleProjectile = 22, "intangible_projectile", Unit;
    Food = 23, "food", Food;
    Consumable = 24, "consumable", Consumable;
    UseRemainder = 25, "use_remainder", ItemTemplate;
    UseCooldown = 26, "use_cooldown", UseCooldown;
    DamageResistant = 27, "damage_resistant", RegistrySet;
    Tool = 28, "tool", Tool;
    Weapon = 29, "weapon", Weapon;
    AttackRange = 30, "attack_range", AttackRange;
    Enchantable = 31, "enchantable", I32;
    Equippable = 32, "equippable", Equippable;
    Repairable = 33, "repairable", RegistrySet;
    Glider = 34, "glider", Unit;
    TooltipStyle = 35, "tooltip_style", Identifier;
    DeathProtection = 36, "death_protection", DeathProtection;
    BlocksAttacks = 37, "blocks_attacks", BlocksAttacks;
    PiercingWeapon = 38, "piercing_weapon", PiercingWeapon;
    KineticWeapon = 39, "kinetic_weapon", KineticWeapon;
    AttackAnimation = 40, "attack_animation", SwingAnimation;
    InteractAnimation = 41, "interact_animation", SwingAnimation;
    AdditionalTradeCost = 42, "additional_trade_cost", I32;
    BlockTransformer = 43, "block_transformer", RegistryRef;
    VillagerFood = 44, "villager_food", VillagerFood;
    StoredEnchantments = 45, "stored_enchantments", Enchantments;
    Dye = 46, "dye", DyeColor;
    DyedColor = 47, "dyed_color", DyedColor;
    MapId = 48, "map_id", I32;
    MapDecorations = 49, "map_decorations", MapDecorations;
    MapPostProcessing = 50, "map_post_processing", MapPostProcessing;
    ChargedProjectiles = 51, "charged_projectiles", ItemTemplates;
    BundleContents = 52, "bundle_contents", ItemTemplates;
    PotionContents = 53, "potion_contents", PotionContents;
    PotionDurationScale = 54, "potion_duration_scale", F32;
    SuspiciousStewEffects = 55, "suspicious_stew_effects", StewEffects;
    WritableBookContent = 56, "writable_book_content", WritableBook;
    WrittenBookContent = 57, "written_book_content", WrittenBook;
    Trim = 58, "trim", ArmorTrim;
    DebugStickState = 59, "debug_stick_state", DebugStick;
    EntityData = 60, "entity_data", OpaqueNbt;
    BucketEntityData = 61, "bucket_entity_data", OpaqueNbt;
    BlockEntityData = 62, "block_entity_data", OpaqueNbt;
    Instrument = 63, "instrument", Instrument;
    ProvidesTrimMaterial = 64, "provides_trim_material", TrimMaterial;
    OminousBottleAmplifier = 65, "ominous_bottle_amplifier", I32;
    JukeboxPlayable = 66, "jukebox_playable", JukeboxSong;
    ProvidesBannerPatterns = 67, "provides_banner_patterns", RegistrySet;
    Recipes = 68, "recipes", ResourceList;
    LodestoneTracker = 69, "lodestone_tracker", LodestoneTracker;
    FireworkExplosion = 70, "firework_explosion", FireworkExplosion;
    Fireworks = 71, "fireworks", Fireworks;
    Profile = 72, "profile", Profile;
    NoteBlockSound = 73, "note_block_sound", Identifier;
    BannerPatterns = 74, "banner_patterns", BannerPatterns;
    BaseColor = 75, "base_color", DyeColor;
    PotDecorations = 76, "pot_decorations", PotDecorations;
    Container = 77, "container", Container;
    BlockState = 78, "block_state", BlockProperties;
    Bees = 79, "bees", Bees;
    SulfurCubeContent = 80, "sulfur_cube_content", ItemTemplate;
    Lock = 81, "lock", ItemPredicate;
    ContainerLoot = 82, "container_loot", ContainerLoot;
    BreakSound = 83, "break_sound", Sound;
    Compostable = 84, "compostable", Compostable;
    CookingFuel = 85, "cooking_fuel", CookingFuel;
    BrewingFuel = 86, "brewing_fuel", BrewingFuel;
    MobVisibility = 87, "mob_visibility", MobVisibility;
    VillagerVariant = 88, "villager/variant", RegistryRef;
    WolfVariant = 89, "wolf/variant", RegistryRef;
    WolfSoundVariant = 90, "wolf/sound_variant", RegistryRef;
    WolfCollar = 91, "wolf/collar", DyeColor;
    FoxVariant = 92, "fox/variant", FoxVariant;
    SalmonSize = 93, "salmon/size", SalmonSize;
    ParrotVariant = 94, "parrot/variant", ParrotVariant;
    TropicalFishPattern = 95, "tropical_fish/pattern", TropicalFishPattern;
    TropicalFishBaseColor = 96, "tropical_fish/base_color", DyeColor;
    TropicalFishPatternColor = 97, "tropical_fish/pattern_color", DyeColor;
    MooshroomVariant = 98, "mooshroom/variant", MooshroomVariant;
    RabbitVariant = 99, "rabbit/variant", RabbitVariant;
    PigVariant = 100, "pig/variant", RegistryRef;
    PigSoundVariant = 101, "pig/sound_variant", RegistryRef;
    CowVariant = 102, "cow/variant", RegistryRef;
    CowSoundVariant = 103, "cow/sound_variant", RegistryRef;
    ChickenVariant = 104, "chicken/variant", RegistryRef;
    ChickenSoundVariant = 105, "chicken/sound_variant", RegistryRef;
    ZombieNautilusVariant = 106, "zombie_nautilus/variant", RegistryRef;
    FrogVariant = 107, "frog/variant", RegistryRef;
    HorseVariant = 108, "horse/variant", HorseVariant;
    PaintingVariant = 109, "painting/variant", RegistryRef;
    LlamaVariant = 110, "llama/variant", LlamaVariant;
    AxolotlVariant = 111, "axolotl/variant", AxolotlVariant;
    CatVariant = 112, "cat/variant", RegistryRef;
    CatSoundVariant = 113, "cat/sound_variant", RegistryRef;
    CatCollar = 114, "cat/collar", DyeColor;
    SheepColor = 115, "sheep/color", DyeColor;
    ShulkerColor = 116, "shulker/color", DyeColor;
    ProvidesPotteryPattern = 117, "provides_pottery_pattern", PotteryPattern;
    SignTextFront = 118, "sign_text_front", SignText;
    SignTextBack = 119, "sign_text_back", SignText;
    Waxed = 120, "waxed", Unit;
    CushionColor = 121, "cushion/color", DyeColor;
}
pub const ALL: [DataComponentId; DATA_COMPONENT_COUNT] = DataComponentId::ALL;

/// Logical operation; the DCP1 operation tags below are local-format tags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttributeOperation {
    AddValue,
    AddMultipliedBase,
    AddMultipliedTotal,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeModifierEntry {
    pub attribute: String,
    pub modifier_id: String,
    pub amount: f64,
    pub operation: AttributeOperation,
    // Logical slot-group name; native registry resolution is external.
    pub slot_group: String,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ComponentValue {
    Unit,
    Bool(bool),
    Int(i32),
    Float(f32),
    Text(String),
    TextList(Vec<String>),
    Identifier(String),
    ColorRgb(u32),
    Enchantments(BTreeMap<String, i32>),
    CustomModelData {
        floats: Vec<f32>,
        flags: Vec<bool>,
        strings: Vec<String>,
        colors: Vec<i32>,
    },
    AttributeModifiers(Vec<AttributeModifierEntry>),
    /// A bounded explicitly supplied NBT blob, allowed only for the four
    /// arbitrary compound components.
    RawNbt(Vec<u8>),
    /// Rich equivalent of the legacy literal Text value.
    RichText(RichText),
    RichLore(Vec<RichText>),
    UseEffects(UseEffects),
    DamageType(Holder<DamageTypeValue>),
    Rarity(Rarity),
    AdventurePredicate(AdventurePredicate),
    TooltipDisplay(TooltipDisplay),
    Food(Food),
    Consumable(Consumable),
    ItemTemplate(ItemTemplate),
    UseCooldown(UseCooldown),
    RegistrySet(RegistrySet),
    Tool(Tool),
    Weapon(Weapon),
    AttackRange(AttackRange),
    Equippable(Equippable),
    DeathProtection(DeathProtection),
    BlocksAttacks(BlocksAttacks),
    PiercingWeapon(PiercingWeapon),
    KineticWeapon(KineticWeapon),
    SwingAnimation(SwingAnimation),
    RegistryRef(ResourceId),
    VillagerFood(VillagerFood),
    DyeColor(DyeColor),
    MapDecorations(BTreeMap<String, MapDecoration>),
    MapPostProcessing(MapPostProcessing),
    ItemTemplates(Vec<ItemTemplate>),
    PotionContents(PotionContents),
    StewEffects(Vec<StewEffect>),
    WritableBook(WritableBook),
    WrittenBook(WrittenBook),
    ArmorTrim(Box<ArmorTrim>),
    DebugStick(BTreeMap<ResourceId, String>),
    Instrument(Holder<InstrumentValue>),
    TrimMaterial(Holder<TrimMaterialValue>),
    JukeboxSong(Holder<JukeboxSongValue>),
    ResourceList(Vec<ResourceId>),
    LodestoneTracker(LodestoneTracker),
    FireworkExplosion(FireworkExplosion),
    Fireworks(Fireworks),
    Profile(Profile),
    BannerPatterns(Vec<BannerLayer>),
    PotDecorations(PotDecorations),
    Container(ContainerContents),
    BlockProperties(BTreeMap<String, String>),
    Bees(Vec<BeeOccupant>),
    ItemPredicate(ItemPredicate),
    ContainerLoot(ContainerLoot),
    Sound(Holder<SoundValue>),
    Compostable(Compostable),
    CookingFuel(CookingFuel),
    BrewingFuel(BrewingFuel),
    MobVisibility(MobVisibility),
    FoxVariant(FoxVariant),
    SalmonSize(SalmonSize),
    ParrotVariant(ParrotVariant),
    TropicalFishPattern(TropicalFishPattern),
    MooshroomVariant(MooshroomVariant),
    RabbitVariant(RabbitVariant),
    HorseVariant(HorseVariant),
    LlamaVariant(LlamaVariant),
    AxolotlVariant(AxolotlVariant),
    PotteryPattern(Holder<PotteryPatternValue>),
    SignText(SignText),
}
impl ComponentValue {
    pub const fn value_kind(&self) -> ComponentValueKind {
        match self {
            Self::Unit => ComponentValueKind::Unit,
            Self::Bool(_) => ComponentValueKind::Bool,
            Self::Int(_) => ComponentValueKind::I32,
            Self::Float(_) => ComponentValueKind::F32,
            Self::Text(_) => ComponentValueKind::Text,
            Self::TextList(_) => ComponentValueKind::Lore,
            Self::Identifier(_) => ComponentValueKind::Identifier,
            Self::ColorRgb(_) => ComponentValueKind::DyedColor,
            Self::Enchantments(_) => ComponentValueKind::Enchantments,
            Self::CustomModelData { .. } => ComponentValueKind::CustomModelData,
            Self::AttributeModifiers(_) => ComponentValueKind::AttributeModifiers,
            Self::RawNbt(_) => ComponentValueKind::OpaqueNbt,
            Self::RichText(_) => ComponentValueKind::Text,
            Self::RichLore(_) => ComponentValueKind::Lore,
            Self::UseEffects(_) => ComponentValueKind::UseEffects,
            Self::DamageType(_) => ComponentValueKind::DamageType,
            Self::Rarity(_) => ComponentValueKind::Rarity,
            Self::AdventurePredicate(_) => ComponentValueKind::AdventurePredicate,
            Self::TooltipDisplay(_) => ComponentValueKind::TooltipDisplay,
            Self::Food(_) => ComponentValueKind::Food,
            Self::Consumable(_) => ComponentValueKind::Consumable,
            Self::ItemTemplate(_) => ComponentValueKind::ItemTemplate,
            Self::UseCooldown(_) => ComponentValueKind::UseCooldown,
            Self::RegistrySet(_) => ComponentValueKind::RegistrySet,
            Self::Tool(_) => ComponentValueKind::Tool,
            Self::Weapon(_) => ComponentValueKind::Weapon,
            Self::AttackRange(_) => ComponentValueKind::AttackRange,
            Self::Equippable(_) => ComponentValueKind::Equippable,
            Self::DeathProtection(_) => ComponentValueKind::DeathProtection,
            Self::BlocksAttacks(_) => ComponentValueKind::BlocksAttacks,
            Self::PiercingWeapon(_) => ComponentValueKind::PiercingWeapon,
            Self::KineticWeapon(_) => ComponentValueKind::KineticWeapon,
            Self::SwingAnimation(_) => ComponentValueKind::SwingAnimation,
            Self::RegistryRef(_) => ComponentValueKind::RegistryRef,
            Self::VillagerFood(_) => ComponentValueKind::VillagerFood,
            Self::DyeColor(_) => ComponentValueKind::DyeColor,
            Self::MapDecorations(_) => ComponentValueKind::MapDecorations,
            Self::MapPostProcessing(_) => ComponentValueKind::MapPostProcessing,
            Self::ItemTemplates(_) => ComponentValueKind::ItemTemplates,
            Self::PotionContents(_) => ComponentValueKind::PotionContents,
            Self::StewEffects(_) => ComponentValueKind::StewEffects,
            Self::WritableBook(_) => ComponentValueKind::WritableBook,
            Self::WrittenBook(_) => ComponentValueKind::WrittenBook,
            Self::ArmorTrim(_) => ComponentValueKind::ArmorTrim,
            Self::DebugStick(_) => ComponentValueKind::DebugStick,
            Self::Instrument(_) => ComponentValueKind::Instrument,
            Self::TrimMaterial(_) => ComponentValueKind::TrimMaterial,
            Self::JukeboxSong(_) => ComponentValueKind::JukeboxSong,
            Self::ResourceList(_) => ComponentValueKind::ResourceList,
            Self::LodestoneTracker(_) => ComponentValueKind::LodestoneTracker,
            Self::FireworkExplosion(_) => ComponentValueKind::FireworkExplosion,
            Self::Fireworks(_) => ComponentValueKind::Fireworks,
            Self::Profile(_) => ComponentValueKind::Profile,
            Self::BannerPatterns(_) => ComponentValueKind::BannerPatterns,
            Self::PotDecorations(_) => ComponentValueKind::PotDecorations,
            Self::Container(_) => ComponentValueKind::Container,
            Self::BlockProperties(_) => ComponentValueKind::BlockProperties,
            Self::Bees(_) => ComponentValueKind::Bees,
            Self::ItemPredicate(_) => ComponentValueKind::ItemPredicate,
            Self::ContainerLoot(_) => ComponentValueKind::ContainerLoot,
            Self::Sound(_) => ComponentValueKind::Sound,
            Self::Compostable(_) => ComponentValueKind::Compostable,
            Self::CookingFuel(_) => ComponentValueKind::CookingFuel,
            Self::BrewingFuel(_) => ComponentValueKind::BrewingFuel,
            Self::MobVisibility(_) => ComponentValueKind::MobVisibility,
            Self::FoxVariant(_) => ComponentValueKind::FoxVariant,
            Self::SalmonSize(_) => ComponentValueKind::SalmonSize,
            Self::ParrotVariant(_) => ComponentValueKind::ParrotVariant,
            Self::TropicalFishPattern(_) => ComponentValueKind::TropicalFishPattern,
            Self::MooshroomVariant(_) => ComponentValueKind::MooshroomVariant,
            Self::RabbitVariant(_) => ComponentValueKind::RabbitVariant,
            Self::HorseVariant(_) => ComponentValueKind::HorseVariant,
            Self::LlamaVariant(_) => ComponentValueKind::LlamaVariant,
            Self::AxolotlVariant(_) => ComponentValueKind::AxolotlVariant,
            Self::PotteryPattern(_) => ComponentValueKind::PotteryPattern,
            Self::SignText(_) => ComponentValueKind::SignText,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ComponentCodecError {
    BadMagic,
    Truncated,
    TrailingBytes,
    OversizedPatch,
    OversizedCount,
    OversizedBlob,
    UnknownId(u16),
    UnknownTag(u8),
    UnknownOperation(u8),
    DuplicateId(DataComponentId),
    ConflictingId(DataComponentId),
    DuplicateEnchantment,
    NonCanonicalOrder,
    WrongValueKind {
        id: DataComponentId,
        expected: ComponentValueKind,
        actual: ComponentValueKind,
    },
    InvalidBoolean(u8),
    NonFiniteFloat,
    InvalidColor(u32),
    InvalidUtf8,
    InvalidIdentifier,
    InvalidSlotGroup,
    InvalidValue(&'static str),
    NestingLimit,
}
impl fmt::Display for ComponentCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ComponentCodecError {}
type CodecResult<T> = Result<T, ComponentCodecError>;

/// Fields are private so callers cannot construct overlapping add/remove sets.
/// Missing from both means unchanged; removal is a tombstone, not Unit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DataComponentPatch {
    added: BTreeMap<DataComponentId, ComponentValue>,
    removed: BTreeSet<DataComponentId>,
}
impl DataComponentPatch {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn added(&self) -> &BTreeMap<DataComponentId, ComponentValue> {
        &self.added
    }
    pub fn removed(&self) -> &BTreeSet<DataComponentId> {
        &self.removed
    }
    pub fn set(
        &mut self,
        id: DataComponentId,
        value: ComponentValue,
    ) -> Result<(), ComponentCodecError> {
        validate(id, &value)?;
        self.replace_added(id, value);
        Ok(())
    }
    fn replace_added(&mut self, id: DataComponentId, value: ComponentValue) {
        self.removed.remove(&id);
        drop(self.added.insert(id, value));
    }
    pub fn remove(&mut self, id: DataComponentId) {
        drop(self.added.remove(&id));
        self.removed.insert(id);
    }

    /// Later operations win. Values absent from other remain unchanged.
    pub fn merge(&mut self, other: &Self) {
        for &id in &other.removed {
            self.remove(id);
        }
        for (&id, value) in &other.added {
            self.replace_added(id, value.clone());
        }
    }
    pub fn encode_patch(&self) -> Result<Vec<u8>, ComponentCodecError> {
        let mut out = Writer::new();
        self.write_into(&mut out)?;
        Ok(out.data)
    }
    fn write_into(&self, out: &mut Writer) -> CodecResult<()> {
        out.bytes(MAGIC)?;
        out.count(self.added.len())?;
        out.count(self.removed.len())?;
        for (&id, value) in &self.added {
            check_kind(id, value)?;
            if self.removed.contains(&id) {
                return Err(ComponentCodecError::ConflictingId(id));
            }
            out.u16(id.protocol_id())?;
            write_value(out, value)?;
        }
        for &id in &self.removed {
            out.u16(id.protocol_id())?;
        }
        Ok(())
    }
    pub fn decode_patch(bytes: &[u8]) -> Result<Self, ComponentCodecError> {
        if bytes.len() > MAX_PATCH_BYTES {
            return Err(ComponentCodecError::OversizedPatch);
        }
        let mut rd = Reader::new(bytes);
        let patch = Self::read_from(&mut rd)?;
        if rd.pos != bytes.len() {
            return Err(ComponentCodecError::TrailingBytes);
        }
        Ok(patch)
    }
    fn read_from(rd: &mut Reader<'_>) -> CodecResult<Self> {
        if rd.take(4)? != MAGIC {
            return Err(ComponentCodecError::BadMagic);
        }
        let added_count = rd.count()?;
        let removed_count = rd.count()?;
        // No valid patch can contain more than 122 distinct IDs.
        if added_count + removed_count > DATA_COMPONENT_COUNT {
            return Err(ComponentCodecError::OversizedCount);
        }
        let mut patch = Self::new();
        let mut prev = None;
        for _ in 0..added_count {
            let id = rd.id()?;
            if patch.added.contains_key(&id) {
                return Err(ComponentCodecError::DuplicateId(id));
            }
            strictly_increasing(prev, id)?;
            prev = Some(id);
            let value = read_value(rd)?;
            check_kind(id, &value)?;
            patch.replace_added(id, value);
        }
        prev = None;
        for _ in 0..removed_count {
            let id = rd.id()?;
            if patch.added.contains_key(&id) {
                return Err(ComponentCodecError::ConflictingId(id));
            }
            if patch.removed.contains(&id) {
                return Err(ComponentCodecError::DuplicateId(id));
            }
            strictly_increasing(prev, id)?;
            prev = Some(id);
            patch.remove(id);
        }
        Ok(patch)
    }
}
fn strictly_increasing<T: Ord>(previous: Option<T>, current: T) -> CodecResult<()> {
    if previous.is_some_and(|p| p >= current) {
        return Err(ComponentCodecError::NonCanonicalOrder);
    }
    Ok(())
}
fn check_count(n: usize) -> CodecResult<()> {
    if n > MAX_COMPONENT_COUNT {
        return Err(ComponentCodecError::OversizedCount);
    }
    Ok(())
}
fn check_blob(n: usize, limit: usize) -> CodecResult<()> {
    if n > limit {
        return Err(ComponentCodecError::OversizedBlob);
    }
    Ok(())
}
fn check_f32(value: f32) -> CodecResult<()> {
    if !value.is_finite() {
        return Err(ComponentCodecError::NonFiniteFloat);
    }
    Ok(())
}
fn check_f64(value: f64) -> CodecResult<()> {
    if !value.is_finite() {
        return Err(ComponentCodecError::NonFiniteFloat);
    }
    Ok(())
}
fn check_identifier(value: &str) -> CodecResult<()> {
    check_blob(value.len(), MAX_IDENTIFIER_BYTES)?;
    let Some((namespace, path)) = value.split_once(':') else {
        return Err(ComponentCodecError::InvalidIdentifier);
    };
    fn common(b: u8) -> bool {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
    }
    if namespace.is_empty()
        || path.is_empty()
        || !namespace.bytes().all(common)
        || !path.bytes().all(|b| common(b) || b == b'/')
    {
        return Err(ComponentCodecError::InvalidIdentifier);
    }
    Ok(())
}
fn check_slot_group(value: &str) -> CodecResult<()> {
    check_blob(value.len(), MAX_SLOT_GROUP_BYTES)?;
    // This is a logical name, not a resolved registry value.
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(ComponentCodecError::InvalidSlotGroup);
    }
    Ok(())
}
fn check_color(rgb: u32) -> CodecResult<()> {
    if rgb > 0x00ff_ffff {
        return Err(ComponentCodecError::InvalidColor(rgb));
    }
    Ok(())
}
fn check_kind(id: DataComponentId, value: &ComponentValue) -> CodecResult<()> {
    let expected = id.value_kind();
    let actual = value.value_kind();
    if expected != actual {
        return Err(ComponentCodecError::WrongValueKind {
            id,
            expected,
            actual,
        });
    }
    if matches!(value, ComponentValue::RawNbt(_))
        && !matches!(
            id,
            DataComponentId::CustomData
                | DataComponentId::EntityData
                | DataComponentId::BucketEntityData
                | DataComponentId::BlockEntityData
        )
    {
        return Err(ComponentCodecError::InvalidValue(
            "raw NBT not permitted for structured component",
        ));
    }
    // ID-local numeric constraints from the pinned DataComponents /
    // Enchantable / ItemEnchantments value codecs. Enforce on set, patch
    // write/read and exact nested predicate values, without guessing the
    // enclosing item's defaults (Damage alone, MaxDamage alone stay valid).
    if let ComponentValue::Int(n) = value {
        let valid = match id {
            DataComponentId::MaxStackSize => (1..=99).contains(n),
            DataComponentId::MaxDamage | DataComponentId::Enchantable => *n > 0,
            DataComponentId::Damage | DataComponentId::RepairCost => *n >= 0,
            _ => true,
        };
        if !valid {
            return Err(ComponentCodecError::InvalidValue("component integer range"));
        }
    }
    if let ComponentValue::Enchantments(levels) = value
        && levels.values().any(|level| !(1..=255).contains(level))
    {
        return Err(ComponentCodecError::InvalidValue("enchantment level range"));
    }
    Ok(())
}
fn validate(id: DataComponentId, value: &ComponentValue) -> CodecResult<()> {
    check_kind(id, value)?;
    match value {
        ComponentValue::Unit => Ok(()),
        ComponentValue::Bool(_) => Ok(()),
        ComponentValue::Int(_) => Ok(()),
        ComponentValue::Float(v) => check_f32(*v),
        ComponentValue::Text(v) => check_blob(v.len(), MAX_TEXT_BYTES),
        ComponentValue::TextList(v) => {
            check_count(v.len())?;
            for s in v {
                check_blob(s.len(), MAX_TEXT_BYTES)?;
            }
            Ok(())
        }
        ComponentValue::Identifier(v) => check_identifier(v),
        ComponentValue::ColorRgb(v) => check_color(*v),
        ComponentValue::Enchantments(v) => {
            check_count(v.len())?;
            for key in v.keys() {
                check_identifier(key)?;
            }
            Ok(())
        }
        ComponentValue::CustomModelData {
            floats,
            flags,
            strings,
            colors,
        } => {
            check_count(floats.len())?;
            check_count(flags.len())?;
            check_count(strings.len())?;
            check_count(colors.len())?;
            for &v in floats {
                check_f32(v)?;
            }
            for s in strings {
                check_blob(s.len(), MAX_TEXT_BYTES)?;
            }
            Ok(())
        }
        ComponentValue::AttributeModifiers(v) => {
            check_count(v.len())?;
            for entry in v {
                check_identifier(&entry.attribute)?;
                check_identifier(&entry.modifier_id)?;
                check_f64(entry.amount)?;
                check_slot_group(&entry.slot_group)?;
            }
            Ok(())
        }
        ComponentValue::RawNbt(v) => check_blob(v.len(), MAX_RAW_NBT_BYTES),
        typed => write_value(&mut Writer::new(), typed),
    }
}
struct Writer {
    data: Vec<u8>,
    depth: usize,
}

impl Writer {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            depth: 0,
        }
    }
    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> CodecResult<T>) -> CodecResult<T> {
        if self.depth >= 64 {
            return Err(ComponentCodecError::NestingLimit);
        }
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        res
    }
    fn bytes(&mut self, bytes: &[u8]) -> CodecResult<()> {
        let len = self
            .data
            .len()
            .checked_add(bytes.len())
            .ok_or(ComponentCodecError::OversizedPatch)?;
        if len > MAX_PATCH_BYTES {
            return Err(ComponentCodecError::OversizedPatch);
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }
    fn u8(&mut self, v: u8) -> CodecResult<()> {
        self.bytes(&[v])
    }
    fn u16(&mut self, v: u16) -> CodecResult<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> CodecResult<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn i32(&mut self, v: i32) -> CodecResult<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn f32(&mut self, v: f32) -> CodecResult<()> {
        check_f32(v)?;
        self.bytes(&v.to_le_bytes())
    }
    fn f64(&mut self, v: f64) -> CodecResult<()> {
        check_f64(v)?;
        self.bytes(&v.to_le_bytes())
    }
    fn boolean(&mut self, v: bool) -> CodecResult<()> {
        self.u8(u8::from(v))
    }
    fn count(&mut self, n: usize) -> CodecResult<()> {
        check_count(n)?;
        self.u32(u32::try_from(n).map_err(|_| ComponentCodecError::OversizedCount)?)
    }
    fn blob(&mut self, bytes: &[u8], limit: usize) -> CodecResult<()> {
        check_blob(bytes.len(), limit)?;
        self.u32(u32::try_from(bytes.len()).map_err(|_| ComponentCodecError::OversizedBlob)?)?;
        self.bytes(bytes)
    }
    fn text(&mut self, v: &str) -> CodecResult<()> {
        self.blob(v.as_bytes(), MAX_TEXT_BYTES)
    }
    fn identifier(&mut self, v: &str) -> CodecResult<()> {
        check_identifier(v)?;
        self.blob(v.as_bytes(), MAX_IDENTIFIER_BYTES)
    }
}
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            depth: 0,
        }
    }
    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> CodecResult<T>) -> CodecResult<T> {
        if self.depth >= 64 {
            return Err(ComponentCodecError::NestingLimit);
        }
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        res
    }
    fn take(&mut self, n: usize) -> CodecResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(ComponentCodecError::Truncated)?;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or(ComponentCodecError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }
    fn array<const N: usize>(&mut self) -> CodecResult<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| ComponentCodecError::Truncated)
    }
    fn u8(&mut self) -> CodecResult<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }
    fn u16(&mut self) -> CodecResult<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> CodecResult<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn i32(&mut self) -> CodecResult<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    fn f32(&mut self) -> CodecResult<f32> {
        let v = f32::from_le_bytes(self.array()?);
        check_f32(v)?;
        Ok(v)
    }
    fn f64(&mut self) -> CodecResult<f64> {
        let v = f64::from_le_bytes(self.array()?);
        check_f64(v)?;
        Ok(v)
    }
    fn boolean(&mut self) -> CodecResult<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(ComponentCodecError::InvalidBoolean(v)),
        }
    }
    fn count(&mut self) -> CodecResult<usize> {
        let n = usize::try_from(self.u32()?).map_err(|_| ComponentCodecError::OversizedCount)?;
        check_count(n)?;
        Ok(n)
    }
    fn blob(&mut self, limit: usize) -> CodecResult<&'a [u8]> {
        let n = usize::try_from(self.u32()?).map_err(|_| ComponentCodecError::OversizedBlob)?;
        check_blob(n, limit)?;
        self.take(n)
    }
    fn string(&mut self, limit: usize) -> CodecResult<String> {
        let bytes = self.blob(limit)?;
        let s = std::str::from_utf8(bytes).map_err(|_| ComponentCodecError::InvalidUtf8)?;
        Ok(s.to_owned())
    }
    fn text(&mut self) -> CodecResult<String> {
        self.string(MAX_TEXT_BYTES)
    }
    fn identifier(&mut self) -> CodecResult<String> {
        let v = self.string(MAX_IDENTIFIER_BYTES)?;
        check_identifier(&v)?;
        Ok(v)
    }
    fn id(&mut self) -> CodecResult<DataComponentId> {
        let v = self.u16()?;
        DataComponentId::from_protocol_id(v).ok_or(ComponentCodecError::UnknownId(v))
    }
    fn list<T>(&mut self, read: impl Fn(&mut Self) -> CodecResult<T>) -> CodecResult<Vec<T>> {
        let n = self.count()?;
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(read(self)?);
        }
        Ok(out)
    }
}
/// Internal typed DCP1 field codec, never a public escape hatch. Record
/// codecs explicitly order fields; maps are key-sorted, vectors preserve
/// order, option presence is a strict boolean. Recursive fields share the
/// same bounded reader/writer, including nested item templates.
trait FieldCodec: Sized {
    fn put(&self, out: &mut Writer) -> CodecResult<()>;
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self>;
}
macro_rules! field_primitive {
    ($t:ty,$w:ident,$r:ident) => {
        impl FieldCodec for $t {
            fn put(&self, out: &mut Writer) -> CodecResult<()> {
                out.$w(*self)
            }
            fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
                rd.$r()
            }
        }
    };
}
field_primitive!(u8, u8, u8);
field_primitive!(u16, u16, u16);
field_primitive!(u32, u32, u32);
field_primitive!(i32, i32, i32);
field_primitive!(f32, f32, f32);
field_primitive!(f64, f64, f64);
field_primitive!(bool, boolean, boolean);
macro_rules! signed_primitive {
    ($t:ty) => {
        impl FieldCodec for $t {
            fn put(&self, out: &mut Writer) -> CodecResult<()> {
                out.bytes(&self.to_le_bytes())
            }
            fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
                Ok(<$t>::from_le_bytes(rd.array()?))
            }
        }
    };
}
signed_primitive!(i8);
signed_primitive!(i16);
signed_primitive!(i64);
signed_primitive!(u64);
impl FieldCodec for [u8; 16] {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.bytes(self)
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.array()
    }
}
impl FieldCodec for String {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.text(self)
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.text()
    }
}
impl<T: FieldCodec> FieldCodec for Box<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| self.as_ref().put(w))
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| Ok(Box::new(T::get(r)?)))
    }
}
impl<T: FieldCodec> FieldCodec for Option<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        self.is_some().put(out)?;
        if let Some(v) = self {
            out.scoped(|w| v.put(w))?;
        }
        Ok(())
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        if bool::get(rd)? {
            rd.scoped(|r| Ok(Some(T::get(r)?)))
        } else {
            Ok(None)
        }
    }
}
impl<T: FieldCodec> FieldCodec for Vec<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.count(self.len())?;
        out.scoped(|w| {
            for v in self {
                v.put(w)?;
            }
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        let n = rd.count()?;
        rd.scoped(|r| {
            let mut out = Vec::new();
            for _ in 0..n {
                out.push(T::get(r)?);
            }
            Ok(out)
        })
    }
}
impl<K: FieldCodec + Ord, V: FieldCodec> FieldCodec for BTreeMap<K, V> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.count(self.len())?;
        out.scoped(|w| {
            for (k, v) in self {
                k.put(w)?;
                v.put(w)?;
            }
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        let n = rd.count()?;
        rd.scoped(|r| {
            let mut map = BTreeMap::new();
            for _ in 0..n {
                let k = K::get(r)?;
                if map.last_key_value().is_some_and(|(old, _)| old >= &k) {
                    return Err(ComponentCodecError::NonCanonicalOrder);
                }
                let v = V::get(r)?;
                map.insert(k, v);
            }
            Ok(map)
        })
    }
}
impl FieldCodec for DataComponentId {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.u16(self.protocol_id())
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.id()
    }
}
impl FieldCodec for DataComponentPatch {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| self.write_into(w))
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(Self::read_from)
    }
}
impl FieldCodec for AttributeOperation {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.u8(match self {
            Self::AddValue => 0,
            Self::AddMultipliedBase => 1,
            Self::AddMultipliedTotal => 2,
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        match rd.u8()? {
            0 => Ok(Self::AddValue),
            1 => Ok(Self::AddMultipliedBase),
            2 => Ok(Self::AddMultipliedTotal),
            v => Err(ComponentCodecError::UnknownOperation(v)),
        }
    }
}
/// Canonical resource key. Registry membership is the caller's responsibility.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResourceId(String);
impl ResourceId {
    pub fn new(key: impl Into<String>) -> Result<Self, ComponentCodecError> {
        let key = key.into();
        check_identifier(&key)?;
        Ok(Self(key))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl FieldCodec for ResourceId {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.identifier(&self.0)
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        Ok(Self(rd.identifier()?))
    }
}
/// Holder with actual typed direct value, not an opaque fallback.
#[derive(Clone, Debug, PartialEq)]
pub enum Holder<T> {
    Reference(ResourceId),
    Direct(T),
}
impl<T: FieldCodec> FieldCodec for Holder<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Reference(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Direct(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Reference(ResourceId::get(r)?)),
            1 => Ok(Self::Direct(T::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrySet {
    Tag(ResourceId),
    Elements(Vec<ResourceId>),
}
impl FieldCodec for RegistrySet {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        match self {
            Self::Tag(v) => {
                out.u8(0)?;
                v.put(out)
            }
            Self::Elements(v) => {
                if v.iter().collect::<BTreeSet<_>>().len() != v.len() {
                    return Err(ComponentCodecError::InvalidValue("duplicate holder"));
                }
                out.u8(1)?;
                v.put(out)
            }
        }
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        match rd.u8()? {
            0 => Ok(Self::Tag(ResourceId::get(rd)?)),
            1 => {
                let v = Vec::<ResourceId>::get(rd)?;
                if v.iter().collect::<BTreeSet<_>>().len() != v.len() {
                    return Err(ComponentCodecError::InvalidValue("duplicate holder"));
                }
                Ok(Self::Elements(v))
            }
            v => Err(ComponentCodecError::UnknownTag(v)),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Filterable<T> {
    pub raw: T,
    pub filtered: Option<T>,
}
impl<T: FieldCodec> FieldCodec for Filterable<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.raw.put(w)?;
            self.filtered.put(w)
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            Ok(Self {
                raw: T::get(r)?,
                filtered: Option::<T>::get(r)?,
            })
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct CountPredicate<T> {
    pub test: T,
    pub count: IntBounds,
}
impl<T: FieldCodec> FieldCodec for CountPredicate<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.test.put(w)?;
            self.count.put(w)
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            Ok(Self {
                test: T::get(r)?,
                count: IntBounds::get(r)?,
            })
        })
    }
}
/// The zero/single/multiple Java implementations serialize as collection
/// predicates; retain ordered entries and optional size constraints.
#[derive(Clone, Debug, PartialEq)]
pub struct CollectionPredicate<T> {
    pub contains: Option<Vec<T>>,
    pub counts: Option<Vec<CountPredicate<T>>>,
    pub size: Option<IntBounds>,
}
impl<T: FieldCodec> FieldCodec for CollectionPredicate<T> {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.contains.put(w)?;
            self.counts.put(w)?;
            self.size.put(w)
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            Ok(Self {
                contains: Option::<Vec<T>>::get(r)?,
                counts: Option::<Vec<CountPredicate<T>>>::get(r)?,
                size: Option::<IntBounds>::get(r)?,
            })
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum Rarity {
    Common,
    Uncommon,
    Rare,
    Epic,
}
impl FieldCodec for Rarity {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Common => w.u8(0),
            Self::Uncommon => w.u8(1),
            Self::Rare => w.u8(2),
            Self::Epic => w.u8(3),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Common),
            1 => Ok(Self::Uncommon),
            2 => Ok(Self::Rare),
            3 => Ok(Self::Epic),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum DyeColor {
    White,
    Orange,
    Magenta,
    LightBlue,
    Yellow,
    Lime,
    Pink,
    Gray,
    LightGray,
    Cyan,
    Purple,
    Blue,
    Brown,
    Green,
    Red,
    Black,
}
impl FieldCodec for DyeColor {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::White => w.u8(0),
            Self::Orange => w.u8(1),
            Self::Magenta => w.u8(2),
            Self::LightBlue => w.u8(3),
            Self::Yellow => w.u8(4),
            Self::Lime => w.u8(5),
            Self::Pink => w.u8(6),
            Self::Gray => w.u8(7),
            Self::LightGray => w.u8(8),
            Self::Cyan => w.u8(9),
            Self::Purple => w.u8(10),
            Self::Blue => w.u8(11),
            Self::Brown => w.u8(12),
            Self::Green => w.u8(13),
            Self::Red => w.u8(14),
            Self::Black => w.u8(15),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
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
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum ItemUseAnimation {
    None,
    Eat,
    Drink,
    Block,
    Bow,
    Trident,
    Crossbow,
    Spyglass,
    TootHorn,
    Brush,
    Bundle,
    Spear,
}
impl FieldCodec for ItemUseAnimation {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::None => w.u8(0),
            Self::Eat => w.u8(1),
            Self::Drink => w.u8(2),
            Self::Block => w.u8(3),
            Self::Bow => w.u8(4),
            Self::Trident => w.u8(5),
            Self::Crossbow => w.u8(6),
            Self::Spyglass => w.u8(7),
            Self::TootHorn => w.u8(8),
            Self::Brush => w.u8(9),
            Self::Bundle => w.u8(10),
            Self::Spear => w.u8(11),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::None),
            1 => Ok(Self::Eat),
            2 => Ok(Self::Drink),
            3 => Ok(Self::Block),
            4 => Ok(Self::Bow),
            5 => Ok(Self::Trident),
            6 => Ok(Self::Crossbow),
            7 => Ok(Self::Spyglass),
            8 => Ok(Self::TootHorn),
            9 => Ok(Self::Brush),
            10 => Ok(Self::Bundle),
            11 => Ok(Self::Spear),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum SwingAnimationType {
    None,
    Whack,
    Stab,
}
impl FieldCodec for SwingAnimationType {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::None => w.u8(0),
            Self::Whack => w.u8(1),
            Self::Stab => w.u8(2),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::None),
            1 => Ok(Self::Whack),
            2 => Ok(Self::Stab),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum EquipmentSlot {
    Mainhand,
    Offhand,
    Feet,
    Legs,
    Chest,
    Head,
    Body,
    Saddle,
}
impl FieldCodec for EquipmentSlot {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Mainhand => w.u8(0),
            Self::Offhand => w.u8(1),
            Self::Feet => w.u8(2),
            Self::Legs => w.u8(3),
            Self::Chest => w.u8(4),
            Self::Head => w.u8(5),
            Self::Body => w.u8(6),
            Self::Saddle => w.u8(7),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Mainhand),
            1 => Ok(Self::Offhand),
            2 => Ok(Self::Feet),
            3 => Ok(Self::Legs),
            4 => Ok(Self::Chest),
            5 => Ok(Self::Head),
            6 => Ok(Self::Body),
            7 => Ok(Self::Saddle),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum EquipmentSlotGroup {
    Any,
    Mainhand,
    Offhand,
    Hand,
    Feet,
    Legs,
    Chest,
    Head,
    Armor,
    Body,
    Saddle,
}
impl FieldCodec for EquipmentSlotGroup {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Any => w.u8(0),
            Self::Mainhand => w.u8(1),
            Self::Offhand => w.u8(2),
            Self::Hand => w.u8(3),
            Self::Feet => w.u8(4),
            Self::Legs => w.u8(5),
            Self::Chest => w.u8(6),
            Self::Head => w.u8(7),
            Self::Armor => w.u8(8),
            Self::Body => w.u8(9),
            Self::Saddle => w.u8(10),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Any),
            1 => Ok(Self::Mainhand),
            2 => Ok(Self::Offhand),
            3 => Ok(Self::Hand),
            4 => Ok(Self::Feet),
            5 => Ok(Self::Legs),
            6 => Ok(Self::Chest),
            7 => Ok(Self::Head),
            8 => Ok(Self::Armor),
            9 => Ok(Self::Body),
            10 => Ok(Self::Saddle),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum MapPostProcessing {
    Lock,
    Scale,
}
impl FieldCodec for MapPostProcessing {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Lock => w.u8(0),
            Self::Scale => w.u8(1),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Lock),
            1 => Ok(Self::Scale),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum FireworkShape {
    SmallBall,
    LargeBall,
    Star,
    Creeper,
    Burst,
}
impl FieldCodec for FireworkShape {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::SmallBall => w.u8(0),
            Self::LargeBall => w.u8(1),
            Self::Star => w.u8(2),
            Self::Creeper => w.u8(3),
            Self::Burst => w.u8(4),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::SmallBall),
            1 => Ok(Self::LargeBall),
            2 => Ok(Self::Star),
            3 => Ok(Self::Creeper),
            4 => Ok(Self::Burst),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum FoxVariant {
    Red,
    Snow,
}
impl FieldCodec for FoxVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Red => w.u8(0),
            Self::Snow => w.u8(1),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Red),
            1 => Ok(Self::Snow),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum SalmonSize {
    Small,
    Medium,
    Large,
}
impl FieldCodec for SalmonSize {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Small => w.u8(0),
            Self::Medium => w.u8(1),
            Self::Large => w.u8(2),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Small),
            1 => Ok(Self::Medium),
            2 => Ok(Self::Large),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum ParrotVariant {
    RedBlue,
    Blue,
    Green,
    YellowBlue,
    Gray,
}
impl FieldCodec for ParrotVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::RedBlue => w.u8(0),
            Self::Blue => w.u8(1),
            Self::Green => w.u8(2),
            Self::YellowBlue => w.u8(3),
            Self::Gray => w.u8(4),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::RedBlue),
            1 => Ok(Self::Blue),
            2 => Ok(Self::Green),
            3 => Ok(Self::YellowBlue),
            4 => Ok(Self::Gray),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum TropicalFishPattern {
    Kob,
    Sunstreak,
    Snooper,
    Dasher,
    Brinely,
    Spotty,
    Flopper,
    Stripey,
    Glitter,
    Blockfish,
    Betty,
    Clayfish,
}
impl FieldCodec for TropicalFishPattern {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Kob => w.u8(0),
            Self::Sunstreak => w.u8(1),
            Self::Snooper => w.u8(2),
            Self::Dasher => w.u8(3),
            Self::Brinely => w.u8(4),
            Self::Spotty => w.u8(5),
            Self::Flopper => w.u8(6),
            Self::Stripey => w.u8(7),
            Self::Glitter => w.u8(8),
            Self::Blockfish => w.u8(9),
            Self::Betty => w.u8(10),
            Self::Clayfish => w.u8(11),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Kob),
            1 => Ok(Self::Sunstreak),
            2 => Ok(Self::Snooper),
            3 => Ok(Self::Dasher),
            4 => Ok(Self::Brinely),
            5 => Ok(Self::Spotty),
            6 => Ok(Self::Flopper),
            7 => Ok(Self::Stripey),
            8 => Ok(Self::Glitter),
            9 => Ok(Self::Blockfish),
            10 => Ok(Self::Betty),
            11 => Ok(Self::Clayfish),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum MooshroomVariant {
    Red,
    Brown,
}
impl FieldCodec for MooshroomVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Red => w.u8(0),
            Self::Brown => w.u8(1),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Red),
            1 => Ok(Self::Brown),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum RabbitVariant {
    Brown,
    White,
    Black,
    WhiteSplotched,
    Gold,
    Salt,
    Evil,
}
impl FieldCodec for RabbitVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Brown => w.u8(0),
            Self::White => w.u8(1),
            Self::Black => w.u8(2),
            Self::WhiteSplotched => w.u8(3),
            Self::Gold => w.u8(4),
            Self::Salt => w.u8(5),
            Self::Evil => w.u8(6),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Brown),
            1 => Ok(Self::White),
            2 => Ok(Self::Black),
            3 => Ok(Self::WhiteSplotched),
            4 => Ok(Self::Gold),
            5 => Ok(Self::Salt),
            6 => Ok(Self::Evil),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum HorseVariant {
    White,
    Creamy,
    Chestnut,
    Brown,
    Black,
    Gray,
    DarkBrown,
}
impl FieldCodec for HorseVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::White => w.u8(0),
            Self::Creamy => w.u8(1),
            Self::Chestnut => w.u8(2),
            Self::Brown => w.u8(3),
            Self::Black => w.u8(4),
            Self::Gray => w.u8(5),
            Self::DarkBrown => w.u8(6),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::White),
            1 => Ok(Self::Creamy),
            2 => Ok(Self::Chestnut),
            3 => Ok(Self::Brown),
            4 => Ok(Self::Black),
            5 => Ok(Self::Gray),
            6 => Ok(Self::DarkBrown),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum LlamaVariant {
    Creamy,
    White,
    Brown,
    Gray,
}
impl FieldCodec for LlamaVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Creamy => w.u8(0),
            Self::White => w.u8(1),
            Self::Brown => w.u8(2),
            Self::Gray => w.u8(3),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Creamy),
            1 => Ok(Self::White),
            2 => Ok(Self::Brown),
            3 => Ok(Self::Gray),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum AxolotlVariant {
    Lucy,
    Wild,
    Gold,
    Cyan,
    Blue,
}
impl FieldCodec for AxolotlVariant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Lucy => w.u8(0),
            Self::Wild => w.u8(1),
            Self::Gold => w.u8(2),
            Self::Cyan => w.u8(3),
            Self::Blue => w.u8(4),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Lucy),
            1 => Ok(Self::Wild),
            2 => Ok(Self::Gold),
            3 => Ok(Self::Cyan),
            4 => Ok(Self::Blue),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum PlayerModelType {
    Slim,
    Wide,
}
impl FieldCodec for PlayerModelType {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Slim => w.u8(0),
            Self::Wide => w.u8(1),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Slim),
            1 => Ok(Self::Wide),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum DamageScaling {
    Never,
    WhenCausedByLivingNonPlayer,
    Always,
}
impl FieldCodec for DamageScaling {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Never => w.u8(0),
            Self::WhenCausedByLivingNonPlayer => w.u8(1),
            Self::Always => w.u8(2),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Never),
            1 => Ok(Self::WhenCausedByLivingNonPlayer),
            2 => Ok(Self::Always),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum DamageEffects {
    Hurt,
    Thorns,
    Drowning,
    Burning,
    Poking,
    Freezing,
}
impl FieldCodec for DamageEffects {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Hurt => w.u8(0),
            Self::Thorns => w.u8(1),
            Self::Drowning => w.u8(2),
            Self::Burning => w.u8(3),
            Self::Poking => w.u8(4),
            Self::Freezing => w.u8(5),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Hurt),
            1 => Ok(Self::Thorns),
            2 => Ok(Self::Drowning),
            3 => Ok(Self::Burning),
            4 => Ok(Self::Poking),
            5 => Ok(Self::Freezing),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum DeathMessageType {
    Default,
    FallVariants,
    IntentionalGameDesign,
}
impl FieldCodec for DeathMessageType {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Default => w.u8(0),
            Self::FallVariants => w.u8(1),
            Self::IntentionalGameDesign => w.u8(2),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Default),
            1 => Ok(Self::FallVariants),
            2 => Ok(Self::IntentionalGameDesign),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum NbtTag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    FloatBits(u32),
    DoubleBits(u64),
    ByteArray(Vec<i8>),
    String(String),
    List(NbtList),
    Compound(BTreeMap<String, NbtTag>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}
impl FieldCodec for NbtTag {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Byte(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Short(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::Int(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::Long(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::FloatBits(v) => {
                w.u8(4)?;
                v.put(w)
            }
            Self::DoubleBits(v) => {
                w.u8(5)?;
                v.put(w)
            }
            Self::ByteArray(v) => {
                w.u8(6)?;
                v.put(w)
            }
            Self::String(v) => {
                w.u8(7)?;
                v.put(w)
            }
            Self::List(v) => {
                w.u8(8)?;
                v.put(w)
            }
            Self::Compound(v) => {
                w.u8(9)?;
                v.put(w)
            }
            Self::IntArray(v) => {
                w.u8(10)?;
                v.put(w)
            }
            Self::LongArray(v) => {
                w.u8(11)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Byte(<i8>::get(r)?)),
            1 => Ok(Self::Short(<i16>::get(r)?)),
            2 => Ok(Self::Int(<i32>::get(r)?)),
            3 => Ok(Self::Long(<i64>::get(r)?)),
            4 => Ok(Self::FloatBits(<u32>::get(r)?)),
            5 => Ok(Self::DoubleBits(<u64>::get(r)?)),
            6 => Ok(Self::ByteArray(<Vec<i8>>::get(r)?)),
            7 => Ok(Self::String(<String>::get(r)?)),
            8 => Ok(Self::List(<NbtList>::get(r)?)),
            9 => Ok(Self::Compound(
                <BTreeMap<String, NbtTag> as FieldCodec>::get(r)?,
            )),
            10 => Ok(Self::IntArray(<Vec<i32>>::get(r)?)),
            11 => Ok(Self::LongArray(<Vec<i64>>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
impl NbtTag {
    fn tag_id(&self) -> u8 {
        match self {
            Self::Byte(_) => 1,
            Self::Short(_) => 2,
            Self::Int(_) => 3,
            Self::Long(_) => 4,
            Self::FloatBits(_) => 5,
            Self::DoubleBits(_) => 6,
            Self::ByteArray(_) => 7,
            Self::String(_) => 8,
            Self::List(_) => 9,
            Self::Compound(_) => 10,
            Self::IntArray(_) => 11,
            Self::LongArray(_) => 12,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct NbtList {
    pub element_tag: u8,
    pub values: Vec<NbtTag>,
}
impl FieldCodec for NbtList {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.element_tag <= 12
            && (self.element_tag != 0 || self.values.is_empty())
            && self.values.iter().all(|v| v.tag_id() == self.element_tag))
        {
            return Err(ComponentCodecError::InvalidValue("NbtList"));
        }
        out.scoped(|w| {
            self.element_tag.put(w)?;
            self.values.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                element_tag: <u8>::get(r)?,
                values: <Vec<NbtTag>>::get(r)?,
            };
            if !(value.element_tag <= 12
                && (value.element_tag != 0 || value.values.is_empty())
                && value.values.iter().all(|v| v.tag_id() == value.element_tag))
            {
                return Err(ComponentCodecError::InvalidValue("NbtList"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ItemTemplate {
    pub item: ResourceId,
    pub count: i32,
    pub components: DataComponentPatch,
}
impl FieldCodec for ItemTemplate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.count > 0) {
            return Err(ComponentCodecError::InvalidValue("ItemTemplate"));
        }
        out.scoped(|w| {
            self.item.put(w)?;
            self.count.put(w)?;
            self.components.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                item: <ResourceId>::get(r)?,
                count: <i32>::get(r)?,
                components: <DataComponentPatch>::get(r)?,
            };
            if !(value.count > 0) {
                return Err(ComponentCodecError::InvalidValue("ItemTemplate"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}
impl FieldCodec for ProfileProperty {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(!self.name.is_empty()) {
            return Err(ComponentCodecError::InvalidValue("ProfileProperty"));
        }
        out.scoped(|w| {
            self.name.put(w)?;
            self.value.put(w)?;
            self.signature.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                name: <String>::get(r)?,
                value: <String>::get(r)?,
                signature: <Option<String>>::get(r)?,
            };
            if !(!value.name.is_empty()) {
                return Err(ComponentCodecError::InvalidValue("ProfileProperty"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SkinTexture {
    pub id: ResourceId,
    pub texture_path: ResourceId,
}
impl FieldCodec for SkinTexture {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.id.put(w)?;
            self.texture_path.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                id: <ResourceId>::get(r)?,
                texture_path: <ResourceId>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SkinPatch {
    pub body: Option<SkinTexture>,
    pub cape: Option<SkinTexture>,
    pub elytra: Option<SkinTexture>,
    pub model: Option<PlayerModelType>,
}
impl FieldCodec for SkinPatch {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.body.put(w)?;
            self.cape.put(w)?;
            self.elytra.put(w)?;
            self.model.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                body: <Option<SkinTexture>>::get(r)?,
                cape: <Option<SkinTexture>>::get(r)?,
                elytra: <Option<SkinTexture>>::get(r)?,
                model: <Option<PlayerModelType>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PartialProfile {
    pub name: Option<String>,
    pub id: Option<[u8; 16]>,
    pub properties: Vec<ProfileProperty>,
}
impl FieldCodec for PartialProfile {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.name.put(w)?;
            self.id.put(w)?;
            self.properties.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                name: <Option<String>>::get(r)?,
                id: <Option<[u8; 16]>>::get(r)?,
                properties: <Vec<ProfileProperty>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct StaticProfile {
    pub name: String,
    pub id: [u8; 16],
    pub properties: Vec<ProfileProperty>,
}
impl FieldCodec for StaticProfile {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.name.put(w)?;
            self.id.put(w)?;
            self.properties.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                name: <String>::get(r)?,
                id: <[u8; 16]>::get(r)?,
                properties: <Vec<ProfileProperty>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileContents {
    DynamicName(String),
    DynamicId([u8; 16]),
    Static(StaticProfile),
    Partial(PartialProfile),
}
impl FieldCodec for ProfileContents {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::DynamicName(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::DynamicId(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::Static(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::Partial(v) => {
                w.u8(3)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::DynamicName(<String>::get(r)?)),
            1 => Ok(Self::DynamicId(<[u8; 16]>::get(r)?)),
            2 => Ok(Self::Static(<StaticProfile>::get(r)?)),
            3 => Ok(Self::Partial(<PartialProfile>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub contents: ProfileContents,
    pub skin_patch: SkinPatch,
}
impl FieldCodec for Profile {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.contents.put(w)?;
            self.skin_patch.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                contents: <ProfileContents>::get(r)?,
                skin_patch: <SkinPatch>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct AtlasSprite {
    pub atlas: ResourceId,
    pub sprite: ResourceId,
}
impl FieldCodec for AtlasSprite {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.atlas.put(w)?;
            self.sprite.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                atlas: <ResourceId>::get(r)?,
                sprite: <ResourceId>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerSprite {
    pub profile: Profile,
    pub hat: bool,
}
impl FieldCodec for PlayerSprite {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.profile.put(w)?;
            self.hat.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                profile: <Profile>::get(r)?,
                hat: <bool>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum FontDescription {
    Resource(ResourceId),
    AtlasSprite(AtlasSprite),
    PlayerSprite(PlayerSprite),
}
impl FieldCodec for FontDescription {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Resource(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::AtlasSprite(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::PlayerSprite(v) => {
                w.u8(2)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Resource(<ResourceId>::get(r)?)),
            1 => Ok(Self::AtlasSprite(<AtlasSprite>::get(r)?)),
            2 => Ok(Self::PlayerSprite(<PlayerSprite>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum TextArg {
    String(String),
    Integer(i64),
    Number(f64),
    Boolean(bool),
    Component(Box<RichText>),
}
impl FieldCodec for TextArg {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::String(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Integer(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::Number(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::Boolean(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::Component(v) => {
                w.u8(4)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::String(<String>::get(r)?)),
            1 => Ok(Self::Integer(<i64>::get(r)?)),
            2 => Ok(Self::Number(<f64>::get(r)?)),
            3 => Ok(Self::Boolean(<bool>::get(r)?)),
            4 => Ok(Self::Component(<Box<RichText>>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TranslatedText {
    pub key: String,
    pub fallback: Option<String>,
    pub args: Vec<TextArg>,
}
impl FieldCodec for TranslatedText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(!self.key.is_empty()) {
            return Err(ComponentCodecError::InvalidValue("TranslatedText"));
        }
        out.scoped(|w| {
            self.key.put(w)?;
            self.fallback.put(w)?;
            self.args.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                key: <String>::get(r)?,
                fallback: <Option<String>>::get(r)?,
                args: <Vec<TextArg>>::get(r)?,
            };
            if !(!value.key.is_empty()) {
                return Err(ComponentCodecError::InvalidValue("TranslatedText"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ScoreName {
    Literal(String),
    Selector(String),
}
impl FieldCodec for ScoreName {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Literal(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Selector(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Literal(<String>::get(r)?)),
            1 => Ok(Self::Selector(<String>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreText {
    pub name: ScoreName,
    pub objective: String,
}
impl FieldCodec for ScoreText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.name.put(w)?;
            self.objective.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                name: <ScoreName>::get(r)?,
                objective: <String>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SelectorText {
    pub selector: String,
    pub separator: Option<Box<RichText>>,
}
impl FieldCodec for SelectorText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.selector.put(w)?;
            self.separator.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                selector: <String>::get(r)?,
                separator: <Option<Box<RichText>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum NbtTextSource {
    Block(String),
    Entity(String),
    Storage(ResourceId),
}
impl FieldCodec for NbtTextSource {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Block(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Entity(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::Storage(v) => {
                w.u8(2)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Block(<String>::get(r)?)),
            1 => Ok(Self::Entity(<String>::get(r)?)),
            2 => Ok(Self::Storage(<ResourceId>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct NbtText {
    pub path: String,
    pub interpreting: bool,
    pub plain: bool,
    pub separator: Option<Box<RichText>>,
    pub source: NbtTextSource,
}
impl FieldCodec for NbtText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.path.put(w)?;
            self.interpreting.put(w)?;
            self.plain.put(w)?;
            self.separator.put(w)?;
            self.source.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                path: <String>::get(r)?,
                interpreting: <bool>::get(r)?,
                plain: <bool>::get(r)?,
                separator: <Option<Box<RichText>>>::get(r)?,
                source: <NbtTextSource>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ObjectInfo {
    Atlas(AtlasSprite),
    Player(PlayerSprite),
}
impl FieldCodec for ObjectInfo {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Atlas(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Player(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Atlas(<AtlasSprite>::get(r)?)),
            1 => Ok(Self::Player(<PlayerSprite>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectText {
    pub object: ObjectInfo,
    pub fallback: Option<Box<RichText>>,
}
impl FieldCodec for ObjectText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.object.put(w)?;
            self.fallback.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                object: <ObjectInfo>::get(r)?,
                fallback: <Option<Box<RichText>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum TextContent {
    Literal(String),
    Translate(TranslatedText),
    Keybind(String),
    Score(ScoreText),
    Selector(SelectorText),
    Nbt(NbtText),
    Object(ObjectText),
}
impl FieldCodec for TextContent {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Literal(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Translate(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::Keybind(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::Score(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::Selector(v) => {
                w.u8(4)?;
                v.put(w)
            }
            Self::Nbt(v) => {
                w.u8(5)?;
                v.put(w)
            }
            Self::Object(v) => {
                w.u8(6)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Literal(<String>::get(r)?)),
            1 => Ok(Self::Translate(<TranslatedText>::get(r)?)),
            2 => Ok(Self::Keybind(<String>::get(r)?)),
            3 => Ok(Self::Score(<ScoreText>::get(r)?)),
            4 => Ok(Self::Selector(<SelectorText>::get(r)?)),
            5 => Ok(Self::Nbt(<NbtText>::get(r)?)),
            6 => Ok(Self::Object(<ObjectText>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct CustomClick {
    pub id: ResourceId,
    pub payload: Option<NbtTag>,
}
impl FieldCodec for CustomClick {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.id.put(w)?;
            self.payload.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                id: <ResourceId>::get(r)?,
                payload: <Option<NbtTag>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ClickEvent {
    OpenUrl(String),
    OpenFile(String),
    RunCommand(String),
    SuggestCommand(String),
    ChangePage(i32),
    CopyToClipboard(String),
    ShowDialog(ResourceId),
    Custom(CustomClick),
}
impl FieldCodec for ClickEvent {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::OpenUrl(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::OpenFile(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::RunCommand(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::SuggestCommand(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::ChangePage(v) => {
                w.u8(4)?;
                v.put(w)
            }
            Self::CopyToClipboard(v) => {
                w.u8(5)?;
                v.put(w)
            }
            Self::ShowDialog(v) => {
                w.u8(6)?;
                v.put(w)
            }
            Self::Custom(v) => {
                w.u8(7)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::OpenUrl(<String>::get(r)?)),
            1 => Ok(Self::OpenFile(<String>::get(r)?)),
            2 => Ok(Self::RunCommand(<String>::get(r)?)),
            3 => Ok(Self::SuggestCommand(<String>::get(r)?)),
            4 => Ok(Self::ChangePage(<i32>::get(r)?)),
            5 => Ok(Self::CopyToClipboard(<String>::get(r)?)),
            6 => Ok(Self::ShowDialog(<ResourceId>::get(r)?)),
            7 => Ok(Self::Custom(<CustomClick>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct EntityTooltip {
    pub entity_type: ResourceId,
    pub uuid: [u8; 16],
    pub name: Option<Box<RichText>>,
}
impl FieldCodec for EntityTooltip {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.entity_type.put(w)?;
            self.uuid.put(w)?;
            self.name.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                entity_type: <ResourceId>::get(r)?,
                uuid: <[u8; 16]>::get(r)?,
                name: <Option<Box<RichText>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum HoverEvent {
    ShowText(Box<RichText>),
    ShowItem(ItemTemplate),
    ShowEntity(EntityTooltip),
}
impl FieldCodec for HoverEvent {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::ShowText(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::ShowItem(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::ShowEntity(v) => {
                w.u8(2)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::ShowText(<Box<RichText>>::get(r)?)),
            1 => Ok(Self::ShowItem(<ItemTemplate>::get(r)?)),
            2 => Ok(Self::ShowEntity(<EntityTooltip>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub color: Option<RgbColor>,
    pub shadow_color: Option<i32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
    pub click: Option<ClickEvent>,
    pub hover: Option<HoverEvent>,
    pub insertion: Option<String>,
    pub font: Option<FontDescription>,
}
impl FieldCodec for TextStyle {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.color.put(w)?;
            self.shadow_color.put(w)?;
            self.bold.put(w)?;
            self.italic.put(w)?;
            self.underlined.put(w)?;
            self.strikethrough.put(w)?;
            self.obfuscated.put(w)?;
            self.click.put(w)?;
            self.hover.put(w)?;
            self.insertion.put(w)?;
            self.font.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                color: <Option<RgbColor>>::get(r)?,
                shadow_color: <Option<i32>>::get(r)?,
                bold: <Option<bool>>::get(r)?,
                italic: <Option<bool>>::get(r)?,
                underlined: <Option<bool>>::get(r)?,
                strikethrough: <Option<bool>>::get(r)?,
                obfuscated: <Option<bool>>::get(r)?,
                click: <Option<ClickEvent>>::get(r)?,
                hover: <Option<HoverEvent>>::get(r)?,
                insertion: <Option<String>>::get(r)?,
                font: <Option<FontDescription>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct RichText {
    pub content: TextContent,
    pub style: TextStyle,
    pub extra: Vec<RichText>,
}
impl FieldCodec for RichText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.content.put(w)?;
            self.style.put(w)?;
            self.extra.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                content: <TextContent>::get(r)?,
                style: <TextStyle>::get(r)?,
                extra: <Vec<RichText>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct RgbColor(pub u32);
impl FieldCodec for RgbColor {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        check_color(self.0)?;
        out.u32(self.0)
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        let v = rd.u32()?;
        check_color(v)?;
        Ok(Self(v))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SoundValue {
    pub location: ResourceId,
    pub fixed_range: Option<f32>,
}
impl FieldCodec for SoundValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.fixed_range.is_none_or(|n| n >= 0.0)) {
            return Err(ComponentCodecError::InvalidValue("SoundValue"));
        }
        out.scoped(|w| {
            self.location.put(w)?;
            self.fixed_range.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                location: <ResourceId>::get(r)?,
                fixed_range: <Option<f32>>::get(r)?,
            };
            if !(value.fixed_range.is_none_or(|n| n >= 0.0)) {
                return Err(ComponentCodecError::InvalidValue("SoundValue"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DamageTypeValue {
    pub msg_id: String,
    pub scaling: DamageScaling,
    pub exhaustion: f32,
    pub effects: DamageEffects,
    pub death_message_type: DeathMessageType,
}
impl FieldCodec for DamageTypeValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(!self.msg_id.is_empty() && self.exhaustion >= 0.0) {
            return Err(ComponentCodecError::InvalidValue("DamageTypeValue"));
        }
        out.scoped(|w| {
            self.msg_id.put(w)?;
            self.scaling.put(w)?;
            self.exhaustion.put(w)?;
            self.effects.put(w)?;
            self.death_message_type.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                msg_id: <String>::get(r)?,
                scaling: <DamageScaling>::get(r)?,
                exhaustion: <f32>::get(r)?,
                effects: <DamageEffects>::get(r)?,
                death_message_type: <DeathMessageType>::get(r)?,
            };
            if !(!value.msg_id.is_empty() && value.exhaustion >= 0.0) {
                return Err(ComponentCodecError::InvalidValue("DamageTypeValue"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TrimMaterialValue {
    pub palette_id: ResourceId,
    pub description: RichText,
}
impl FieldCodec for TrimMaterialValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.palette_id.put(w)?;
            self.description.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                palette_id: <ResourceId>::get(r)?,
                description: <RichText>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TrimPatternValue {
    pub asset_id: ResourceId,
    pub description: RichText,
    pub decal: bool,
}
impl FieldCodec for TrimPatternValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.asset_id.put(w)?;
            self.description.put(w)?;
            self.decal.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                asset_id: <ResourceId>::get(r)?,
                description: <RichText>::get(r)?,
                decal: <bool>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentValue {
    pub sound_event: Holder<SoundValue>,
    pub use_duration: f32,
    pub range: f32,
    pub durability_damage: i32,
    pub description: RichText,
}
impl FieldCodec for InstrumentValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.use_duration >= 0.0 && self.range >= 0.0 && self.durability_damage >= 0) {
            return Err(ComponentCodecError::InvalidValue("InstrumentValue"));
        }
        out.scoped(|w| {
            self.sound_event.put(w)?;
            self.use_duration.put(w)?;
            self.range.put(w)?;
            self.durability_damage.put(w)?;
            self.description.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                sound_event: <Holder<SoundValue>>::get(r)?,
                use_duration: <f32>::get(r)?,
                range: <f32>::get(r)?,
                durability_damage: <i32>::get(r)?,
                description: <RichText>::get(r)?,
            };
            if !(value.use_duration >= 0.0 && value.range >= 0.0 && value.durability_damage >= 0) {
                return Err(ComponentCodecError::InvalidValue("InstrumentValue"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct JukeboxSongValue {
    pub sound_event: Holder<SoundValue>,
    pub description: RichText,
    pub length_in_seconds: f32,
    pub comparator_output: i32,
}
impl FieldCodec for JukeboxSongValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.length_in_seconds >= 0.0 && (0..=15).contains(&self.comparator_output)) {
            return Err(ComponentCodecError::InvalidValue("JukeboxSongValue"));
        }
        out.scoped(|w| {
            self.sound_event.put(w)?;
            self.description.put(w)?;
            self.length_in_seconds.put(w)?;
            self.comparator_output.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                sound_event: <Holder<SoundValue>>::get(r)?,
                description: <RichText>::get(r)?,
                length_in_seconds: <f32>::get(r)?,
                comparator_output: <i32>::get(r)?,
            };
            if !(value.length_in_seconds >= 0.0 && (0..=15).contains(&value.comparator_output)) {
                return Err(ComponentCodecError::InvalidValue("JukeboxSongValue"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BannerPatternValue {
    pub asset_id: ResourceId,
    pub translation_key: String,
}
impl FieldCodec for BannerPatternValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.asset_id.put(w)?;
            self.translation_key.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                asset_id: <ResourceId>::get(r)?,
                translation_key: <String>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PotteryPatternValue {
    pub asset_id: ResourceId,
}
impl FieldCodec for PotteryPatternValue {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.asset_id.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                asset_id: <ResourceId>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct UseEffects {
    pub can_sprint: bool,
    pub interact_vibrations: bool,
    pub speed_multiplier: f32,
}
impl FieldCodec for UseEffects {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.speed_multiplier.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("UseEffects"));
        }
        out.scoped(|w| {
            self.can_sprint.put(w)?;
            self.interact_vibrations.put(w)?;
            self.speed_multiplier.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                can_sprint: <bool>::get(r)?,
                interact_vibrations: <bool>::get(r)?,
                speed_multiplier: <f32>::get(r)?,
            };
            if !matches!(
                value.speed_multiplier.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("UseEffects"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipDisplay {
    pub hide_tooltip: bool,
    pub hidden_components: Vec<DataComponentId>,
}
impl FieldCodec for TooltipDisplay {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.hidden_components.iter().collect::<BTreeSet<_>>().len()
            == self.hidden_components.len())
        {
            return Err(ComponentCodecError::InvalidValue("TooltipDisplay"));
        }
        out.scoped(|w| {
            self.hide_tooltip.put(w)?;
            self.hidden_components.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                hide_tooltip: <bool>::get(r)?,
                hidden_components: <Vec<DataComponentId>>::get(r)?,
            };
            if !(value
                .hidden_components
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                == value.hidden_components.len())
            {
                return Err(ComponentCodecError::InvalidValue("TooltipDisplay"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Food {
    pub nutrition: i32,
    pub saturation: f32,
    pub can_always_eat: bool,
}
impl FieldCodec for Food {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.nutrition >= 0 && self.saturation >= 0.0) {
            return Err(ComponentCodecError::InvalidValue("Food"));
        }
        out.scoped(|w| {
            self.nutrition.put(w)?;
            self.saturation.put(w)?;
            self.can_always_eat.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                nutrition: <i32>::get(r)?,
                saturation: <f32>::get(r)?,
                can_always_eat: <bool>::get(r)?,
            };
            if !(value.nutrition >= 0 && value.saturation >= 0.0) {
                return Err(ComponentCodecError::InvalidValue("Food"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct MobEffect {
    pub effect: ResourceId,
    pub duration: i32,
    pub amplifier: i32,
    pub ambient: bool,
    pub visible: bool,
    pub show_icon: bool,
    pub hidden: Option<Box<MobEffect>>,
}
impl FieldCodec for MobEffect {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.duration >= -1 && self.amplifier >= 0) {
            return Err(ComponentCodecError::InvalidValue("MobEffect"));
        }
        out.scoped(|w| {
            self.effect.put(w)?;
            self.duration.put(w)?;
            self.amplifier.put(w)?;
            self.ambient.put(w)?;
            self.visible.put(w)?;
            self.show_icon.put(w)?;
            self.hidden.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                effect: <ResourceId>::get(r)?,
                duration: <i32>::get(r)?,
                amplifier: <i32>::get(r)?,
                ambient: <bool>::get(r)?,
                visible: <bool>::get(r)?,
                show_icon: <bool>::get(r)?,
                hidden: <Option<Box<MobEffect>>>::get(r)?,
            };
            if !(value.duration >= -1 && value.amplifier >= 0) {
                return Err(ComponentCodecError::InvalidValue("MobEffect"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyEffects {
    pub effects: Vec<MobEffect>,
    pub probability: f32,
}
impl FieldCodec for ApplyEffects {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !((0.0..=1.0).contains(&self.probability)) {
            return Err(ComponentCodecError::InvalidValue("ApplyEffects"));
        }
        out.scoped(|w| {
            self.effects.put(w)?;
            self.probability.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                effects: <Vec<MobEffect>>::get(r)?,
                probability: <f32>::get(r)?,
            };
            if !((0.0..=1.0).contains(&value.probability)) {
                return Err(ComponentCodecError::InvalidValue("ApplyEffects"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TeleportRandomly {
    pub diameter: f32,
    pub directional_particles: bool,
}
impl FieldCodec for TeleportRandomly {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.diameter.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("TeleportRandomly"));
        }
        out.scoped(|w| {
            self.diameter.put(w)?;
            self.directional_particles.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                diameter: <f32>::get(r)?,
                directional_particles: <bool>::get(r)?,
            };
            if !matches!(
                value.diameter.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("TeleportRandomly"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ConsumeEffect {
    ApplyEffects(ApplyEffects),
    ClearAll,
    PlaySound(Holder<SoundValue>),
    RemoveEffects(RegistrySet),
    TeleportRandomly(TeleportRandomly),
}
impl FieldCodec for ConsumeEffect {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::ApplyEffects(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::ClearAll => w.u8(1),
            Self::PlaySound(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::RemoveEffects(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::TeleportRandomly(v) => {
                w.u8(4)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::ApplyEffects(<ApplyEffects>::get(r)?)),
            1 => Ok(Self::ClearAll),
            2 => Ok(Self::PlaySound(<Holder<SoundValue>>::get(r)?)),
            3 => Ok(Self::RemoveEffects(<RegistrySet>::get(r)?)),
            4 => Ok(Self::TeleportRandomly(<TeleportRandomly>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Consumable {
    pub consume_seconds: f32,
    pub animation: ItemUseAnimation,
    pub sound: Holder<SoundValue>,
    pub has_consume_particles: bool,
    pub on_consume_effects: Vec<ConsumeEffect>,
}
impl FieldCodec for Consumable {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.consume_seconds.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("Consumable"));
        }
        out.scoped(|w| {
            self.consume_seconds.put(w)?;
            self.animation.put(w)?;
            self.sound.put(w)?;
            self.has_consume_particles.put(w)?;
            self.on_consume_effects.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                consume_seconds: <f32>::get(r)?,
                animation: <ItemUseAnimation>::get(r)?,
                sound: <Holder<SoundValue>>::get(r)?,
                has_consume_particles: <bool>::get(r)?,
                on_consume_effects: <Vec<ConsumeEffect>>::get(r)?,
            };
            if !matches!(
                value.consume_seconds.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("Consumable"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct UseCooldown {
    pub seconds: f32,
    pub cooldown_group: Option<ResourceId>,
}
impl FieldCodec for UseCooldown {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.seconds.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("UseCooldown"));
        }
        out.scoped(|w| {
            self.seconds.put(w)?;
            self.cooldown_group.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                seconds: <f32>::get(r)?,
                cooldown_group: <Option<ResourceId>>::get(r)?,
            };
            if !matches!(
                value.seconds.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("UseCooldown"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolRule {
    pub blocks: RegistrySet,
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}
impl FieldCodec for ToolRule {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.speed.is_none_or(|n| n >= 0.0)) {
            return Err(ComponentCodecError::InvalidValue("ToolRule"));
        }
        out.scoped(|w| {
            self.blocks.put(w)?;
            self.speed.put(w)?;
            self.correct_for_drops.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                blocks: <RegistrySet>::get(r)?,
                speed: <Option<f32>>::get(r)?,
                correct_for_drops: <Option<bool>>::get(r)?,
            };
            if !(value.speed.is_none_or(|n| n >= 0.0)) {
                return Err(ComponentCodecError::InvalidValue("ToolRule"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub rules: Vec<ToolRule>,
    pub default_mining_speed: f32,
    pub damage_per_block: i32,
    pub can_destroy_blocks_in_creative: bool,
}
impl FieldCodec for Tool {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.default_mining_speed >= 0.0 && self.damage_per_block >= 0) {
            return Err(ComponentCodecError::InvalidValue("Tool"));
        }
        out.scoped(|w| {
            self.rules.put(w)?;
            self.default_mining_speed.put(w)?;
            self.damage_per_block.put(w)?;
            self.can_destroy_blocks_in_creative.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                rules: <Vec<ToolRule>>::get(r)?,
                default_mining_speed: <f32>::get(r)?,
                damage_per_block: <i32>::get(r)?,
                can_destroy_blocks_in_creative: <bool>::get(r)?,
            };
            if !(value.default_mining_speed >= 0.0 && value.damage_per_block >= 0) {
                return Err(ComponentCodecError::InvalidValue("Tool"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Weapon {
    pub item_damage_per_attack: i32,
    pub disable_blocking_for_seconds: f32,
}
impl FieldCodec for Weapon {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.item_damage_per_attack >= 0 && self.disable_blocking_for_seconds >= 0.0) {
            return Err(ComponentCodecError::InvalidValue("Weapon"));
        }
        out.scoped(|w| {
            self.item_damage_per_attack.put(w)?;
            self.disable_blocking_for_seconds.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                item_damage_per_attack: <i32>::get(r)?,
                disable_blocking_for_seconds: <f32>::get(r)?,
            };
            if !(value.item_damage_per_attack >= 0 && value.disable_blocking_for_seconds >= 0.0) {
                return Err(ComponentCodecError::InvalidValue("Weapon"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct AttackRange {
    pub min_reach: f32,
    pub max_reach: f32,
    pub min_creative_reach: f32,
    pub max_creative_reach: f32,
    pub hitbox_margin: f32,
    pub mob_factor: f32,
}
impl FieldCodec for AttackRange {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.min_reach >= 0.0
            && self.min_reach <= self.max_reach
            && self.min_creative_reach >= 0.0
            && self.min_creative_reach <= self.max_creative_reach
            && self.hitbox_margin >= 0.0
            && self.mob_factor >= 0.0)
        {
            return Err(ComponentCodecError::InvalidValue("AttackRange"));
        }
        out.scoped(|w| {
            self.min_reach.put(w)?;
            self.max_reach.put(w)?;
            self.min_creative_reach.put(w)?;
            self.max_creative_reach.put(w)?;
            self.hitbox_margin.put(w)?;
            self.mob_factor.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                min_reach: <f32>::get(r)?,
                max_reach: <f32>::get(r)?,
                min_creative_reach: <f32>::get(r)?,
                max_creative_reach: <f32>::get(r)?,
                hitbox_margin: <f32>::get(r)?,
                mob_factor: <f32>::get(r)?,
            };
            if !(value.min_reach >= 0.0
                && value.min_reach <= value.max_reach
                && value.min_creative_reach >= 0.0
                && value.min_creative_reach <= value.max_creative_reach
                && value.hitbox_margin >= 0.0
                && value.mob_factor >= 0.0)
            {
                return Err(ComponentCodecError::InvalidValue("AttackRange"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Equippable {
    pub slot: EquipmentSlot,
    pub equip_sound: Holder<SoundValue>,
    pub asset_id: Option<ResourceId>,
    pub camera_overlay: Option<ResourceId>,
    pub allowed_entities: Option<RegistrySet>,
    pub dispensable: bool,
    pub swappable: bool,
    pub damage_on_hurt: bool,
    pub equip_on_interact: bool,
    pub can_be_sheared: bool,
    pub shearing_sound: Holder<SoundValue>,
}
impl FieldCodec for Equippable {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.slot.put(w)?;
            self.equip_sound.put(w)?;
            self.asset_id.put(w)?;
            self.camera_overlay.put(w)?;
            self.allowed_entities.put(w)?;
            self.dispensable.put(w)?;
            self.swappable.put(w)?;
            self.damage_on_hurt.put(w)?;
            self.equip_on_interact.put(w)?;
            self.can_be_sheared.put(w)?;
            self.shearing_sound.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                slot: <EquipmentSlot>::get(r)?,
                equip_sound: <Holder<SoundValue>>::get(r)?,
                asset_id: <Option<ResourceId>>::get(r)?,
                camera_overlay: <Option<ResourceId>>::get(r)?,
                allowed_entities: <Option<RegistrySet>>::get(r)?,
                dispensable: <bool>::get(r)?,
                swappable: <bool>::get(r)?,
                damage_on_hurt: <bool>::get(r)?,
                equip_on_interact: <bool>::get(r)?,
                can_be_sheared: <bool>::get(r)?,
                shearing_sound: <Holder<SoundValue>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DeathProtection {
    pub death_effects: Vec<ConsumeEffect>,
}
impl FieldCodec for DeathProtection {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.death_effects.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                death_effects: <Vec<ConsumeEffect>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DamageReduction {
    pub horizontal_blocking_angle: f32,
    pub damage_type: Option<RegistrySet>,
    pub base: f32,
    pub factor: f32,
}
impl FieldCodec for DamageReduction {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.horizontal_blocking_angle.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("DamageReduction"));
        }
        out.scoped(|w| {
            self.horizontal_blocking_angle.put(w)?;
            self.damage_type.put(w)?;
            self.base.put(w)?;
            self.factor.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                horizontal_blocking_angle: <f32>::get(r)?,
                damage_type: <Option<RegistrySet>>::get(r)?,
                base: <f32>::get(r)?,
                factor: <f32>::get(r)?,
            };
            if !matches!(
                value.horizontal_blocking_angle.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("DamageReduction"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ItemDamageFunction {
    pub threshold: f32,
    pub base: f32,
    pub factor: f32,
}
impl FieldCodec for ItemDamageFunction {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.threshold.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("ItemDamageFunction"));
        }
        out.scoped(|w| {
            self.threshold.put(w)?;
            self.base.put(w)?;
            self.factor.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                threshold: <f32>::get(r)?,
                base: <f32>::get(r)?,
                factor: <f32>::get(r)?,
            };
            if !matches!(
                value.threshold.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("ItemDamageFunction"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BlocksAttacks {
    pub block_delay_seconds: f32,
    pub disable_cooldown_scale: f32,
    pub damage_reductions: Vec<DamageReduction>,
    pub item_damage: ItemDamageFunction,
    pub bypassed_by: Option<RegistrySet>,
    pub block_sound: Option<Holder<SoundValue>>,
    pub disable_sound: Option<Holder<SoundValue>>,
}
impl FieldCodec for BlocksAttacks {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.block_delay_seconds >= 0.0 && self.disable_cooldown_scale >= 0.0) {
            return Err(ComponentCodecError::InvalidValue("BlocksAttacks"));
        }
        out.scoped(|w| {
            self.block_delay_seconds.put(w)?;
            self.disable_cooldown_scale.put(w)?;
            self.damage_reductions.put(w)?;
            self.item_damage.put(w)?;
            self.bypassed_by.put(w)?;
            self.block_sound.put(w)?;
            self.disable_sound.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                block_delay_seconds: <f32>::get(r)?,
                disable_cooldown_scale: <f32>::get(r)?,
                damage_reductions: <Vec<DamageReduction>>::get(r)?,
                item_damage: <ItemDamageFunction>::get(r)?,
                bypassed_by: <Option<RegistrySet>>::get(r)?,
                block_sound: <Option<Holder<SoundValue>>>::get(r)?,
                disable_sound: <Option<Holder<SoundValue>>>::get(r)?,
            };
            if !(value.block_delay_seconds >= 0.0 && value.disable_cooldown_scale >= 0.0) {
                return Err(ComponentCodecError::InvalidValue("BlocksAttacks"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PiercingWeapon {
    pub deals_knockback: bool,
    pub dismounts: bool,
    pub sound: Option<Holder<SoundValue>>,
    pub hit_sound: Option<Holder<SoundValue>>,
}
impl FieldCodec for PiercingWeapon {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.deals_knockback.put(w)?;
            self.dismounts.put(w)?;
            self.sound.put(w)?;
            self.hit_sound.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                deals_knockback: <bool>::get(r)?,
                dismounts: <bool>::get(r)?,
                sound: <Option<Holder<SoundValue>>>::get(r)?,
                hit_sound: <Option<Holder<SoundValue>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct KineticCondition {
    pub max_duration_ticks: i32,
    pub min_speed: f32,
    pub min_relative_speed: f32,
}
impl FieldCodec for KineticCondition {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.max_duration_ticks >= 0
            && self.min_speed >= 0.0
            && self.min_relative_speed >= 0.0)
        {
            return Err(ComponentCodecError::InvalidValue("KineticCondition"));
        }
        out.scoped(|w| {
            self.max_duration_ticks.put(w)?;
            self.min_speed.put(w)?;
            self.min_relative_speed.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                max_duration_ticks: <i32>::get(r)?,
                min_speed: <f32>::get(r)?,
                min_relative_speed: <f32>::get(r)?,
            };
            if !(value.max_duration_ticks >= 0
                && value.min_speed >= 0.0
                && value.min_relative_speed >= 0.0)
            {
                return Err(ComponentCodecError::InvalidValue("KineticCondition"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct KineticWeapon {
    pub contact_cooldown_ticks: i32,
    pub delay_ticks: i32,
    pub dismount_conditions: Option<KineticCondition>,
    pub knockback_conditions: Option<KineticCondition>,
    pub damage_conditions: Option<KineticCondition>,
    pub forward_movement: f32,
    pub damage_multiplier: f32,
    pub sound: Option<Holder<SoundValue>>,
    pub hit_sound: Option<Holder<SoundValue>>,
}
impl FieldCodec for KineticWeapon {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.contact_cooldown_ticks >= 0
            && self.delay_ticks >= 0
            && self.damage_multiplier >= 0.0)
        {
            return Err(ComponentCodecError::InvalidValue("KineticWeapon"));
        }
        out.scoped(|w| {
            self.contact_cooldown_ticks.put(w)?;
            self.delay_ticks.put(w)?;
            self.dismount_conditions.put(w)?;
            self.knockback_conditions.put(w)?;
            self.damage_conditions.put(w)?;
            self.forward_movement.put(w)?;
            self.damage_multiplier.put(w)?;
            self.sound.put(w)?;
            self.hit_sound.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                contact_cooldown_ticks: <i32>::get(r)?,
                delay_ticks: <i32>::get(r)?,
                dismount_conditions: <Option<KineticCondition>>::get(r)?,
                knockback_conditions: <Option<KineticCondition>>::get(r)?,
                damage_conditions: <Option<KineticCondition>>::get(r)?,
                forward_movement: <f32>::get(r)?,
                damage_multiplier: <f32>::get(r)?,
                sound: <Option<Holder<SoundValue>>>::get(r)?,
                hit_sound: <Option<Holder<SoundValue>>>::get(r)?,
            };
            if !(value.contact_cooldown_ticks >= 0
                && value.delay_ticks >= 0
                && value.damage_multiplier >= 0.0)
            {
                return Err(ComponentCodecError::InvalidValue("KineticWeapon"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SwingAnimation {
    pub animation_type: SwingAnimationType,
    pub duration: i32,
}
impl FieldCodec for SwingAnimation {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.duration >= 0) {
            return Err(ComponentCodecError::InvalidValue("SwingAnimation"));
        }
        out.scoped(|w| {
            self.animation_type.put(w)?;
            self.duration.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                animation_type: <SwingAnimationType>::get(r)?,
                duration: <i32>::get(r)?,
            };
            if !(value.duration >= 0) {
                return Err(ComponentCodecError::InvalidValue("SwingAnimation"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct VillagerFood {
    pub nutrition: i32,
}
impl FieldCodec for VillagerFood {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.nutrition >= 0) {
            return Err(ComponentCodecError::InvalidValue("VillagerFood"));
        }
        out.scoped(|w| {
            self.nutrition.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                nutrition: <i32>::get(r)?,
            };
            if !(value.nutrition >= 0) {
                return Err(ComponentCodecError::InvalidValue("VillagerFood"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct MapDecoration {
    pub decoration_type: ResourceId,
    pub x: f64,
    pub z: f64,
    pub rotation: f32,
}
impl FieldCodec for MapDecoration {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.decoration_type.put(w)?;
            self.x.put(w)?;
            self.z.put(w)?;
            self.rotation.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                decoration_type: <ResourceId>::get(r)?,
                x: <f64>::get(r)?,
                z: <f64>::get(r)?,
                rotation: <f32>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PotionContents {
    pub potion: Option<ResourceId>,
    pub custom_color: Option<RgbColor>,
    pub custom_effects: Vec<MobEffect>,
    pub custom_name: Option<String>,
}
impl FieldCodec for PotionContents {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.potion.put(w)?;
            self.custom_color.put(w)?;
            self.custom_effects.put(w)?;
            self.custom_name.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                potion: <Option<ResourceId>>::get(r)?,
                custom_color: <Option<RgbColor>>::get(r)?,
                custom_effects: <Vec<MobEffect>>::get(r)?,
                custom_name: <Option<String>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct StewEffect {
    pub effect: ResourceId,
    pub duration: i32,
}
impl FieldCodec for StewEffect {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.duration >= -1) {
            return Err(ComponentCodecError::InvalidValue("StewEffect"));
        }
        out.scoped(|w| {
            self.effect.put(w)?;
            self.duration.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                effect: <ResourceId>::get(r)?,
                duration: <i32>::get(r)?,
            };
            if !(value.duration >= -1) {
                return Err(ComponentCodecError::InvalidValue("StewEffect"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WritableBook {
    pub pages: Vec<Filterable<String>>,
}
impl FieldCodec for WritableBook {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.pages.len() <= 100) {
            return Err(ComponentCodecError::InvalidValue("WritableBook"));
        }
        out.scoped(|w| {
            self.pages.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                pages: <Vec<Filterable<String>>>::get(r)?,
            };
            if !(value.pages.len() <= 100) {
                return Err(ComponentCodecError::InvalidValue("WritableBook"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenBook {
    pub title: Filterable<String>,
    pub author: String,
    pub generation: i32,
    pub pages: Vec<Filterable<RichText>>,
    pub resolved: bool,
}
impl FieldCodec for WrittenBook {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.pages.len() <= 100 && (0..=3).contains(&self.generation)) {
            return Err(ComponentCodecError::InvalidValue("WrittenBook"));
        }
        out.scoped(|w| {
            self.title.put(w)?;
            self.author.put(w)?;
            self.generation.put(w)?;
            self.pages.put(w)?;
            self.resolved.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                title: <Filterable<String>>::get(r)?,
                author: <String>::get(r)?,
                generation: <i32>::get(r)?,
                pages: <Vec<Filterable<RichText>>>::get(r)?,
                resolved: <bool>::get(r)?,
            };
            if !(value.pages.len() <= 100 && (0..=3).contains(&value.generation)) {
                return Err(ComponentCodecError::InvalidValue("WrittenBook"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ArmorTrim {
    pub material: Holder<TrimMaterialValue>,
    pub pattern: Holder<TrimPatternValue>,
}
impl FieldCodec for ArmorTrim {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.material.put(w)?;
            self.pattern.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                material: <Holder<TrimMaterialValue>>::get(r)?,
                pattern: <Holder<TrimPatternValue>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalPos {
    pub dimension: ResourceId,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
impl FieldCodec for GlobalPos {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.dimension.put(w)?;
            self.x.put(w)?;
            self.y.put(w)?;
            self.z.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                dimension: <ResourceId>::get(r)?,
                x: <i32>::get(r)?,
                y: <i32>::get(r)?,
                z: <i32>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct LodestoneTracker {
    pub target: Option<GlobalPos>,
    pub tracked: bool,
}
impl FieldCodec for LodestoneTracker {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.target.put(w)?;
            self.tracked.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                target: <Option<GlobalPos>>::get(r)?,
                tracked: <bool>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct FireworkExplosion {
    pub shape: FireworkShape,
    pub colors: Vec<RgbColor>,
    pub fade_colors: Vec<RgbColor>,
    pub has_trail: bool,
    pub has_twinkle: bool,
}
impl FieldCodec for FireworkExplosion {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.shape.put(w)?;
            self.colors.put(w)?;
            self.fade_colors.put(w)?;
            self.has_trail.put(w)?;
            self.has_twinkle.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                shape: <FireworkShape>::get(r)?,
                colors: <Vec<RgbColor>>::get(r)?,
                fade_colors: <Vec<RgbColor>>::get(r)?,
                has_trail: <bool>::get(r)?,
                has_twinkle: <bool>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Fireworks {
    pub flight_duration: i32,
    pub explosions: Vec<FireworkExplosion>,
}
impl FieldCodec for Fireworks {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !((0..=255).contains(&self.flight_duration)) {
            return Err(ComponentCodecError::InvalidValue("Fireworks"));
        }
        out.scoped(|w| {
            self.flight_duration.put(w)?;
            self.explosions.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                flight_duration: <i32>::get(r)?,
                explosions: <Vec<FireworkExplosion>>::get(r)?,
            };
            if !((0..=255).contains(&value.flight_duration)) {
                return Err(ComponentCodecError::InvalidValue("Fireworks"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BannerLayer {
    pub pattern: Holder<BannerPatternValue>,
    pub color: DyeColor,
}
impl FieldCodec for BannerLayer {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.pattern.put(w)?;
            self.color.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                pattern: <Holder<BannerPatternValue>>::get(r)?,
                color: <DyeColor>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PotDecorations {
    pub back: Option<ItemTemplate>,
    pub left: Option<ItemTemplate>,
    pub right: Option<ItemTemplate>,
    pub front: Option<ItemTemplate>,
}
impl FieldCodec for PotDecorations {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.back.put(w)?;
            self.left.put(w)?;
            self.right.put(w)?;
            self.front.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                back: <Option<ItemTemplate>>::get(r)?,
                left: <Option<ItemTemplate>>::get(r)?,
                right: <Option<ItemTemplate>>::get(r)?,
                front: <Option<ItemTemplate>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerContents {
    pub items: Vec<Option<ItemTemplate>>,
}
impl FieldCodec for ContainerContents {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.items.len() <= 256) {
            return Err(ComponentCodecError::InvalidValue("ContainerContents"));
        }
        out.scoped(|w| {
            self.items.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                items: <Vec<Option<ItemTemplate>>>::get(r)?,
            };
            if !(value.items.len() <= 256) {
                return Err(ComponentCodecError::InvalidValue("ContainerContents"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BeeOccupant {
    pub entity_type: ResourceId,
    pub entity_data: BTreeMap<String, NbtTag>,
    pub ticks_in_hive: i32,
    pub min_ticks_in_hive: i32,
}
impl FieldCodec for BeeOccupant {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.ticks_in_hive >= 0
            && self.min_ticks_in_hive >= 0
            && !self.entity_data.contains_key("id"))
        {
            return Err(ComponentCodecError::InvalidValue("BeeOccupant"));
        }
        out.scoped(|w| {
            self.entity_type.put(w)?;
            self.entity_data.put(w)?;
            self.ticks_in_hive.put(w)?;
            self.min_ticks_in_hive.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                entity_type: <ResourceId>::get(r)?,
                entity_data: <BTreeMap<String, NbtTag> as FieldCodec>::get(r)?,
                ticks_in_hive: <i32>::get(r)?,
                min_ticks_in_hive: <i32>::get(r)?,
            };
            if !(value.ticks_in_hive >= 0
                && value.min_ticks_in_hive >= 0
                && !value.entity_data.contains_key("id"))
            {
                return Err(ComponentCodecError::InvalidValue("BeeOccupant"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerLoot {
    pub loot_table: ResourceId,
    pub seed: i64,
}
impl FieldCodec for ContainerLoot {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.loot_table.put(w)?;
            self.seed.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                loot_table: <ResourceId>::get(r)?,
                seed: <i64>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvableInt {
    Constant(i32),
    Reference(ResourceId),
}
impl FieldCodec for ResolvableInt {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Constant(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Reference(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Constant(<i32>::get(r)?)),
            1 => Ok(Self::Reference(<ResourceId>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvableFloat {
    Constant(f32),
    Reference(ResourceId),
}
impl FieldCodec for ResolvableFloat {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Constant(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Reference(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Constant(<f32>::get(r)?)),
            1 => Ok(Self::Reference(<ResourceId>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Compostable {
    pub layers: ResolvableInt,
}
impl FieldCodec for Compostable {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.layers.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                layers: <ResolvableInt>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct CookingFuel {
    pub burn_time: ResolvableInt,
    pub speed_multiplier: ResolvableFloat,
}
impl FieldCodec for CookingFuel {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.burn_time.put(w)?;
            self.speed_multiplier.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                burn_time: <ResolvableInt>::get(r)?,
                speed_multiplier: <ResolvableFloat>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BrewingFuel {
    pub uses: ResolvableInt,
    pub speed_multiplier: ResolvableFloat,
}
impl FieldCodec for BrewingFuel {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.uses.put(w)?;
            self.speed_multiplier.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                uses: <ResolvableInt>::get(r)?,
                speed_multiplier: <ResolvableFloat>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct MobVisibility {
    pub targeting_entity_types: RegistrySet,
    pub visibility: f32,
}
impl FieldCodec for MobVisibility {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !matches!(
            self.visibility.partial_cmp(&0.0),
            Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
        ) {
            return Err(ComponentCodecError::InvalidValue("MobVisibility"));
        }
        out.scoped(|w| {
            self.targeting_entity_types.put(w)?;
            self.visibility.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                targeting_entity_types: <RegistrySet>::get(r)?,
                visibility: <f32>::get(r)?,
            };
            if !matches!(
                value.visibility.partial_cmp(&0.0),
                Some(core::cmp::Ordering::Greater | core::cmp::Ordering::Equal)
            ) {
                return Err(ComponentCodecError::InvalidValue("MobVisibility"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SignText {
    pub messages: Vec<RichText>,
    pub filtered_messages: Vec<RichText>,
    pub color: DyeColor,
    pub has_glowing_text: bool,
}
impl FieldCodec for SignText {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.messages.len() == 4 && self.filtered_messages.len() == 4) {
            return Err(ComponentCodecError::InvalidValue("SignText"));
        }
        out.scoped(|w| {
            self.messages.put(w)?;
            self.filtered_messages.put(w)?;
            self.color.put(w)?;
            self.has_glowing_text.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                messages: <Vec<RichText>>::get(r)?,
                filtered_messages: <Vec<RichText>>::get(r)?,
                color: <DyeColor>::get(r)?,
                has_glowing_text: <bool>::get(r)?,
            };
            if !(value.messages.len() == 4 && value.filtered_messages.len() == 4) {
                return Err(ComponentCodecError::InvalidValue("SignText"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct IntBounds {
    pub min: Option<i32>,
    pub max: Option<i32>,
}
impl FieldCodec for IntBounds {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.min.zip(self.max).is_none_or(|(a, b)| a <= b)) {
            return Err(ComponentCodecError::InvalidValue("IntBounds"));
        }
        out.scoped(|w| {
            self.min.put(w)?;
            self.max.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                min: <Option<i32>>::get(r)?,
                max: <Option<i32>>::get(r)?,
            };
            if !(value.min.zip(value.max).is_none_or(|(a, b)| a <= b)) {
                return Err(ComponentCodecError::InvalidValue("IntBounds"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DoubleBounds {
    pub min: Option<f64>,
    pub max: Option<f64>,
}
impl FieldCodec for DoubleBounds {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.min.zip(self.max).is_none_or(|(a, b)| a <= b)) {
            return Err(ComponentCodecError::InvalidValue("DoubleBounds"));
        }
        out.scoped(|w| {
            self.min.put(w)?;
            self.max.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                min: <Option<f64>>::get(r)?,
                max: <Option<f64>>::get(r)?,
            };
            if !(value.min.zip(value.max).is_none_or(|(a, b)| a <= b)) {
                return Err(ComponentCodecError::InvalidValue("DoubleBounds"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyRange {
    pub min_value: Option<String>,
    pub max_value: Option<String>,
}
impl FieldCodec for PropertyRange {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.min_value.put(w)?;
            self.max_value.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                min_value: <Option<String>>::get(r)?,
                max_value: <Option<String>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum PropertyMatcher {
    Exact(String),
    Range(PropertyRange),
}
impl FieldCodec for PropertyMatcher {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Exact(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Range(v) => {
                w.u8(1)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Exact(<String>::get(r)?)),
            1 => Ok(Self::Range(<PropertyRange>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DamagePredicate {
    pub durability: IntBounds,
    pub damage: IntBounds,
}
impl FieldCodec for DamagePredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.durability.put(w)?;
            self.damage.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                durability: <IntBounds>::get(r)?,
                damage: <IntBounds>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct EnchantmentPredicate {
    pub enchantments: Option<RegistrySet>,
    pub level: IntBounds,
}
impl FieldCodec for EnchantmentPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.enchantments.put(w)?;
            self.level.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                enchantments: <Option<RegistrySet>>::get(r)?,
                level: <IntBounds>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct EffectPredicate {
    pub amplifier: IntBounds,
    pub duration: IntBounds,
    pub ambient: Option<bool>,
    pub visible: Option<bool>,
}
impl FieldCodec for EffectPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.amplifier.put(w)?;
            self.duration.put(w)?;
            self.ambient.put(w)?;
            self.visible.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                amplifier: <IntBounds>::get(r)?,
                duration: <IntBounds>::get(r)?,
                ambient: <Option<bool>>::get(r)?,
                visible: <Option<bool>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PotionsPredicate {
    pub potions: Option<RegistrySet>,
    pub effects: Option<CollectionPredicate<BTreeMap<ResourceId, EffectPredicate>>>,
}
impl FieldCodec for PotionsPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.potions.put(w)?;
            self.effects.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                potions: <Option<RegistrySet>>::get(r)?,
                effects: <Option<CollectionPredicate<BTreeMap<ResourceId, EffectPredicate>>>>::get(
                    r,
                )?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerPredicate {
    pub items: Option<CollectionPredicate<ItemPredicate>>,
}
impl FieldCodec for ContainerPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.items.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                items: <Option<CollectionPredicate<ItemPredicate>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct FireworkPredicate {
    pub shape: Option<FireworkShape>,
    pub twinkle: Option<bool>,
    pub trail: Option<bool>,
}
impl FieldCodec for FireworkPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.shape.put(w)?;
            self.twinkle.put(w)?;
            self.trail.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                shape: <Option<FireworkShape>>::get(r)?,
                twinkle: <Option<bool>>::get(r)?,
                trail: <Option<bool>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct FireworksPredicate {
    pub explosions: Option<CollectionPredicate<FireworkPredicate>>,
    pub flight_duration: IntBounds,
}
impl FieldCodec for FireworksPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.explosions.put(w)?;
            self.flight_duration.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                explosions: <Option<CollectionPredicate<FireworkPredicate>>>::get(r)?,
                flight_duration: <IntBounds>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WritableBookPredicate {
    pub pages: Option<CollectionPredicate<String>>,
}
impl FieldCodec for WritableBookPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.pages.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                pages: <Option<CollectionPredicate<String>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenBookPredicate {
    pub pages: Option<CollectionPredicate<RichText>>,
    pub author: Option<String>,
    pub title: Option<String>,
    pub generation: IntBounds,
    pub resolved: Option<bool>,
}
impl FieldCodec for WrittenBookPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.pages.put(w)?;
            self.author.put(w)?;
            self.title.put(w)?;
            self.generation.put(w)?;
            self.resolved.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                pages: <Option<CollectionPredicate<RichText>>>::get(r)?,
                author: <Option<String>>::get(r)?,
                title: <Option<String>>::get(r)?,
                generation: <IntBounds>::get(r)?,
                resolved: <Option<bool>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeEntryPredicate {
    pub attribute: Option<RegistrySet>,
    pub id: Option<ResourceId>,
    pub amount: DoubleBounds,
    pub operation: Option<AttributeOperation>,
    pub slot: Option<EquipmentSlotGroup>,
}
impl FieldCodec for AttributeEntryPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.attribute.put(w)?;
            self.id.put(w)?;
            self.amount.put(w)?;
            self.operation.put(w)?;
            self.slot.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                attribute: <Option<RegistrySet>>::get(r)?,
                id: <Option<ResourceId>>::get(r)?,
                amount: <DoubleBounds>::get(r)?,
                operation: <Option<AttributeOperation>>::get(r)?,
                slot: <Option<EquipmentSlotGroup>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeModifiersPredicate {
    pub modifiers: Option<CollectionPredicate<AttributeEntryPredicate>>,
}
impl FieldCodec for AttributeModifiersPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.modifiers.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                modifiers: <Option<CollectionPredicate<AttributeEntryPredicate>>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct TrimPredicate {
    pub material: Option<RegistrySet>,
    pub pattern: Option<RegistrySet>,
}
impl FieldCodec for TrimPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.material.put(w)?;
            self.pattern.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                material: <Option<RegistrySet>>::get(r)?,
                pattern: <Option<RegistrySet>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct JukeboxPredicate {
    pub song: Option<RegistrySet>,
}
impl FieldCodec for JukeboxPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.song.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                song: <Option<RegistrySet>>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum PartialPredicate {
    Damage(DamagePredicate),
    Enchantments(Vec<EnchantmentPredicate>),
    StoredEnchantments(Vec<EnchantmentPredicate>),
    Potions(PotionsPredicate),
    CustomData(BTreeMap<String, NbtTag>),
    Container(ContainerPredicate),
    Bundle(ContainerPredicate),
    FireworkExplosion(FireworkPredicate),
    Fireworks(FireworksPredicate),
    WritableBook(WritableBookPredicate),
    WrittenBook(WrittenBookPredicate),
    AttributeModifiers(AttributeModifiersPredicate),
    Trim(TrimPredicate),
    Jukebox(JukeboxPredicate),
    VillagerVariant(RegistrySet),
}
impl FieldCodec for PartialPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Damage(v) => {
                w.u8(0)?;
                v.put(w)
            }
            Self::Enchantments(v) => {
                w.u8(1)?;
                v.put(w)
            }
            Self::StoredEnchantments(v) => {
                w.u8(2)?;
                v.put(w)
            }
            Self::Potions(v) => {
                w.u8(3)?;
                v.put(w)
            }
            Self::CustomData(v) => {
                w.u8(4)?;
                v.put(w)
            }
            Self::Container(v) => {
                w.u8(5)?;
                v.put(w)
            }
            Self::Bundle(v) => {
                w.u8(6)?;
                v.put(w)
            }
            Self::FireworkExplosion(v) => {
                w.u8(7)?;
                v.put(w)
            }
            Self::Fireworks(v) => {
                w.u8(8)?;
                v.put(w)
            }
            Self::WritableBook(v) => {
                w.u8(9)?;
                v.put(w)
            }
            Self::WrittenBook(v) => {
                w.u8(10)?;
                v.put(w)
            }
            Self::AttributeModifiers(v) => {
                w.u8(11)?;
                v.put(w)
            }
            Self::Trim(v) => {
                w.u8(12)?;
                v.put(w)
            }
            Self::Jukebox(v) => {
                w.u8(13)?;
                v.put(w)
            }
            Self::VillagerVariant(v) => {
                w.u8(14)?;
                v.put(w)
            }
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Damage(<DamagePredicate>::get(r)?)),
            1 => Ok(Self::Enchantments(<Vec<EnchantmentPredicate>>::get(r)?)),
            2 => Ok(Self::StoredEnchantments(<Vec<EnchantmentPredicate>>::get(
                r,
            )?)),
            3 => Ok(Self::Potions(<PotionsPredicate>::get(r)?)),
            4 => Ok(Self::CustomData(
                <BTreeMap<String, NbtTag> as FieldCodec>::get(r)?,
            )),
            5 => Ok(Self::Container(<ContainerPredicate>::get(r)?)),
            6 => Ok(Self::Bundle(<ContainerPredicate>::get(r)?)),
            7 => Ok(Self::FireworkExplosion(<FireworkPredicate>::get(r)?)),
            8 => Ok(Self::Fireworks(<FireworksPredicate>::get(r)?)),
            9 => Ok(Self::WritableBook(<WritableBookPredicate>::get(r)?)),
            10 => Ok(Self::WrittenBook(<WrittenBookPredicate>::get(r)?)),
            11 => Ok(Self::AttributeModifiers(
                <AttributeModifiersPredicate>::get(r)?,
            )),
            12 => Ok(Self::Trim(<TrimPredicate>::get(r)?)),
            13 => Ok(Self::Jukebox(<JukeboxPredicate>::get(r)?)),
            14 => Ok(Self::VillagerVariant(<RegistrySet>::get(r)?)),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Copy)]
pub enum PartialPredicateKind {
    Damage,
    Enchantments,
    StoredEnchantments,
    Potions,
    CustomData,
    Container,
    Bundle,
    FireworkExplosion,
    Fireworks,
    WritableBook,
    WrittenBook,
    AttributeModifiers,
    Trim,
    Jukebox,
    VillagerVariant,
}
impl FieldCodec for PartialPredicateKind {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| match self {
            Self::Damage => w.u8(0),
            Self::Enchantments => w.u8(1),
            Self::StoredEnchantments => w.u8(2),
            Self::Potions => w.u8(3),
            Self::CustomData => w.u8(4),
            Self::Container => w.u8(5),
            Self::Bundle => w.u8(6),
            Self::FireworkExplosion => w.u8(7),
            Self::Fireworks => w.u8(8),
            Self::WritableBook => w.u8(9),
            Self::WrittenBook => w.u8(10),
            Self::AttributeModifiers => w.u8(11),
            Self::Trim => w.u8(12),
            Self::Jukebox => w.u8(13),
            Self::VillagerVariant => w.u8(14),
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| match r.u8()? {
            0 => Ok(Self::Damage),
            1 => Ok(Self::Enchantments),
            2 => Ok(Self::StoredEnchantments),
            3 => Ok(Self::Potions),
            4 => Ok(Self::CustomData),
            5 => Ok(Self::Container),
            6 => Ok(Self::Bundle),
            7 => Ok(Self::FireworkExplosion),
            8 => Ok(Self::Fireworks),
            9 => Ok(Self::WritableBook),
            10 => Ok(Self::WrittenBook),
            11 => Ok(Self::AttributeModifiers),
            12 => Ok(Self::Trim),
            13 => Ok(Self::Jukebox),
            14 => Ok(Self::VillagerVariant),
            v => Err(ComponentCodecError::UnknownTag(v)),
        })
    }
}
impl PartialPredicate {
    pub fn kind(&self) -> PartialPredicateKind {
        match self {
            Self::Damage(_) => PartialPredicateKind::Damage,
            Self::Enchantments(_) => PartialPredicateKind::Enchantments,
            Self::StoredEnchantments(_) => PartialPredicateKind::StoredEnchantments,
            Self::Potions(_) => PartialPredicateKind::Potions,
            Self::CustomData(_) => PartialPredicateKind::CustomData,
            Self::Container(_) => PartialPredicateKind::Container,
            Self::Bundle(_) => PartialPredicateKind::Bundle,
            Self::FireworkExplosion(_) => PartialPredicateKind::FireworkExplosion,
            Self::Fireworks(_) => PartialPredicateKind::Fireworks,
            Self::WritableBook(_) => PartialPredicateKind::WritableBook,
            Self::WrittenBook(_) => PartialPredicateKind::WrittenBook,
            Self::AttributeModifiers(_) => PartialPredicateKind::AttributeModifiers,
            Self::Trim(_) => PartialPredicateKind::Trim,
            Self::Jukebox(_) => PartialPredicateKind::Jukebox,
            Self::VillagerVariant(_) => PartialPredicateKind::VillagerVariant,
        }
    }
}
/// Actual exact predicate contains typed component values, with no
/// tombstones. Both writer and reader use the normal DCP1 type dispatch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExactComponents(pub BTreeMap<DataComponentId, ComponentValue>);
impl FieldCodec for ExactComponents {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.count(self.0.len())?;
        out.scoped(|w| {
            for (id, v) in &self.0 {
                check_kind(*id, v)?;
                id.put(w)?;
                write_value(w, v)?;
            }
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        let n = rd.count()?;
        if n > DATA_COMPONENT_COUNT {
            return Err(ComponentCodecError::OversizedCount);
        }
        rd.scoped(|r| {
            let mut map = BTreeMap::new();
            for _ in 0..n {
                let id = DataComponentId::get(r)?;
                if map.last_key_value().is_some_and(|(old, _)| old >= &id) {
                    return Err(ComponentCodecError::NonCanonicalOrder);
                }
                let v = read_value(r)?;
                check_kind(id, &v)?;
                map.insert(id, v);
            }
            Ok(Self(map))
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentMatchers {
    pub exact: ExactComponents,
    pub partial: BTreeMap<PartialPredicateKind, PartialPredicate>,
}
impl FieldCodec for ComponentMatchers {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        if !(self.partial.iter().all(|(k, v)| *k == v.kind())) {
            return Err(ComponentCodecError::InvalidValue("ComponentMatchers"));
        }
        out.scoped(|w| {
            self.exact.put(w)?;
            self.partial.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                exact: <ExactComponents>::get(r)?,
                partial: <BTreeMap<PartialPredicateKind, PartialPredicate> as FieldCodec>::get(r)?,
            };
            if !(value.partial.iter().all(|(k, v)| *k == v.kind())) {
                return Err(ComponentCodecError::InvalidValue("ComponentMatchers"));
            }
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ItemPredicate {
    pub items: Option<RegistrySet>,
    pub count: IntBounds,
    pub components: ComponentMatchers,
}
impl FieldCodec for ItemPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.items.put(w)?;
            self.count.put(w)?;
            self.components.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                items: <Option<RegistrySet>>::get(r)?,
                count: <IntBounds>::get(r)?,
                components: <ComponentMatchers>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct BlockPredicate {
    pub blocks: Option<RegistrySet>,
    pub properties: Option<BTreeMap<String, PropertyMatcher>>,
    pub nbt: Option<BTreeMap<String, NbtTag>>,
    pub components: ComponentMatchers,
}
impl FieldCodec for BlockPredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.blocks.put(w)?;
            self.properties.put(w)?;
            self.nbt.put(w)?;
            self.components.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                blocks: <Option<RegistrySet>>::get(r)?,
                properties: <Option<BTreeMap<String, PropertyMatcher>>>::get(r)?,
                nbt: <Option<BTreeMap<String, NbtTag>>>::get(r)?,
                components: <ComponentMatchers>::get(r)?,
            };
            Ok(value)
        })
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct AdventurePredicate {
    pub predicates: Vec<BlockPredicate>,
}
impl FieldCodec for AdventurePredicate {
    fn put(&self, out: &mut Writer) -> CodecResult<()> {
        out.scoped(|w| {
            self.predicates.put(w)?;
            Ok(())
        })
    }
    fn get(rd: &mut Reader<'_>) -> CodecResult<Self> {
        rd.scoped(|r| {
            let value = Self {
                predicates: <Vec<BlockPredicate>>::get(r)?,
            };
            Ok(value)
        })
    }
}
fn write_value(out: &mut Writer, value: &ComponentValue) -> CodecResult<()> {
    match value {
        ComponentValue::Unit => out.u8(0),
        ComponentValue::Bool(v) => {
            out.u8(1)?;
            out.boolean(*v)
        }
        ComponentValue::Int(v) => {
            out.u8(2)?;
            out.i32(*v)
        }
        ComponentValue::Float(v) => {
            out.u8(3)?;
            out.f32(*v)
        }
        ComponentValue::Text(v) => {
            out.u8(4)?;
            out.text(v)
        }
        ComponentValue::TextList(v) => {
            out.u8(5)?;
            out.count(v.len())?;
            for s in v {
                out.text(s)?;
            }
            Ok(())
        }
        ComponentValue::Identifier(v) => {
            out.u8(6)?;
            out.identifier(v)
        }
        ComponentValue::ColorRgb(v) => {
            check_color(*v)?;
            out.u8(7)?;
            out.u32(*v)
        }
        ComponentValue::Enchantments(v) => {
            out.u8(8)?;
            out.count(v.len())?;
            for (key, &level) in v {
                out.identifier(key)?;
                out.i32(level)?;
            }
            Ok(())
        }
        ComponentValue::CustomModelData {
            floats,
            flags,
            strings,
            colors,
        } => {
            out.u8(9)?;
            out.count(floats.len())?;
            for &v in floats {
                out.f32(v)?;
            }
            out.count(flags.len())?;
            for &v in flags {
                out.boolean(v)?;
            }
            out.count(strings.len())?;
            for v in strings {
                out.text(v)?;
            }
            out.count(colors.len())?;
            for &v in colors {
                out.i32(v)?;
            }
            Ok(())
        }
        ComponentValue::AttributeModifiers(v) => {
            out.u8(10)?;
            out.count(v.len())?;
            for entry in v {
                out.identifier(&entry.attribute)?;
                out.identifier(&entry.modifier_id)?;
                out.f64(entry.amount)?;
                let operation = match entry.operation {
                    AttributeOperation::AddValue => 0,
                    AttributeOperation::AddMultipliedBase => 1,
                    AttributeOperation::AddMultipliedTotal => 2,
                };
                out.u8(operation)?;
                check_slot_group(&entry.slot_group)?;
                out.blob(entry.slot_group.as_bytes(), MAX_SLOT_GROUP_BYTES)?;
            }
            Ok(())
        }
        ComponentValue::RawNbt(v) => {
            out.u8(11)?;
            out.blob(v, MAX_RAW_NBT_BYTES)
        }
        ComponentValue::RichText(v) => {
            out.u8(12)?;
            v.put(out)
        }
        ComponentValue::RichLore(v) => {
            out.u8(13)?;
            v.put(out)
        }
        ComponentValue::UseEffects(v) => {
            out.u8(14)?;
            v.put(out)
        }
        ComponentValue::DamageType(v) => {
            out.u8(15)?;
            v.put(out)
        }
        ComponentValue::Rarity(v) => {
            out.u8(16)?;
            v.put(out)
        }
        ComponentValue::AdventurePredicate(v) => {
            out.u8(17)?;
            v.put(out)
        }
        ComponentValue::TooltipDisplay(v) => {
            out.u8(18)?;
            v.put(out)
        }
        ComponentValue::Food(v) => {
            out.u8(19)?;
            v.put(out)
        }
        ComponentValue::Consumable(v) => {
            out.u8(20)?;
            v.put(out)
        }
        ComponentValue::ItemTemplate(v) => {
            out.u8(21)?;
            v.put(out)
        }
        ComponentValue::UseCooldown(v) => {
            out.u8(22)?;
            v.put(out)
        }
        ComponentValue::RegistrySet(v) => {
            out.u8(23)?;
            v.put(out)
        }
        ComponentValue::Tool(v) => {
            out.u8(24)?;
            v.put(out)
        }
        ComponentValue::Weapon(v) => {
            out.u8(25)?;
            v.put(out)
        }
        ComponentValue::AttackRange(v) => {
            out.u8(26)?;
            v.put(out)
        }
        ComponentValue::Equippable(v) => {
            out.u8(27)?;
            v.put(out)
        }
        ComponentValue::DeathProtection(v) => {
            out.u8(28)?;
            v.put(out)
        }
        ComponentValue::BlocksAttacks(v) => {
            out.u8(29)?;
            v.put(out)
        }
        ComponentValue::PiercingWeapon(v) => {
            out.u8(30)?;
            v.put(out)
        }
        ComponentValue::KineticWeapon(v) => {
            out.u8(31)?;
            v.put(out)
        }
        ComponentValue::SwingAnimation(v) => {
            out.u8(32)?;
            v.put(out)
        }
        ComponentValue::RegistryRef(v) => {
            out.u8(33)?;
            v.put(out)
        }
        ComponentValue::VillagerFood(v) => {
            out.u8(34)?;
            v.put(out)
        }
        ComponentValue::DyeColor(v) => {
            out.u8(35)?;
            v.put(out)
        }
        ComponentValue::MapDecorations(v) => {
            out.u8(36)?;
            v.put(out)
        }
        ComponentValue::MapPostProcessing(v) => {
            out.u8(37)?;
            v.put(out)
        }
        ComponentValue::ItemTemplates(v) => {
            out.u8(38)?;
            v.put(out)
        }
        ComponentValue::PotionContents(v) => {
            out.u8(39)?;
            v.put(out)
        }
        ComponentValue::StewEffects(v) => {
            out.u8(40)?;
            v.put(out)
        }
        ComponentValue::WritableBook(v) => {
            out.u8(41)?;
            v.put(out)
        }
        ComponentValue::WrittenBook(v) => {
            out.u8(42)?;
            v.put(out)
        }
        ComponentValue::ArmorTrim(v) => {
            out.u8(43)?;
            v.as_ref().put(out)
        }
        ComponentValue::DebugStick(v) => {
            out.u8(44)?;
            v.put(out)
        }
        ComponentValue::Instrument(v) => {
            out.u8(45)?;
            v.put(out)
        }
        ComponentValue::TrimMaterial(v) => {
            out.u8(46)?;
            v.put(out)
        }
        ComponentValue::JukeboxSong(v) => {
            out.u8(47)?;
            v.put(out)
        }
        ComponentValue::ResourceList(v) => {
            out.u8(48)?;
            v.put(out)
        }
        ComponentValue::LodestoneTracker(v) => {
            out.u8(49)?;
            v.put(out)
        }
        ComponentValue::FireworkExplosion(v) => {
            out.u8(50)?;
            v.put(out)
        }
        ComponentValue::Fireworks(v) => {
            out.u8(51)?;
            v.put(out)
        }
        ComponentValue::Profile(v) => {
            out.u8(52)?;
            v.put(out)
        }
        ComponentValue::BannerPatterns(v) => {
            out.u8(53)?;
            v.put(out)
        }
        ComponentValue::PotDecorations(v) => {
            out.u8(54)?;
            v.put(out)
        }
        ComponentValue::Container(v) => {
            out.u8(55)?;
            v.put(out)
        }
        ComponentValue::BlockProperties(v) => {
            out.u8(56)?;
            v.put(out)
        }
        ComponentValue::Bees(v) => {
            out.u8(57)?;
            v.put(out)
        }
        ComponentValue::ItemPredicate(v) => {
            out.u8(58)?;
            v.put(out)
        }
        ComponentValue::ContainerLoot(v) => {
            out.u8(59)?;
            v.put(out)
        }
        ComponentValue::Sound(v) => {
            out.u8(60)?;
            v.put(out)
        }
        ComponentValue::Compostable(v) => {
            out.u8(61)?;
            v.put(out)
        }
        ComponentValue::CookingFuel(v) => {
            out.u8(62)?;
            v.put(out)
        }
        ComponentValue::BrewingFuel(v) => {
            out.u8(63)?;
            v.put(out)
        }
        ComponentValue::MobVisibility(v) => {
            out.u8(64)?;
            v.put(out)
        }
        ComponentValue::FoxVariant(v) => {
            out.u8(65)?;
            v.put(out)
        }
        ComponentValue::SalmonSize(v) => {
            out.u8(66)?;
            v.put(out)
        }
        ComponentValue::ParrotVariant(v) => {
            out.u8(67)?;
            v.put(out)
        }
        ComponentValue::TropicalFishPattern(v) => {
            out.u8(68)?;
            v.put(out)
        }
        ComponentValue::MooshroomVariant(v) => {
            out.u8(69)?;
            v.put(out)
        }
        ComponentValue::RabbitVariant(v) => {
            out.u8(70)?;
            v.put(out)
        }
        ComponentValue::HorseVariant(v) => {
            out.u8(71)?;
            v.put(out)
        }
        ComponentValue::LlamaVariant(v) => {
            out.u8(72)?;
            v.put(out)
        }
        ComponentValue::AxolotlVariant(v) => {
            out.u8(73)?;
            v.put(out)
        }
        ComponentValue::PotteryPattern(v) => {
            out.u8(74)?;
            v.put(out)
        }
        ComponentValue::SignText(v) => {
            out.u8(75)?;
            v.put(out)
        }
    }
}
fn read_value(rd: &mut Reader<'_>) -> CodecResult<ComponentValue> {
    match rd.u8()? {
        0 => Ok(ComponentValue::Unit),
        1 => Ok(ComponentValue::Bool(rd.boolean()?)),
        2 => Ok(ComponentValue::Int(rd.i32()?)),
        3 => Ok(ComponentValue::Float(rd.f32()?)),
        4 => Ok(ComponentValue::Text(rd.text()?)),
        5 => Ok(ComponentValue::TextList(rd.list(Reader::text)?)),
        6 => Ok(ComponentValue::Identifier(rd.identifier()?)),
        7 => {
            let rgb = rd.u32()?;
            check_color(rgb)?;
            Ok(ComponentValue::ColorRgb(rgb))
        }
        8 => {
            let count = rd.count()?;
            let mut map: BTreeMap<String, i32> = BTreeMap::new();
            for _ in 0..count {
                let key = rd.identifier()?;
                if map.contains_key(&key) {
                    return Err(ComponentCodecError::DuplicateEnchantment);
                }
                if map.last_key_value().is_some_and(|(last, _)| last >= &key) {
                    return Err(ComponentCodecError::NonCanonicalOrder);
                }
                let level = rd.i32()?;
                if map.insert(key, level).is_some() {
                    return Err(ComponentCodecError::DuplicateEnchantment);
                }
            }
            Ok(ComponentValue::Enchantments(map))
        }
        9 => Ok(ComponentValue::CustomModelData {
            floats: rd.list(Reader::f32)?,
            flags: rd.list(Reader::boolean)?,
            strings: rd.list(Reader::text)?,
            colors: rd.list(Reader::i32)?,
        }),
        10 => {
            let entries = rd.list(|r| {
                let attribute = r.identifier()?;
                let modifier_id = r.identifier()?;
                let amount = r.f64()?;
                let operation = match r.u8()? {
                    0 => AttributeOperation::AddValue,
                    1 => AttributeOperation::AddMultipliedBase,
                    2 => AttributeOperation::AddMultipliedTotal,
                    v => return Err(ComponentCodecError::UnknownOperation(v)),
                };
                let slot_group = r.string(MAX_SLOT_GROUP_BYTES)?;
                check_slot_group(&slot_group)?;
                Ok(AttributeModifierEntry {
                    attribute,
                    modifier_id,
                    amount,
                    operation,
                    slot_group,
                })
            })?;
            Ok(ComponentValue::AttributeModifiers(entries))
        }
        11 => Ok(ComponentValue::RawNbt(rd.blob(MAX_RAW_NBT_BYTES)?.to_vec())),
        12 => Ok(ComponentValue::RichText(RichText::get(rd)?)),
        13 => Ok(ComponentValue::RichLore(Vec::<RichText>::get(rd)?)),
        14 => Ok(ComponentValue::UseEffects(<UseEffects>::get(rd)?)),
        15 => Ok(ComponentValue::DamageType(<Holder<DamageTypeValue>>::get(
            rd,
        )?)),
        16 => Ok(ComponentValue::Rarity(<Rarity>::get(rd)?)),
        17 => Ok(ComponentValue::AdventurePredicate(
            <AdventurePredicate>::get(rd)?,
        )),
        18 => Ok(ComponentValue::TooltipDisplay(<TooltipDisplay>::get(rd)?)),
        19 => Ok(ComponentValue::Food(<Food>::get(rd)?)),
        20 => Ok(ComponentValue::Consumable(<Consumable>::get(rd)?)),
        21 => Ok(ComponentValue::ItemTemplate(<ItemTemplate>::get(rd)?)),
        22 => Ok(ComponentValue::UseCooldown(<UseCooldown>::get(rd)?)),
        23 => Ok(ComponentValue::RegistrySet(<RegistrySet>::get(rd)?)),
        24 => Ok(ComponentValue::Tool(<Tool>::get(rd)?)),
        25 => Ok(ComponentValue::Weapon(<Weapon>::get(rd)?)),
        26 => Ok(ComponentValue::AttackRange(<AttackRange>::get(rd)?)),
        27 => Ok(ComponentValue::Equippable(<Equippable>::get(rd)?)),
        28 => Ok(ComponentValue::DeathProtection(<DeathProtection>::get(rd)?)),
        29 => Ok(ComponentValue::BlocksAttacks(<BlocksAttacks>::get(rd)?)),
        30 => Ok(ComponentValue::PiercingWeapon(<PiercingWeapon>::get(rd)?)),
        31 => Ok(ComponentValue::KineticWeapon(<KineticWeapon>::get(rd)?)),
        32 => Ok(ComponentValue::SwingAnimation(<SwingAnimation>::get(rd)?)),
        33 => Ok(ComponentValue::RegistryRef(<ResourceId>::get(rd)?)),
        34 => Ok(ComponentValue::VillagerFood(<VillagerFood>::get(rd)?)),
        35 => Ok(ComponentValue::DyeColor(<DyeColor>::get(rd)?)),
        36 => Ok(ComponentValue::MapDecorations(<BTreeMap<
            String,
            MapDecoration,
        > as FieldCodec>::get(
            rd
        )?)),
        37 => Ok(ComponentValue::MapPostProcessing(<MapPostProcessing>::get(
            rd,
        )?)),
        38 => Ok(ComponentValue::ItemTemplates(<Vec<ItemTemplate>>::get(rd)?)),
        39 => Ok(ComponentValue::PotionContents(<PotionContents>::get(rd)?)),
        40 => Ok(ComponentValue::StewEffects(<Vec<StewEffect>>::get(rd)?)),
        41 => Ok(ComponentValue::WritableBook(<WritableBook>::get(rd)?)),
        42 => Ok(ComponentValue::WrittenBook(<WrittenBook>::get(rd)?)),
        43 => Ok(ComponentValue::ArmorTrim(Box::new(<ArmorTrim>::get(rd)?))),
        44 => Ok(ComponentValue::DebugStick(
            <BTreeMap<ResourceId, String> as FieldCodec>::get(rd)?,
        )),
        45 => Ok(ComponentValue::Instrument(<Holder<InstrumentValue>>::get(
            rd,
        )?)),
        46 => Ok(ComponentValue::TrimMaterial(
            <Holder<TrimMaterialValue>>::get(rd)?,
        )),
        47 => Ok(ComponentValue::JukeboxSong(
            <Holder<JukeboxSongValue>>::get(rd)?,
        )),
        48 => Ok(ComponentValue::ResourceList(<Vec<ResourceId>>::get(rd)?)),
        49 => Ok(ComponentValue::LodestoneTracker(<LodestoneTracker>::get(
            rd,
        )?)),
        50 => Ok(ComponentValue::FireworkExplosion(<FireworkExplosion>::get(
            rd,
        )?)),
        51 => Ok(ComponentValue::Fireworks(<Fireworks>::get(rd)?)),
        52 => Ok(ComponentValue::Profile(<Profile>::get(rd)?)),
        53 => Ok(ComponentValue::BannerPatterns(<Vec<BannerLayer>>::get(rd)?)),
        54 => Ok(ComponentValue::PotDecorations(<PotDecorations>::get(rd)?)),
        55 => Ok(ComponentValue::Container(<ContainerContents>::get(rd)?)),
        56 => Ok(ComponentValue::BlockProperties(
            <BTreeMap<String, String> as FieldCodec>::get(rd)?,
        )),
        57 => Ok(ComponentValue::Bees(<Vec<BeeOccupant>>::get(rd)?)),
        58 => Ok(ComponentValue::ItemPredicate(<ItemPredicate>::get(rd)?)),
        59 => Ok(ComponentValue::ContainerLoot(<ContainerLoot>::get(rd)?)),
        60 => Ok(ComponentValue::Sound(<Holder<SoundValue>>::get(rd)?)),
        61 => Ok(ComponentValue::Compostable(<Compostable>::get(rd)?)),
        62 => Ok(ComponentValue::CookingFuel(<CookingFuel>::get(rd)?)),
        63 => Ok(ComponentValue::BrewingFuel(<BrewingFuel>::get(rd)?)),
        64 => Ok(ComponentValue::MobVisibility(<MobVisibility>::get(rd)?)),
        65 => Ok(ComponentValue::FoxVariant(<FoxVariant>::get(rd)?)),
        66 => Ok(ComponentValue::SalmonSize(<SalmonSize>::get(rd)?)),
        67 => Ok(ComponentValue::ParrotVariant(<ParrotVariant>::get(rd)?)),
        68 => Ok(ComponentValue::TropicalFishPattern(
            <TropicalFishPattern>::get(rd)?,
        )),
        69 => Ok(ComponentValue::MooshroomVariant(<MooshroomVariant>::get(
            rd,
        )?)),
        70 => Ok(ComponentValue::RabbitVariant(<RabbitVariant>::get(rd)?)),
        71 => Ok(ComponentValue::HorseVariant(<HorseVariant>::get(rd)?)),
        72 => Ok(ComponentValue::LlamaVariant(<LlamaVariant>::get(rd)?)),
        73 => Ok(ComponentValue::AxolotlVariant(<AxolotlVariant>::get(rd)?)),
        74 => Ok(ComponentValue::PotteryPattern(
            <Holder<PotteryPatternValue>>::get(rd)?,
        )),
        75 => Ok(ComponentValue::SignText(<SignText>::get(rd)?)),

        v => Err(ComponentCodecError::UnknownTag(v)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn rid(s: &str) -> ResourceId {
        ResourceId::new(s).unwrap()
    }
    fn sound() -> Holder<SoundValue> {
        Holder::Reference(rid("minecraft:entity.generic.eat"))
    }
    fn literal(text: &str) -> RichText {
        RichText {
            content: TextContent::Literal(text.into()),
            style: TextStyle {
                color: None,
                shadow_color: None,
                bold: None,
                italic: None,
                underlined: None,
                strikethrough: None,
                obfuscated: None,
                click: None,
                hover: None,
                insertion: None,
                font: None,
            },
            extra: vec![],
        }
    }
    fn rich() -> RichText {
        RichText {
            content: TextContent::Translate(TranslatedText {
                key: "item.minecraft.stone".into(),
                fallback: Some("Stone".into()),
                args: vec![TextArg::Integer(1)],
            }),
            ..literal("")
        }
    }
    fn item() -> ItemTemplate {
        let mut components = DataComponentPatch::new();
        components
            .set(
                DataComponentId::CustomName,
                ComponentValue::RichText(rich()),
            )
            .unwrap();
        ItemTemplate {
            item: rid("minecraft:glass_bottle"),
            count: 1,
            components,
        }
    }
    fn effect() -> MobEffect {
        MobEffect {
            effect: rid("minecraft:regeneration"),
            duration: 400,
            amplifier: 1,
            ambient: false,
            visible: true,
            show_icon: true,
            hidden: None,
        }
    }
    fn firework() -> FireworkExplosion {
        FireworkExplosion {
            shape: FireworkShape::Star,
            colors: vec![RgbColor(0xff0000)],
            fade_colors: vec![RgbColor(0x00ff00)],
            has_trail: true,
            has_twinkle: false,
        }
    }
    fn empty_matchers() -> ComponentMatchers {
        ComponentMatchers {
            exact: ExactComponents::default(),
            partial: BTreeMap::new(),
        }
    }
    fn sample(kind: ComponentValueKind) -> ComponentValue {
        match kind {
            ComponentValueKind::Unit => ComponentValue::Unit,
            ComponentValueKind::Bool => ComponentValue::Bool(true),
            ComponentValueKind::I32 => ComponentValue::Int(32),
            ComponentValueKind::F32 => ComponentValue::Float(-0.0),
            ComponentValueKind::Text => ComponentValue::Text("한글".into()),
            ComponentValueKind::Identifier => ComponentValue::Identifier("test:models/a".into()),
            ComponentValueKind::Enchantments => ComponentValue::Enchantments(BTreeMap::from([
                ("minecraft:efficiency".into(), 3),
                ("minecraft:unbreaking".into(), 2),
            ])),
            ComponentValueKind::CustomModelData => ComponentValue::CustomModelData {
                floats: vec![1.5, -0.0],
                flags: vec![true, false],
                strings: vec!["one".into(), "".into()],
                colors: vec![0x123456, -1],
            },
            ComponentValueKind::AttributeModifiers => ComponentValue::AttributeModifiers(vec![
                AttributeModifierEntry {
                    attribute: "minecraft:attack_damage".into(),
                    modifier_id: "test:a".into(),
                    amount: 2.5,
                    operation: AttributeOperation::AddValue,
                    slot_group: "mainhand".into(),
                },
                AttributeModifierEntry {
                    attribute: "minecraft:attack_speed".into(),
                    modifier_id: "test:b".into(),
                    amount: -0.125,
                    operation: AttributeOperation::AddMultipliedBase,
                    slot_group: "any".into(),
                },
                AttributeModifierEntry {
                    attribute: "minecraft:attack_speed".into(),
                    modifier_id: "test:c".into(),
                    amount: 0.5,
                    operation: AttributeOperation::AddMultipliedTotal,
                    slot_group: "any".into(),
                },
            ]),
            ComponentValueKind::UseEffects => ComponentValue::UseEffects(UseEffects {
                can_sprint: true,
                interact_vibrations: false,
                speed_multiplier: 1.0,
            }),
            ComponentValueKind::DamageType => {
                ComponentValue::DamageType(Holder::Reference(rid("minecraft:spear")))
            }
            ComponentValueKind::Rarity => ComponentValue::Rarity(Rarity::Rare),
            ComponentValueKind::AdventurePredicate => {
                ComponentValue::AdventurePredicate(AdventurePredicate {
                    predicates: vec![BlockPredicate {
                        blocks: Some(RegistrySet::Tag(rid("minecraft:mineable/pickaxe"))),
                        properties: Some(BTreeMap::from([(
                            "axis".into(),
                            PropertyMatcher::Exact("y".into()),
                        )])),
                        nbt: None,
                        components: empty_matchers(),
                    }],
                })
            }
            ComponentValueKind::TooltipDisplay => ComponentValue::TooltipDisplay(TooltipDisplay {
                hide_tooltip: false,
                hidden_components: vec![DataComponentId::Enchantments],
            }),
            ComponentValueKind::Food => ComponentValue::Food(Food {
                nutrition: 6,
                saturation: 7.2,
                can_always_eat: true,
            }),
            ComponentValueKind::Consumable => ComponentValue::Consumable(Consumable {
                consume_seconds: 1.6,
                animation: ItemUseAnimation::Eat,
                sound: sound(),
                has_consume_particles: true,
                on_consume_effects: vec![ConsumeEffect::ApplyEffects(ApplyEffects {
                    effects: vec![effect()],
                    probability: 0.75,
                })],
            }),
            ComponentValueKind::ItemTemplate => ComponentValue::ItemTemplate(item()),
            ComponentValueKind::UseCooldown => ComponentValue::UseCooldown(UseCooldown {
                seconds: 1.0,
                cooldown_group: Some(rid("minecraft:shield")),
            }),
            ComponentValueKind::RegistrySet => {
                ComponentValue::RegistrySet(RegistrySet::Tag(rid("minecraft:is_explosion")))
            }
            ComponentValueKind::Tool => ComponentValue::Tool(Tool {
                rules: vec![ToolRule {
                    blocks: RegistrySet::Elements(vec![rid("minecraft:stone")]),
                    speed: Some(6.),
                    correct_for_drops: Some(true),
                }],
                default_mining_speed: 1.,
                damage_per_block: 1,
                can_destroy_blocks_in_creative: true,
            }),
            ComponentValueKind::Weapon => ComponentValue::Weapon(Weapon {
                item_damage_per_attack: 2,
                disable_blocking_for_seconds: 5.0,
            }),
            ComponentValueKind::AttackRange => ComponentValue::AttackRange(AttackRange {
                min_reach: 2.,
                max_reach: 4.5,
                min_creative_reach: 2.,
                max_creative_reach: 6.5,
                hitbox_margin: 0.125,
                mob_factor: 0.5,
            }),
            ComponentValueKind::Equippable => ComponentValue::Equippable(Equippable {
                slot: EquipmentSlot::Body,
                equip_sound: sound(),
                asset_id: Some(rid("minecraft:netherite")),
                camera_overlay: None,
                allowed_entities: Some(RegistrySet::Tag(rid("minecraft:can_wear_nautilus_armor"))),
                dispensable: true,
                swappable: true,
                damage_on_hurt: false,
                equip_on_interact: true,
                can_be_sheared: true,
                shearing_sound: sound(),
            }),
            ComponentValueKind::DeathProtection => {
                ComponentValue::DeathProtection(DeathProtection {
                    death_effects: vec![
                        ConsumeEffect::ClearAll,
                        ConsumeEffect::ApplyEffects(ApplyEffects {
                            effects: vec![effect()],
                            probability: 1.,
                        }),
                    ],
                })
            }
            ComponentValueKind::BlocksAttacks => ComponentValue::BlocksAttacks(BlocksAttacks {
                block_delay_seconds: 0.25,
                disable_cooldown_scale: 1.,
                damage_reductions: vec![DamageReduction {
                    horizontal_blocking_angle: 90.,
                    damage_type: None,
                    base: 0.,
                    factor: 1.,
                }],
                item_damage: ItemDamageFunction {
                    threshold: 3.,
                    base: 1.,
                    factor: 1.,
                },
                bypassed_by: Some(RegistrySet::Tag(rid("minecraft:bypasses_shield"))),
                block_sound: Some(sound()),
                disable_sound: None,
            }),
            ComponentValueKind::PiercingWeapon => ComponentValue::PiercingWeapon(PiercingWeapon {
                deals_knockback: true,
                dismounts: false,
                sound: Some(sound()),
                hit_sound: None,
            }),
            ComponentValueKind::KineticWeapon => ComponentValue::KineticWeapon(KineticWeapon {
                contact_cooldown_ticks: 10,
                delay_ticks: 15,
                dismount_conditions: None,
                knockback_conditions: Some(KineticCondition {
                    max_duration_ticks: 200,
                    min_speed: 5.1,
                    min_relative_speed: 0.,
                }),
                damage_conditions: None,
                forward_movement: 0.38,
                damage_multiplier: 0.7,
                sound: Some(sound()),
                hit_sound: None,
            }),
            ComponentValueKind::SwingAnimation => ComponentValue::SwingAnimation(SwingAnimation {
                animation_type: SwingAnimationType::Stab,
                duration: 17,
            }),
            ComponentValueKind::RegistryRef => {
                ComponentValue::RegistryRef(rid("minecraft:temperate"))
            }
            ComponentValueKind::VillagerFood => {
                ComponentValue::VillagerFood(VillagerFood { nutrition: 1 })
            }
            ComponentValueKind::DyeColor => ComponentValue::DyeColor(DyeColor::LightBlue),
            ComponentValueKind::MapDecorations => {
                ComponentValue::MapDecorations(BTreeMap::from([(
                    "marker".into(),
                    MapDecoration {
                        decoration_type: rid("minecraft:player"),
                        x: 1.5,
                        z: -2.25,
                        rotation: 15.,
                    },
                )]))
            }
            ComponentValueKind::MapPostProcessing => {
                ComponentValue::MapPostProcessing(MapPostProcessing::Lock)
            }
            ComponentValueKind::ItemTemplates => ComponentValue::ItemTemplates(vec![item()]),
            ComponentValueKind::PotionContents => ComponentValue::PotionContents(PotionContents {
                potion: Some(rid("minecraft:regeneration")),
                custom_color: Some(RgbColor(0x123456)),
                custom_effects: vec![effect()],
                custom_name: Some("custom".into()),
            }),
            ComponentValueKind::StewEffects => ComponentValue::StewEffects(vec![StewEffect {
                effect: rid("minecraft:night_vision"),
                duration: 100,
            }]),
            ComponentValueKind::WritableBook => ComponentValue::WritableBook(WritableBook {
                pages: vec![Filterable {
                    raw: "hello".into(),
                    filtered: None,
                }],
            }),
            ComponentValueKind::WrittenBook => ComponentValue::WrittenBook(WrittenBook {
                title: Filterable {
                    raw: "title".into(),
                    filtered: Some("safe".into()),
                },
                author: "author".into(),
                generation: 1,
                pages: vec![Filterable {
                    raw: rich(),
                    filtered: None,
                }],
                resolved: true,
            }),
            ComponentValueKind::ArmorTrim => ComponentValue::ArmorTrim(Box::new(ArmorTrim {
                material: Holder::Reference(rid("minecraft:netherite")),
                pattern: Holder::Reference(rid("minecraft:sentry")),
            })),
            ComponentValueKind::DebugStick => ComponentValue::DebugStick(BTreeMap::from([(
                rid("minecraft:oak_log"),
                "axis".into(),
            )])),
            ComponentValueKind::Instrument => {
                ComponentValue::Instrument(Holder::Reference(rid("minecraft:ponder_goat_horn")))
            }
            ComponentValueKind::TrimMaterial => {
                ComponentValue::TrimMaterial(Holder::Reference(rid("minecraft:netherite")))
            }
            ComponentValueKind::JukeboxSong => {
                ComponentValue::JukeboxSong(Holder::Reference(rid("minecraft:cat")))
            }
            ComponentValueKind::ResourceList => {
                ComponentValue::ResourceList(vec![rid("minecraft:oak_planks")])
            }
            ComponentValueKind::LodestoneTracker => {
                ComponentValue::LodestoneTracker(LodestoneTracker {
                    target: Some(GlobalPos {
                        dimension: rid("minecraft:overworld"),
                        x: -9,
                        y: 64,
                        z: 20,
                    }),
                    tracked: true,
                })
            }
            ComponentValueKind::FireworkExplosion => ComponentValue::FireworkExplosion(firework()),
            ComponentValueKind::Fireworks => ComponentValue::Fireworks(Fireworks {
                flight_duration: 1,
                explosions: vec![firework()],
            }),
            ComponentValueKind::Profile => ComponentValue::Profile(Profile {
                contents: ProfileContents::DynamicId([1; 16]),
                skin_patch: SkinPatch {
                    body: None,
                    cape: None,
                    elytra: None,
                    model: Some(PlayerModelType::Slim),
                },
            }),
            ComponentValueKind::BannerPatterns => {
                ComponentValue::BannerPatterns(vec![BannerLayer {
                    pattern: Holder::Reference(rid("minecraft:rhombus")),
                    color: DyeColor::Cyan,
                }])
            }
            ComponentValueKind::PotDecorations => ComponentValue::PotDecorations(PotDecorations {
                back: Some(item()),
                left: None,
                right: None,
                front: Some(item()),
            }),
            ComponentValueKind::Container => ComponentValue::Container(ContainerContents {
                items: vec![None, Some(item())],
            }),
            ComponentValueKind::BlockProperties => {
                ComponentValue::BlockProperties(BTreeMap::from([("axis".into(), "y".into())]))
            }
            ComponentValueKind::Bees => ComponentValue::Bees(vec![BeeOccupant {
                entity_type: rid("minecraft:bee"),
                entity_data: BTreeMap::from([("HasNectar".into(), NbtTag::Byte(1))]),
                ticks_in_hive: 3,
                min_ticks_in_hive: 20,
            }]),
            ComponentValueKind::ItemPredicate => ComponentValue::ItemPredicate(ItemPredicate {
                items: Some(RegistrySet::Tag(rid("minecraft:planks"))),
                count: IntBounds {
                    min: Some(1),
                    max: Some(64),
                },
                components: empty_matchers(),
            }),
            ComponentValueKind::ContainerLoot => ComponentValue::ContainerLoot(ContainerLoot {
                loot_table: rid("minecraft:chests/simple_dungeon"),
                seed: -42,
            }),
            ComponentValueKind::Sound => ComponentValue::Sound(sound()),
            ComponentValueKind::Compostable => ComponentValue::Compostable(Compostable {
                layers: ResolvableInt::Reference(rid("minecraft:compostable/always_add_one")),
            }),
            ComponentValueKind::CookingFuel => ComponentValue::CookingFuel(CookingFuel {
                burn_time: ResolvableInt::Reference(rid(
                    "minecraft:cooking/time_wood_items_extra_small",
                )),
                speed_multiplier: ResolvableFloat::Constant(1.),
            }),
            ComponentValueKind::BrewingFuel => ComponentValue::BrewingFuel(BrewingFuel {
                uses: ResolvableInt::Constant(20),
                speed_multiplier: ResolvableFloat::Reference(rid(
                    "minecraft:brewing/speed_default",
                )),
            }),
            ComponentValueKind::MobVisibility => ComponentValue::MobVisibility(MobVisibility {
                targeting_entity_types: RegistrySet::Elements(vec![rid("minecraft:piglin")]),
                visibility: 0.5,
            }),
            ComponentValueKind::FoxVariant => ComponentValue::FoxVariant(FoxVariant::Snow),
            ComponentValueKind::SalmonSize => ComponentValue::SalmonSize(SalmonSize::Large),
            ComponentValueKind::ParrotVariant => {
                ComponentValue::ParrotVariant(ParrotVariant::YellowBlue)
            }
            ComponentValueKind::TropicalFishPattern => {
                ComponentValue::TropicalFishPattern(TropicalFishPattern::Clayfish)
            }
            ComponentValueKind::MooshroomVariant => {
                ComponentValue::MooshroomVariant(MooshroomVariant::Brown)
            }
            ComponentValueKind::RabbitVariant => ComponentValue::RabbitVariant(RabbitVariant::Gold),
            ComponentValueKind::HorseVariant => {
                ComponentValue::HorseVariant(HorseVariant::DarkBrown)
            }
            ComponentValueKind::LlamaVariant => ComponentValue::LlamaVariant(LlamaVariant::Gray),
            ComponentValueKind::AxolotlVariant => {
                ComponentValue::AxolotlVariant(AxolotlVariant::Cyan)
            }
            ComponentValueKind::PotteryPattern => {
                ComponentValue::PotteryPattern(Holder::Reference(rid("minecraft:heartbreak")))
            }
            ComponentValueKind::SignText => ComponentValue::SignText(SignText {
                messages: vec![rich(); 4],
                filtered_messages: vec![literal(""); 4],
                color: DyeColor::Black,
                has_glowing_text: true,
            }),

            ComponentValueKind::DyedColor => ComponentValue::ColorRgb(0x123456),
            ComponentValueKind::Lore => ComponentValue::TextList(vec!["a".into(), "나".into()]),
            ComponentValueKind::OpaqueNbt => ComponentValue::RawNbt(vec![0, 255, 10, 2]),
        }
    }
    fn single(id: DataComponentId, value: ComponentValue) -> Vec<u8> {
        let mut patch = DataComponentPatch::new();
        patch.set(id, value).unwrap();
        patch.encode_patch().unwrap()
    }
    fn decode(bytes: &[u8]) -> CodecResult<DataComponentPatch> {
        DataComponentPatch::decode_patch(bytes)
    }
    #[test]
    fn structured_components_reject_raw_payload_and_nested_malformed_values() {
        let allowed = BTreeSet::from([
            DataComponentId::CustomData,
            DataComponentId::EntityData,
            DataComponentId::BucketEntityData,
            DataComponentId::BlockEntityData,
        ]);
        for id in ALL {
            let mut patch = DataComponentPatch::new();
            let result = patch.set(id, ComponentValue::RawNbt(vec![10, 0, 0]));
            assert_eq!(result.is_ok(), allowed.contains(&id), "{id:?}");
        }
        let bad_tree = NbtTag::List(NbtList {
            element_tag: 3,
            values: vec![NbtTag::Byte(1)],
        });
        let bad_bee = BeeOccupant {
            entity_type: rid("minecraft:bee"),
            entity_data: BTreeMap::from([("bad".into(), bad_tree)]),
            ticks_in_hive: 1,
            min_ticks_in_hive: 2,
        };
        assert!(matches!(
            DataComponentPatch::new()
                .set(DataComponentId::Bees, ComponentValue::Bees(vec![bad_bee])),
            Err(ComponentCodecError::InvalidValue("NbtList"))
        ));
        let mut nested = literal("x");
        for _ in 0..80 {
            nested = RichText {
                extra: vec![nested],
                ..literal("")
            };
        }
        assert_eq!(
            DataComponentPatch::new().set(
                DataComponentId::CustomName,
                ComponentValue::RichText(nested)
            ),
            Err(ComponentCodecError::NestingLimit)
        );
        let bad = ItemPredicate {
            items: None,
            count: IntBounds {
                min: Some(1),
                max: Some(64),
            },
            components: ComponentMatchers {
                exact: ExactComponents(BTreeMap::from([(
                    DataComponentId::Food,
                    ComponentValue::RawNbt(vec![10, 0, 0]),
                )])),
                partial: BTreeMap::new(),
            },
        };
        assert!(matches!(
            DataComponentPatch::new()
                .set(DataComponentId::Lock, ComponentValue::ItemPredicate(bad)),
            Err(ComponentCodecError::WrongValueKind { .. })
        ));
        let wrong = ItemPredicate {
            items: None,
            count: IntBounds {
                min: None,
                max: None,
            },
            components: ComponentMatchers {
                exact: ExactComponents::default(),
                partial: BTreeMap::from([(
                    PartialPredicateKind::Damage,
                    PartialPredicate::VillagerVariant(RegistrySet::Tag(rid("minecraft:test"))),
                )]),
            },
        };
        assert_eq!(
            DataComponentPatch::new()
                .set(DataComponentId::Lock, ComponentValue::ItemPredicate(wrong)),
            Err(ComponentCodecError::InvalidValue("ComponentMatchers"))
        );
        let container = single(
            DataComponentId::Container,
            ComponentValue::Container(ContainerContents {
                items: vec![Some(item()), None],
            }),
        );
        for n in 0..container.len() {
            assert!(decode(&container[..n]).is_err(), "container prefix {n}");
        }
    }

    // Independent pinned data-generator report evidence. Decode actual
    // fields of representative nonempty component assets into the same
    // production types and DCP1 writer used by the SDK. The report is JSON
    // data, not the DCP1 wire and not a native client oracle.
    #[test]
    fn actual_mc263_report_registry_and_component_field_roundtrips() {
        use serde_json::Value;
        let reports = std::env::var_os("ARROW_REPORTS_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"E:\projects\Arrow\generated\reports"));
        let report: Value = serde_json::from_slice(
            &std::fs::read(reports.join("registries.json")).expect("pinned registries.json"),
        )
        .unwrap();
        let official = report["minecraft:data_component_type"]["entries"]
            .as_object()
            .unwrap();
        assert_eq!(official.len(), ALL.len());
        for id in ALL {
            assert_eq!(
                official[id.key()]["protocol_id"].as_u64(),
                Some(u64::from(id.protocol_id()))
            );
        }
        let assets = reports.join("minecraft/components/item");
        let mut asset_count = 0usize;
        let mut observed = BTreeMap::<DataComponentId, usize>::new();
        for entry in std::fs::read_dir(&assets).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let v: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let entries = v["components"].as_object().unwrap();
            asset_count += 1;
            for key in entries.keys() {
                let id = DataComponentId::from_key(key).expect("report component not in registry");
                *observed.entry(id).or_default() += 1;
            }
        }
        assert_eq!(asset_count, 1658);
        assert_eq!(observed.len(), 69);
        let get = |item: &str, key: &str| -> Value {
            let v: Value = serde_json::from_slice(
                &std::fs::read(assets.join(format!("{item}.json"))).unwrap(),
            )
            .unwrap();
            v["components"][format!("minecraft:{key}")].clone()
        };
        let f = |v: &Value, k: &str| v[k].as_f64().unwrap() as f32;
        let i = |v: &Value, k: &str| i32::try_from(v[k].as_i64().unwrap()).unwrap();
        let b = |v: &Value, k: &str| v[k].as_bool().unwrap();
        let key = |v: &Value, k: &str| ResourceId::new(v[k].as_str().unwrap()).unwrap();
        let check = |id: DataComponentId, value: ComponentValue| {
            let bytes = single(id, value.clone());
            let patch = decode(&bytes).unwrap();
            assert_eq!(patch.added().get(&id), Some(&value));
            assert_eq!(patch.encode_patch().unwrap(), bytes);
        };
        let v = get("copper_spear", "use_effects");
        check(
            DataComponentId::UseEffects,
            ComponentValue::UseEffects(UseEffects {
                can_sprint: b(&v, "can_sprint"),
                interact_vibrations: b(&v, "interact_vibrations"),
                speed_multiplier: f(&v, "speed_multiplier"),
            }),
        );
        let v = get("suspicious_stew", "food");
        check(
            DataComponentId::Food,
            ComponentValue::Food(Food {
                nutrition: i(&v, "nutrition"),
                saturation: f(&v, "saturation"),
                can_always_eat: b(&v, "can_always_eat"),
            }),
        );
        let v = get("copper_spear", "attack_range");
        check(
            DataComponentId::AttackRange,
            ComponentValue::AttackRange(AttackRange {
                min_reach: f(&v, "min_reach"),
                max_reach: f(&v, "max_reach"),
                min_creative_reach: f(&v, "min_creative_reach"),
                max_creative_reach: f(&v, "max_creative_reach"),
                hitbox_margin: f(&v, "hitbox_margin"),
                mob_factor: f(&v, "mob_factor"),
            }),
        );
        let v = get("decorated_pot", "pot_decorations");
        let pot_item = |k: &str| {
            Some(ItemTemplate {
                item: key(&v[k], "id"),
                count: v[k]["count"]
                    .as_i64()
                    .map_or(1, |n| i32::try_from(n).unwrap()),
                components: DataComponentPatch::new(),
            })
        };
        check(
            DataComponentId::PotDecorations,
            ComponentValue::PotDecorations(PotDecorations {
                back: pot_item("back"),
                left: pot_item("left"),
                right: pot_item("right"),
                front: pot_item("front"),
            }),
        );
        let v = get("acacia_button", "cooking_fuel");
        check(
            DataComponentId::CookingFuel,
            ComponentValue::CookingFuel(CookingFuel {
                burn_time: ResolvableInt::Reference(key(&v, "burn_time")),
                speed_multiplier: ResolvableFloat::Reference(key(&v, "speed_multiplier")),
            }),
        );
        let v = get("acacia_hanging_sign", "sign_text_front");
        assert_eq!(v["color"].as_str(), Some("black"));
        let messages = v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| literal(s.as_str().unwrap()))
            .collect::<Vec<_>>();
        check(
            DataComponentId::SignTextFront,
            ComponentValue::SignText(SignText {
                filtered_messages: messages.clone(),
                messages,
                color: DyeColor::Black,
                has_glowing_text: b(&v, "has_glowing_text"),
            }),
        );
        let v = get("lingering_potion", "potion_contents");
        assert!(v.as_object().unwrap().is_empty());
        check(
            DataComponentId::PotionContents,
            ComponentValue::PotionContents(PotionContents {
                potion: None,
                custom_color: None,
                custom_effects: vec![],
                custom_name: None,
            }),
        );
        let v = get("copper_spear", "item_name");
        check(
            DataComponentId::ItemName,
            ComponentValue::RichText(RichText {
                content: TextContent::Translate(TranslatedText {
                    key: v["translate"].as_str().unwrap().into(),
                    fallback: None,
                    args: vec![],
                }),
                ..literal("")
            }),
        );
        eprintln!(
            "actual report registry IDs={}, item component files={}, observed component families={}, representative typed asset roundtrips=8",
            official.len(),
            asset_count,
            observed.len()
        );
    }

    #[test]
    fn registry_bijection() {
        let mut keys = BTreeSet::new();
        assert_eq!(ALL, DataComponentId::ALL);
        for (n, id) in ALL.into_iter().enumerate() {
            assert_eq!(id.protocol_id(), n as u16);
            assert_eq!(DataComponentId::from_protocol_id(n as u16), Some(id));
            assert!(keys.insert(id.key()));
            assert_eq!(DataComponentId::from_key(id.key()), Some(id));
            assert_eq!(
                DataComponentId::from_key(id.key().strip_prefix("minecraft:").unwrap()),
                Some(id)
            );
        }
        assert_eq!(keys.len(), 122);
        assert_eq!(DataComponentId::from_protocol_id(122), None);
        assert_eq!(DataComponentId::from_protocol_id(u16::MAX), None);
        assert_eq!(DataComponentId::from_key("other:max_stack_size"), None);
        assert_eq!(DataComponentId::from_key("Minecraft:damage"), None);
        assert_eq!(
            DataComponentId::WolfSoundVariant.key(),
            "minecraft:wolf/sound_variant"
        );
        assert_eq!(DataComponentId::SignTextBack.protocol_id(), 119);
        assert_eq!(DataComponentId::CushionColor.protocol_id(), 121);
    }
    #[test]
    fn set_remove_merge() {
        use DataComponentId::{Damage, MaxDamage, Waxed};
        let mut a = DataComponentPatch::new();
        a.set(Damage, ComponentValue::Int(20)).unwrap();
        a.remove(Damage);
        assert!(!a.added().contains_key(&Damage));
        assert!(a.removed().contains(&Damage));
        a.set(Damage, ComponentValue::Int(10)).unwrap();
        assert!(!a.removed().contains(&Damage));
        a.set(MaxDamage, ComponentValue::Int(100)).unwrap();
        let mut b = DataComponentPatch::new();
        b.remove(Damage);
        b.set(Waxed, ComponentValue::Unit).unwrap();
        a.merge(&b);
        assert!(a.removed().contains(&Damage));
        assert_eq!(a.added().get(&MaxDamage), Some(&ComponentValue::Int(100)));
        assert_eq!(a.added().get(&Waxed), Some(&ComponentValue::Unit));
        assert_eq!(decode(&a.encode_patch().unwrap()).unwrap(), a);
    }
    #[test]
    fn every_registry_id_and_value_variant_roundtrip() {
        let mut patch = DataComponentPatch::new();
        for id in ALL {
            patch.set(id, sample(id.value_kind())).unwrap();
        }
        let bytes = patch.encode_patch().unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded, patch);
        assert_eq!(decoded.added().len(), 122);
        assert_eq!(decoded.encode_patch().unwrap(), bytes);
    }
    #[test]
    fn all_tombstones_roundtrip() {
        let mut patch = DataComponentPatch::new();
        for id in ALL {
            patch.remove(id);
        }
        assert_eq!(decode(&patch.encode_patch().unwrap()).unwrap(), patch);
    }
    #[test]
    fn fixed_width_le_fixture() {
        let bytes = single(DataComponentId::Damage, ComponentValue::Int(0x01020304));
        assert_eq!(
            bytes,
            vec![
                b'D', b'C', b'P', b'1', 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 2, 4, 3, 2, 1
            ]
        );
        assert_eq!(decode(&bytes).unwrap().encode_patch().unwrap(), bytes);
    }
    #[test]
    fn nan_and_infinity_rejected_on_set_and_decode() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut p = DataComponentPatch::new();
            p.set(
                DataComponentId::MinimumAttackCharge,
                ComponentValue::Float(0.5),
            )
            .unwrap();
            assert_eq!(
                p.set(
                    DataComponentId::MinimumAttackCharge,
                    ComponentValue::Float(bad)
                ),
                Err(ComponentCodecError::NonFiniteFloat)
            );
            assert_eq!(
                p.added().get(&DataComponentId::MinimumAttackCharge),
                Some(&ComponentValue::Float(0.5))
            );
            let mut bytes = p.encode_patch().unwrap();
            bytes[15..19].copy_from_slice(&bad.to_le_bytes());
            assert_eq!(decode(&bytes), Err(ComponentCodecError::NonFiniteFloat));
        }
        let mut value = sample(ComponentValueKind::AttributeModifiers);
        if let ComponentValue::AttributeModifiers(entries) = &mut value {
            entries[0].amount = f64::INFINITY;
        }
        assert_eq!(
            DataComponentPatch::new().set(DataComponentId::AttributeModifiers, value),
            Err(ComponentCodecError::NonFiniteFloat)
        );
    }
    #[test]
    fn bad_id_tag_bool_and_trailing() {
        let mut bytes = single(
            DataComponentId::EnchantmentGlintOverride,
            ComponentValue::Bool(false),
        );
        let good = bytes.clone();
        bytes[12..14].copy_from_slice(&122u16.to_le_bytes());
        assert_eq!(decode(&bytes), Err(ComponentCodecError::UnknownId(122)));
        bytes = good.clone();
        bytes[14] = 255;
        assert_eq!(decode(&bytes), Err(ComponentCodecError::UnknownTag(255)));
        bytes = good.clone();
        bytes[15] = 2;
        assert_eq!(decode(&bytes), Err(ComponentCodecError::InvalidBoolean(2)));
        bytes = good;
        bytes.push(0);
        assert_eq!(decode(&bytes), Err(ComponentCodecError::TrailingBytes));
    }
    #[test]
    fn truncation_of_every_prefix() {
        let bytes = single(
            DataComponentId::CustomModelData,
            sample(ComponentValueKind::CustomModelData),
        );
        for n in 0..bytes.len() {
            assert!(decode(&bytes[..n]).is_err(), "prefix {n}");
        }
    }
    #[test]
    fn malformed_patch_order_and_overlap() {
        let mut bytes = b"DCP1".to_vec();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&3u16.to_le_bytes());
        assert_eq!(decode(&bytes), Err(ComponentCodecError::NonCanonicalOrder));
        bytes[14..16].copy_from_slice(&4u16.to_le_bytes());
        assert_eq!(
            decode(&bytes),
            Err(ComponentCodecError::DuplicateId(
                DataComponentId::Unbreakable
            ))
        );
        let mut overlap = single(DataComponentId::Unbreakable, ComponentValue::Unit);
        overlap[8..12].copy_from_slice(&1u32.to_le_bytes());
        overlap.extend_from_slice(&4u16.to_le_bytes());
        assert_eq!(
            decode(&overlap),
            Err(ComponentCodecError::ConflictingId(
                DataComponentId::Unbreakable
            ))
        );
        let mut duplicate = single(DataComponentId::Unbreakable, ComponentValue::Unit);
        duplicate[4..8].copy_from_slice(&2u32.to_le_bytes());
        duplicate.extend_from_slice(&[4, 0, 0]);
        assert_eq!(
            decode(&duplicate),
            Err(ComponentCodecError::DuplicateId(
                DataComponentId::Unbreakable
            ))
        );
    }
    #[test]
    fn bounds_and_wrong_kind() {
        let mut p = DataComponentPatch::new();
        assert!(matches!(
            p.set(DataComponentId::Damage, ComponentValue::Unit),
            Err(ComponentCodecError::WrongValueKind { .. })
        ));
        assert_eq!(
            p.set(
                DataComponentId::Lore,
                ComponentValue::TextList(vec!["".into(); 4097])
            ),
            Err(ComponentCodecError::OversizedCount)
        );
        assert_eq!(
            p.set(
                DataComponentId::CustomData,
                ComponentValue::RawNbt(vec![0; MAX_RAW_NBT_BYTES + 1])
            ),
            Err(ComponentCodecError::OversizedBlob)
        );
        assert_eq!(
            p.set(
                DataComponentId::DyedColor,
                ComponentValue::ColorRgb(0xff000000)
            ),
            Err(ComponentCodecError::InvalidColor(0xff000000))
        );
        assert_eq!(
            p.set(
                DataComponentId::ItemModel,
                ComponentValue::Identifier("Upper:path".into())
            ),
            Err(ComponentCodecError::InvalidIdentifier)
        );
        let mut wrong = single(DataComponentId::Damage, ComponentValue::Int(1));
        wrong[14] = 0;
        wrong.truncate(15);
        assert!(matches!(
            decode(&wrong),
            Err(ComponentCodecError::WrongValueKind { .. })
        ));
        let mut bytes = single(DataComponentId::Lore, ComponentValue::TextList(vec![]));
        bytes[15..19].copy_from_slice(&4097u32.to_le_bytes());
        assert_eq!(decode(&bytes), Err(ComponentCodecError::OversizedCount));
        bytes = single(DataComponentId::CustomData, ComponentValue::RawNbt(vec![]));
        bytes[15..19].copy_from_slice(&((MAX_RAW_NBT_BYTES as u32) + 1).to_le_bytes());
        assert_eq!(decode(&bytes), Err(ComponentCodecError::OversizedBlob));
        assert_eq!(
            decode(&vec![0; MAX_PATCH_BYTES + 1]),
            Err(ComponentCodecError::OversizedPatch)
        );
    }
    #[test]
    fn rejects_invalid_utf8_and_noncanonical_enchantments() {
        let mut bytes = single(
            DataComponentId::CustomName,
            ComponentValue::Text("x".into()),
        );
        bytes[19] = 255;
        assert_eq!(decode(&bytes), Err(ComponentCodecError::InvalidUtf8));
        let mut w = Writer::new();
        w.bytes(MAGIC).unwrap();
        w.count(1).unwrap();
        w.count(0).unwrap();
        w.u16(DataComponentId::Enchantments.protocol_id()).unwrap();
        w.u8(8).unwrap();
        w.count(2).unwrap();
        w.identifier("x:b").unwrap();
        w.i32(1).unwrap();
        w.identifier("x:a").unwrap();
        w.i32(2).unwrap();
        assert_eq!(decode(&w.data), Err(ComponentCodecError::NonCanonicalOrder));
        // 19-byte header then first length(4), key(3), level(4), second length(4).
        w.data[34..37].copy_from_slice(b"x:b");
        assert_eq!(
            decode(&w.data),
            Err(ComponentCodecError::DuplicateEnchantment)
        );
    }
    #[test]
    fn seeded_bytes_do_not_panic() {
        let mut state = 0x8d32_a7c5_569b_0123u64;
        for len in 0..=128usize {
            for sample_id in 0..16 {
                let mut bytes = vec![0; len];
                for byte in &mut bytes {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    *byte = state as u8;
                }
                // Include correctly framed prefixes to exercise deeper rejection.
                if sample_id % 2 == 0 && len >= 12 {
                    bytes[..4].copy_from_slice(MAGIC);
                    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
                    bytes[8..12].copy_from_slice(&0u32.to_le_bytes());
                }
                let result = std::panic::catch_unwind(|| decode(&bytes));
                assert!(result.is_ok());
                if let Ok(Ok(patch)) = result {
                    assert_eq!(patch.encode_patch().unwrap(), bytes);
                }
            }
        }
    }
}
