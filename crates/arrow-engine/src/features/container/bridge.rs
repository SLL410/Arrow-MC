//! Pure official furnace facts and menu/storage projections, not a commit
//! owner. The furnace planner still owns unsupported speed/remainder guards.
use super::StoredContainer;
use crate::{
    features::inventory::{effective_max_stack, menu::ContainerMenuKind},
    official::OfficialData,
    state::world::WorldState,
};
use arrow_game::{
    container::{
        ContainerItemRead, ContainerPlanError, FurnaceFuel, FurnaceKind, FurnaceRecipe,
        FurnaceRuleResolver,
    },
    item::{ItemComponents, ItemStack},
    types::{BlockPos, ItemId},
};

/// Resolve from the startup-verified cooking family and fuel provider tables.
/// The legacy bool constructor retains ordinary recipe selection for callers
/// that request provider facts only; actual machine owners select their kind.
pub struct OfficialDataFurnaceRules<'a> {
    official: &'a OfficialData,
    kind: FurnaceKind,
    fast_cooking: bool,
}

impl<'a> OfficialDataFurnaceRules<'a> {
    pub fn new(official: &'a OfficialData, fast_cooking: bool) -> Self {
        Self {
            official,
            kind: FurnaceKind::Furnace,
            fast_cooking,
        }
    }

    pub fn for_kind(official: &'a OfficialData, kind: FurnaceKind) -> Self {
        Self {
            official,
            kind,
            fast_cooking: kind.fast_cooking(),
        }
    }

    fn prototype(&self, stack: &ItemStack) -> Result<ItemId, ContainerPlanError> {
        if self.official.item_name(stack.item).is_none() {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        // OfficialData stores default component facts, not arbitrary stack
        // patches. Do not silently treat a changed/removal component as default.
        if stack.components != ItemComponents::default() {
            return Err(ContainerPlanError::UnsupportedFurnaceEffect);
        }
        Ok(stack.item)
    }

    fn item(&self, name: &str) -> Result<ItemId, ContainerPlanError> {
        self.official
            .item_by_name(name)
            .ok_or(ContainerPlanError::InvalidFurnaceRule)
    }
}

impl ContainerItemRead for OfficialDataFurnaceRules<'_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        effective_max_stack(stack, self.official).ok()
    }
}

impl FurnaceRuleResolver for OfficialDataFurnaceRules<'_> {
    fn smelting_recipe(
        &self,
        input: &ItemStack,
    ) -> Result<Option<FurnaceRecipe>, ContainerPlanError> {
        let item = self.prototype(input)?;
        Ok(self
            .official
            .cooking_recipe_for(self.kind, item)
            .map(|recipe| FurnaceRecipe {
                result: ItemStack::new(recipe.result, recipe.result_count),
                cook_ticks: recipe.cooking_ticks,
            }))
    }

    fn fuel(&self, stack: &ItemStack) -> Result<Option<FurnaceFuel>, ContainerPlanError> {
        let item = self.prototype(stack)?;
        if let Some(fuel) = self.official.cooking_fuel(item) {
            let (burn_ticks, speed_multiplier) = if self.fast_cooking {
                (fuel.burn_ticks_fast, fuel.speed_multiplier_fast)
            } else {
                (fuel.burn_ticks_normal, fuel.speed_multiplier_normal)
            };
            Ok(Some(FurnaceFuel {
                burn_ticks,
                speed_multiplier,
                remainder: fuel.crafting_remainder.map(|item| ItemStack::new(item, 1)),
            }))
        } else if self.official.is_known_non_fuel(item) {
            Ok(None)
        } else {
            Err(ContainerPlanError::InvalidFurnaceRule)
        }
    }

    fn smelt_fuel_replacement(
        &self,
        input: &ItemStack,
        fuel_slot: Option<&ItemStack>,
    ) -> Result<Option<ItemStack>, ContainerPlanError> {
        let item = self.prototype(input)?;
        if self.official.cooking_recipe_for(self.kind, item).is_none() {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        // Pinned 26.3 AbstractFurnaceBlockEntity.burn: wet sponge and a
        // nonempty bucket in fuel slot 1 produce one water bucket. The pure
        // planner separately rejects a replacement needing extra disposition.
        if item != self.item("minecraft:wet_sponge")? {
            return Ok(None);
        }
        let Some(fuel) = fuel_slot else {
            return Ok(None);
        };
        if self.prototype(fuel)? == self.item("minecraft:bucket")? {
            Ok(Some(ItemStack::new(
                self.item("minecraft:water_bucket")?,
                1,
            )))
        } else {
            Ok(None)
        }
    }
}

/// Actual generated protocol menu registry, no guessed numeric identity.
pub fn official_menu_type_id(kind: ContainerMenuKind) -> Option<i32> {
    arrow_protocol::generated::registries::menu::by_name(kind.menu_type_name())
}

/// Borrow the live block entity's independent generation and container
/// revision/SlotBox from the same authoritative WorldState.
pub fn stored_container_from_world(
    world: &WorldState,
    pos: BlockPos,
) -> Option<StoredContainer<'_>> {
    let be = world.block_entity(pos)?;
    Some(StoredContainer {
        pos,
        kind: be.kind.as_str(),
        generation: be.r#gen,
        container_rev: be.container_rev(),
        slots: be.container()?,
    })
}
