use super::{
    BoundContainer, ContainerFeatureError, ContainerProposal, OfficialData,
    StoredContainer, WorldState, block_at, bind_storage, capture, effective_max_stack, player_view,
};
use arrow_game::{
    container::{CHEST_CAPACITY, ChestSlot, ChestView, ContainerItemRead, ContainerTransferPlan, plan_chest_shift_click, plan_chest_slot_click},
    item::{InventoryBox, ItemStack},
    types::{BlockPos, BlockStateId},
};

struct OfficialItemRules<'a>(&'a OfficialData);

impl ContainerItemRead for OfficialItemRules<'_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        effective_max_stack(stack, self.0).ok()
    }
}

fn horizontal(value: &str) -> Option<(i32, i32)> {
    match value {
        "north" => Some((0, -1)), "south" => Some((0, 1)),
        "west" => Some((-1, 0)), "east" => Some((1, 0)), _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Half { Single, Left, Right }

struct ChestState<'a> {
    state: BlockStateId,
    name: &'a str,
    half: Half,
    facing: (i32, i32),
}

fn chest_state<'a>(world: &WorldState, official: &'a OfficialData, pos: BlockPos)
    -> Result<ChestState<'a>, ContainerFeatureError>
{
    let (state, name) = block_at(world, official, pos)?;
    if !matches!(name, "minecraft:chest" | "minecraft:trapped_chest") {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    let bad = || ContainerFeatureError::InvalidProperties(pos);
    let properties = official.block_state_properties(state).ok_or_else(bad)?;
    let facing = properties.get("facing").and_then(|facing| horizontal(facing)).ok_or_else(bad)?;
    let half = match properties.get("type").map(String::as_str) {
        Some("single") => Half::Single, Some("left") => Half::Left, Some("right") => Half::Right,
        _ => return Err(bad()),
    };
    Ok(ChestState { state, name, half, facing })
}

/// Pinned MC 26.3 ChestBlock.getConnectedDirection: LEFT rotates clockwise,
/// RIGHT counterclockwise. Both results use the block's actual facing.
fn partner(pos: BlockPos, chest: &ChestState<'_>) -> Option<BlockPos> {
    let (x, z) = chest.facing;
    let (dx, dz) = match chest.half {
        Half::Left => (-z, x), Half::Right => (z, -x), Half::Single => return None,
    };
    pos.offset(dx, 0, dz)
}

/// Snapshot of actual, validated physical halves in canonical menu order.
/// ChestBlock.getBlockType: RIGHT=FIRST, LEFT=SECOND. No self-referential
/// storage; view borrows these already-validated read adapters.
pub struct ChestSelection<'a> {
    primary: BoundContainer<'a>,
    secondary: Option<BoundContainer<'a>>,
}

pub fn discover_chest<'a>(
    world: &'a WorldState,
    official: &OfficialData,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
) -> Result<ChestSelection<'a>, ContainerFeatureError> {
    let chest = chest_state(world, official, pos)?;
    let current = bind_storage(world, official, lookup, pos, chest.state, CHEST_CAPACITY)?;
    let result = if chest.half == Half::Single {
        ChestSelection { primary: current, secondary: None }
    } else {
        let other_pos = partner(pos, &chest).ok_or(ContainerFeatureError::InvalidProperties(pos))?;
        let other = chest_state(world, official, other_pos)?;
        if other.name != chest.name || other.half == Half::Single || other.half == chest.half
            || other.facing != chest.facing || partner(other_pos, &other) != Some(pos)
        {
            return Err(ContainerFeatureError::InvalidProperties(other_pos));
        }
        let adjacent = bind_storage(world, official, lookup, other_pos, other.state, CHEST_CAPACITY)?;
        if chest.half == Half::Right {
            ChestSelection { primary: current, secondary: Some(adjacent) }
        } else {
            ChestSelection { primary: adjacent, secondary: Some(current) }
        }
    };
    result.view()?;
    Ok(result)
}

impl ChestSelection<'_> {
    pub fn view(&self) -> Result<ChestView<'_>, ContainerFeatureError> {
        Ok(match &self.secondary {
            Some(other) => ChestView::double(self.primary.view(), other.view())?,
            None => ChestView::single(self.primary.view())?,
        })
    }

    pub fn primary_pos(&self) -> BlockPos { self.primary.storage.pos }
    pub fn secondary_pos(&self) -> Option<BlockPos> { self.secondary.as_ref().map(|other| other.storage.pos) }

    pub(super) fn blocks(&self) -> Vec<&BoundContainer<'_>> {
        std::iter::once(&self.primary).chain(self.secondary.iter()).collect()
    }

    pub fn plan_shift_click(
        &self, player: &InventoryBox, source: ChestSlot, official: &OfficialData,
    ) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
        let plan = plan_chest_shift_click(&self.view()?, player_view(player), source, &OfficialItemRules(official))?;
        let (block_fences, slot_preimages) = capture(&plan, &self.blocks(), Some(player))?;
        Ok(ContainerProposal { plan, block_fences, slot_preimages })
    }

    pub fn plan_slot_click(
        &self, player: &InventoryBox, source: ChestSlot, destination: ChestSlot, count: u16,
        official: &OfficialData,
    ) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
        let plan = plan_chest_slot_click(&self.view()?, player_view(player), source, destination, count, &OfficialItemRules(official))?;
        let (block_fences, slot_preimages) = capture(&plan, &self.blocks(), Some(player))?;
        Ok(ContainerProposal { plan, block_fences, slot_preimages })
    }
}
