//! Read-only adapters from actual world/official views to pure D-030 plans.
//! Commit, menu admission, persistence and publication remain owner actions.
#![forbid(unsafe_code)]

mod break_contents;
mod bridge;
mod chest;
mod furnace;
mod hopper;

pub(crate) use break_contents::{
    container_break_disposition, validate_removal_contents, validate_staged_removal_fields,
};
pub use bridge::{OfficialDataFurnaceRules, official_menu_type_id, stored_container_from_world};
pub use chest::{ChestClick, ChestClickActor, ChestSelection, discover_chest, plan_chest_click_tx};
pub use furnace::{
    FurnaceClick, FurnaceClickActor, FurnaceRecipeTable, NamedCompletion, NamedFuel, NamedRecipe,
    NamedStack, OfficialFurnaceRules, plan_furnace_click, plan_furnace_click_official,
    plan_furnace_click_tx, plan_furnace_tick_official, plan_furnace_tick_tx, plan_furnace_update,
    read_furnace_timers,
};
pub use hopper::{
    HopperFacing, HopperOrientation, plan_hopper_click_tx, plan_hopper_pull, plan_hopper_pull_tx,
    plan_hopper_push, plan_hopper_push_tx, plan_hopper_tick_tx, read_hopper_orientation,
};

use crate::{
    features::inventory::effective_max_stack, official::OfficialData, state::world::WorldState,
};
use arrow_game::{
    change::Reject,
    container::{
        ContainerPlanError, ContainerSlots, ContainerTarget, ContainerTransferPlan, ContainerView,
    },
    item::{InventoryBox, ItemStack, SlotBox},
    types::{BlockEntityGen, BlockPos, BlockRead, BlockStateId, ItemRead},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ContainerFeatureError {
    #[error("unavailable block at {0:?}")]
    UnavailableBlock(BlockPos),
    #[error("unknown official block state at {0:?}")]
    UnknownBlock(BlockPos),
    #[error("unsupported container at {0:?}")]
    UnsupportedContainer(BlockPos),
    #[error("invalid container block property or pairing at {0:?}")]
    InvalidProperties(BlockPos),
    #[error("missing or mismatched container storage at {0:?}")]
    InvalidStorage(BlockPos),
    #[error("container proposal does not match the read owner at {0:?}")]
    InvalidOwner(ContainerTarget),
    #[error("unknown official item {0}")]
    UnknownItem(String),
    #[error("invalid or duplicate resolved furnace fact for {0}")]
    InvalidFact(String),
    #[error("invalid typed block entity field {key} at {pos:?}")]
    InvalidField { pos: BlockPos, key: &'static str },
    #[error("unsupported container effect at {0:?}")]
    UnsupportedEffect(BlockPos),
    #[error("transaction rejected: {0:?}")]
    Transaction(Reject),
    #[error(transparent)]
    Plan(#[from] ContainerPlanError),
}

/// Supplied by the immutable storage owner from the *same* WorldState.
/// MC-N3-25A exposes block_entity(pos), kind, r#gen, container_rev() and
/// container(); this adapter does not guess a revision from the SlotBox.
#[derive(Clone, Copy)]
pub struct StoredContainer<'a> {
    pub pos: BlockPos,
    pub kind: &'a str,
    pub generation: BlockEntityGen,
    pub container_rev: u64,
    pub slots: &'a SlotBox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContainerFence {
    pub pos: BlockPos,
    pub state: BlockStateId,
    pub generation: BlockEntityGen,
    pub container_rev: u64,
    pub slot_box_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotPreimage {
    pub target: ContainerTarget,
    pub index: usize,
    pub stack: Option<ItemStack>,
}

/// Uncommitted low-level proposal. The actual actor/menu/timer preimage and
/// all block/slot fences must be checked in one existing transaction.
#[derive(Debug)]
pub struct ContainerProposal<P> {
    pub plan: P,
    pub block_fences: Vec<ContainerFence>,
    pub slot_preimages: Vec<SlotPreimage>,
}

struct BoundContainer<'a> {
    storage: StoredContainer<'a>,
    state: BlockStateId,
}

impl ContainerSlots for BoundContainer<'_> {
    fn capacity(&self) -> usize {
        self.storage.slots.capacity()
    }
    fn revision(&self) -> u64 {
        self.storage.container_rev
    }
    fn slot(&self, index: usize) -> Option<&ItemStack> {
        self.storage.slots.slot(index)
    }
}

impl BoundContainer<'_> {
    fn view(&self) -> ContainerView<'_> {
        ContainerView::new(ContainerTarget::Container(self.storage.pos), self)
    }

    fn fence(&self) -> ContainerFence {
        ContainerFence {
            pos: self.storage.pos,
            state: self.state,
            generation: self.storage.generation,
            container_rev: self.storage.container_rev,
            slot_box_revision: self.storage.slots.revision(),
        }
    }
}

fn block_at<'a>(
    world: &WorldState,
    official: &'a OfficialData,
    pos: BlockPos,
) -> Result<(BlockStateId, &'a str), ContainerFeatureError> {
    let state = world
        .block_state(pos)
        .ok_or(ContainerFeatureError::UnavailableBlock(pos))?;
    let name = official
        .block_id(state)
        .and_then(|id| official.block_name(id))
        .ok_or(ContainerFeatureError::UnknownBlock(pos))?;
    Ok((state, name))
}

fn bind_storage<'a>(
    world: &'a WorldState,
    official: &OfficialData,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    pos: BlockPos,
    state: BlockStateId,
    capacity: usize,
) -> Result<BoundContainer<'a>, ContainerFeatureError> {
    let kind = official
        .block_entity_type_for_state(state)
        .and_then(|id| official.block_entity_type_name(id))
        .ok_or(ContainerFeatureError::UnsupportedContainer(pos))?;
    let storage = lookup(world, pos).ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    if storage.pos != pos || storage.kind != kind || storage.slots.capacity() != capacity {
        return Err(ContainerFeatureError::InvalidStorage(pos));
    }
    Ok(BoundContainer { storage, state })
}

fn resolve_owner<'a>(
    target: ContainerTarget,
    blocks: &[&'a BoundContainer<'_>],
    player: Option<&'a InventoryBox>,
) -> Result<&'a dyn ContainerSlots, ContainerFeatureError> {
    match target {
        ContainerTarget::PlayerMain => player.map(|slots| slots as &dyn ContainerSlots),
        ContainerTarget::Container(pos) => blocks
            .iter()
            .find(|block| block.storage.pos == pos)
            .map(|block| *block as &dyn ContainerSlots),
    }
    .ok_or(ContainerFeatureError::InvalidOwner(target))
}

fn capture(
    transfer: &ContainerTransferPlan,
    blocks: &[&BoundContainer<'_>],
    player: Option<&InventoryBox>,
) -> Result<(Vec<ContainerFence>, Vec<SlotPreimage>), ContainerFeatureError> {
    let mut fences = Vec::new();
    for block in blocks {
        let fence = block.fence();
        let target = ContainerTarget::Container(fence.pos);
        if fences
            .iter()
            .any(|old: &ContainerFence| old.pos == fence.pos)
            || !transfer
                .expected_revisions
                .contains(&(target, fence.container_rev))
        {
            return Err(ContainerFeatureError::InvalidOwner(target));
        }
        let writes = transfer
            .writes
            .iter()
            .filter(|w| w.container_id == target)
            .count() as u64;
        fence
            .slot_box_revision
            .checked_add(writes)
            .ok_or(ContainerPlanError::RevisionExhausted)?;
        fences.push(fence);
    }
    for &(target, rev) in &transfer.expected_revisions {
        if resolve_owner(target, blocks, player)?.revision() != rev {
            return Err(ContainerFeatureError::InvalidOwner(target));
        }
    }
    let mut preimages = Vec::with_capacity(transfer.writes.len());
    for write in &transfer.writes {
        let target = write.container_id;
        let slots = resolve_owner(target, blocks, player)?;
        if write.slot_index >= slots.capacity()
            || !transfer
                .expected_revisions
                .contains(&(target, slots.revision()))
            || preimages
                .iter()
                .any(|old: &SlotPreimage| old.target == target && old.index == write.slot_index)
        {
            return Err(ContainerFeatureError::InvalidOwner(target));
        }
        preimages.push(SlotPreimage {
            target,
            index: write.slot_index,
            stack: slots.slot(write.slot_index).cloned(),
        });
    }
    Ok((fences, preimages))
}

fn player_view(player: &InventoryBox) -> ContainerView<'_> {
    ContainerView::new(ContainerTarget::PlayerMain, player)
}
