use super::*;
use crate::nbt::{NbtCompound, NbtTag};
use crate::types::{
    BlockPos, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, ProtocolError, ProtocolResult,
    write_varint,
};
use bytes::{BufMut, BytesMut};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct UseEffects {
    pub can_sprint: bool,
    pub interact_vibrations: bool,
    pub speed_multiplier: f32,
}
impl UseEffects {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        out.put_u8(u8::from(self.can_sprint));
        out.put_u8(u8::from(self.interact_vibrations));
        put_float(out, self.speed_multiplier, "UseEffects.speed_multiplier")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            can_sprint: r.read_bool()?,
            interact_vibrations: r.read_bool()?,
            speed_multiplier: finite(r.read_f32()?, "UseEffects.speed_multiplier")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FoodProperties {
    pub nutrition: i32,
    pub saturation: f32,
    pub can_always_eat: bool,
}
impl FoodProperties {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.nutrition, "FoodProperties.nutrition")?;
        put_float(out, self.saturation, "FoodProperties.saturation")?;
        out.put_u8(u8::from(self.can_always_eat));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            nutrition: read_nonnegative(r, "FoodProperties.nutrition")?,
            saturation: finite(r.read_f32()?, "FoodProperties.saturation")?,
            can_always_eat: r.read_bool()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseCooldown {
    pub seconds: f32,
    pub cooldown_group: Option<Identifier>,
}
impl UseCooldown {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(out, self.seconds, "UseCooldown.seconds")?;
        put_opt(out, self.cooldown_group.as_ref(), |w, v| v.write(w))?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            seconds: finite(r.read_f32()?, "UseCooldown.seconds")?,
            cooldown_group: r.read_option(PacketReader::read_identifier)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Weapon {
    pub item_damage_per_attack: i32,
    pub disable_blocking_for_seconds: f32,
}
impl Weapon {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(
            out,
            self.item_damage_per_attack,
            "Weapon.item_damage_per_attack",
        )?;
        put_float(
            out,
            self.disable_blocking_for_seconds,
            "Weapon.disable_blocking_for_seconds",
        )?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            item_damage_per_attack: read_nonnegative(r, "Weapon.item_damage_per_attack")?,
            disable_blocking_for_seconds: finite(
                r.read_f32()?,
                "Weapon.disable_blocking_for_seconds",
            )?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttackRange {
    pub min_reach: f32,
    pub max_reach: f32,
    pub min_creative_reach: f32,
    pub max_creative_reach: f32,
    pub hitbox_margin: f32,
    pub mob_factor: f32,
}
impl AttackRange {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(out, self.min_reach, "AttackRange.min_reach")?;
        put_float(out, self.max_reach, "AttackRange.max_reach")?;
        put_float(
            out,
            self.min_creative_reach,
            "AttackRange.min_creative_reach",
        )?;
        put_float(
            out,
            self.max_creative_reach,
            "AttackRange.max_creative_reach",
        )?;
        put_float(out, self.hitbox_margin, "AttackRange.hitbox_margin")?;
        put_float(out, self.mob_factor, "AttackRange.mob_factor")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            min_reach: finite(r.read_f32()?, "AttackRange.min_reach")?,
            max_reach: finite(r.read_f32()?, "AttackRange.max_reach")?,
            min_creative_reach: finite(r.read_f32()?, "AttackRange.min_creative_reach")?,
            max_creative_reach: finite(r.read_f32()?, "AttackRange.max_creative_reach")?,
            hitbox_margin: finite(r.read_f32()?, "AttackRange.hitbox_margin")?,
            mob_factor: finite(r.read_f32()?, "AttackRange.mob_factor")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DamageReduction {
    pub horizontal_blocking_angle: f32,
    pub damage_type: Option<HolderSet>,
    pub base: f32,
    pub factor: f32,
}
impl DamageReduction {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(
            out,
            self.horizontal_blocking_angle,
            "DamageReduction.horizontal_blocking_angle",
        )?;
        put_opt(out, self.damage_type.as_ref(), |w, v| v.write(w))?;
        put_float(out, self.base, "DamageReduction.base")?;
        put_float(out, self.factor, "DamageReduction.factor")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            horizontal_blocking_angle: finite(
                r.read_f32()?,
                "DamageReduction.horizontal_blocking_angle",
            )?,
            damage_type: r.read_option(HolderSet::read)?,
            base: finite(r.read_f32()?, "DamageReduction.base")?,
            factor: finite(r.read_f32()?, "DamageReduction.factor")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemDamageFunction {
    pub threshold: f32,
    pub base: f32,
    pub factor: f32,
}
impl ItemDamageFunction {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(out, self.threshold, "ItemDamageFunction.threshold")?;
        put_float(out, self.base, "ItemDamageFunction.base")?;
        put_float(out, self.factor, "ItemDamageFunction.factor")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            threshold: finite(r.read_f32()?, "ItemDamageFunction.threshold")?,
            base: finite(r.read_f32()?, "ItemDamageFunction.base")?,
            factor: finite(r.read_f32()?, "ItemDamageFunction.factor")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlocksAttacks {
    pub block_delay_seconds: f32,
    pub disable_cooldown_scale: f32,
    pub damage_reductions: Vec<DamageReduction>,
    pub item_damage: ItemDamageFunction,
    pub bypassed_by: Option<HolderSet>,
    pub block_sound: Option<SoundHolder>,
    pub disable_sound: Option<SoundHolder>,
}
impl BlocksAttacks {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(
            out,
            self.block_delay_seconds,
            "BlocksAttacks.block_delay_seconds",
        )?;
        put_float(
            out,
            self.disable_cooldown_scale,
            "BlocksAttacks.disable_cooldown_scale",
        )?;
        put_vec(out, &self.damage_reductions, MAX_LIST, |w, v| v.write(w))?;
        self.item_damage.write(out)?;
        put_opt(out, self.bypassed_by.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.block_sound.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.disable_sound.as_ref(), |w, v| v.write(w))?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            block_delay_seconds: finite(r.read_f32()?, "BlocksAttacks.block_delay_seconds")?,
            disable_cooldown_scale: finite(r.read_f32()?, "BlocksAttacks.disable_cooldown_scale")?,
            damage_reductions: read_vec(r, MAX_LIST, DamageReduction::read)?,
            item_damage: ItemDamageFunction::read(r)?,
            bypassed_by: r.read_option(HolderSet::read)?,
            block_sound: r.read_option(SoundHolder::read)?,
            disable_sound: r.read_option(SoundHolder::read)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PiercingWeapon {
    pub deals_knockback: bool,
    pub dismounts: bool,
    pub sound: Option<SoundHolder>,
    pub hit_sound: Option<SoundHolder>,
}
impl PiercingWeapon {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        out.put_u8(u8::from(self.deals_knockback));
        out.put_u8(u8::from(self.dismounts));
        put_opt(out, self.sound.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.hit_sound.as_ref(), |w, v| v.write(w))?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            deals_knockback: r.read_bool()?,
            dismounts: r.read_bool()?,
            sound: r.read_option(SoundHolder::read)?,
            hit_sound: r.read_option(SoundHolder::read)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KineticCondition {
    pub max_duration_ticks: i32,
    pub min_speed: f32,
    pub min_relative_speed: f32,
}
impl KineticCondition {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(
            out,
            self.max_duration_ticks,
            "KineticCondition.max_duration_ticks",
        )?;
        put_float(out, self.min_speed, "KineticCondition.min_speed")?;
        put_float(
            out,
            self.min_relative_speed,
            "KineticCondition.min_relative_speed",
        )?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            max_duration_ticks: read_nonnegative(r, "KineticCondition.max_duration_ticks")?,
            min_speed: finite(r.read_f32()?, "KineticCondition.min_speed")?,
            min_relative_speed: finite(r.read_f32()?, "KineticCondition.min_relative_speed")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KineticWeapon {
    pub contact_cooldown_ticks: i32,
    pub delay_ticks: i32,
    pub dismount_conditions: Option<KineticCondition>,
    pub knockback_conditions: Option<KineticCondition>,
    pub damage_conditions: Option<KineticCondition>,
    pub forward_movement: f32,
    pub damage_multiplier: f32,
    pub sound: Option<SoundHolder>,
    pub hit_sound: Option<SoundHolder>,
}
impl KineticWeapon {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(
            out,
            self.contact_cooldown_ticks,
            "KineticWeapon.contact_cooldown_ticks",
        )?;
        put_nonnegative(out, self.delay_ticks, "KineticWeapon.delay_ticks")?;
        put_opt(out, self.dismount_conditions.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.knockback_conditions.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.damage_conditions.as_ref(), |w, v| v.write(w))?;
        put_float(out, self.forward_movement, "KineticWeapon.forward_movement")?;
        put_float(
            out,
            self.damage_multiplier,
            "KineticWeapon.damage_multiplier",
        )?;
        put_opt(out, self.sound.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.hit_sound.as_ref(), |w, v| v.write(w))?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            contact_cooldown_ticks: read_nonnegative(r, "KineticWeapon.contact_cooldown_ticks")?,
            delay_ticks: read_nonnegative(r, "KineticWeapon.delay_ticks")?,
            dismount_conditions: r.read_option(KineticCondition::read)?,
            knockback_conditions: r.read_option(KineticCondition::read)?,
            damage_conditions: r.read_option(KineticCondition::read)?,
            forward_movement: finite(r.read_f32()?, "KineticWeapon.forward_movement")?,
            damage_multiplier: finite(r.read_f32()?, "KineticWeapon.damage_multiplier")?,
            sound: r.read_option(SoundHolder::read)?,
            hit_sound: r.read_option(SoundHolder::read)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwingAnimation {
    pub animation: SwingAnimationType,
    pub duration: i32,
}
impl SwingAnimation {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.animation.write(out)?;
        put_nonnegative(out, self.duration, "SwingAnimation.duration")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            animation: SwingAnimationType::read(r)?,
            duration: read_nonnegative(r, "SwingAnimation.duration")?,
        })
    }
}

pub(super) fn write_enchantments(out: &mut BytesMut, entries: &[(i32, i32)]) -> ProtocolResult<()> {
    unique_ids(entries.iter().map(|&(id, _)| id), "enchantment ID")?;
    put_vec(out, entries, MAX_PATCH, |w, &(id, level)| {
        put_nonnegative(w, id, "enchantment ID")?;
        put_nonnegative(w, level, "enchantment level")
    })
}
pub(super) fn read_enchantments(r: &mut PacketReader<'_>) -> ProtocolResult<Vec<(i32, i32)>> {
    let entries = read_vec(r, MAX_PATCH, |r| {
        Ok((
            read_nonnegative(r, "enchantment ID")?,
            read_nonnegative(r, "enchantment level")?,
        ))
    })?;
    unique_ids(entries.iter().map(|&(id, _)| id), "enchantment ID")?;
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq)]
pub struct StewEffect {
    pub effect: MobEffectRef,
    pub duration: i32,
}
impl StewEffect {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.effect.write(out)?;
        write_varint(self.duration, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            effect: MobEffectRef::read(r)?,
            duration: r.read_varint()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MobEffectDetails {
    pub amplifier: i32,
    pub duration: i32,
    pub ambient: bool,
    pub show_particles: bool,
    pub show_icon: bool,
    pub hidden_effect: Option<Box<MobEffectDetails>>,
}
impl MobEffectDetails {
    pub(super) fn write_at(&self, out: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
        check_component_depth(depth)?;
        put_nonnegative(out, self.amplifier, "effect amplifier")?;
        write_varint(self.duration, out);
        for b in [self.ambient, self.show_particles, self.show_icon] {
            out.put_u8(u8::from(b));
        }
        put_opt(out, self.hidden_effect.as_deref(), |w, v| {
            v.write_at(w, depth + 1)
        })
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, depth: usize) -> ProtocolResult<Self> {
        check_component_depth(depth)?;
        Ok(Self {
            amplifier: read_nonnegative(r, "effect amplifier")?,
            duration: r.read_varint()?,
            ambient: r.read_bool()?,
            show_particles: r.read_bool()?,
            show_icon: r.read_bool()?,
            hidden_effect: r.read_option(|r| Self::read_at(r, depth + 1).map(Box::new))?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PotionEffect {
    pub effect: MobEffectRef,
    pub details: MobEffectDetails,
}
impl PotionEffect {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.effect.write(out)?;
        self.details.write_at(out, 0)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            effect: MobEffectRef::read(r)?,
            details: MobEffectDetails::read_at(r, 0)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PotionContents {
    pub potion: Option<PotionRef>,
    pub custom_color: Option<i32>,
    pub custom_effects: Vec<PotionEffect>,
    pub custom_name: Option<String>,
}
impl PotionContents {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_opt(out, self.potion.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.custom_color.as_ref(), |w, v| {
            w.put_i32(*v);
            Ok(())
        })?;
        put_vec(out, &self.custom_effects, MAX_LIST, |w, v| v.write(w))?;
        put_opt(out, self.custom_name.as_ref(), |w, v| {
            put_string(w, v, DEFAULT_MAX_STRING_CHARS)
        })
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            potion: r.read_option(PotionRef::read)?,
            custom_color: r.read_option(PacketReader::read_i32)?,
            custom_effects: read_vec(r, MAX_LIST, PotionEffect::read)?,
            custom_name: r.read_option(|r| r.read_string(DEFAULT_MAX_STRING_CHARS))?,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterableString {
    pub raw: String,
    pub filtered: Option<String>,
}
impl FilterableString {
    pub(super) fn write(&self, out: &mut BytesMut, max: usize) -> ProtocolResult<()> {
        put_string(out, &self.raw, max)?;
        put_opt(out, self.filtered.as_ref(), |w, v| put_string(w, v, max))
    }
    pub(super) fn read(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<Self> {
        Ok(Self {
            raw: r.read_string(max)?,
            filtered: r.read_option(|r| r.read_string(max))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityData {
    pub kind: EntityTypeRef,
    pub tag: NetworkNbt,
}
impl EntityData {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.kind.write(out)?;
        self.tag.write(out, NbtRoot::Compound)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            kind: EntityTypeRef::read(r)?,
            tag: NetworkNbt::read(r, NbtRoot::Compound)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEntityData {
    pub kind: BlockEntityTypeRef,
    pub tag: NetworkNbt,
}
impl BlockEntityData {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.kind.write(out)?;
        self.tag.write(out, NbtRoot::Compound)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            kind: BlockEntityTypeRef::read(r)?,
            tag: NetworkNbt::read(r, NbtRoot::Compound)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FireworkExplosion {
    pub shape: FireworkShape,
    pub colors: Vec<i32>,
    pub fade_colors: Vec<i32>,
    pub has_trail: bool,
    pub has_twinkle: bool,
}
impl FireworkExplosion {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.shape.write(out)?;
        put_vec(out, &self.colors, MAX_LIST, |w, v| {
            w.put_i32(*v);
            Ok(())
        })?;
        put_vec(out, &self.fade_colors, MAX_LIST, |w, v| {
            w.put_i32(*v);
            Ok(())
        })?;
        out.put_u8(u8::from(self.has_trail));
        out.put_u8(u8::from(self.has_twinkle));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            shape: FireworkShape::read(r)?,
            colors: read_vec(r, MAX_LIST, PacketReader::read_i32)?,
            fade_colors: read_vec(r, MAX_LIST, PacketReader::read_i32)?,
            has_trail: r.read_bool()?,
            has_twinkle: r.read_bool()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalPos {
    pub dimension: Identifier,
    pub pos: BlockPos,
}
impl GlobalPos {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if BlockPos::unpack(self.pos.pack()) != self.pos {
            return Err(invalid(
                "global position outside packed coordinate range",
                0,
            ));
        }
        self.dimension.write(out)?;
        self.pos.write(out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            dimension: r.read_identifier()?,
            pos: r.read_block_pos()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum RegistryHolder<T> {
    Reference(i32),
    Direct(T),
}
impl<T> RegistryHolder<T> {
    pub(super) fn write_with(
        &self,
        out: &mut BytesMut,
        direct: impl FnOnce(&T, &mut BytesMut) -> ProtocolResult<()>,
    ) -> ProtocolResult<()> {
        match self {
            Self::Reference(id) => {
                let n = nonnegative(*id, "holder ID")?
                    .checked_add(1)
                    .ok_or_else(|| invalid("holder ID", *id))?;
                write_varint(n, out);
                Ok(())
            }
            Self::Direct(v) => {
                write_varint(0, out);
                direct(v, out)
            }
        }
    }
    pub(super) fn read_with(
        r: &mut PacketReader<'_>,
        direct: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) -> ProtocolResult<Self> {
        let n = read_nonnegative(r, "holder discriminator")?;
        if n == 0 {
            Ok(Self::Direct(direct(r)?))
        } else {
            Ok(Self::Reference(n - 1))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fireworks {
    pub flight_duration: i32,
    pub explosions: Vec<FireworkExplosion>,
}
impl Fireworks {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.flight_duration, out);
        put_vec(out, &self.explosions, 256, |w, v| v.write(w))?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            flight_duration: r.read_varint()?,
            explosions: read_vec(r, 256, FireworkExplosion::read)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LodestoneTracker {
    pub target: Option<GlobalPos>,
    pub tracked: bool,
}
impl LodestoneTracker {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_opt(out, self.target.as_ref(), |w, v| v.write(w))?;
        out.put_u8(u8::from(self.tracked));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            target: r.read_option(GlobalPos::read)?,
            tracked: r.read_bool()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BannerPattern {
    pub asset_id: Identifier,
    pub translation_key: String,
}
impl BannerPattern {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.asset_id.write(out)?;
        put_string(out, &self.translation_key, DEFAULT_MAX_STRING_CHARS)?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            asset_id: r.read_identifier()?,
            translation_key: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BannerPatternLayer {
    pub pattern: RegistryHolder<BannerPattern>,
    pub color: DyeColor,
}
impl BannerPatternLayer {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.pattern.write_with(out, BannerPattern::write)?;
        self.color.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            pattern: RegistryHolder::read_with(r, BannerPattern::read)?,
            color: DyeColor::read(r)?,
        })
    }
}
pub(super) fn write_block_states(
    out: &mut BytesMut,
    v: &BTreeMap<String, String>,
) -> ProtocolResult<()> {
    put_len(out, v.len(), MAX_LIST)?;
    for (key, value) in v {
        put_string(out, key, DEFAULT_MAX_STRING_CHARS)?;
        put_string(out, value, DEFAULT_MAX_STRING_CHARS)?;
    }
    Ok(())
}
pub(super) fn read_block_states(
    r: &mut PacketReader<'_>,
) -> ProtocolResult<BTreeMap<String, String>> {
    let count = read_len(r, MAX_LIST)?;
    let mut v = BTreeMap::new();
    for _ in 0..count {
        let key = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let value = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        if v.insert(key, value).is_some() {
            return Err(invalid("duplicate block state property", 1));
        }
    }
    Ok(v)
}
pub(super) const MAX_COMPONENT_DEPTH: usize = 32;
pub(super) fn check_component_depth(depth: usize) -> ProtocolResult<()> {
    if depth > MAX_COMPONENT_DEPTH {
        Err(ProtocolError::LengthExceedsLimit {
            len: depth,
            max: MAX_COMPONENT_DEPTH,
        })
    } else {
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PotDecorations {
    pub back: Option<ItemStackTemplate>,
    pub left: Option<ItemStackTemplate>,
    pub right: Option<ItemStackTemplate>,
    pub front: Option<ItemStackTemplate>,
}
impl PotDecorations {
    pub(super) fn write_at(&self, out: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
        for value in [&self.back, &self.left, &self.right, &self.front] {
            put_opt(out, value.as_ref(), |w, v| v.write_at(w, depth + 1))?;
        }
        Ok(())
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, depth: usize) -> ProtocolResult<Self> {
        Ok(Self {
            back: r.read_option(|r| ItemStackTemplate::read_at(r, depth + 1))?,
            left: r.read_option(|r| ItemStackTemplate::read_at(r, depth + 1))?,
            right: r.read_option(|r| ItemStackTemplate::read_at(r, depth + 1))?,
            front: r.read_option(|r| ItemStackTemplate::read_at(r, depth + 1))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MobVisibility {
    pub targeting_entity_types: HolderSet,
    pub visibility: f32,
}
impl MobVisibility {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.targeting_entity_types.write(out)?;
        put_float(out, self.visibility, "MobVisibility.visibility")?;
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            targeting_entity_types: HolderSet::read(r)?,
            visibility: finite(r.read_f32()?, "MobVisibility.visibility")?,
        })
    }
}

/// Unit.CODEC is MapCodec.unitCodec, with no explicit stream codec for the
/// intangible_projectile registration. NbtOps.emptyMap is an empty compound.
pub(super) fn write_intangible_projectile(out: &mut BytesMut) -> ProtocolResult<()> {
    ensure_append(out, 2)?;
    out.extend_from_slice(&[10, 0]);
    Ok(())
}
pub(super) fn read_intangible_projectile(r: &mut PacketReader<'_>) -> ProtocolResult<()> {
    // Exact Unit.CODEC encoding: the compound tag immediately ends.
    // Reject a nonempty compound before allocating/parsing arbitrary NBT.
    let root = r.read_u8()?;
    if root != 10 {
        return Err(invalid("unit compound root", i32::from(root)));
    }
    let end = r.read_u8()?;
    if end != 0 {
        return Err(invalid("unit compound end", i32::from(end)));
    }
    Ok(())
}

/// Persistent Recipe.KEY_CODEC.listOf() via registry-aware DFU NBT, a list of
/// resource-location strings, not a VarInt-prefixed string vector.
pub(super) fn write_recipe_keys(out: &mut BytesMut, keys: &[Identifier]) -> ProtocolResult<()> {
    if keys.len() > MAX_LIST {
        return Err(ProtocolError::LengthExceedsLimit {
            len: keys.len(),
            max: MAX_LIST,
        });
    }
    // NBT list header: root tag, element tag, signed i32 element count.
    out.put_u8(9);
    out.put_u8(if keys.is_empty() { 0 } else { 8 });
    out.put_i32(keys.len() as i32);
    let before = out.len();
    for key in keys {
        JavaString::from_text(key.as_str()).write_nbt(out)?;
        if out.len() - before > MAX_NBT_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: out.len() - before,
                max: MAX_NBT_BYTES,
            });
        }
    }
    Ok(())
}
pub(super) fn read_recipe_keys(r: &mut PacketReader<'_>) -> ProtocolResult<Vec<Identifier>> {
    // Decode the homogeneous list directly. No generic NbtTag value or
    // semantically incompatible list members need to be allocated.
    let root = r.read_u8()?;
    if root != 9 {
        return Err(invalid("recipe list root", i32::from(root)));
    }
    let element = r.read_u8()?;
    let len = nbt_count(r, MAX_LIST)?;
    if (len > 0 && element != 8) || (len == 0 && element > 12) {
        return Err(invalid("recipe list element", i32::from(element)));
    }
    let before = r.remaining();
    let mut keys = Vec::with_capacity(len);
    for _ in 0..len {
        let key = JavaString::read_nbt(r)?.to_scalar_string()?;
        keys.push(Identifier::parse(&key)?);
        if before - r.remaining() > MAX_NBT_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: before - r.remaining(),
                max: MAX_NBT_BYTES,
            });
        }
    }
    Ok(keys)
}
/// SeededContainerLoot.CODEC via fromCodecWithRegistries: loot_table resource
/// key, optional seed Long default zero. No generic NBT component value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeededContainerLoot {
    pub loot_table: Identifier,
    pub seed: i64,
}
impl SeededContainerLoot {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        let mut c = NbtCompound::new();
        c.insert(
            "loot_table",
            NbtTag::String(self.loot_table.as_str().to_owned()),
        );
        if self.seed != 0 {
            c.insert("seed", NbtTag::Long(self.seed));
        }
        NetworkNbt::from_nbt_tag(&NbtTag::Compound(c))?.write(out, NbtRoot::Compound)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let NbtTag::Compound(c) = NetworkNbt::read(r, NbtRoot::Compound)?.to_nbt_tag()? else {
            return Err(ProtocolError::Nbt(
                "expected container loot compound".into(),
            ));
        };
        if c.entries()
            .iter()
            .any(|(key, _)| key != "loot_table" && key != "seed")
        {
            return Err(ProtocolError::Nbt("unexpected container loot field".into()));
        }
        let loot_table = Identifier::parse(
            c.get_str("loot_table")
                .ok_or_else(|| ProtocolError::Nbt("missing loot_table".into()))?,
        )?;
        let seed = match c.get("seed") {
            None => 0,
            Some(NbtTag::Long(v)) => *v,
            Some(NbtTag::Int(v)) => i64::from(*v),
            Some(NbtTag::Short(v)) => i64::from(*v),
            Some(NbtTag::Byte(v)) => i64::from(*v),
            Some(_) => return Err(ProtocolError::Nbt("invalid seed numeric tag".into())),
        };
        Ok(Self { loot_table, seed })
    }
}

/// Exact fixed registry IDs from consume_effect_type report and Java Type
/// registration. Full nested effect codecs; no unknown unframed branch skip.
#[derive(Debug, Clone, PartialEq)]
pub enum ConsumeEffect {
    ApplyEffects {
        effects: Vec<PotionEffect>,
        probability: f32,
    },
    RemoveEffects(HolderSet),
    ClearAllEffects,
    TeleportRandomly {
        diameter: f32,
        directional_particles: bool,
    },
    PlaySound(SoundHolder),
}
impl ConsumeEffect {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::ApplyEffects {
                effects,
                probability,
            } => {
                if !(0.0..=1.0).contains(probability) {
                    return Err(invalid(
                        "consume effect probability",
                        probability.to_bits() as i32,
                    ));
                }
                write_varint(0, out);
                put_vec(out, effects, MAX_LIST, |w, v| v.write(w))?;
                put_float(out, *probability, "consume effect probability")
            }
            Self::RemoveEffects(v) => {
                write_varint(1, out);
                v.write(out)
            }
            Self::ClearAllEffects => {
                write_varint(2, out);
                Ok(())
            }
            Self::TeleportRandomly {
                diameter,
                directional_particles,
            } => {
                if *diameter <= 0.0 {
                    return Err(invalid("teleport diameter", diameter.to_bits() as i32));
                }
                write_varint(3, out);
                put_float(out, *diameter, "teleport diameter")?;
                out.put_u8(u8::from(*directional_particles));
                Ok(())
            }
            Self::PlaySound(v) => {
                write_varint(4, out);
                v.write(out)
            }
        }
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(match r.read_varint()? {
            0 => {
                let effects = read_vec(r, MAX_LIST, PotionEffect::read)?;
                let probability = finite(r.read_f32()?, "consume effect probability")?;
                if !(0.0..=1.0).contains(&probability) {
                    return Err(invalid(
                        "consume effect probability",
                        probability.to_bits() as i32,
                    ));
                }
                Self::ApplyEffects {
                    effects,
                    probability,
                }
            }
            1 => Self::RemoveEffects(HolderSet::read(r)?),
            2 => Self::ClearAllEffects,
            3 => {
                let diameter = finite(r.read_f32()?, "teleport diameter")?;
                if diameter <= 0.0 {
                    return Err(invalid("teleport diameter", diameter.to_bits() as i32));
                }
                Self::TeleportRandomly {
                    diameter,
                    directional_particles: r.read_bool()?,
                }
            }
            4 => Self::PlaySound(SoundHolder::read(r)?),
            v => return Err(invalid("consume effect type", v)),
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ItemUseAnimation {
    None = 0,
    Eat = 1,
    Drink = 2,
    Block = 3,
    Bow = 4,
    Trident = 5,
    Crossbow = 6,
    Spyglass = 7,
    TootHorn = 8,
    Brush = 9,
    Bundle = 10,
    Spear = 11,
}
impl ItemUseAnimation {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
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
            v => Err(invalid("item use animation", v)),
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Consumable {
    pub consume_seconds: f32,
    pub animation: ItemUseAnimation,
    pub sound: SoundHolder,
    pub has_consume_particles: bool,
    pub on_consume_effects: Vec<ConsumeEffect>,
}
impl Consumable {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_float(out, self.consume_seconds, "consume seconds")?;
        self.animation.write(out)?;
        self.sound.write(out)?;
        out.put_u8(u8::from(self.has_consume_particles));
        put_vec(out, &self.on_consume_effects, MAX_LIST, |w, v| v.write(w))
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            consume_seconds: finite(r.read_f32()?, "consume seconds")?,
            animation: ItemUseAnimation::read(r)?,
            sound: SoundHolder::read(r)?,
            has_consume_particles: r.read_bool()?,
            on_consume_effects: read_vec(r, MAX_LIST, ConsumeEffect::read)?,
        })
    }
}

/// The bee occupant is structured: exact entity-type+compound subvalue,
/// followed by two tick VarInts, not a generic compound for the whole list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeeOccupant {
    pub entity_data: EntityData,
    pub ticks_in_hive: i32,
    pub min_ticks_in_hive: i32,
}
impl BeeOccupant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.entity_data.write(out)?;
        write_varint(self.ticks_in_hive, out);
        write_varint(self.min_ticks_in_hive, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_data: EntityData::read(r)?,
            ticks_in_hive: r.read_varint()?,
            min_ticks_in_hive: r.read_varint()?,
        })
    }
}
/// Resolvable provider codecs use Either(true=constant,false=resource key).
/// Constant int is fixed big-endian INT, not VarInt. Provider execution and
/// name resolution is a separate engine concern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvableInt {
    Constant(i32),
    Reference(Identifier),
}
impl ResolvableInt {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Constant(v) => {
                out.put_u8(1);
                out.put_i32(*v);
                Ok(())
            }
            Self::Reference(id) => {
                out.put_u8(0);
                id.write(out)
            }
        }
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        if r.read_bool()? {
            Ok(Self::Constant(r.read_i32()?))
        } else {
            Ok(Self::Reference(r.read_identifier()?))
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvableFloat {
    Constant(f32),
    Reference(Identifier),
}
impl ResolvableFloat {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Constant(v) => {
                out.put_u8(1);
                put_float(out, *v, "resolvable float")
            }
            Self::Reference(id) => {
                out.put_u8(0);
                id.write(out)
            }
        }
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        if r.read_bool()? {
            Ok(Self::Constant(finite(r.read_f32()?, "resolvable float")?))
        } else {
            Ok(Self::Reference(r.read_identifier()?))
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct CookingFuel {
    pub burn_time: ResolvableInt,
    pub speed_multiplier: ResolvableFloat,
}
impl CookingFuel {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.burn_time.write(out)?;
        self.speed_multiplier.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            burn_time: ResolvableInt::read(r)?,
            speed_multiplier: ResolvableFloat::read(r)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct BrewingFuel {
    pub uses: ResolvableInt,
    pub speed_multiplier: ResolvableFloat,
}
impl BrewingFuel {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.uses.write(out)?;
        self.speed_multiplier.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            uses: ResolvableInt::read(r)?,
            speed_multiplier: ResolvableFloat::read(r)?,
        })
    }
}

/// BlockTransformer is holderRegistry, not its DIRECT_CODEC list of rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockTransformerRef(i32);
impl BlockTransformerRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        Ok(Self(nonnegative(id, "block transformer registry ID")?))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_nonnegative(out, self.0, "block transformer registry ID")
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}
/// DebugStickState persistent dispatched map with a block resource key and
/// actual property name, encoded via DFU NBT. Verify the property against the
/// generated official block-state table (fallback only admits known states).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugStickState {
    pub properties: BTreeMap<Identifier, String>,
}
impl DebugStickState {
    fn validate(&self) -> ProtocolResult<()> {
        if self.properties.len() > MAX_LIST {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.properties.len(),
                max: MAX_LIST,
            });
        }
        for (block, property) in &self.properties {
            let state = crate::generated::default_state_id(block.as_str()).ok_or_else(|| {
                ProtocolError::Nbt(format!("unknown debug stick block {}", block.as_str()))
            })?;
            if crate::generated::block_state_property(state, property).is_none() {
                return Err(ProtocolError::Nbt(format!(
                    "unknown debug stick property {property}"
                )));
            }
        }
        Ok(())
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut c = NbtCompound::new();
        for (block, property) in &self.properties {
            c.insert(block.as_str(), NbtTag::String(property.clone()));
        }
        NetworkNbt::from_nbt_tag(&NbtTag::Compound(c))?.write(out, NbtRoot::Compound)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let NbtTag::Compound(c) = NetworkNbt::read(r, NbtRoot::Compound)?.to_nbt_tag()? else {
            return Err(ProtocolError::Nbt("expected debug stick map".into()));
        };
        let mut properties = BTreeMap::new();
        for (block, property) in c.entries() {
            let NbtTag::String(property) = property else {
                return Err(ProtocolError::Nbt(
                    "expected debug stick property name".into(),
                ));
            };
            let key = Identifier::parse(block)?;
            if properties.insert(key, property.clone()).is_some() {
                return Err(ProtocolError::Nbt("duplicate debug stick block".into()));
            }
        }
        let value = Self { properties };
        value.validate()?;
        Ok(value)
    }
}
/// Java String key in DFU's NBT map. UTF-16 units retain unpaired surrogates
/// and supplementary characters exactly; NBT uses modified UTF-8, unlike
/// normal protocol UTF-8 strings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct JavaString(pub Vec<u16>);
impl JavaString {
    pub fn from_text(s: &str) -> Self {
        Self(s.encode_utf16().collect())
    }
    pub(super) fn write_nbt(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        let count = self
            .0
            .iter()
            .try_fold(0usize, |n, &u| {
                n.checked_add(if u != 0 && u < 0x80 {
                    1
                } else if u < 0x800 {
                    2
                } else {
                    3
                })
            })
            .ok_or_else(|| ProtocolError::Nbt("MUTF length overflow".into()))?;
        if count > u16::MAX as usize {
            return Err(ProtocolError::LengthExceedsLimit {
                len: count,
                max: u16::MAX as usize,
            });
        }
        ensure_append(out, count + 2)?;
        out.put_u16(count as u16);
        for &u in &self.0 {
            if u != 0 && u < 0x80 {
                out.put_u8(u as u8);
            } else if u < 0x800 {
                out.put_u8(0xc0 | (u >> 6) as u8);
                out.put_u8(0x80 | (u & 63) as u8);
            } else {
                out.put_u8(0xe0 | (u >> 12) as u8);
                out.put_u8(0x80 | ((u >> 6) & 63) as u8);
                out.put_u8(0x80 | (u & 63) as u8);
            }
        }
        Ok(())
    }
    pub(super) fn read_nbt(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let n = r.read_u16()? as usize;
        let bytes = r.read_bytes(n)?;
        let mut units = Vec::with_capacity(n);
        let mut i = 0;
        while i < n {
            let b = bytes[i];
            i += 1;
            let u = if (1..=0x7f).contains(&b) {
                u16::from(b)
            } else if (0xc0..=0xdf).contains(&b) {
                if i >= n || bytes[i] & 0xc0 != 0x80 {
                    return Err(ProtocolError::Nbt("malformed MUTF pair".into()));
                }
                let u = (u16::from(b & 31) << 6) | u16::from(bytes[i] & 63);
                i += 1;
                if u != 0 && u < 0x80 {
                    return Err(ProtocolError::Nbt("noncanonical MUTF pair".into()));
                }
                u
            } else if (0xe0..=0xef).contains(&b) {
                if i + 1 >= n || bytes[i] & 0xc0 != 0x80 || bytes[i + 1] & 0xc0 != 0x80 {
                    return Err(ProtocolError::Nbt("malformed MUTF triple".into()));
                }
                let u = (u16::from(b & 15) << 12)
                    | (u16::from(bytes[i] & 63) << 6)
                    | u16::from(bytes[i + 1] & 63);
                i += 2;
                if u < 0x800 {
                    return Err(ProtocolError::Nbt("noncanonical MUTF triple".into()));
                }
                u
            } else {
                return Err(ProtocolError::Nbt("invalid MUTF lead".into()));
            };
            units.push(u);
        }
        Ok(Self(units))
    }
    pub(super) fn to_scalar_string(&self) -> ProtocolResult<String> {
        String::from_utf16(&self.0)
            .map_err(|_| ProtocolError::Nbt("invalid Unicode resource key".into()))
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct MapDecoration {
    pub kind: Identifier,
    pub x: f64,
    pub z: f64,
    pub rotation: f32,
}
#[derive(Debug, Clone, PartialEq)]
pub struct MapDecorations {
    pub entries: BTreeMap<JavaString, MapDecoration>,
}
impl MapDecorations {
    // MapDecorations.CODEC is an unbounded String->Entry map. Entry has
    // registry holder by name, DOUBLE x/z and FLOAT rotation. The typed wire
    // implementation uses actual NBT tags rather than retaining a raw blob.
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if self.entries.len() > MAX_LIST {
            return Err(ProtocolError::LengthExceedsLimit {
                len: self.entries.len(),
                max: MAX_LIST,
            });
        }
        out.put_u8(10);
        for (key, v) in &self.entries {
            if !v.x.is_finite() || !v.z.is_finite() || !v.rotation.is_finite() {
                return Err(ProtocolError::Nbt("non-finite map decoration".into()));
            }
            out.put_u8(10);
            key.write_nbt(out)?;
            out.put_u8(8);
            JavaString::from_text("type").write_nbt(out)?;
            JavaString::from_text(v.kind.as_str()).write_nbt(out)?;
            out.put_u8(6);
            JavaString::from_text("x").write_nbt(out)?;
            out.put_f64(v.x);
            out.put_u8(6);
            JavaString::from_text("z").write_nbt(out)?;
            out.put_f64(v.z);
            out.put_u8(5);
            JavaString::from_text("rotation").write_nbt(out)?;
            out.put_f32(v.rotation);
            out.put_u8(0);
            if out.len() > MAX_NBT_BYTES {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: out.len(),
                    max: MAX_NBT_BYTES,
                });
            }
        }
        out.put_u8(0);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Bounded scan isolates exactly one compound, then typed parsing.
        let nbt = NetworkNbt::read(r, NbtRoot::Compound)?;
        let mut input = PacketReader::new(nbt.as_bytes());
        input.read_u8()?;
        let mut entries = BTreeMap::new();
        loop {
            let kind = input.read_u8()?;
            if kind == 0 {
                break;
            }
            if kind != 10 {
                return Err(ProtocolError::Nbt("expected map decoration entry".into()));
            }
            if entries.len() >= MAX_LIST {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: entries.len() + 1,
                    max: MAX_LIST,
                });
            }
            let key = JavaString::read_nbt(&mut input)?;
            let (mut typ, mut x, mut z, mut rotation) = (None, None, None, None);
            loop {
                let kind = input.read_u8()?;
                if kind == 0 {
                    break;
                }
                let field = JavaString::read_nbt(&mut input)?.to_scalar_string()?;
                match (kind, field.as_str()) {
                    (8, "type") if typ.is_none() => {
                        typ = Some(Identifier::parse(
                            &JavaString::read_nbt(&mut input)?.to_scalar_string()?,
                        )?)
                    }
                    (6, "x") if x.is_none() => x = Some(input.read_f64()?),
                    (6, "z") if z.is_none() => z = Some(input.read_f64()?),
                    (5, "rotation") if rotation.is_none() => rotation = Some(input.read_f32()?),
                    _ => {
                        return Err(ProtocolError::Nbt(
                            "unexpected or duplicate map decoration field".into(),
                        ));
                    }
                }
            }
            let value = MapDecoration {
                kind: typ
                    .ok_or_else(|| ProtocolError::Nbt("missing map decoration type".into()))?,
                x: x.ok_or_else(|| ProtocolError::Nbt("missing map decoration x".into()))?,
                z: z.ok_or_else(|| ProtocolError::Nbt("missing map decoration z".into()))?,
                rotation: rotation
                    .ok_or_else(|| ProtocolError::Nbt("missing map decoration rotation".into()))?,
            };
            if !value.x.is_finite() || !value.z.is_finite() || !value.rotation.is_finite() {
                return Err(ProtocolError::Nbt("non-finite map decoration".into()));
            }
            if entries.insert(key, value).is_some() {
                return Err(ProtocolError::Nbt("duplicate map decoration key".into()));
            }
        }
        if !input.is_empty() {
            return Err(ProtocolError::Nbt("trailing map decoration bytes".into()));
        }
        Ok(Self { entries })
    }
}
