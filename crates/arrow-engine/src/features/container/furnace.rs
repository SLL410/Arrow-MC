//! Pure furnace planning against startup-verified official data.
//! Retain the manually supplied table adapter for compatibility, but the
//! official entrypoints use the authoritative immutable resolver directly.
use super::{
    BoundContainer, ContainerFeatureError, ContainerProposal, OfficialData, StoredContainer,
    OfficialDataFurnaceRules, WorldState, bind_storage, block_at, capture,
    effective_max_stack, player_view, stored_container_from_world,
};
use crate::{
    features::inventory::menu::within_reach,
    state::player::PlayerStore,
};
use arrow_game::{
    change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint, StateOp},
    container::{
        ContainerItemRead, ContainerPlanError, ContainerTarget, ContainerTransferPlan, FURNACE_CAPACITY, FURNACE_INPUT, FURNACE_OUTPUT, FurnaceClickSlot,
        FurnaceFuel, FurnaceRecipe, FurnaceRuleResolver, FurnaceTickPlan, FurnaceTickState,
        plan_furnace_slot_click, plan_furnace_tick,
    },
    item::{InventoryBox, InventoryRead, ItemComponents, ItemStack, SlotIndex},
    types::{BlockEntityGen, BlockPos, ConnGen, GameMode, ItemId, PlayerId},
};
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
    ReplaceFuel { fuel: &'a str, replacement: NamedStack<'a> },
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
    ReplaceFuel { fuel: ItemId, replacement: ItemStack },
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
        Self { official, recipes: BTreeMap::new(), fuels: BTreeMap::new() }
    }

    fn id(&self, name: &str) -> Result<ItemId, ContainerFeatureError> {
        self.official.item_by_name(name).ok_or_else(|| ContainerFeatureError::UnknownItem(name.to_owned()))
    }

    fn stack(&self, named: NamedStack<'_>) -> Result<ItemStack, ContainerFeatureError> {
        let item = self.id(named.item)?;
        let stack = ItemStack { item, count: named.count, components: named.components };
        let max = effective_max_stack(&stack, self.official).map_err(|_| ContainerFeatureError::InvalidFact(named.item.to_owned()))?;
        if stack.count == 0 || stack.count > max { return Err(ContainerFeatureError::InvalidFact(named.item.to_owned())); }
        Ok(stack)
    }

    /// One verified resolved match (or verified absence) for a prototype.
    /// Duplicate facts fail without replacing prior data.
    pub fn insert_recipe(&mut self, input: &str, spec: Option<NamedRecipe<'_>>) -> Result<(), ContainerFeatureError> {
        let input_id = self.id(input)?;
        let bad = || ContainerFeatureError::InvalidFact(input.to_owned());
        if self.recipes.contains_key(&input_id) { return Err(bad()); }
        let fact = match spec {
            Some(spec) => {
                if spec.cook_ticks == 0 { return Err(bad()); }
                let recipe = FurnaceRecipe { result: self.stack(spec.result)?, cook_ticks: spec.cook_ticks };
                let completion = match spec.completion {
                    NamedCompletion::Unchanged => Completion::Unchanged,
                    NamedCompletion::ReplaceFuel { fuel, replacement } => {
                        let replacement = self.stack(replacement)?;
                        if replacement.count != 1 { return Err(bad()); }
                        Completion::ReplaceFuel { fuel: self.id(fuel)?, replacement }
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
    pub fn insert_fuel(&mut self, input: &str, spec: Option<NamedFuel<'_>>) -> Result<(), ContainerFeatureError> {
        let input_id = self.id(input)?;
        let bad = || ContainerFeatureError::InvalidFact(input.to_owned());
        if self.fuels.contains_key(&input_id) { return Err(bad()); }
        let components = self.official.item_components(input_id).ok_or_else(bad)?;
        let fuel_component = components.get("minecraft:cooking_fuel");
        let fuel = match (spec, fuel_component) {
            (Some(spec), Some(component)) => {
                if component.get("burn_time").and_then(|v| v.as_str()) != Some(spec.burn_time_provider)
                    || component.get("speed_multiplier").and_then(|v| v.as_str()) != Some(spec.speed_multiplier_provider)
                    || spec.burn_ticks == 0 || !spec.speed_multiplier.is_finite() || spec.speed_multiplier <= 0.0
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
    pub fn new(table: &'a FurnaceRecipeTable<'data>) -> Self { Self { table } }

    pub(super) fn official(&self) -> &OfficialData { self.table.official }

    fn prototype(&self, stack: &ItemStack) -> Result<ItemId, ContainerPlanError> {
        if stack.components != ItemComponents::default() || self.official().item_name(stack.item).is_none() {
            return Err(ContainerPlanError::UnsupportedFurnaceEffect);
        }
        Ok(stack.item)
    }

    fn recipe(&self, input: &ItemStack) -> Result<Option<&RecipeFact>, ContainerPlanError> {
        let item = self.prototype(input)?;
        self.table.recipes.get(&item).map(Option::as_ref).ok_or(ContainerPlanError::InvalidFurnaceRule)
    }
}

impl ContainerItemRead for OfficialFurnaceRules<'_, '_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> { effective_max_stack(stack, self.official()).ok() }
}

impl FurnaceRuleResolver for OfficialFurnaceRules<'_, '_> {
    fn smelting_recipe(&self, input: &ItemStack) -> Result<Option<FurnaceRecipe>, ContainerPlanError> {
        Ok(self.recipe(input)?.map(|fact| fact.recipe.clone()))
    }

    fn fuel(&self, stack: &ItemStack) -> Result<Option<FurnaceFuel>, ContainerPlanError> {
        let item = self.prototype(stack)?;
        self.table.fuels.get(&item).cloned().ok_or(ContainerPlanError::InvalidFurnaceRule)
    }

    fn smelt_fuel_replacement(
        &self, input: &ItemStack, fuel_slot: Option<&ItemStack>,
    ) -> Result<Option<ItemStack>, ContainerPlanError> {
        let fact = self.recipe(input)?.ok_or(ContainerPlanError::InvalidFurnaceRule)?;
        match &fact.completion {
            Completion::Unchanged => Ok(None),
            Completion::ReplaceFuel { fuel, replacement } => {
                let Some(stack) = fuel_slot else { return Ok(None); };
                let item = self.prototype(stack)?;
                Ok((item == *fuel).then(|| replacement.clone()))
            }
        }
    }
}

pub(super) fn furnace_at<'a>(
    world: &'a WorldState, official: &OfficialData, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
) -> Result<BoundContainer<'a>, ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    // These rules are specifically ordinary smelting, not blasting/smoking.
    if name != "minecraft:furnace" { return Err(ContainerFeatureError::UnsupportedContainer(pos)); }
    bind_storage(world, official, lookup, pos, state, FURNACE_CAPACITY)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FurnaceClick {
    pub source: FurnaceClickSlot,
    pub destination: FurnaceClickSlot,
    pub count: u16,
}

pub fn plan_furnace_click<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    player: &InventoryBox, click: FurnaceClick, rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
    plan_click(world, pos, lookup, player, click, rules.official(), rules)
}

fn plan_click<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    player: &InventoryBox, click: FurnaceClick, official: &OfficialData,
    rules: &impl FurnaceRuleResolver,
) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, lookup)?;
    let plan = plan_furnace_slot_click(furnace.view(), player_view(player), click.source, click.destination, click.count, rules)?;
    let (block_fences, slot_preimages) = capture(&plan, &[&furnace], Some(player))?;
    Ok(ContainerProposal { plan, block_fences, slot_preimages })
}

pub fn plan_furnace_update<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    timers: FurnaceTickState, rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    plan_update(world, pos, lookup, timers, rules.official(), rules)
}

fn plan_update<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    timers: FurnaceTickState, official: &OfficialData, rules: &impl FurnaceRuleResolver,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    let furnace = furnace_at(world, official, pos, lookup)?;
    let plan = plan_furnace_tick(furnace.view(), timers, rules)?;
    let (block_fences, slot_preimages) = capture(&plan.transfer, &[&furnace], None)?;
    Ok(ContainerProposal { plan, block_fences, slot_preimages })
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
/// No cursor or menu admission is implied. Until the timer/recipe-use/XP
/// owners are wired, reject transfers that need those atomic side effects.
pub fn plan_furnace_click_official(
    world: &WorldState, official: &OfficialData, players: &PlayerStore,
    pos: BlockPos, actor: FurnaceClickActor, click: FurnaceClick,
) -> Result<PlannedTx, Reject> {
    let player = actor.player;
    let resync = ResyncHint::Batch(vec![ResyncHint::PlayerInventory(player), ResyncHint::Block(pos)]);
    let reject = |code, message| Reject::new(code, message, Some(resync.clone()));
    let record = players.get(player).filter(|record| record.conn_gen() == actor.generation)
        .ok_or_else(|| reject(RejectCode::StalePrecondition, "stale furnace click actor"))?;
    if record.mode() == GameMode::Spectator || !within_reach(record.position(), pos, None) {
        return Err(reject(RejectCode::PermissionDenied, "furnace click actor not permitted"));
    }
    // furnace_at admits only minecraft:furnace. The verified startup
    // fast_cooking predicate matches exclusively blast_furnace and smoker.
    let rules = OfficialDataFurnaceRules::new(official, false);
    let inventory = record.inventory();
    let proposal = plan_click(world, pos, &stored_container_from_world, inventory, click, official, &rules)
        .map_err(|error| Reject::new(RejectCode::InvalidInput, error.to_string(), Some(resync.clone())))?;
    let [fence] = proposal.block_fences.as_slice() else {
        return Err(reject(RejectCode::InternalInvariant, "furnace proposal has invalid owner fences"));
    };
    if fence.generation != actor.block_entity_generation {
        return Err(reject(RejectCode::StalePrecondition, "stale furnace block entity"));
    }
    for write in &proposal.plan.writes {
        if write.container_id != ContainerTarget::Container(pos) { continue; }
        match write.slot_index {
            FURNACE_INPUT => {
                // Pinned 26.3 setItem: slot 0 identity/emptiness changes
                // reset cookingTimer and recompute cookingTotalTime. The
                // existing field operation has no exact timer CAS.
                let before = proposal.slot_preimages.iter()
                    .find(|preimage| preimage.target == write.container_id && preimage.index == FURNACE_INPUT)
                    .ok_or_else(|| reject(RejectCode::InternalInvariant, "missing furnace input preimage"))?;
                if !before.stack.as_ref().zip(write.new_stack.as_ref())
                    .is_some_and(|(old, new)| old.can_stack_with(new))
                {
                    return Err(reject(RejectCode::RuleViolation, "furnace input change requires atomic timer reset"));
                }
            }
            FURNACE_OUTPUT => {
                // Player output extraction must award recipe-use/XP before
                // clearing RecipesUsed. The current ChangeTx lacks this owner.
                return Err(reject(RejectCode::RuleViolation, "furnace output extraction requires recipe-use and XP owner"));
            }
            _ => {}
        }
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::PlayerAction);
    tx.resync(resync.clone())
        .require(Precondition::ConnGenIs { player, expected: actor.generation })
        .require(Precondition::InventoryRevIs { player, expected: inventory.revision() })
        .require(Precondition::BlockStateIs { pos, expected: fence.state })
        .require(Precondition::BlockEntityGenIs { pos, expected: fence.generation })
        .require(Precondition::ContainerRevIs { pos, expected: fence.container_rev });
    // InventoryRevIs fences all actual player slots captured by this plan;
    // ContainerSlotIs additionally checks each touched furnace slot exactly.
    for preimage in proposal.slot_preimages {
        match preimage.target {
            ContainerTarget::Container(target) if target == pos => {
                tx.require(Precondition::ContainerSlotIs { pos, slot: preimage.index, expected: preimage.stack });
            }
            ContainerTarget::PlayerMain => {
                let slot = u8::try_from(preimage.index).ok().filter(|&index| index < 36).map(SlotIndex)
                    .ok_or_else(|| reject(RejectCode::InternalInvariant, "invalid furnace player-slot preimage"))?;
                if inventory.slot(slot) != preimage.stack.as_ref() {
                    return Err(reject(RejectCode::InternalInvariant, "mismatched furnace player-slot preimage"));
                }
            }
            _ => return Err(reject(RejectCode::InternalInvariant, "invalid furnace slot owner")),
        }
    }
    for write in proposal.plan.writes {
        let op = match write.container_id {
            ContainerTarget::Container(target) if target == pos => StateOp::SetContainerSlot {
                pos, slot: write.slot_index, item: write.new_stack,
            },
            ContainerTarget::PlayerMain => {
                let slot = u8::try_from(write.slot_index).ok().filter(|&index| index < 36).map(SlotIndex)
                    .ok_or_else(|| reject(RejectCode::InternalInvariant, "invalid furnace player slot"))?;
                StateOp::SetPlayerSlot { player, slot, item: write.new_stack }
            }
            _ => return Err(reject(RejectCode::InternalInvariant, "invalid furnace write owner")),
        };
        tx.push(op)?;
    }
    Ok(tx.build())
}

/// Resolve an ordinary-speed furnace tick against actual world storage and
/// the authoritative recipes/fuels, preserving the supplied owner's timing
/// preimage. This is a pure proposal, NOT permission to write its timers:
/// the current ChangeTx needs exact timer metadata fencing and a same-BE
/// LIT state transition before the tick can be committed safely.
pub fn plan_furnace_tick_official(
    world: &WorldState, pos: BlockPos, official: &OfficialData,
    timers: FurnaceTickState,
) -> Result<ContainerProposal<FurnaceTickPlan>, ContainerFeatureError> {
    // furnace_at admits only minecraft:furnace. The verified startup
    // fast_cooking predicate matches exclusively blast_furnace and smoker.
    let rules = OfficialDataFurnaceRules::new(official, false);
    plan_update(world, pos, &stored_container_from_world, timers, official, &rules)
}
