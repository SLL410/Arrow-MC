//! Actual hopper property/neighbor routing, separate from pure one-item math.
//! Cooldown and enablement preimages belong to the tick owner.
use super::{
    BoundContainer, ChestSelection, ContainerFeatureError, ContainerProposal, OfficialData,
    OfficialFurnaceRules, StoredContainer, WorldState, bind_storage, block_at, capture, discover_chest,
    furnace::furnace_at,
};
use arrow_game::{
    container::{HOPPER_CAPACITY, HopperEndpoint, HopperFace, HopperTransferPlan,
        plan_hopper_pull as pure_pull, plan_hopper_push as pure_push},
    types::{BlockPos, BlockStateId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopperFacing { Down, North, South, West, East }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HopperOrientation {
    pub facing: HopperFacing,
    pub enabled: bool,
}

impl HopperOrientation {
    pub fn push_target(self, pos: BlockPos) -> Option<BlockPos> {
        let (x, y, z) = match self.facing {
            HopperFacing::Down => (0, -1, 0), HopperFacing::North => (0, 0, -1),
            HopperFacing::South => (0, 0, 1), HopperFacing::West => (-1, 0, 0),
            HopperFacing::East => (1, 0, 0),
        };
        pos.offset(x, y, z)
    }

    pub fn pull_target(pos: BlockPos) -> Option<BlockPos> { pos.offset(0, 1, 0) }

    fn push_face(self) -> HopperFace {
        if self.facing == HopperFacing::Down { HopperFace::Top } else { HopperFace::Side }
    }
}

fn hopper_state(world: &WorldState, official: &OfficialData, pos: BlockPos)
    -> Result<(BlockStateId, HopperOrientation), ContainerFeatureError>
{
    let (state, name) = block_at(world, official, pos)?;
    if name != "minecraft:hopper" { return Err(ContainerFeatureError::UnsupportedContainer(pos)); }
    let bad = || ContainerFeatureError::InvalidProperties(pos);
    let props = official.block_state_properties(state).ok_or_else(bad)?;
    let facing = match props.get("facing").map(String::as_str) {
        Some("down") => HopperFacing::Down, Some("north") => HopperFacing::North,
        Some("south") => HopperFacing::South, Some("west") => HopperFacing::West,
        Some("east") => HopperFacing::East, _ => return Err(bad()),
    };
    let enabled = match props.get("enabled").map(String::as_str) {
        Some("true") => true, Some("false") => false, _ => return Err(bad()),
    };
    Ok((state, HopperOrientation { facing, enabled }))
}

pub fn read_hopper_orientation(world: &WorldState, official: &OfficialData, pos: BlockPos)
    -> Result<HopperOrientation, ContainerFeatureError>
{
    hopper_state(world, official, pos).map(|(_, orientation)| orientation)
}

enum Endpoint<'a> {
    Chest(ChestSelection<'a>),
    Hopper(BoundContainer<'a>),
    Furnace(BoundContainer<'a>, HopperFace),
}

impl Endpoint<'_> {
    fn view(&self) -> Result<HopperEndpoint<'_>, ContainerFeatureError> {
        Ok(match self {
            Self::Chest(chest) => HopperEndpoint::Chest(chest.view()?),
            Self::Hopper(block) => HopperEndpoint::Hopper(block.view()),
            Self::Furnace(block, face) => HopperEndpoint::Furnace { view: block.view(), face: *face },
        })
    }

    fn blocks(&self) -> Vec<&BoundContainer<'_>> {
        match self {
            Self::Chest(chest) => chest.blocks(),
            Self::Hopper(block) | Self::Furnace(block, _) => vec![block],
        }
    }
}

fn endpoint<'a>(
    world: &'a WorldState, official: &OfficialData, pos: BlockPos, face: HopperFace,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
) -> Result<Option<Endpoint<'a>>, ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    let endpoint = match name {
        "minecraft:chest" | "minecraft:trapped_chest" => Endpoint::Chest(discover_chest(world, official, pos, lookup)?),
        "minecraft:hopper" => Endpoint::Hopper(bind_storage(world, official, lookup, pos, state, HOPPER_CAPACITY)?),
        "minecraft:furnace" => Endpoint::Furnace(furnace_at(world, official, pos, lookup)?, face),
        // Known ordinary block has no supported slot endpoint. An unsupported
        // block-entity kind is not guessed to be an empty/absent container.
        _ if !official.block_requires_block_entity(state) => return Ok(None),
        _ => return Err(ContainerFeatureError::UnsupportedContainer(pos)),
    };
    Ok(Some(endpoint))
}

#[derive(Clone, Copy)]
enum Transfer { Push, Pull }

fn plan<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32, rules: &OfficialFurnaceRules<'_, '_>, transfer: Transfer,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    let official = rules.official();
    let (state, orientation) = hopper_state(world, official, pos)?;
    let hopper = bind_storage(world, official, lookup, pos, state, HOPPER_CAPACITY)?;
    let (target, face) = match transfer {
        Transfer::Push => (orientation.push_target(pos), orientation.push_face()),
        Transfer::Pull => (HopperOrientation::pull_target(pos), HopperFace::Bottom),
    };
    let target = target.ok_or(ContainerFeatureError::InvalidProperties(pos))?;
    let Some(other) = endpoint(world, official, target, face, lookup)? else { return Ok(None); };
    let other_view = other.view()?;
    let plan = match transfer {
        Transfer::Push => pure_push(hopper.view(), other_view, orientation.enabled, cooldown_ticks, rules)?,
        Transfer::Pull => pure_pull(hopper.view(), other_view, orientation.enabled, cooldown_ticks, rules)?,
    };
    let mut blocks = vec![&hopper];
    blocks.extend(other.blocks());
    let (block_fences, slot_preimages) = capture(&plan.transfer, &blocks, None)?;
    Ok(Some(ContainerProposal { plan, block_fences, slot_preimages }))
}

/// None means the actual adjacent loaded block has no supported slot endpoint.
/// Errors include unknown/unloaded or unsupported block-entity kinds. The
/// supplied post-decrement cooldown is unchanged by this adapter; only the
/// committed proposal may update it.
pub fn plan_hopper_push<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32, rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    plan(world, pos, lookup, cooldown_ticks, rules, Transfer::Push)
}

pub fn plan_hopper_pull<'a>(
    world: &'a WorldState, pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32, rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    plan(world, pos, lookup, cooldown_ticks, rules, Transfer::Pull)
}
