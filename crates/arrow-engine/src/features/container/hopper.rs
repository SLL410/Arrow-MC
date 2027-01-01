//! Actual hopper property/neighbor routing, separate from pure one-item math.
//! Cooldown and enablement preimages belong to the tick owner.
use super::{
    BoundContainer, ChestClick, ChestClickActor, ChestSelection, ContainerFeatureError,
    ContainerProposal, OfficialData, OfficialDataFurnaceRules, OfficialFurnaceRules,
    StoredContainer, WorldState, bind_storage, block_at, capture,
    chest::{
        append_transfer, counted_stack, menu_error, menu_plan, menu_slot, plan_storage_click,
        require_container_fence, valid_menu_stack,
    },
    discover_chest,
    furnace::{furnace_at, reset_furnace_input},
    stored_container_from_world,
};
use crate::state::player::PlayerStore;
use arrow_game::{
    change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, StateOp},
    container::{
        ChestSlot, ContainerPlanError, ContainerTarget, ContainerTransferPlan, FURNACE_INPUT,
        FurnaceRuleResolver, HOPPER_CAPACITY, HOPPER_TRANSFER_COOLDOWN_TICKS, HopperEndpoint,
        HopperFace, HopperTransferPlan, SlotWrite, plan_hopper_pull as pure_pull,
        plan_hopper_push as pure_push,
    },
    item::InventoryBox,
    types::{BlockPos, BlockStateId},
};
use arrow_world::nbt::TypedNbtValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopperFacing {
    Down,
    North,
    South,
    West,
    East,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HopperOrientation {
    pub facing: HopperFacing,
    pub enabled: bool,
}

impl HopperOrientation {
    pub fn push_target(self, pos: BlockPos) -> Option<BlockPos> {
        let (x, y, z) = match self.facing {
            HopperFacing::Down => (0, -1, 0),
            HopperFacing::North => (0, 0, -1),
            HopperFacing::South => (0, 0, 1),
            HopperFacing::West => (-1, 0, 0),
            HopperFacing::East => (1, 0, 0),
        };
        pos.offset(x, y, z)
    }

    pub fn pull_target(pos: BlockPos) -> Option<BlockPos> {
        pos.offset(0, 1, 0)
    }

    fn push_face(self) -> HopperFace {
        if self.facing == HopperFacing::Down {
            HopperFace::Top
        } else {
            HopperFace::Side
        }
    }
}

fn hopper_state(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<(BlockStateId, HopperOrientation), ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    if name != "minecraft:hopper" {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    let bad = || ContainerFeatureError::InvalidProperties(pos);
    let props = official.block_state_properties(state).ok_or_else(bad)?;
    let facing = match props.get("facing").map(String::as_str) {
        Some("down") => HopperFacing::Down,
        Some("north") => HopperFacing::North,
        Some("south") => HopperFacing::South,
        Some("west") => HopperFacing::West,
        Some("east") => HopperFacing::East,
        _ => return Err(bad()),
    };
    let enabled = match props.get("enabled").map(String::as_str) {
        Some("true") => true,
        Some("false") => false,
        _ => return Err(bad()),
    };
    Ok((state, HopperOrientation { facing, enabled }))
}

pub fn read_hopper_orientation(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<HopperOrientation, ContainerFeatureError> {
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
            Self::Furnace(block, face) => HopperEndpoint::Furnace {
                view: block.view(),
                face: *face,
            },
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
    world: &'a WorldState,
    official: &OfficialData,
    pos: BlockPos,
    face: HopperFace,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
) -> Result<Option<Endpoint<'a>>, ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    let endpoint = match name {
        "minecraft:chest" | "minecraft:trapped_chest" => {
            Endpoint::Chest(discover_chest(world, official, pos, lookup)?)
        }
        "minecraft:hopper" => Endpoint::Hopper(bind_storage(
            world,
            official,
            lookup,
            pos,
            state,
            HOPPER_CAPACITY,
        )?),
        "minecraft:furnace" => Endpoint::Furnace(furnace_at(world, official, pos, lookup)?, face),
        // Known ordinary block has no supported slot endpoint. An unsupported
        // block-entity kind is not guessed to be an empty/absent container.
        _ if !official.block_requires_block_entity(state) => return Ok(None),
        _ => return Err(ContainerFeatureError::UnsupportedContainer(pos)),
    };
    Ok(Some(endpoint))
}

#[derive(Clone, Copy)]
enum Transfer {
    Push,
    Pull,
}

fn plan<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32,
    official: &OfficialData,
    rules: &impl FurnaceRuleResolver,
    transfer: Transfer,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    let (state, orientation) = hopper_state(world, official, pos)?;
    let hopper = bind_storage(world, official, lookup, pos, state, HOPPER_CAPACITY)?;
    let (target, face) = match transfer {
        Transfer::Push => (orientation.push_target(pos), orientation.push_face()),
        Transfer::Pull => (HopperOrientation::pull_target(pos), HopperFace::Bottom),
    };
    let target = target.ok_or(ContainerFeatureError::InvalidProperties(pos))?;
    let Some(other) = endpoint(world, official, target, face, lookup)? else {
        return Ok(None);
    };
    let other_view = other.view()?;
    let plan = match transfer {
        Transfer::Push => pure_push(
            hopper.view(),
            other_view,
            orientation.enabled,
            cooldown_ticks,
            rules,
        )?,
        Transfer::Pull => pure_pull(
            hopper.view(),
            other_view,
            orientation.enabled,
            cooldown_ticks,
            rules,
        )?,
    };
    let mut blocks = vec![&hopper];
    blocks.extend(other.blocks());
    let (block_fences, slot_preimages) = capture(&plan.transfer, &blocks, None)?;
    Ok(Some(ContainerProposal {
        plan,
        block_fences,
        slot_preimages,
    }))
}

/// None means the actual adjacent loaded block has no supported slot endpoint.
/// Errors include unknown/unloaded or unsupported block-entity kinds. The
/// supplied post-decrement cooldown is unchanged by this adapter; only the
/// committed proposal may update it.
pub fn plan_hopper_push<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32,
    rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    plan(
        world,
        pos,
        lookup,
        cooldown_ticks,
        rules.official(),
        rules,
        Transfer::Push,
    )
}

pub fn plan_hopper_pull<'a>(
    world: &'a WorldState,
    pos: BlockPos,
    lookup: &impl Fn(&'a WorldState, BlockPos) -> Option<StoredContainer<'a>>,
    cooldown_ticks: u32,
    rules: &OfficialFurnaceRules<'_, '_>,
) -> Result<Option<ContainerProposal<HopperTransferPlan>>, ContainerFeatureError> {
    plan(
        world,
        pos,
        lookup,
        cooldown_ticks,
        rules.official(),
        rules,
        Transfer::Pull,
    )
}

const COOLDOWN: &str = "TransferCooldown";

fn hopper_tick(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    directions: &[Transfer],
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    let (state, orientation) = hopper_state(world, official, pos)?;
    let hopper = bind_storage(
        world,
        official,
        &stored_container_from_world,
        pos,
        state,
        HOPPER_CAPACITY,
    )?;
    let be = world
        .block_entity(pos)
        .ok_or(ContainerFeatureError::InvalidStorage(pos))?;
    let raw = be.nbt.get(COOLDOWN);
    let before = match raw {
        None => -1, // pinned HopperBlockEntity.loadAdditional
        Some(TypedNbtValue::Int(value)) => *value,
        Some(_) => return Err(ContainerFeatureError::InvalidField { pos, key: COOLDOWN }),
    };
    let mut after = if before > 0 {
        before - 1
    } else if before < -1 {
        0
    } else {
        before
    };
    let mut chosen = None;
    // R509: one bounded action per hopper tick; reaching zero may transfer
    // now, not one tick later. Try the directions in deterministic order.
    if after <= 0 && orientation.enabled {
        let rules = OfficialDataFurnaceRules::new(official, false);
        for &direction in directions {
            let Some(proposal) = plan(
                world,
                pos,
                &stored_container_from_world,
                0,
                official,
                &rules,
                direction,
            )?
            else {
                continue;
            };
            if !proposal.plan.transfer.writes.is_empty() {
                if proposal.plan.new_cooldown_ticks != HOPPER_TRANSFER_COOLDOWN_TICKS {
                    return Err(ContainerPlanError::InvalidTarget.into());
                }
                after = i32::try_from(proposal.plan.new_cooldown_ticks)
                    .map_err(|_| ContainerFeatureError::InvalidField { pos, key: COOLDOWN })?;
                chosen = Some(proposal);
                break;
            }
        }
    }
    if chosen.is_none() && before == after {
        return Ok(None);
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
    if chosen.is_none() {
        require_container_fence(&mut tx, &hopper.fence());
    }
    tx.require(Precondition::BlockEntityFieldIs {
        pos,
        key: COOLDOWN.to_owned(),
        expected: raw.cloned(),
    });
    if let Some(proposal) = chosen {
        for write in &proposal.plan.transfer.writes {
            let ContainerTarget::Container(target) = write.container_id else {
                return Err(ContainerFeatureError::InvalidOwner(write.container_id));
            };
            if target == pos {
                continue;
            }
            let (_, name) = block_at(world, official, target)?;
            let before = proposal
                .slot_preimages
                .iter()
                .find(|before| {
                    before.target == write.container_id && before.index == write.slot_index
                })
                .ok_or(ContainerFeatureError::InvalidOwner(write.container_id))?;
            // A receiving hopper needs vanilla last-tick order (7/8).
            // Without the owner metadata, never silently assume its cooldown.
            if name == "minecraft:hopper"
                && write.new_stack.as_ref().is_some_and(|new| {
                    before
                        .stack
                        .as_ref()
                        .is_none_or(|old| new.count > old.count)
                })
            {
                return Err(ContainerFeatureError::UnsupportedEffect(target));
            }
            if name == "minecraft:furnace" && write.slot_index == FURNACE_INPUT {
                reset_furnace_input(
                    &mut tx,
                    world,
                    official,
                    target,
                    before.stack.as_ref(),
                    write.new_stack.as_ref(),
                )?;
            }
            // Automated output removal leaves RecipesUsed untouched, unlike
            // player extraction. No recipe/XP entitlement is fabricated/lost.
        }
        append_transfer(
            &mut tx,
            &proposal.block_fences,
            proposal.slot_preimages,
            proposal.plan.transfer.writes,
            None,
        )?;
    }
    if before != after {
        tx.push(StateOp::SetBlockEntityField {
            pos,
            key: COOLDOWN.to_owned(),
            value: Some(TypedNbtValue::Int(after)),
        })
        .map_err(ContainerFeatureError::Transaction)?;
    }
    Ok(Some(tx.build()))
}

/// Preferred tick-owner entrypoint: push first, then pull as fallback,
/// committing at most one transfer with a single cooldown transition.
/// R509 defers composed same-tick push+pull and receiving-hopper timing.
pub fn plan_hopper_tick_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(world, official, pos, &[Transfer::Push, Transfer::Pull])
}

/// Mutually exclusive alternative to push or tick. Never call two of
/// these builders for the same hopper and tick.
pub fn plan_hopper_pull_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(world, official, pos, &[Transfer::Pull])
}

/// Mutually exclusive alternative to pull or tick. Never call two of
/// these builders for the same hopper and tick.
pub fn plan_hopper_push_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(world, official, pos, &[Transfer::Push])
}

/// HopperMenu uses five storage slots followed by 27 player-main slots and
/// nine hotbar slots. As in ChestMenu, push to container in forward order;
/// container->player reverses that player menu range.
fn hopper_menu_transfer(
    hopper: &BoundContainer<'_>,
    inventory: &InventoryBox,
    official: &OfficialData,
    click: ChestClick,
) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
    let blocks = [hopper];
    let mut plan = menu_plan(&blocks, inventory);
    let (source, destinations, requested) = match click {
        ChestClick::QuickMove { source } => {
            let destinations = match source {
                ChestSlot::Player(_) => (0..HOPPER_CAPACITY)
                    .map(ChestSlot::Chest)
                    .collect::<Vec<_>>(),
                ChestSlot::Chest(_) => (0..9)
                    .rev()
                    .chain((9..36).rev())
                    .map(ChestSlot::Player)
                    .collect(),
            };
            (source, destinations, u16::MAX)
        }
        ChestClick::SlotTransfer {
            source,
            destination,
            count,
        } => {
            if count == 0 {
                return Err(ContainerPlanError::InvalidCount.into());
            }
            (source, vec![destination], count)
        }
        ChestClick::Pickup { .. } => return Err(ContainerPlanError::InvalidTarget.into()),
    };
    let (source_target, source_index, source_stack) = menu_slot(&blocks, inventory, source)?;
    if let Some(stack) = source_stack {
        let max = valid_menu_stack(stack, official)?;
        let count = requested.min(stack.count);
        let mut left = count;
        for empty_pass in [false, true] {
            for &destination in &destinations {
                if left == 0 {
                    break;
                }
                let (target, index, old) = menu_slot(&blocks, inventory, destination)?;
                if (target, index) == (source_target, source_index) || old.is_none() != empty_pass {
                    continue;
                }
                let used = match old {
                    Some(old) if old.can_stack_with(stack) => {
                        valid_menu_stack(old, official)?;
                        old.count
                    }
                    Some(_) => continue,
                    None => 0,
                };
                let moved = left.min(max - used);
                if moved != 0 {
                    plan.writes.push(SlotWrite {
                        container_id: target,
                        slot_index: index,
                        new_stack: counted_stack(stack, used + moved),
                    });
                    left -= moved;
                }
            }
        }
        let moved = count - left;
        if moved != 0 {
            plan.writes.push(SlotWrite {
                container_id: source_target,
                slot_index: source_index,
                new_stack: counted_stack(stack, stack.count - moved),
            });
        }
    } else {
        // Validate even an otherwise empty source's explicit destination.
        for destination in destinations {
            menu_slot(&blocks, inventory, destination)?;
        }
    }
    let (block_fences, slot_preimages) = capture(&plan, &blocks, Some(inventory))?;
    Ok(ContainerProposal {
        plan,
        block_fences,
        slot_preimages,
    })
}

/// Authorized five-slot hopper menu; logical ChestSlot::Chest(0..5).
/// No packet predictions or direct mutation; exact menu owner authorization
/// and synchronous FlowRunner execution remain the caller's responsibility.
pub fn plan_hopper_click_tx(
    world: &WorldState,
    official: &OfficialData,
    players: &PlayerStore,
    pos: BlockPos,
    actor: ChestClickActor,
    click: ChestClick,
) -> Result<PlannedTx, Reject> {
    let result = hopper_state(world, official, pos).and_then(|(state, _)| {
        bind_storage(
            world,
            official,
            &stored_container_from_world,
            pos,
            state,
            HOPPER_CAPACITY,
        )
    });
    let hopper = result.map_err(|error| menu_error(actor.player, error))?;
    plan_storage_click(
        official,
        players,
        actor,
        &[&hopper],
        click,
        |inventory, action| hopper_menu_transfer(&hopper, inventory, official, action),
    )
}
