//! Bind a pure content scatter to the actual block entity and its partner.
use super::{
    ContainerFeatureError, ContainerFence, OfficialData, WorldState, bind_storage, capture,
    chest::{append_transfer, require_container_fence},
    discover_chest, stored_container_from_world,
};
use crate::{
    features::inventory::{effective_max_stack, game_to_wire_stack},
    state::world::BlockEntityData,
};
use arrow_game::{
    change::{
        MutationCause, PlannedTxBuilder, Precondition, PreparedTx, Reject, RejectCode, StateOp,
    },
    container::{ContainerItemRead, FurnaceKind, plan_container_break_contents},
    item::ItemStack,
    types::{BlockPos, BlockRead, BlockStateId, DeterministicRng, ItemRead},
};
use arrow_world::nbt::TypedNbtValue;
use std::collections::BTreeSet;

struct ItemRules<'a>(&'a OfficialData);
impl ContainerItemRead for ItemRules<'_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        // Do not turn retained but unprojectable component payloads into
        // unobservable/lossy drops. The same actual outbound codec guards it.
        game_to_wire_stack(Some(stack), self.0).ok()?;
        effective_max_stack(stack, self.0).ok()
    }
}

pub(crate) struct ContainerBreakDisposition {
    pub(crate) operations: Vec<StateOp>,
    pub(crate) preconditions: Vec<Precondition>,
}

const UNSUPPORTED_FIELDS: [&str; 9] = [
    "Items",
    "Lock",
    "lock",
    "LootTable",
    "loot_table",
    "LootTableSeed",
    "loot_table_seed",
    "CustomName",
    "custom_name",
];

fn valid_recipes_used(
    used: Option<&TypedNbtValue>,
    official: &OfficialData,
    kind: FurnaceKind,
) -> bool {
    match used {
        None => true,
        Some(TypedNbtValue::Compound(used)) => used.iter().all(|(key, value)| {
            matches!(value, TypedNbtValue::Int(count) if *count > 0)
                && official
                    .cooking_recipes(kind)
                    .iter()
                    .any(|recipe| recipe.recipe_id == key)
        }),
        _ => false,
    }
}

fn validate_removal_fields(
    be: &BlockEntityData,
    official: &OfficialData,
    pos: BlockPos,
    furnace: Option<FurnaceKind>,
) -> Result<(), ContainerFeatureError> {
    // Ordinary container admission rejects these fields; no fabricated loot
    // roll/name conversion or duplicate Items owner.
    for key in UNSUPPORTED_FIELDS {
        if be.nbt.get(key).is_some() {
            return Err(ContainerFeatureError::InvalidField { pos, key });
        }
    }
    if let Some(kind) = furnace
        && !valid_recipes_used(be.nbt.get("RecipesUsed"), official, kind)
    {
        return Err(ContainerFeatureError::InvalidField {
            pos,
            key: "RecipesUsed",
        });
    }
    Ok(())
}

pub(crate) fn validate_staged_removal_fields(
    be: &BlockEntityData,
    official: &OfficialData,
    state: BlockStateId,
    pos: BlockPos,
) -> Result<(), ContainerFeatureError> {
    let name = official
        .block_id(state)
        .and_then(|id| official.block_name(id));
    if matches!(
        name,
        Some(
            "minecraft:chest"
                | "minecraft:trapped_chest"
                | "minecraft:barrel"
                | "minecraft:dispenser"
                | "minecraft:dropper"
                | "minecraft:furnace"
                | "minecraft:blast_furnace"
                | "minecraft:smoker"
                | "minecraft:hopper"
        )
    ) {
        validate_removal_fields(
            be,
            official,
            pos,
            name.and_then(FurnaceKind::from_block_name),
        )?;
    }
    Ok(())
}

fn fence_removal_fields(
    tx: &mut PlannedTxBuilder,
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    furnace: Option<FurnaceKind>,
) -> Result<(), ContainerFeatureError> {
    let be = world
        .block_entity(pos)
        .ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    validate_removal_fields(be, official, pos, furnace)?;
    for key in UNSUPPORTED_FIELDS {
        tx.require(Precondition::BlockEntityFieldIs {
            pos,
            key: key.to_owned(),
            expected: None,
        });
    }
    if furnace.is_some() {
        // R566 / MC-N4-FURNACE-BREAK-XP: N3 has no XP/recipe award
        // owner. The valid entitlement ends with the removed block; N4
        // must implement its actual award. Malformed entitlement is rejected.
        let used = be.nbt.get("RecipesUsed");
        tx.require(Precondition::BlockEntityFieldIs {
            pos,
            key: "RecipesUsed".to_owned(),
            expected: used.cloned(),
        });
    }
    Ok(())
}

fn partner_single(
    world: &WorldState,
    official: &OfficialData,
    target: BlockPos,
) -> Result<Option<(ContainerFence, BlockStateId)>, ContainerFeatureError> {
    let chest = discover_chest(world, official, target, &stored_container_from_world)?;
    let Some(other) = chest
        .blocks()
        .into_iter()
        .find(|block| block.storage.pos != target)
    else {
        return Ok(None);
    };
    let fence = other.fence();
    let invalid = || ContainerFeatureError::InvalidProperties(fence.pos);
    let block = official.block_id(fence.state).ok_or_else(invalid)?;
    let mut properties = official
        .block_state_properties(fence.state)
        .ok_or_else(invalid)?
        .clone();
    properties.insert("type".to_owned(), "single".to_owned());
    let single = official
        .block_state_by_properties(block, &properties)
        .ok_or_else(invalid)?;
    Ok(Some((fence, single)))
}

/// Return required low-level operations for the existing mining plan's one
/// SetBlock AIR. Original mining costs, optional block loot and event metadata
/// remain in that plan; this never runs a second transaction.
pub(crate) fn container_break_disposition(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    state: BlockStateId,
    mut rng: DeterministicRng,
) -> Result<Option<ContainerBreakDisposition>, ContainerFeatureError> {
    let name = official
        .block_id(state)
        .and_then(|id| official.block_name(id))
        .ok_or(ContainerFeatureError::UnknownBlock(pos))?;
    let furnace = FurnaceKind::from_block_name(name);
    let (capacity, chest) = match name {
        "minecraft:chest" | "minecraft:trapped_chest" => (27, true),
        "minecraft:barrel" => (27, false),
        "minecraft:dispenser" | "minecraft:dropper" => (9, false),
        "minecraft:hopper" => (5, false),
        _ if furnace.is_some() => (3, false),
        _ => return Ok(None),
    };
    if world.block_state(pos) != Some(state) {
        return Err(ContainerFeatureError::InvalidProperties(pos));
    }
    // N3 does not own the surviving fluid disposition of a waterlogged block.
    if official
        .block_state_properties(state)
        .and_then(|p| p.get("waterlogged"))
        .is_some_and(|value| value == "true")
    {
        return Err(ContainerFeatureError::UnsupportedEffect(pos));
    }

    let block = bind_storage(
        world,
        official,
        &stored_container_from_world,
        pos,
        state,
        capacity,
    )?;
    let mut tx = PlannedTxBuilder::new(MutationCause::PlayerAction);
    fence_removal_fields(&mut tx, world, official, pos, furnace)?;
    let contents = plan_container_break_contents(block.view(), &ItemRules(official), &mut rng)?;
    let (fences, preimages) = capture(&contents.transfer, &[&block], None)?;
    append_transfer(&mut tx, &fences, preimages, contents.transfer.writes, None)?;
    tx.push(StateOp::RemoveBlockEntity {
        pos,
        new_state: BlockStateId::AIR,
    })
    .map_err(ContainerFeatureError::Transaction)?;
    if chest && let Some((fence, state)) = partner_single(world, official, pos)? {
        require_container_fence(&mut tx, &fence);
        tx.push(StateOp::UpdateBlockEntityState {
            pos: fence.pos,
            state,
        })
        .map_err(ContainerFeatureError::Transaction)?;
    }
    for drop in contents.drops {
        tx.push(StateOp::SpawnItemDrop {
            position: drop.position,
            velocity: drop.velocity,
            item: drop.item,
            pickup_delay_ticks: 0,
            pickup_owner: None,
        })
        .map_err(ContainerFeatureError::Transaction)?;
    }
    let plan = tx.build();
    Ok(Some(ContainerBreakDisposition {
        operations: plan.operations().to_vec(),
        preconditions: plan.preconditions().to_vec(),
    }))
}

fn disposition_reject(message: &'static str) -> Reject {
    Reject::new(RejectCode::BackendRejected, message, None)
}

/// A removal may only clear actual initial slots with exact preimages.
/// Count the approved transaction's actual item/component postimages once
/// at this block; a spawn at another removal position cannot discharge it.
/// This is low-level owner conservation, not a feature scatter/loot rule.
pub(crate) fn validate_removal_contents(
    world: &WorldState,
    tx: &PreparedTx,
    pos: BlockPos,
) -> Result<(), Reject> {
    let Some(slots) = world.block_entity(pos).and_then(BlockEntityData::container) else {
        return Ok(());
    };
    let mut cleared = BTreeSet::new();
    for op in tx.operations() {
        if matches!(op, StateOp::SetBlockEntityField { pos: target, .. } if *target == pos) {
            return Err(disposition_reject(
                "removed container field cannot be changed before disposition",
            ));
        }
        let StateOp::SetContainerSlot {
            pos: target,
            slot,
            item,
        } = op
        else {
            continue;
        };
        if *target != pos {
            continue;
        }
        let Some(initial) = slots.slot(*slot) else {
            return Err(disposition_reject(
                "removal slot write has no occupied preimage",
            ));
        };
        if item.is_some()
            || !cleared.insert(*slot)
            || !tx.preconditions().iter().any(|condition| {
                matches!(condition,
                Precondition::ContainerSlotIs { pos: target, slot: index, expected: Some(before) }
                if *target == pos && *index == *slot && before == initial)
            })
        {
            return Err(disposition_reject(
                "removal requires exactly one preimage-fenced clear per slot",
            ));
        }
    }
    if cleared.len() != slots.iter().count() {
        return Err(disposition_reject(
            "removal omits an occupied container slot",
        ));
    }
    // Count identity deliberately ignores stackability: damaged items with
    // identical components are still the same required conservation value.
    // SlotBox has at most 256 u16 counts, fitting in u32.
    let mut required: Vec<(&arrow_game::item::ItemStack, u32)> = Vec::new();
    for (_, stack) in slots.iter() {
        if let Some((_, count)) = required
            .iter_mut()
            .find(|(key, _)| key.item == stack.item && key.components == stack.components)
        {
            *count += u32::from(stack.count);
        } else {
            required.push((stack, u32::from(stack.count)));
        }
    }
    if required.is_empty() {
        return Ok(());
    }
    for (index, op) in tx.operations().iter().enumerate() {
        let StateOp::SpawnItemDrop { position, item, .. } = op else {
            continue;
        };
        if tx.is_overridable_drop(index)
            || position.x.floor() != f64::from(pos.x)
            || position.y.floor() != f64::from(pos.y)
            || position.z.floor() != f64::from(pos.z)
        {
            continue;
        }
        let (_, count) = required
            .iter_mut()
            .find(|(key, _)| key.item == item.item && key.components == item.components)
            .ok_or_else(|| disposition_reject("unaccounted required drop at container removal"))?;
        *count = count.checked_sub(u32::from(item.count)).ok_or_else(|| {
            disposition_reject("required drop exceeds initial container contents")
        })?;
    }
    if required.iter().any(|(_, count)| *count != 0) {
        return Err(disposition_reject(
            "removal omits initial container drop contents",
        ));
    }
    Ok(())
}
