use super::{ComponentPatchEntry, ItemComponents};
use crate::types::{EnchantId, ItemId};
use serde::{Deserialize, Serialize};

/// Unified game item. The count and component patch are part of its value;
/// there is no separate SDK item state or legacy durability field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemStack {
    pub item: ItemId,
    pub count: u16,
    pub components: ItemComponents,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DamageOutcome {
    Survived(ItemStack),
    Broken,
    Unchanged,
}

impl ItemStack {
    pub fn new(item: ItemId, count: u16) -> Self {
        Self {
            item,
            count,
            components: ItemComponents::default(),
        }
    }

    /// Official durability defaults to zero. Legacy custom data is deliberately
    /// not consulted, even if it contains an old durability field.
    pub fn damage(&self) -> u32 {
        match self.components.damage {
            ComponentPatchEntry::Add(damage) => damage,
            ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
        }
    }

    pub fn set_damage(&mut self, damage: u32) {
        self.components.damage = ComponentPatchEntry::Add(damage);
    }

    pub(super) fn effective_max_damage(&self, official_max_damage: u32) -> u32 {
        match self.components.max_damage {
            ComponentPatchEntry::Inherit => official_max_damage,
            ComponentPatchEntry::Add(value) => value,
            ComponentPatchEntry::Remove => 0,
        }
    }

    /// Component presence matters in the official damageable predicate. The
    /// boundary maps SDK "unbreakable=false" to Remove, not a present marker.
    fn has_unbreakable_component(&self) -> bool {
        matches!(self.components.unbreakable, ComponentPatchEntry::Add(_))
    }

    fn has_active_damage(&self) -> bool {
        self.damage() > 0
            && !self.has_unbreakable_component()
            && !matches!(
                self.components.max_damage,
                ComponentPatchEntry::Remove | ComponentPatchEntry::Add(0)
            )
    }

    /// Plan a wear change; the original item stays untouched until commit.
    /// max_damage must come from the actual resolved item prototype (or 0
    /// for a non-damageable item); explicit local component overrides win.
    /// Enchantment/probability rules decide delta before calling this method.
    pub fn apply_damage(&self, delta: u32, max_damage: u32) -> DamageOutcome {
        let max_damage = self.effective_max_damage(max_damage);
        if delta == 0
            || max_damage == 0
            || matches!(self.components.damage, ComponentPatchEntry::Remove)
            || self.has_unbreakable_component()
            || self.count == 0
        {
            return DamageOutcome::Unchanged;
        }
        let next_damage = self.damage().saturating_add(delta);
        if next_damage >= max_damage {
            return DamageOutcome::Broken;
        }
        let mut updated = self.clone();
        updated.set_damage(next_damage);
        DamageOutcome::Survived(updated)
    }

    pub fn enchant_level(&self, enchant: EnchantId) -> u16 {
        match &self.components.enchantments {
            ComponentPatchEntry::Add(levels) => levels.0.get(&enchant).copied().unwrap_or(0),
            ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
        }
    }

    /// Count is deliberately not compared. The caller supplies the effective
    /// stack limit, which may depend on official data and native components.
    pub fn can_stack_with(&self, other: &Self) -> bool {
        self.count != 0
            && other.count != 0
            && !self.has_active_damage()
            && !other.has_active_damage()
            && self.item == other.item
            && self.components == other.components
    }

    pub fn merge_sdk_patch(&mut self, patch: &ItemComponents) {
        self.components.merge_sdk_patch(patch);
    }
}
