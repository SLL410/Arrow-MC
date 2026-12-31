use super::*;
use crate::generated::registries::data_component_type;
use crate::types::{Identifier, PacketReader, ProtocolError, ProtocolResult, write_varint};
use bytes::{BufMut, BytesMut};
use std::collections::{BTreeMap, BTreeSet};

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
    StoredEnchantments(Vec<(i32, i32)>),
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
    BlockState(BTreeMap<String, String>),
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

    pub fn write_payload(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(out, |w| self.write_payload_at(w, 0))
    }
    pub(super) fn write_payload_at(&self, out: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
        check_component_depth(depth)?;
        match self {
            Self::IntangibleProjectile => write_intangible_projectile(out),
            Self::Consumable(v) => v.write(out),
            Self::DeathProtection(v) => put_vec(out, v, MAX_LIST, |w, v| v.write(w)),
            Self::Recipes(v) => write_recipe_keys(out, v),
            Self::Bees(v) => put_vec(out, v, MAX_LIST, |w, v| v.write(w)),
            Self::ContainerLoot(v) => v.write(out),
            Self::Compostable(v) => v.write(out),
            Self::CookingFuel(v) => v.write(out),
            Self::BrewingFuel(v) => v.write(out),
            Self::BlockTransformer(v) => v.write(out),
            Self::DebugStickState(v) => v.write(out),
            Self::MapDecorations(v) => v.write(out),
            Self::AttributeModifiers(v) => put_vec(out, v, MAX_LIST, |w, v| v.write(w)),
            Self::WrittenBookContent(v) => v.write(out),
            Self::Trim(v) => v.write(out),
            Self::Instrument(v) => v.write_with(out, Instrument::write),
            Self::ProvidesTrimMaterial(v) => v.write_with(out, TrimMaterial::write),
            Self::JukeboxPlayable(v) => v.write_with(out, JukeboxSong::write),
            Self::PaintingVariant(v) => v.write_with(out, PaintingVariant::write),
            Self::SignTextFront(v) => v.write(out),
            Self::SignTextBack(v) => v.write(out),
            Self::CanPlaceOn(v) => v.write_at(out, depth + 1),
            Self::CanBreak(v) => v.write_at(out, depth + 1),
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
            Self::MaxDamage(v) => {
                write_varint(positive(*v, "MaxDamage")?, out);
                Ok(())
            }
            Self::Damage(v) => put_nonnegative(out, *v, "Damage"),
            Self::UseEffects(v) => v.write(out),
            Self::MinimumAttackCharge(v) => put_float(out, *v, "MinimumAttackCharge"),
            Self::DamageType(v) => v.write(out),
            Self::Rarity(v) => v.write(out),
            Self::RepairCost(v) => put_nonnegative(out, *v, "RepairCost"),
            Self::CreativeSlotLock => Ok(()),
            Self::Food(v) => v.write(out),
            Self::UseRemainder(v) => v.write_at(out, depth + 1),
            Self::UseCooldown(v) => v.write(out),
            Self::DamageResistant(v) => v.write(out),
            Self::Weapon(v) => v.write(out),
            Self::AttackRange(v) => v.write(out),
            Self::Enchantable(v) => {
                write_varint(positive(*v, "Enchantable")?, out);
                Ok(())
            }
            Self::Repairable(v) => v.write(out),
            Self::Glider => Ok(()),
            Self::TooltipStyle(v) => v.write(out),
            Self::BlocksAttacks(v) => v.write(out),
            Self::PiercingWeapon(v) => v.write(out),
            Self::KineticWeapon(v) => v.write(out),
            Self::AttackAnimation(v) => v.write(out),
            Self::InteractAnimation(v) => v.write(out),
            Self::AdditionalTradeCost(v) => {
                write_varint(*v, out);
                Ok(())
            }
            Self::VillagerFood(v) => put_nonnegative(out, *v, "VillagerFood"),
            Self::StoredEnchantments(v) => write_enchantments(out, v),
            Self::Dye(v) => v.write(out),
            Self::MapId(v) => {
                write_varint(*v, out);
                Ok(())
            }
            Self::MapPostProcessing(v) => v.write(out),
            Self::ChargedProjectiles(v) => put_vec(out, v, 1024, |w, v| v.write_at(w, depth + 1)),
            Self::BundleContents(v) => put_vec(out, v, MAX_LIST, |w, v| v.write_at(w, depth + 1)),
            Self::PotionContents(v) => v.write(out),
            Self::PotionDurationScale(v) => put_float(out, *v, "PotionDurationScale"),
            Self::SuspiciousStewEffects(v) => put_vec(out, v, MAX_LIST, |w, e| e.write(w)),
            Self::WritableBookContent(v) => put_vec(out, v, 100, |w, p| p.write(w, 1024)),
            Self::EntityData(v) => v.write(out),
            Self::BucketEntityData(v) => v.write(out, NbtRoot::Compound),
            Self::BlockEntityData(v) => v.write(out),
            Self::OminousBottleAmplifier(v) => {
                if *v > 4 {
                    return Err(invalid("ominous bottle amplifier", i32::from(*v)));
                }
                write_varint(i32::from(*v), out);
                Ok(())
            }
            Self::ProvidesBannerPatterns(v) => v.write(out),
            Self::LodestoneTracker(v) => v.write(out),
            Self::FireworkExplosion(v) => v.write(out),
            Self::Fireworks(v) => v.write(out),
            Self::NoteBlockSound(v) => v.write(out),
            Self::BannerPatterns(v) => put_vec(out, v, MAX_LIST, |w, v| v.write(w)),
            Self::BaseColor(v) => v.write(out),
            Self::PotDecorations(v) => v.write_at(out, depth),
            Self::Container(v) => put_vec(out, v, 256, |w, v| {
                put_opt(w, v.as_ref(), |w, v| v.write_at(w, depth + 1))
            }),
            Self::BlockState(v) => write_block_states(out, v),
            Self::SulfurCubeContent(v) => v.write_at(out, depth + 1),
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

    pub fn read_payload(id: i32, r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining();
        let component = Self::read_payload_at(id, r, 0)?;
        check_body_budget(before - r.remaining())?;
        Ok(component)
    }
    pub(super) fn read_payload_at(
        id: i32,
        r: &mut PacketReader<'_>,
        depth: usize,
    ) -> ProtocolResult<Self> {
        check_component_depth(depth)?;
        use component_ids::*;
        Ok(match id {
            INTANGIBLE_PROJECTILE => {
                read_intangible_projectile(r)?;
                Self::IntangibleProjectile
            }
            CONSUMABLE => Self::Consumable(Consumable::read(r)?),
            DEATH_PROTECTION => Self::DeathProtection(read_vec(r, MAX_LIST, ConsumeEffect::read)?),
            RECIPES => Self::Recipes(read_recipe_keys(r)?),
            BEES => Self::Bees(read_vec(r, MAX_LIST, BeeOccupant::read)?),
            CONTAINER_LOOT => Self::ContainerLoot(SeededContainerLoot::read(r)?),
            COMPOSTABLE => Self::Compostable(ResolvableInt::read(r)?),
            COOKING_FUEL => Self::CookingFuel(CookingFuel::read(r)?),
            BREWING_FUEL => Self::BrewingFuel(BrewingFuel::read(r)?),
            BLOCK_TRANSFORMER => Self::BlockTransformer(BlockTransformerRef::read(r)?),
            DEBUG_STICK_STATE => Self::DebugStickState(DebugStickState::read(r)?),
            MAP_DECORATIONS => Self::MapDecorations(MapDecorations::read(r)?),
            ATTRIBUTE_MODIFIERS => {
                Self::AttributeModifiers(read_vec(r, MAX_LIST, AttributeModifierEntry::read)?)
            }
            WRITTEN_BOOK_CONTENT => Self::WrittenBookContent(WrittenBookContent::read(r)?),
            TRIM => Self::Trim(ArmorTrim::read(r)?),
            INSTRUMENT => Self::Instrument(RegistryHolder::read_with(r, Instrument::read)?),
            PROVIDES_TRIM_MATERIAL => {
                Self::ProvidesTrimMaterial(RegistryHolder::read_with(r, TrimMaterial::read)?)
            }
            JUKEBOX_PLAYABLE => {
                Self::JukeboxPlayable(RegistryHolder::read_with(r, JukeboxSong::read)?)
            }
            PAINTING_VARIANT => {
                Self::PaintingVariant(RegistryHolder::read_with(r, PaintingVariant::read)?)
            }
            SIGN_TEXT_FRONT => Self::SignTextFront(SignText::read(r)?),
            SIGN_TEXT_BACK => Self::SignTextBack(SignText::read(r)?),
            CAN_PLACE_ON => Self::CanPlaceOn(AdventureModePredicate::read_at(r, depth + 1)?),
            CAN_BREAK => Self::CanBreak(AdventureModePredicate::read_at(r, depth + 1)?),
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
            MAX_DAMAGE => Self::MaxDamage(positive(r.read_varint()?, "MaxDamage")?),
            DAMAGE => Self::Damage(read_nonnegative(r, "Damage")?),
            USE_EFFECTS => Self::UseEffects(UseEffects::read(r)?),
            MINIMUM_ATTACK_CHARGE => {
                Self::MinimumAttackCharge(finite(r.read_f32()?, "MinimumAttackCharge")?)
            }
            DAMAGE_TYPE => Self::DamageType(DamageTypeRef::read(r)?),
            RARITY => Self::Rarity(ItemRarity::read(r)?),
            REPAIR_COST => Self::RepairCost(read_nonnegative(r, "RepairCost")?),
            CREATIVE_SLOT_LOCK => Self::CreativeSlotLock,
            FOOD => Self::Food(FoodProperties::read(r)?),
            USE_REMAINDER => {
                Self::UseRemainder(Box::new(ItemStackTemplate::read_at(r, depth + 1)?))
            }
            USE_COOLDOWN => Self::UseCooldown(UseCooldown::read(r)?),
            DAMAGE_RESISTANT => Self::DamageResistant(HolderSet::read(r)?),
            WEAPON => Self::Weapon(Weapon::read(r)?),
            ATTACK_RANGE => Self::AttackRange(AttackRange::read(r)?),
            ENCHANTABLE => Self::Enchantable(positive(r.read_varint()?, "Enchantable")?),
            REPAIRABLE => Self::Repairable(HolderSet::read(r)?),
            GLIDER => Self::Glider,
            TOOLTIP_STYLE => Self::TooltipStyle(r.read_identifier()?),
            BLOCKS_ATTACKS => Self::BlocksAttacks(BlocksAttacks::read(r)?),
            PIERCING_WEAPON => Self::PiercingWeapon(PiercingWeapon::read(r)?),
            KINETIC_WEAPON => Self::KineticWeapon(KineticWeapon::read(r)?),
            ATTACK_ANIMATION => Self::AttackAnimation(SwingAnimation::read(r)?),
            INTERACT_ANIMATION => Self::InteractAnimation(SwingAnimation::read(r)?),
            ADDITIONAL_TRADE_COST => Self::AdditionalTradeCost(r.read_varint()?),
            VILLAGER_FOOD => Self::VillagerFood(read_nonnegative(r, "VillagerFood")?),
            STORED_ENCHANTMENTS => Self::StoredEnchantments(read_enchantments(r)?),
            DYE => Self::Dye(DyeColor::read(r)?),
            MAP_ID => Self::MapId(r.read_varint()?),
            MAP_POST_PROCESSING => Self::MapPostProcessing(MapPostProcessing::read(r)?),
            CHARGED_PROJECTILES => Self::ChargedProjectiles(read_vec(r, 1024, |r| {
                ItemStackTemplate::read_at(r, depth + 1)
            })?),
            BUNDLE_CONTENTS => Self::BundleContents(read_vec(r, MAX_LIST, |r| {
                ItemStackTemplate::read_at(r, depth + 1)
            })?),
            POTION_CONTENTS => Self::PotionContents(PotionContents::read(r)?),
            POTION_DURATION_SCALE => {
                Self::PotionDurationScale(finite(r.read_f32()?, "PotionDurationScale")?)
            }
            SUSPICIOUS_STEW_EFFECTS => {
                Self::SuspiciousStewEffects(read_vec(r, MAX_LIST, StewEffect::read)?)
            }
            WRITABLE_BOOK_CONTENT => {
                Self::WritableBookContent(read_vec(r, 100, |r| FilterableString::read(r, 1024))?)
            }
            ENTITY_DATA => Self::EntityData(EntityData::read(r)?),
            BUCKET_ENTITY_DATA => Self::BucketEntityData(NetworkNbt::read(r, NbtRoot::Compound)?),
            BLOCK_ENTITY_DATA => Self::BlockEntityData(BlockEntityData::read(r)?),
            OMINOUS_BOTTLE_AMPLIFIER => Self::OminousBottleAmplifier({
                let n = r.read_varint()?;
                if !(0..=4).contains(&n) {
                    return Err(invalid("ominous bottle amplifier", n));
                }
                n as u8
            }),
            PROVIDES_BANNER_PATTERNS => Self::ProvidesBannerPatterns(HolderSet::read(r)?),
            LODESTONE_TRACKER => Self::LodestoneTracker(LodestoneTracker::read(r)?),
            FIREWORK_EXPLOSION => Self::FireworkExplosion(FireworkExplosion::read(r)?),
            FIREWORKS => Self::Fireworks(Fireworks::read(r)?),
            NOTE_BLOCK_SOUND => Self::NoteBlockSound(r.read_identifier()?),
            BANNER_PATTERNS => {
                Self::BannerPatterns(read_vec(r, MAX_LIST, BannerPatternLayer::read)?)
            }
            BASE_COLOR => Self::BaseColor(DyeColor::read(r)?),
            POT_DECORATIONS => Self::PotDecorations(PotDecorations::read_at(r, depth)?),
            CONTAINER => Self::Container(read_vec(r, 256, |r| {
                r.read_option(|r| ItemStackTemplate::read_at(r, depth + 1))
            })?),
            BLOCK_STATE => Self::BlockState(read_block_states(r)?),
            SULFUR_CUBE_CONTENT => {
                Self::SulfurCubeContent(Box::new(ItemStackTemplate::read_at(r, depth + 1)?))
            }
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
            ZOMBIE_NAUTILUS_VARIANT => {
                Self::ZombieNautilusVariant(ZombieNautilusVariantRef::read(r)?)
            }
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
    pub fn write_typed(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        atomic_write(out, |w| {
            write_varint(self.id(), w);
            self.write_payload_at(w, 0)
        })
    }
    pub fn read_typed(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::read_payload(read_nonnegative(r, "typed component ID")?, r)
    }
    pub fn decode_typed_exact(body: &[u8]) -> ProtocolResult<Self> {
        check_body_budget(body.len())?;
        let mut r = PacketReader::new(body);
        let component = Self::read_typed(&mut r)?;
        finish_reader(&r, -1)?;
        Ok(component)
    }
}

/// Java TypedDataComponent: the enum already ties the type ID to its concrete value.
pub type TypedDataComponent = DataComponent;
/// DataComponentExactPredicate.STREAM_CODEC is a list of typed components.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DataComponentExactPredicate {
    pub components: Vec<TypedDataComponent>,
}
impl DataComponentExactPredicate {
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        unique_ids(
            self.components.iter().map(DataComponent::id),
            "predicate component id",
        )?;
        atomic_write(out, |w| {
            put_vec(w, &self.components, MAX_PATCH, |w, v| v.write_typed(w))
        })
    }
    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let components = read_vec(r, MAX_PATCH, DataComponent::read_typed)?;
        unique_ids(
            components.iter().map(DataComponent::id),
            "predicate component id",
        )?;
        Ok(Self { components })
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
        for id in self
            .added
            .iter()
            .map(DataComponent::id)
            .chain(self.removed.iter().copied())
        {
            if !(0..=121).contains(&id) {
                return Err(invalid("26.3 data component ID", id));
            }
        }
        unique_ids(
            self.added
                .iter()
                .map(DataComponent::id)
                .chain(self.removed.iter().copied()),
            "duplicate/overlapping component ID",
        )
    }

    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.write_at(out, 0)
    }
    pub(super) fn write_at(&self, out: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
        check_component_depth(depth)?;
        self.validate()?;
        put_len(out, self.added.len(), MAX_PATCH)?;
        put_len(out, self.removed.len(), MAX_PATCH)?;
        for component in &self.added {
            write_varint(component.id(), out);
            component.write_payload_at(out, depth)?;
            check_body_budget(out.len())?;
        }
        for &id in &self.removed {
            put_nonnegative(out, id, "removed component ID")?;
        }
        Ok(())
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::read_at(r, 0)
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, depth: usize) -> ProtocolResult<Self> {
        check_component_depth(depth)?;
        let before = r.remaining();
        let added_len = read_len(r, MAX_PATCH)?;
        let removed_len = read_len(r, MAX_PATCH)?;
        let mut added = Vec::with_capacity(added_len);
        let mut removed = Vec::with_capacity(removed_len);
        let mut seen = BTreeSet::new();
        for _ in 0..added_len {
            let id = read_nonnegative(r, "added component ID")?;
            if !seen.insert(id) {
                return Err(invalid("duplicate component ID", id));
            }
            added.push(DataComponent::read_payload_at(id, r, depth)?);
            check_body_budget(before - r.remaining())?;
        }
        for _ in 0..removed_len {
            let id = read_nonnegative(r, "removed component ID")?;
            if id > 121 {
                return Err(invalid("26.3 data component ID", id));
            }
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
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.write_at(out, 0)
    }
    pub(super) fn write_at(&self, out: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
        check_component_depth(depth)?;
        put_nonnegative(out, self.item_id, "ItemStackTemplate item ID")?;
        write_varint(positive(self.count, "ItemStackTemplate count")?, out);
        self.patch.write_at(out, depth)
    }

    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::read_at(r, 0)
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, depth: usize) -> ProtocolResult<Self> {
        check_component_depth(depth)?;
        let item_id = read_nonnegative(r, "ItemStackTemplate item ID")?;
        let count = positive(r.read_varint()?, "ItemStackTemplate count")?;
        let patch = DataComponentPatch::read_at(r, depth)?;
        Ok(Self {
            item_id,
            count,
            patch,
        })
    }
}

// Client packet lengths/IDs need a stricter width check than the shared
// permissive read_varint; do not change unrelated S2C component codecs.
pub(super) fn c2s_nonnegative(
    r: &mut PacketReader<'_>,
    field: &'static str,
) -> ProtocolResult<i32> {
    nonnegative(crate::packets::chat_commands::strict_c2s_varint(r)?, field)
}
pub(super) fn c2s_vec<'a, T>(
    r: &mut PacketReader<'a>,
    max: usize,
    mut read: impl FnMut(&mut PacketReader<'a>) -> ProtocolResult<T>,
) -> ProtocolResult<Vec<T>> {
    let n = crate::packets::chat_commands::strict_c2s_varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let n = n as usize;
    if n > max {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    // Each entry in these C2S lists consumes at least one byte.
    if n > r.remaining() {
        return Err(ProtocolError::UnexpectedEof {
            needed: n,
            remaining: r.remaining(),
        });
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read(r)?);
    }
    Ok(out)
}
pub(super) fn hashed_item_id(id: i32) -> ProtocolResult<i32> {
    // Actual holderRegistry(ITEM) membership. Generated table comes from
    // the pinned official registry report rather than guessed numeric IDs.
    if crate::generated::registries::item::by_id(id).is_none() {
        return Err(invalid("hashed item ID", id));
    }
    Ok(id)
}
pub(super) fn hashed_component_id(id: i32) -> ProtocolResult<i32> {
    if data_component_type::by_id(id).is_none() {
        return Err(invalid("hashed component ID", id));
    }
    Ok(id)
}
pub(super) fn validate_hashed_components(
    added: &[(i32, i32)],
    removed: &[i32],
) -> ProtocolResult<()> {
    for entries in [added.len(), removed.len()] {
        if entries > MAX_PATCH {
            return Err(ProtocolError::LengthExceedsLimit {
                len: entries,
                max: MAX_PATCH,
            });
        }
    }
    // Exact registry membership and one operation per component; a
    // duplicate/overlap is not an authoritative client patch.
    let ids = added
        .iter()
        .map(|&(id, _)| id)
        .chain(removed.iter().copied());
    let mut seen = BTreeSet::new();
    for id in ids {
        hashed_component_id(id)?;
        if !seen.insert(id) {
            return Err(invalid("hashed component ID", id));
        }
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
                positive(*count, "hashed item count")?;
                validate_hashed_components(added_hashes, removed)?;
                out.put_u8(1);
                write_varint(*item_id, out);
                write_varint(*count, out);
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
        let item_id = hashed_item_id(crate::packets::chat_commands::strict_c2s_varint(r)?)?;
        let count = positive(
            crate::packets::chat_commands::strict_c2s_varint(r)?,
            "hashed item count",
        )?;
        let added_hashes = c2s_vec(r, MAX_PATCH, |r| {
            Ok((
                hashed_component_id(crate::packets::chat_commands::strict_c2s_varint(r)?)?,
                r.read_i32()?,
            ))
        })?;
        let removed = c2s_vec(r, MAX_PATCH, |r| {
            hashed_component_id(crate::packets::chat_commands::strict_c2s_varint(r)?)
        })?;
        validate_hashed_components(&added_hashes, &removed)?;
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

pub(super) fn hotbar(slot: i32) -> ProtocolResult<i32> {
    if (0..=8).contains(&slot) {
        Ok(slot)
    } else {
        Err(invalid("hotbar slot", slot))
    }
}

pub(super) fn equipment_slot(slot: u8) -> ProtocolResult<u8> {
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
