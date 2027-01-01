//! Pure furnace planning against startup-verified official data.
//! Retain the manually supplied table adapter for compatibility, but the
//! official entrypoints use the authoritative immutable resolver directly.
use super::{
    BoundContainer, ChestClick, ChestClickActor, ContainerFeatureError, ContainerProposal,
    OfficialData, OfficialDataFurnaceRules, StoredContainer, WorldState, bind_storage, block_at,
    capture,
    chest::{append_transfer, counted_stack, menu_plan, menu_slot, valid_menu_stack},
    effective_max_stack, player_view, stored_container_from_world,
};
use crate::{
    features::inventory::menu::within_reach, official::OfficialSmeltingRecipe,
    state::player::PlayerStore,
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
        StateOp,
    },
    container::{
        ChestSlot, ContainerItemRead, ContainerPlanError, ContainerTarget, ContainerTransferPlan,
        FURNACE_CAPACITY, FURNACE_INPUT, FURNACE_OUTPUT, FurnaceClickSlot, FurnaceFuel,
        FurnaceKind, FurnaceRecipe, FurnaceRuleResolver, FurnaceTickDelta, FurnaceTickPlan,
        FurnaceTickState, SlotWrite, can_place_furnace_item, furnace_cook_total,
        plan_furnace_slot_click, plan_furnace_tick,
    },
    item::{InventoryBox, InventoryRead, ItemComponents, ItemStack},
    types::{BlockEntityGen, BlockPos, ConnGen, GameMode, ItemId, ItemRead, PlayerId},
};
use arrow_world::nbt::{TypedNbtCompound, TypedNbtValue};
use std::collections::BTreeMap;

/// A resolved official stack fact; the result ID is always looked up by name.
pub struct NamedStack<'a> {
    pub item: &'a str,
    pub count: u16,
    pub components: ItemComponents,
}

/// Verified completion rule for an ordinary input. The startup owner must
/// explicitly resolve this fact; unspecified special behavior is not allowed.
pub enum NamedCompletion<'a> {
    Unchanged,
    ReplaceFuel {
        fuel: &'a str,
        replacement: NamedStack<'a>,
    },
}

pub struct NamedRecipe<'a> {
    pub result: NamedStack<'a>,
    pub cook_ticks: u32,
    pub completion: NamedCompletion<'a>,
}

/// The two keys must match the exact prototype cooking_fuel references. Their
/// resolved values and remainder are supplied by the verified startup owner.
pub struct NamedFuel<'a> {
    pub burn_time_provider: &'a str,
    pub speed_multiplier_provider: &'a str,
    pub burn_ticks: u32,
    pub speed_multiplier: f32,
    pub remainder: Option<NamedStack<'a>>,
}

enum Completion {
    Unchanged,
    ReplaceFuel {
        fuel: ItemId,
        replacement: ItemStack,
    },
}

struct RecipeFact {
    recipe: FurnaceRecipe,
    completion: Completion,
}

/// The table retains its exact immutable OfficialData owner. The startup
/// loader supplies resolved smelting facts (including tag expansion/precedence)
/// and cooking_fuel providers/remainders. A missing entry is *unknown*, while
/// an explicit None is a verified no-recipe or nonfuel result. An empty table
/// never claims any recipe exists or that an unsupported recipe is absent.
pub struct FurnaceRecipeTable<'a> {
    official: &'a OfficialData,
    recipes: BTreeMap<ItemId, Option<RecipeFact>>,
    fuels: BTreeMap<ItemId, Option<FurnaceFuel>>,
}

impl<'a> FurnaceRecipeTable<'a> {
    pub fn new(official: &'a OfficialData) -> Self {
        Self {
            official,
            recipes: BTreeMap::new(),
            fuels: BTreeMap::new(),
        }
    }

    fn id(&self, name: &str) -> Result<ItemId, ContainerFeatureError> {
        self.official
            .item_by_name(name)
            .ok_or_else(|| ContainerFeatureError::UnknownItem(name.to_owned()))
    }

    fn stack(&self, named: NamedStack<'_>) -> Result<ItemStack, ContainerFeatureError> {
        let item = self.id(named.item)?;
        let stack = ItemStack {
            item,
            count: named.count,
            components: named.components,
        };
        let max = effective_max_stack(&stack, self.official)
            .map_err(|_| ContainerFeatureError::InvalidFact(named.item.to_owned()))?;
        if stack.count == 0 || stack.count > max {
            return Err(ContainerFeatureError::InvalidFact(named.item.to_owned()));
        }
        Ok(stack)
    }

    /// One verified resolved match (or verified absence) for a prototype.
    /// Duplicate facts fail without replacing prior data.
    pub fn insert_recipe(
        &mut self,
        input: &str,
        spec: Option<NamedRecipe<'_>>,
    ) -> Result<(), ContainerFeatureError> {
        let input_id = self.id(input)?;
        let bad = || ContainerFeatureError::InvalidFact(input.to_owned());
        if self.recipes.contains_key(&input_id) {
            return Err(bad());
        }
        let fact = match spec {
            Some(spec) => {
                if spec.cook_ticks == 0 {
                    return Err(bad());
                }
                let recipe = FurnaceRecipe {
                    result: self.stack(spec.result)?,
                    cook_ticks: spec.cook_ticks,
                };
                let completion = match spec.completion {
                    NamedCompletion::Unchanged => Completion::Unchanged,
                    NamedCompletion::ReplaceFuel { fuel, replacement } => {
                        let replacement = self.stack(replacement)?;
                        if replacement.count != 1 {
                            return Err(bad());
                        }
                        Completion::ReplaceFuel {
                            fuel: self.id(fuel)?,
                            replacement,
                        }
                    }
                };
                Some(RecipeFact { recipe, completion })
            }
            None => None,
        };
        self.recipes.insert(input_id, fact);
        Ok(())
    }

    /// Validate the exact prototype provider keys against OfficialData before
    /// accepting owner-resolved duration/speed/remainder. No fallback value.
    pub fn insert_fuel(
        &mut self,
        input: &str,
        spec: Option<NamedFuel<'_>>,
    ) -> Result<(), ContainerFeatureError> {
        let input_id = self.id(input)?;
        let bad = || ContainerFeatureError::InvalidFact(input.to_owned());
        if self.fuels.contains_key(&input_id) {
            return Err(bad());
        }
        let components = self.official.item_components(input_id).ok_or_else(bad)?;
        let fuel_component = components.get("minecraft:cooking_fuel");
        let fuel = match (spec, fuel_component) {
            (Some(spec), Some(component)) => {
                if component.get("burn_time").and_then(|v| v.as_str())
                    != Some(spec.burn_time_provider)
                    || component.get("speed_multiplier").and_then(|v| v.as_str())
                        != Some(spec.speed_multiplier_provider)
                    || spec.burn_ticks == 0
                    || !spec.speed_multiplier.is_finite()
                    || spec.speed_multiplier <= 0.0
                {
                    return Err(bad());
                }
                Some(FurnaceFuel {
                    burn_ticks: spec.burn_ticks,
                    speed_multiplier: spec.speed_multiplier,
                    remainder: spec.remainder.map(|stack| self.stack(stack)).transpose()?,
                })
            }
            (None, None) => None,
            _ => return Err(bad()),
        };
        self.fuels.insert(input_id, fuel);
        Ok(())
    }
}

/// Immutable borrow for pure planner calls. Only ordinary inherited input
/// and fuel prototypes are covered; any component patch affecting context is
/// unsupported and fails closed until a component-aware resolver is supplied.
pub struct OfficialFurnaceRules<'a, 'data> {
    table: &'a FurnaceRecipeTable<'data>,
}

impl<'a, 'data> OfficialFurnaceRules<'a, 'data> {
    pub fn new(table: &'a FurnaceRecipeTable<'data>) -> Self {
        Self { table }
    }

    pub(super) fn official(&self) -> &OfficialData {
        self.table.official
    }

    fn prototype(&self, stack: &ItemStack) -> Result<ItemId, ContainerPlanError> {
        if stack.components != ItemComponents::default()
            || self.official().item_name(stack.item).is_none()
        {
            return Err(ContainerPlanError::UnsupportedFurnaceEffect);
        }
        Ok(stack.item)
    }

    fn recipe(&self, input: &ItemStack) -> Result<Option<&RecipeFact>, ContainerPlanError> {
        let item = self.prototype(input)?;
        self.table
            .recipes
            .get(&item)
            .map(Option::as_ref)
            .ok_or(ContainerPlanError::InvalidFurnaceRule)
    }
}

impl ContainerItemRead for OfficialFurnaceRules<'_, '_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        effective_max_stack(stack, self.official()).ok()
    }
}

impl FurnaceRuleResolver for OfficialFurnaceRules<'_, '_> {
    fn smelting_recipe(
        &self,
        input: &ItemStack,
    ) -> Result<Option<FurnaceRecipe>, ContainerPlanError> {
        Ok(self.recipe(input)?.map(|fact| fact.recipe.clone()))
    }

    fn fuel(&self, stack: &ItemStack) -> Result<Option<FurnaceFuel>, ContainerPlanError> {
        let item = self.prototype(stack)?;
        self.table
            .fuels
            .get(&item)
            .cloned()
            .ok_or(ContainerPlanError::InvalidFurnaceRule)
    }

    fn smelt_fuel_replacement(
        &self,
        input: &ItemStack,
        fuel_slot: Option<&ItemStack>,
    ) -> Result<Option<ItemStack>, ContainerPlanError> {
        let fact = self
            .recipe(input)?
            .ok_or(ContainerPlanError::InvalidFurnaceRule)?;
        match &fact.completion {
            Completion::Unchanged => Ok(None),
            Completion::ReplaceFuel { fuel, replacement } => {
                let Some(stack) = fuel_slot else {
                    return Ok(None);
                };
                let item = self.prototype(stack)?;
                Ok((item == *fuel).then(|| replacement.clone()))
            }
        }
    }
}

pub(super) fn furnace_at<'a>(
    world: &'a WorldState,
    official: &OfficialData,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
) -> Result<BoundContainer<'a>, ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    if FurnaceKind::from_block_name(name).is_none() {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    bind_storage(world, official, lookup, pos, state, FURNACE_CAPACITY)
}

fn kind_at(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<FurnaceKind, ContainerFeatureError> {
    let (_, name) = block_at(world, official, pos)?;
    FurnaceKind::from_block_name(name).ok_or(ContainerFeatureError::UnsupportedContainer(pos))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FurnaceClick {
    pub source: FurnaceClickSlot,
    pub destination: FurnaceClickSlot,
    pub count: u16,
}

pub fn plan_furnace_click<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    player: &InventoryBox,
    click: FurnaceClick,
    rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
    if kind_at(world, rules.official(), pos)? != FurnaceKind::Furnace {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    plan_click(world, pos, lookup, player, click, rules.official(), rules)
}

fn plan_click<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    player: &InventoryBox,
    click: FurnaceClick,
    official: &OfficialData,
    rules: &impl FurnaceRuleResolver,
) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, lookup)?;
    let plan = plan_furnace_slot_click(
        furnace.view(),
        player_view(player),
        click.source,
        click.destination,
        click.count,
        rules,
    )?;
    let (block_fences, slot_preimages) = capture(&plan, &[&furnace], Some(player))?;
    Ok(ContainerProposal {
        plan,
        block_fences,
        slot_preimages,
    })
}

pub fn plan_furnace_update<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    timers: FurnaceTickState,
    rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    if kind_at(world, rules.official(), pos)? != FurnaceKind::Furnace {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    plan_update(world, pos, lookup, timers, rules.official(), rules)
}

fn plan_update<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    timers: FurnaceTickState,
    official: &OfficialData,
    rules: &impl FurnaceRuleResolver,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, lookup)?;
    let plan = plan_furnace_tick(furnace.view(), timers, rules)?;
    let (block_fences, slot_preimages) = capture(&plan.transfer, &[&furnace], None)?;
    Ok(ContainerProposal {
        plan,
        block_fences,
        slot_preimages,
    })
}

/// The synchronous menu owner must first authorize the exact active
/// window/state and retain the furnace BE generation from menu admission.
/// This token carries that expected identity, not evidence of authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FurnaceClickActor {
    pub player: PlayerId,
    pub generation: ConnGen,
    pub block_entity_generation: BlockEntityGen,
}

/// Plan an authorized explicit slot transfer in one ChangeTx. Read both
/// inventories and official rules directly from their owners. The caller
/// must validate its menu preimage and execute synchronously through the
/// genuine flow owner; only a sealed applied receipt permits publication.
/// No cursor change or menu admission is implied. Input identity resets are
/// now atomic typed metadata changes; output extraction still needs XP owner.
pub fn plan_furnace_click_official(
    world: &WorldState,
    official: &OfficialData,
    players: &PlayerStore,
    pos: BlockPos,
    actor: FurnaceClickActor,
    click: FurnaceClick,
) -> Result<PlannedTx, Reject> {
    plan_furnace_action(
        world,
        official,
        players,
        pos,
        actor,
        FurnaceAction::Transfer(click),
    )
}

/// Actual bound ordinary furnace menu. Output extraction remains fail-closed
/// until recipe-use/XP awards have a committed owner (R509); no QuickMove.
pub fn plan_furnace_click_tx(
    world: &WorldState,
    official: &OfficialData,
    players: &PlayerStore,
    pos: BlockPos,
    actor: ChestClickActor,
    click: ChestClick,
) -> Result<PlannedTx, Reject> {
    let hint = || {
        Some(ResyncHint::Batch(vec![
            ResyncHint::PlayerInventory(actor.player),
            ResyncHint::Block(pos),
        ]))
    };
    if actor.primary.0 != pos || actor.secondary.is_some() {
        return Err(Reject::new(
            RejectCode::StalePrecondition,
            "stale furnace menu identity",
            hint(),
        ));
    }
    let ChestClick::Pickup { slot, button } = click else {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "unsupported furnace click",
            hint(),
        ));
    };
    if slot == ChestSlot::Chest(FURNACE_OUTPUT) {
        return Err(Reject::new(
            RejectCode::RuleViolation,
            "furnace output extraction requires recipe-use and XP owner",
            hint(),
        ));
    }
    let actor = FurnaceClickActor {
        player: actor.player,
        generation: actor.generation,
        block_entity_generation: actor.primary.1,
    };
    plan_furnace_action(
        world,
        official,
        players,
        pos,
        actor,
        FurnaceAction::Pickup { slot, button },
    )
}

enum FurnaceAction {
    Transfer(FurnaceClick),
    Pickup { slot: ChestSlot, button: i8 },
}

fn furnace_pickup(
    furnace: &BoundContainer<'_>,
    inventory: &InventoryBox,
    cursor: Option<&ItemStack>,
    slot: ChestSlot,
    button: i8,
    official: &OfficialData,
    rules: &impl FurnaceRuleResolver,
) -> Result<(ContainerProposal<ContainerTransferPlan>, Option<ItemStack>), ContainerFeatureError> {
    if !matches!(button, 0 | 1) {
        return Err(ContainerPlanError::InvalidCount.into());
    }
    let blocks = [furnace];
    let (target, index, before) = menu_slot(&blocks, inventory, slot)?;
    for stack in [before, cursor].into_iter().flatten() {
        valid_menu_stack(stack, official)?;
    }
    let (new_slot, new_cursor) = match (before, cursor) {
        (None, None) => (None, None),
        (Some(stack), None) => {
            let take = if button == 0 {
                stack.count
            } else {
                stack.count.div_ceil(2)
            };
            (
                counted_stack(stack, stack.count - take),
                counted_stack(stack, take),
            )
        }
        (None, Some(stack)) => {
            let put = if button == 0 { stack.count } else { 1 };
            (
                counted_stack(stack, put),
                counted_stack(stack, stack.count - put),
            )
        }
        (Some(slot), Some(carried)) if slot.can_stack_with(carried) => {
            let max = valid_menu_stack(slot, official)?;
            let put = (if button == 0 { carried.count } else { 1 }).min(max - slot.count);
            (
                counted_stack(slot, slot.count + put),
                counted_stack(carried, carried.count - put),
            )
        }
        (Some(slot), Some(carried)) => (Some(carried.clone()), Some(slot.clone())),
    };
    // A pure extraction may leave a remainder of the existing stack; only
    // insertion/merge/swap requires the genuine official placement rule.
    if matches!(target, ContainerTarget::Container(_))
        && let Some(new) = new_slot.as_ref()
        && before.is_none_or(|old| !old.can_stack_with(new) || new.count > old.count)
        && !can_place_furnace_item(index, new, rules)?
    {
        return Err(ContainerPlanError::InvalidPlacement.into());
    }
    let mut plan = menu_plan(&blocks, inventory);
    if before != new_slot.as_ref() {
        plan.writes.push(SlotWrite {
            container_id: target,
            slot_index: index,
            new_stack: new_slot,
        });
    }
    let (block_fences, slot_preimages) = capture(&plan, &blocks, Some(inventory))?;
    Ok((
        ContainerProposal {
            plan,
            block_fences,
            slot_preimages,
        },
        new_cursor,
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "existing exhaustive operation path, split at the next owner change"
)]
fn plan_furnace_action(
    world: &WorldState,
    official: &OfficialData,
    players: &PlayerStore,
    pos: BlockPos,
    actor: FurnaceClickActor,
    action: FurnaceAction,
) -> Result<PlannedTx, Reject> {
    let player = actor.player;
    let resync = ResyncHint::Batch(vec![
        ResyncHint::PlayerInventory(player),
        ResyncHint::Block(pos),
    ]);
    let reject = |code, message| Reject::new(code, message, Some(resync.clone()));
    let record = players
        .get(player)
        .filter(|record| record.conn_gen() == actor.generation)
        .ok_or_else(|| reject(RejectCode::StalePrecondition, "stale furnace click actor"))?;
    if record.mode() == GameMode::Spectator || !within_reach(record.position(), pos, None) {
        return Err(reject(
            RejectCode::PermissionDenied,
            "furnace click actor not permitted",
        ));
    }
    let kind = kind_at(world, official, pos).map_err(|error| {
        Reject::new(
            RejectCode::InvalidInput,
            error.to_string(),
            Some(resync.clone()),
        )
    })?;
    let rules = OfficialDataFurnaceRules::for_kind(official, kind);
    let inventory = record.inventory();
    let cursor = record.cursor_item();
    let plan = match action {
        FurnaceAction::Transfer(click) => plan_click(
            world,
            pos,
            &stored_container_from_world,
            inventory,
            click,
            official,
            &rules,
        )
        .map(|proposal| (proposal, cursor.cloned())),
        FurnaceAction::Pickup { slot, button } => {
            furnace_at(world, official, pos, &stored_container_from_world).and_then(|furnace| {
                furnace_pickup(&furnace, inventory, cursor, slot, button, official, &rules)
            })
        }
    };
    let (proposal, new_cursor) = plan.map_err(|error| {
        Reject::new(
            RejectCode::InvalidInput,
            error.to_string(),
            Some(resync.clone()),
        )
    })?;
    let [fence] = proposal.block_fences.as_slice() else {
        return Err(reject(
            RejectCode::InternalInvariant,
            "furnace proposal has invalid owner fences",
        ));
    };
    if fence.generation != actor.block_entity_generation {
        return Err(reject(
            RejectCode::StalePrecondition,
            "stale furnace block entity",
        ));
    }
    for stack in proposal
        .slot_preimages
        .iter()
        .filter_map(|before| before.stack.as_ref())
        .chain(
            proposal
                .plan
                .writes
                .iter()
                .filter_map(|write| write.new_stack.as_ref()),
        )
        .chain(cursor)
        .chain(new_cursor.as_ref())
    {
        valid_menu_stack(stack, official).map_err(|error| {
            Reject::new(
                RejectCode::InvalidInput,
                error.to_string(),
                Some(resync.clone()),
            )
        })?;
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::PlayerAction);
    tx.resync(resync.clone())
        .require(Precondition::ConnGenIs {
            player,
            expected: actor.generation,
        })
        .require(Precondition::InventoryRevIs {
            player,
            expected: inventory.revision(),
        })
        .require(Precondition::PlayerCursorIs {
            player,
            expected: record.cursor_item().cloned(),
        });
    for write in &proposal.plan.writes {
        if write.container_id != ContainerTarget::Container(pos) {
            continue;
        }
        match write.slot_index {
            FURNACE_INPUT => {
                let before = proposal
                    .slot_preimages
                    .iter()
                    .find(|preimage| {
                        preimage.target == write.container_id && preimage.index == FURNACE_INPUT
                    })
                    .ok_or_else(|| {
                        reject(
                            RejectCode::InternalInvariant,
                            "missing furnace input preimage",
                        )
                    })?;
                reset_furnace_input(
                    &mut tx,
                    world,
                    official,
                    pos,
                    before.stack.as_ref(),
                    write.new_stack.as_ref(),
                )
                .map_err(|error| {
                    Reject::new(
                        RejectCode::RuleViolation,
                        error.to_string(),
                        Some(resync.clone()),
                    )
                })?;
            }
            FURNACE_OUTPUT => {
                return Err(reject(
                    RejectCode::RuleViolation,
                    "furnace output extraction requires recipe-use and XP owner",
                ));
            }
            _ => {}
        }
    }
    append_transfer(
        &mut tx,
        &proposal.block_fences,
        proposal.slot_preimages,
        proposal.plan.writes,
        Some((player, inventory)),
    )
    .map_err(|error| {
        Reject::new(
            RejectCode::InvalidInput,
            error.to_string(),
            Some(resync.clone()),
        )
    })?;
    if cursor != new_cursor.as_ref() {
        tx.push(StateOp::SetPlayerCursor {
            player,
            item: new_cursor,
        })?;
    }
    Ok(tx.build())
}

/// Resolve a family furnace tick against actual world storage and
/// the authoritative recipes/fuels, preserving the supplied owner's timing
/// preimage. Compatibility pure proposal only; the official tick transaction
/// builder below additionally reads and fences the authoritative metadata.
pub fn plan_furnace_tick_official(
    world: &WorldState,
    pos: BlockPos,
    official: &OfficialData,
    timers: FurnaceTickState,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    let kind = kind_at(world, official, pos)?;
    let rules = OfficialDataFurnaceRules::for_kind(official, kind);
    plan_update(
        world,
        pos,
        &stored_container_from_world,
        timers,
        official,
        &rules,
    )
}

// Pinned 26.3 AbstractFurnaceBlockEntity load/saveAdditional: four Int
// counters (missing defaults 0), Float speed default 1, recipe-key->Int map.
const COOK_SPENT: &str = "cooking_time_spent";
const COOK_TOTAL: &str = "cooking_total_time";
const LIT_REMAINING: &str = "lit_time_remaining";
const LIT_TOTAL: &str = "lit_total_time";
const SPEED: &str = "speed_multiplier";
const RECIPES_USED: &str = "RecipesUsed";
const TIMER_FIELDS: [&str; 5] = [COOK_SPENT, COOK_TOTAL, LIT_REMAINING, LIT_TOTAL, SPEED];

fn timer_value(
    nbt: &TypedNbtCompound,
    pos: BlockPos,
    key: &'static str,
) -> Result<u32, ContainerFeatureError> {
    let invalid = || ContainerFeatureError::InvalidField { pos, key };
    match nbt.get(key) {
        None => Ok(0),
        Some(TypedNbtValue::Int(value)) => u32::try_from(*value).map_err(|_| invalid()),
        Some(_) => Err(invalid()),
    }
}

fn read_timers(
    nbt: &TypedNbtCompound,
    pos: BlockPos,
    kind: FurnaceKind,
    official: &OfficialData,
    input: Option<&ItemStack>,
) -> Result<FurnaceTickState, ContainerFeatureError> {
    let speed_multiplier = match nbt.get(SPEED) {
        None => 1.0,
        Some(TypedNbtValue::FloatBits(bits)) => f32::from_bits(*bits),
        Some(_) => return Err(ContainerFeatureError::InvalidField { pos, key: SPEED }),
    };
    if speed_multiplier != 1.0 && !(kind.fast_cooking() && speed_multiplier == 2.0) {
        return Err(ContainerFeatureError::InvalidField { pos, key: SPEED });
    }
    let timers = FurnaceTickDelta {
        cook_progress: timer_value(nbt, pos, COOK_SPENT)?,
        burn_ticks_left: timer_value(nbt, pos, LIT_REMAINING)?,
        fuel_total: timer_value(nbt, pos, LIT_TOTAL)?,
    };
    let cook_total = timer_value(nbt, pos, COOK_TOTAL)?;
    let state = FurnaceTickState {
        timers,
        cook_total,
        speed_multiplier,
    };
    state.validate()?;
    if state.has_legacy_progress_without_total() {
        let recipe = official_recipe(official, kind, input)?;
        state.validate_legacy_progress(recipe.map(|recipe| recipe.cooking_ticks))?;
    }
    Ok(state)
}

/// Actual owner projection for post-commit furnace data packets.
pub fn read_furnace_timers(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<FurnaceTickState, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, &stored_container_from_world)?;
    let be = world
        .block_entity(pos)
        .ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    read_timers(
        &be.nbt,
        pos,
        kind_at(world, official, pos)?,
        official,
        furnace.storage.slots.slot(FURNACE_INPUT),
    )
}

fn official_recipe<'a>(
    official: &'a OfficialData,
    kind: FurnaceKind,
    input: Option<&ItemStack>,
) -> Result<Option<&'a OfficialSmeltingRecipe>, ContainerFeatureError> {
    let Some(input) = input else {
        return Ok(None);
    };
    if input.components != ItemComponents::default() || official.item_name(input.item).is_none() {
        return Err(ContainerPlanError::UnsupportedFurnaceEffect.into());
    }
    Ok(official.cooking_recipe_for(kind, input.item))
}

fn stage_timers(
    tx: &mut PlannedTxBuilder,
    pos: BlockPos,
    nbt: &TypedNbtCompound,
    old: FurnaceTickState,
    next: FurnaceTickState,
) -> Result<(), ContainerFeatureError> {
    for key in TIMER_FIELDS {
        tx.require(Precondition::BlockEntityFieldIs {
            pos,
            key: key.to_owned(),
            expected: nbt.get(key).cloned(),
        });
    }
    for (key, before, after) in [
        (
            COOK_SPENT,
            old.timers.cook_progress,
            next.timers.cook_progress,
        ),
        (COOK_TOTAL, old.cook_total, next.cook_total),
        (
            LIT_REMAINING,
            old.timers.burn_ticks_left,
            next.timers.burn_ticks_left,
        ),
        (LIT_TOTAL, old.timers.fuel_total, next.timers.fuel_total),
    ] {
        if before != after {
            let after = i32::try_from(after)
                .map_err(|_| ContainerFeatureError::InvalidField { pos, key })?;
            tx.push(StateOp::SetBlockEntityField {
                pos,
                key: key.to_owned(),
                value: Some(TypedNbtValue::Int(after)),
            })
            .map_err(ContainerFeatureError::Transaction)?;
        }
    }
    if old.speed_multiplier.to_bits() != next.speed_multiplier.to_bits() {
        tx.push(StateOp::SetBlockEntityField {
            pos,
            key: SPEED.to_owned(),
            value: Some(TypedNbtValue::FloatBits(next.speed_multiplier.to_bits())),
        })
        .map_err(ContainerFeatureError::Transaction)?;
    }
    Ok(())
}

/// Pinned setItem slot0 resets progress and recomputes total only when the
/// new item is empty or not the same nonempty item+components. The actual
/// 26.3 getTotalCookTime(level,be) no-recipe fallback is 200, not load default.
pub(super) fn reset_furnace_input(
    tx: &mut PlannedTxBuilder,
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    before: Option<&ItemStack>,
    after: Option<&ItemStack>,
) -> Result<(), ContainerFeatureError> {
    if before
        .zip(after)
        .is_some_and(|(old, new)| old.can_stack_with(new))
        || before == after
    {
        return Ok(());
    }
    let be = world
        .block_entity(pos)
        .ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    let kind = kind_at(world, official, pos)?;
    let old = read_timers(&be.nbt, pos, kind, official, before)?;
    let cook_total = match official_recipe(official, kind, after)? {
        Some(recipe) => furnace_cook_total(recipe.cooking_ticks, old.speed_multiplier)?,
        None => 200, // pinned getTotalCookTime no-recipe fallback
    };
    let next = FurnaceTickState {
        timers: FurnaceTickDelta {
            cook_progress: 0,
            ..old.timers
        },
        cook_total,
        ..old
    };
    stage_timers(tx, pos, &be.nbt, old, next)
}

fn stage_recipe_use(
    tx: &mut PlannedTxBuilder,
    pos: BlockPos,
    nbt: &TypedNbtCompound,
    official: &OfficialData,
    kind: FurnaceKind,
    recipe: &OfficialSmeltingRecipe,
) -> Result<(), ContainerFeatureError> {
    let invalid = || ContainerFeatureError::InvalidField {
        pos,
        key: RECIPES_USED,
    };
    // Actual <clinit>: Recipe.KEY_CODEC + Codec.INT -> unboundedMap.
    // This retains recipe/XP entitlement; player extraction cannot clear it
    // without the separate authoritative XP/recipe-award owner.
    let mut used = match nbt.get(RECIPES_USED) {
        None => TypedNbtCompound::new(),
        Some(TypedNbtValue::Compound(used)) => used.clone(),
        Some(_) => return Err(invalid()),
    };
    for (key, value) in used.iter() {
        if !matches!(value, TypedNbtValue::Int(count) if *count > 0)
            || !official
                .cooking_recipes(kind)
                .iter()
                .any(|known| known.recipe_id == key)
        {
            return Err(invalid());
        }
    }
    let count = match used.get(&recipe.recipe_id) {
        None => 0,
        Some(TypedNbtValue::Int(count)) => *count,
        _ => return Err(invalid()),
    };
    let count = count.checked_add(1).ok_or_else(invalid)?;
    used.insert(recipe.recipe_id.clone(), TypedNbtValue::Int(count));
    tx.require(Precondition::BlockEntityFieldIs {
        pos,
        key: RECIPES_USED.to_owned(),
        expected: nbt.get(RECIPES_USED).cloned(),
    });
    tx.push(StateOp::SetBlockEntityField {
        pos,
        key: RECIPES_USED.to_owned(),
        value: Some(TypedNbtValue::Compound(used)),
    })
    .map_err(ContainerFeatureError::Transaction)?;
    Ok(())
}

/// One family furnace tick, including real recipe-use and same-gen LIT
/// transition. Unsupported speed/remainder and malformed state fail closed.
pub fn plan_furnace_tick_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, &stored_container_from_world)?;
    let be = world
        .block_entity(pos)
        .ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    let kind = kind_at(world, official, pos)?;
    let input = furnace.storage.slots.slot(FURNACE_INPUT);
    let old = read_timers(&be.nbt, pos, kind, official, input)?;
    let recipe = official_recipe(official, kind, input)?;
    let proposal = plan_furnace_tick_official(world, pos, official, old)?;
    let completed = proposal
        .plan
        .transfer
        .writes
        .iter()
        .any(|write| write.slot_index == FURNACE_OUTPUT);
    let next = proposal.plan.next_state();
    let mut properties = official
        .block_state_properties(furnace.state)
        .ok_or(ContainerFeatureError::InvalidProperties(pos))?
        .clone();
    let was_lit = match properties.get("lit").map(String::as_str) {
        Some("true") => true,
        Some("false") => false,
        _ => return Err(ContainerFeatureError::InvalidProperties(pos)),
    };
    let lit = next.timers.burn_ticks_left > 0;
    let new_state = if lit != was_lit {
        properties.insert("lit".to_owned(), lit.to_string());
        let block = official
            .block_id(furnace.state)
            .ok_or(ContainerFeatureError::UnknownBlock(pos))?;
        official
            .block_state_by_properties(block, &properties)
            .ok_or(ContainerFeatureError::InvalidProperties(pos))?
    } else {
        furnace.state
    };
    if old == next && proposal.plan.transfer.writes.is_empty() && new_state == furnace.state {
        return Ok(None);
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
    // Every furnace slot and timer read is fenced, including untouched slots.
    for slot in 0..FURNACE_CAPACITY {
        if !proposal
            .slot_preimages
            .iter()
            .any(|before| before.index == slot)
        {
            tx.require(Precondition::ContainerSlotIs {
                pos,
                slot,
                expected: furnace.storage.slots.slot(slot).cloned(),
            });
        }
    }
    stage_timers(&mut tx, pos, &be.nbt, old, next)?;
    if completed {
        stage_recipe_use(
            &mut tx,
            pos,
            &be.nbt,
            official,
            kind,
            recipe.ok_or(ContainerPlanError::InvalidFurnaceRule)?,
        )?;
    }
    append_transfer(
        &mut tx,
        &proposal.block_fences,
        proposal.slot_preimages,
        proposal.plan.transfer.writes,
        None,
    )?;
    if new_state != furnace.state {
        tx.push(StateOp::UpdateBlockEntityState {
            pos,
            state: new_state,
        })
        .map_err(ContainerFeatureError::Transaction)?;
    }
    Ok(Some(tx.build()))
}
