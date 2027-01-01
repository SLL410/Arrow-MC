//! Deterministic shared furnace-family slot and cook-tick plans.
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

/// The pinned cooking recipe family, kept separate from the fuel context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FurnaceKind {
    Furnace,
    BlastFurnace,
    Smoker,
}

impl FurnaceKind {
    pub const fn index(self) -> usize {
        match self {
            Self::Furnace => 0,
            Self::BlastFurnace => 1,
            Self::Smoker => 2,
        }
    }

    pub const fn fast_cooking(self) -> bool {
        !matches!(self, Self::Furnace)
    }

    pub fn from_block_name(name: &str) -> Option<Self> {
        match name {
            "minecraft:furnace" => Some(Self::Furnace),
            "minecraft:blast_furnace" => Some(Self::BlastFurnace),
            "minecraft:smoker" => Some(Self::Smoker),
            _ => None,
        }
    }
}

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

/// Read-only owner's current timing context. The owner persists cook_total
/// and active speed and fences the exact preimage with the slot revision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FurnaceTickState {
    pub timers: FurnaceTickDelta,
    pub cook_total: u32,
    pub speed_multiplier: f32,
}

impl FurnaceTickState {
    /// Timer values are persisted Java Ints. A burning legacy record can
    /// have a zero/missing total despite nonzero saved progress. Cold
    /// zero-total progress and completed/overrun positive totals are not
    /// valid preimages.
    pub fn validate(self) -> Result<(), ContainerPlanError> {
        let invalid_progress = if self.cook_total == 0 {
            self.timers.cook_progress != 0 && self.timers.burn_ticks_left == 0
        } else {
            self.timers.cook_progress >= self.cook_total
        };
        if [
            self.timers.burn_ticks_left,
            self.timers.fuel_total,
            self.timers.cook_progress,
            self.cook_total,
        ]
        .into_iter()
        .any(|value| value > i32::MAX as u32)
            || self.timers.burn_ticks_left > self.timers.fuel_total
            || invalid_progress
            || !self.speed_multiplier.is_finite()
        {
            return Err(ContainerPlanError::InvalidFurnaceState);
        }
        if !matches!(self.speed_multiplier, 1.0 | 2.0) {
            return Err(ContainerPlanError::UnsupportedFurnaceEffect);
        }
        Ok(())
    }

    pub const fn has_legacy_progress_without_total(self) -> bool {
        self.cook_total == 0 && self.timers.cook_progress != 0
    }

    /// Without a stored total, accept only plausible unfinished progress
    /// against the actual pinned recipe's slowest supported duration.
    /// This is a fail-closed compatibility boundary, not a rescale.
    pub fn validate_legacy_progress(
        self,
        recipe_ticks: Option<u32>,
    ) -> Result<(), ContainerPlanError> {
        if self.has_legacy_progress_without_total() {
            let ticks = recipe_ticks.ok_or(ContainerPlanError::InvalidFurnaceState)?;
            if self.timers.cook_progress >= furnace_cook_total(ticks, 1.0)? {
                return Err(ContainerPlanError::InvalidFurnaceState);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FurnaceTickPlan {
    pub transfer: ContainerTransferPlan,
    pub delta: FurnaceTickDelta,
    pub cook_total: u32,
    /// Exact Float NBT bits, preserving Eq for the proposal.
    pub speed_multiplier_bits: u32,
}

impl FurnaceTickPlan {
    pub fn next_state(&self) -> FurnaceTickState {
        FurnaceTickState {
            timers: self.delta,
            cook_total: self.cook_total,
            speed_multiplier: f32::from_bits(self.speed_multiplier_bits),
        }
    }
}

fn tick_plan(transfer: ContainerTransferPlan, state: FurnaceTickState) -> FurnaceTickPlan {
    FurnaceTickPlan {
        transfer,
        delta: state.timers,
        cook_total: state.cook_total,
        speed_multiplier_bits: state.speed_multiplier.to_bits(),
    }
}

/// Pinned getTotalCookTime: Java float division followed by Math.ceil.
/// Official providers resolve only speed 1 or 2 in this version.
pub fn furnace_cook_total(ticks: u32, speed: f32) -> Result<u32, ContainerPlanError> {
    if ticks == 0 || ticks > i32::MAX as u32 || !matches!(speed, 1.0 | 2.0) {
        return Err(ContainerPlanError::UnsupportedFurnaceEffect);
    }
    let total = (ticks as f32 / speed).ceil() as u32;
    if total == 0 || total > i32::MAX as u32 {
        return Err(ContainerPlanError::InvalidFurnaceRule);
    }
    Ok(total)
}

/// serverTick remaps the fraction already cooked on a fuel-context change.
/// Compute the ratio and product at Java float precision, then ceil.
fn remap_cook_total(
    state: &mut FurnaceTickState,
    recipe_ticks: u32,
    speed: f32,
) -> Result<(), ContainerPlanError> {
    let total = furnace_cook_total(recipe_ticks, speed)?;
    if state.cook_total > 0 && state.timers.cook_progress < state.cook_total {
        let progress = state.timers.cook_progress as f32 / state.cook_total as f32;
        state.timers.cook_progress = (progress * total as f32).ceil() as u32;
    }
    // Zero is the fresh-storage compatibility preimage; initialize it to
    // the actual matched duration. Normal slot-0 insertion already sets it.
    state.cook_total = total;
    state.speed_multiplier = speed;
    Ok(())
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
    if !matches!(spec.speed_multiplier, 1.0 | 2.0) {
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
/// burn first; light only if a family recipe fits; remap progress to the
/// resolved fuel speed on ignition; advance one step; cool idle by 2. Custom
/// speeds or a remainder requiring an external drop still fail closed.
pub fn plan_furnace_tick(
    furnace: ContainerView<'_>,
    mut state: FurnaceTickState,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<FurnaceTickPlan, ContainerPlanError> {
    validate_furnace(furnace)?;
    state.validate()?;
    let mut transfer = ContainerTransferPlan::default();
    transfer.expect(furnace)?;
    let input = furnace.read(FURNACE_INPUT)?;
    let fuel = furnace.read(FURNACE_FUEL)?;
    let output = furnace.read(FURNACE_OUTPUT)?;
    for stack in [input, fuel, output].into_iter().flatten() {
        stack_limit(rules, stack)?;
    }
    if state.has_legacy_progress_without_total() {
        let recipe = match input {
            Some(input) => rules.smelting_recipe(input)?,
            None => None,
        };
        state.validate_legacy_progress(recipe.map(|recipe| recipe.cook_ticks))?;
    }
    state.timers.burn_ticks_left = state.timers.burn_ticks_left.saturating_sub(1);
    let already_lit = state.timers.burn_ticks_left != 0;
    if !(already_lit || fuel.is_some() && input.is_some()) {
        state.timers.cook_progress = state
            .timers
            .cook_progress
            .saturating_sub(2)
            .min(state.cook_total);
        return Ok(tick_plan(transfer, state));
    }
    let Some(input) = input else {
        state.timers.cook_progress = 0;
        return Ok(tick_plan(transfer, state));
    };
    let Some(recipe) = rules.smelting_recipe(input)? else {
        state.timers.cook_progress = 0;
        return Ok(tick_plan(transfer, state));
    };
    if recipe.cook_ticks == 0 {
        return Err(ContainerPlanError::InvalidFurnaceRule);
    }
    let Some(new_output) = smelt_output(output, &recipe.result, rules)? else {
        state.timers.cook_progress = 0;
        return Ok(tick_plan(transfer, state));
    };
    let mut new_fuel = fuel.cloned();
    if !already_lit {
        let spec = match fuel {
            Some(item) => fuel_spec(rules, item)?,
            None => None,
        };
        let Some(spec) = spec else {
            remap_cook_total(&mut state, recipe.cook_ticks, 1.0)?;
            state.timers.cook_progress = 0;
            state.timers.fuel_total = 0;
            return Ok(tick_plan(transfer, state));
        };
        let fuel = fuel.ok_or(ContainerPlanError::InvalidFurnaceRule)?;
        new_fuel = consume_fuel(fuel, &spec)?;
        remap_cook_total(&mut state, recipe.cook_ticks, spec.speed_multiplier)?;
        state.timers.burn_ticks_left = spec.burn_ticks;
        state.timers.fuel_total = spec.burn_ticks;
    }
    // Pinned 26.3 serverTick bytecode 323..361: a furnace that is
    // already lit advances against its SAVED total, even when missing
    // (load default zero) or different from the current recipe/speed.
    // Only completion recomputes the next total. No extra fuel is used.
    let completed_cook_total = furnace_cook_total(recipe.cook_ticks, state.speed_multiplier)?;
    state.timers.cook_progress = state
        .timers
        .cook_progress
        .checked_add(1)
        .ok_or(ContainerPlanError::InvalidFurnaceState)?;
    if state.timers.cook_progress >= state.cook_total {
        if let Some(replacement) = rules.smelt_fuel_replacement(input, new_fuel.as_ref())? {
            if replacement.count != 1 || new_fuel.as_ref().is_none_or(|stack| stack.count != 1) {
                return Err(ContainerPlanError::UnsupportedFurnaceEffect);
            }
            stack_limit(rules, &replacement)?;
            new_fuel = Some(replacement);
        }
        transfer.write(furnace, FURNACE_INPUT, remaining(input, 1)?)?;
        transfer.write(furnace, FURNACE_OUTPUT, Some(new_output))?;
        state.timers.cook_progress = 0;
        state.cook_total = completed_cook_total;
    }
    transfer.write(furnace, FURNACE_FUEL, new_fuel)?;
    Ok(tick_plan(transfer, state))
}
