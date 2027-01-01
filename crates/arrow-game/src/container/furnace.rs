//! Deterministic furnace slot and ordinary-speed smelt-tick plans.
//! The caller resolves official recipe/component/fuel facts from a pure read
//! view. No hardcoded item IDs, guessed burn durations or implicit item loss.
use crate::item::ItemStack;

use super::{
    ContainerItemRead, ContainerPlanError, ContainerTarget, ContainerTransferPlan, ContainerView,
    PLAYER_CAPACITY, PLAYER_STORAGE, merge_slot, remaining, stack_limit,
};

pub const FURNACE_CAPACITY: usize = 3;
pub const FURNACE_INPUT: usize = 0;
pub const FURNACE_FUEL: usize = 1;
pub const FURNACE_OUTPUT: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FurnaceRecipe {
    /// Exact result from assembling the matched recipe for the actual input.
    pub result: ItemStack,
    pub cook_ticks: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FurnaceFuel {
    /// Actual resolved COOKING_FUEL duration and speed for the current context.
    pub burn_ticks: u32,
    pub speed_multiplier: f32,
    pub remainder: Option<ItemStack>,
}

/// Narrow official-data facts. None represents a known no-match/nonfuel, not
/// an unavailable resolver. An unavailable/unsupported fact must return Err.
pub trait FurnaceRuleResolver: ContainerItemRead {
    fn smelting_recipe(
        &self,
        input: &ItemStack,
    ) -> Result<Option<FurnaceRecipe>, ContainerPlanError>;
    fn fuel(&self, stack: &ItemStack) -> Result<Option<FurnaceFuel>, ContainerPlanError>;
    /// Exact additional fuel-slot result when an actual recipe completes
    /// (e.g. wet sponge + empty bucket -> water bucket). None means the
    /// official rule leaves the slot unchanged. This does not emit drops.
    fn smelt_fuel_replacement(
        &self,
        input: &ItemStack,
        fuel_slot: Option<&ItemStack>,
    ) -> Result<Option<ItemStack>, ContainerPlanError>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FurnaceTickDelta {
    pub burn_ticks_left: u32,
    pub cook_progress: u32,
    pub fuel_total: u32,
}

/// Read-only owner's current timing context; this planner supports ordinary
/// unit-speed, recipe-stable timing only. The owner persists its cook_total
/// and active speed separately and fences this preimage with the slot revision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FurnaceTickState {
    pub timers: FurnaceTickDelta,
    pub cook_total: u32,
    pub speed_multiplier: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FurnaceTickPlan {
    pub transfer: ContainerTransferPlan,
    pub delta: FurnaceTickDelta,
}

fn validate_furnace(view: ContainerView<'_>) -> Result<(), ContainerPlanError> {
    if !matches!(view.target, ContainerTarget::Container(_)) {
        return Err(ContainerPlanError::InvalidTarget);
    }
    view.require_capacity(FURNACE_CAPACITY)
}

fn fuel_spec(
    rules: &(impl FurnaceRuleResolver + ?Sized),
    item: &ItemStack,
) -> Result<Option<FurnaceFuel>, ContainerPlanError> {
    let spec = rules.fuel(item)?;
    if let Some(fuel) = &spec {
        if fuel.burn_ticks == 0
            || !fuel.speed_multiplier.is_finite()
            || fuel.speed_multiplier <= 0.0
        {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        if let Some(remainder) = &fuel.remainder {
            stack_limit(rules, remainder)?;
        }
    }
    Ok(spec)
}

/// D-030 scope: input accepts items, fuel requires genuine fuel, output only
/// extracts. Empty bucket insertion exception in full vanilla is not included.
/// Placement does not create a stack; use the transfer planner to conserve it.
pub fn can_place_furnace_item(
    index: usize,
    item: &ItemStack,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<bool, ContainerPlanError> {
    stack_limit(rules, item)?;
    match index {
        FURNACE_INPUT => Ok(true),
        FURNACE_FUEL => Ok(fuel_spec(rules, item)?.is_some()),
        _ => Ok(false),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FurnaceClickSlot {
    Player(usize),
    Furnace(usize),
}

fn locate<'a>(
    furnace: ContainerView<'a>,
    player: ContainerView<'a>,
    slot: FurnaceClickSlot,
) -> Result<(ContainerView<'a>, usize), ContainerPlanError> {
    match slot {
        FurnaceClickSlot::Player(index) if index < PLAYER_STORAGE => Ok((player, index)),
        FurnaceClickSlot::Furnace(index) if index < FURNACE_CAPACITY => Ok((furnace, index)),
        FurnaceClickSlot::Player(index) => Err(ContainerPlanError::SlotOutOfBounds {
            target: player.target,
            index,
        }),
        FurnaceClickSlot::Furnace(index) => Err(ContainerPlanError::SlotOutOfBounds {
            target: furnace.target,
            index,
        }),
    }
}

/// Explicit transfer between two existing menu slots. Output may be taken,
/// never directly inserted. The UI cursor/swap/XP publication is not a slot.
pub fn plan_furnace_slot_click(
    furnace: ContainerView<'_>,
    player: ContainerView<'_>,
    source: FurnaceClickSlot,
    destination: FurnaceClickSlot,
    count: u16,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<ContainerTransferPlan, ContainerPlanError> {
    validate_furnace(furnace)?;
    if player.target != ContainerTarget::PlayerMain {
        return Err(ContainerPlanError::InvalidTarget);
    }
    player.require_capacity(PLAYER_CAPACITY)?;
    if count == 0 {
        return Err(ContainerPlanError::InvalidCount);
    }
    let (src, from) = locate(furnace, player, source)?;
    let (dst, to) = locate(furnace, player, destination)?;
    let mut plan = ContainerTransferPlan::default();
    plan.expect(player)?;
    plan.expect(furnace)?;
    if src.target == dst.target && from == to {
        return Ok(plan);
    }
    let Some(stack) = src.read(from)? else {
        return Ok(plan);
    };
    let max = stack_limit(rules, stack)?;
    if matches!(destination, FurnaceClickSlot::Furnace(_))
        && !can_place_furnace_item(to, stack, rules)?
    {
        return Err(ContainerPlanError::InvalidPlacement);
    }
    if let Some((moved, replacement)) =
        merge_slot(dst.read(to)?, stack, count.min(stack.count), max)?
    {
        plan.write(dst, to, Some(replacement))?;
        plan.write(src, from, remaining(stack, moved)?)?;
    }
    Ok(plan)
}

fn smelt_output(
    existing: Option<&ItemStack>,
    result: &ItemStack,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<Option<ItemStack>, ContainerPlanError> {
    let max = stack_limit(rules, result)?;
    let Some(old) = existing else {
        return Ok(Some(result.clone()));
    };
    stack_limit(rules, old)?;
    // Furnace canBurn uses exact same item + components (not count).
    if old.item != result.item || old.components != result.components {
        return Ok(None);
    }
    let Some(count) = old.count.checked_add(result.count) else {
        return Ok(None);
    };
    if count > max {
        return Ok(None);
    }
    Ok(Some(ItemStack {
        count,
        ..old.clone()
    }))
}

fn consume_fuel(
    fuel: &ItemStack,
    spec: &FurnaceFuel,
) -> Result<Option<ItemStack>, ContainerPlanError> {
    if spec.speed_multiplier != 1.0 {
        return Err(ContainerPlanError::UnsupportedFurnaceEffect);
    }
    if fuel.count > 1 && spec.remainder.is_some() {
        return Err(ContainerPlanError::ExternalRemainderRequired);
    }
    match remaining(fuel, 1)? {
        Some(left) => Ok(Some(left)),
        None => Ok(spec.remainder.clone()),
    }
}

/// Pinned MC 26.3 AbstractFurnaceBlockEntity.serverTick: decrement remaining
/// burn first; light only if a matched recipe fits; advance at most one cook
/// step; reset blocked attempts or cool idle progress by 2. No hidden defaults.
/// Special speed remapping or remainder requiring a world drop cannot be
/// represented by the current low-level slot-only delta and fails closed.
pub fn plan_furnace_tick(
    furnace: ContainerView<'_>,
    state: FurnaceTickState,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<FurnaceTickPlan, ContainerPlanError> {
    validate_furnace(furnace)?;
    let mut delta = state.timers;
    if delta.burn_ticks_left > delta.fuel_total
        || (delta.cook_progress != 0 && delta.cook_progress >= state.cook_total)
        || !state.speed_multiplier.is_finite()
    {
        return Err(ContainerPlanError::InvalidFurnaceState);
    }
    if delta.burn_ticks_left > 0 && state.speed_multiplier != 1.0 {
        return Err(ContainerPlanError::UnsupportedFurnaceEffect);
    }
    let mut transfer = ContainerTransferPlan::default();
    transfer.expect(furnace)?;
    let input = furnace.read(FURNACE_INPUT)?;
    let fuel = furnace.read(FURNACE_FUEL)?;
    let output = furnace.read(FURNACE_OUTPUT)?;
    for stack in [input, fuel, output].into_iter().flatten() {
        stack_limit(rules, stack)?;
    }
    delta.burn_ticks_left = delta.burn_ticks_left.saturating_sub(1);
    let already_lit = delta.burn_ticks_left != 0;
    let attempt = already_lit || (fuel.is_some() && input.is_some());
    if !attempt {
        delta.cook_progress = delta.cook_progress.saturating_sub(2).min(state.cook_total);
        return Ok(FurnaceTickPlan { transfer, delta });
    }
    let Some(input) = input else {
        delta.cook_progress = 0;
        return Ok(FurnaceTickPlan { transfer, delta });
    };
    let Some(recipe) = rules.smelting_recipe(input)? else {
        delta.cook_progress = 0;
        return Ok(FurnaceTickPlan { transfer, delta });
    };
    if recipe.cook_ticks == 0 {
        return Err(ContainerPlanError::InvalidFurnaceRule);
    }
    if delta.cook_progress != 0
        && (state.cook_total != recipe.cook_ticks || state.speed_multiplier != 1.0)
    {
        return Err(ContainerPlanError::UnsupportedFurnaceEffect);
    }
    let Some(new_output) = smelt_output(output, &recipe.result, rules)? else {
        delta.cook_progress = 0;
        return Ok(FurnaceTickPlan { transfer, delta });
    };
    let mut new_fuel = fuel.cloned();
    if !already_lit {
        let spec = match fuel {
            Some(item) => fuel_spec(rules, item)?,
            None => None,
        };
        let Some(spec) = spec else {
            delta.cook_progress = 0;
            delta.fuel_total = 0;
            return Ok(FurnaceTickPlan { transfer, delta });
        };
        let fuel = fuel.ok_or(ContainerPlanError::InvalidFurnaceRule)?;
        new_fuel = consume_fuel(fuel, &spec)?;
        delta.burn_ticks_left = spec.burn_ticks;
        delta.fuel_total = spec.burn_ticks;
    }
    delta.cook_progress = delta
        .cook_progress
        .checked_add(1)
        .ok_or(ContainerPlanError::InvalidFurnaceState)?;
    if delta.cook_progress >= recipe.cook_ticks {
        if let Some(replacement) = rules.smelt_fuel_replacement(input, new_fuel.as_ref())? {
            if replacement.count != 1 || new_fuel.as_ref().is_none_or(|stack| stack.count != 1) {
                return Err(ContainerPlanError::UnsupportedFurnaceEffect);
            }
            stack_limit(rules, &replacement)?;
            new_fuel = Some(replacement);
        }
        transfer.write(furnace, FURNACE_INPUT, remaining(input, 1)?)?;
        transfer.write(furnace, FURNACE_OUTPUT, Some(new_output))?;
        delta.cook_progress = 0;
    }
    transfer.write(furnace, FURNACE_FUEL, new_fuel)?;
    Ok(FurnaceTickPlan { transfer, delta })
}
