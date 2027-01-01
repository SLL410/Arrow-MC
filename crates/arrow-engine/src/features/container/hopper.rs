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
use crate::state::{entity::EntityStore, player::PlayerStore, world::SpatialId};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, StateOp,
    },
    container::{
        ChestSlot, ContainerPlanError, ContainerTarget, ContainerTransferPlan, FURNACE_INPUT,
        FurnaceKind, FurnaceRuleResolver, HOPPER_CAPACITY, HOPPER_TRANSFER_COOLDOWN_TICKS,
        HopperEndpoint, HopperFace, HopperTransferPlan, SlotWrite, hopper_pickup_contact,
        hopper_pickup_search, plan_hopper_pickup as pure_pickup, plan_hopper_pull as pure_pull,
        plan_hopper_push as pure_push,
    },
    item::{InventoryBox, ItemStack},
    types::{BlockPos, BlockStateId, EntityKey, ItemRead},
};
use arrow_world::{block_props::official_block_physics_26_3, nbt::TypedNbtValue};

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
        "minecraft:chest"
        | "minecraft:trapped_chest"
        | "minecraft:barrel"
        | "minecraft:dispenser"
        | "minecraft:dropper" => Endpoint::Chest(discover_chest(world, official, pos, lookup)?),
        "minecraft:hopper" => Endpoint::Hopper(bind_storage(
            world,
            official,
            lookup,
            pos,
            state,
            HOPPER_CAPACITY,
        )?),
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            Endpoint::Furnace(furnace_at(world, official, pos, lookup)?, face)
        }
        // The pinned exception tag contains beehives (not inventory
        // containers). Permit pickup through these actual known noncontainers.
        "minecraft:beehive" | "minecraft:bee_nest" if face == HopperFace::Bottom => {
            return Ok(None);
        }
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

struct HopperDropEdit {
    key: EntityKey,
    before: ItemStack,
    remainder: Option<ItemStack>,
    above: BlockPos,
    above_state: BlockStateId,
}

impl HopperDropEdit {
    fn append(self, tx: &mut PlannedTxBuilder) -> Result<(), ContainerFeatureError> {
        tx.require(Precondition::BlockStateIs {
            pos: self.above,
            expected: self.above_state,
        })
        .require(Precondition::EntityAlive { entity: self.key })
        .require(Precondition::DropStackIs {
            entity: self.key,
            expected: self.before,
        });
        let op = match self.remainder {
            Some(item) => StateOp::SetDropStack {
                entity: self.key,
                item,
                pickup_delay_ticks: None,
                age_ticks: None,
            },
            None => StateOp::DespawnEntity { entity: self.key },
        };
        tx.push(op).map_err(ContainerFeatureError::Transaction)?;
        Ok(())
    }
}

struct TickTransfer {
    proposal: ContainerProposal<HopperTransferPlan>,
    drop: Option<HopperDropEdit>,
}

// Called only after the real pull lookup establishes no source container.
fn pickup_above(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    hopper: &BoundContainer<'_>,
    entities: &EntityStore,
    rules: &OfficialDataFurnaceRules<'_>,
) -> Result<Option<TickTransfer>, ContainerFeatureError> {
    if entities.is_empty() {
        return Ok(None);
    }
    let above =
        HopperOrientation::pull_target(pos).ok_or(ContainerFeatureError::InvalidProperties(pos))?;
    let (above_state, _) = block_at(world, official, above)?;
    let block = official
        .block_id(above_state)
        .ok_or(ContainerFeatureError::UnknownBlock(above))?;
    // HopperBlockEntity.suckInItems uses the full collision predicate and
    // DOES_NOT_BLOCK_HOPPERS, not heightmap or rendered opacity. Pinned
    // uncached/dynamic collision is unavailable and fails closed.
    if !official.tag_contains("minecraft:does_not_block_hoppers", block) {
        let physics = official_block_physics_26_3(above_state.0)
            .ok_or(ContainerFeatureError::UnknownBlock(above))?;
        if !physics.is_air() {
            if !physics.has_cached_support() {
                return Err(ContainerFeatureError::UnsupportedEffect(above));
            }
            if physics.full_collision_in_empty_context() {
                return Ok(None);
            }
        }
    }
    let (center, radius) = hopper_pickup_search(pos);
    let query = world
        .spatial()
        .query_radius(center, radius)
        .map_err(|error| {
            ContainerFeatureError::Transaction(Reject::new(
                RejectCode::InternalInvariant,
                format!("hopper pickup spatial query: {error:?}"),
                None,
            ))
        })?;
    // Existing spatial query order is deterministic by typed entity key.
    // Java iterates its accessible section/entity list; no distance sorting.
    // The current Arrow spatial owner does not retain Java list insertion order.
    for entry in query.entries {
        let SpatialId::Entity(key) = entry.id else {
            continue;
        };
        let Some(drop) = entities.get(key) else {
            continue;
        };
        if drop.pos != entry.position {
            return Err(ContainerFeatureError::Transaction(Reject::new(
                RejectCode::InternalInvariant,
                "hopper pickup spatial preimage mismatch",
                None,
            )));
        }
        if !hopper_pickup_contact(pos, drop.pos) {
            continue;
        }
        // Vanilla's alive ItemEntity query does not use player pickup delay
        // or pickup-owner affinity. Both remain unchanged on a partial move.
        let Some(plan) = pure_pickup(hopper.view(), &drop.stack, true, 0, rules)? else {
            continue;
        };
        let (block_fences, slot_preimages) = capture(&plan.transfer, &[hopper], None)?;
        return Ok(Some(TickTransfer {
            proposal: ContainerProposal {
                plan: HopperTransferPlan {
                    transfer: plan.transfer,
                    new_cooldown_ticks: HOPPER_TRANSFER_COOLDOWN_TICKS,
                },
                block_fences,
                slot_preimages,
            },
            drop: Some(HopperDropEdit {
                key,
                before: drop.stack.clone(),
                remainder: plan.remainder,
                above,
                above_state,
            }),
        }));
    }
    Ok(None)
}

fn choose_tick_transfer(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    hopper: &BoundContainer<'_>,
    directions: &[Transfer],
    entities: Option<&EntityStore>,
) -> Result<Option<TickTransfer>, ContainerFeatureError> {
    let rules = OfficialDataFurnaceRules::new(official, false);
    for &direction in directions {
        match plan(
            world,
            pos,
            &stored_container_from_world,
            0,
            official,
            &rules,
            direction,
        )? {
            Some(proposal) if !proposal.plan.transfer.writes.is_empty() => {
                return Ok(Some(TickTransfer {
                    proposal,
                    drop: None,
                }));
            }
            // Even an empty/full source container above has priority; only
            // actual absence authorizes the item-entity fallback.
            None if matches!(direction, Transfer::Pull) => {
                if let Some(entities) = entities {
                    return pickup_above(world, official, pos, hopper, entities, &rules);
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn hopper_tick(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    directions: &[Transfer],
    entities: Option<&EntityStore>,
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
    // At most one positive transfer, including a partial entity pickup.
    // Vanilla would keep looking after a partial pickup (addItem returns
    // false); R509 deliberately stops here with the eight-tick cooldown.
    let chosen = if after <= 0 && orientation.enabled {
        choose_tick_transfer(world, official, pos, &hopper, directions, entities)?
    } else {
        None
    };
    if let Some(action) = &chosen {
        if action.proposal.plan.new_cooldown_ticks != HOPPER_TRANSFER_COOLDOWN_TICKS {
            return Err(ContainerPlanError::InvalidTarget.into());
        }
        after = i32::try_from(action.proposal.plan.new_cooldown_ticks)
            .map_err(|_| ContainerFeatureError::InvalidField { pos, key: COOLDOWN })?;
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
    if let Some(TickTransfer { proposal, drop }) = chosen {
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
            if FurnaceKind::from_block_name(name).is_some() && write.slot_index == FURNACE_INPUT {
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
        if let Some(drop) = drop {
            drop.append(&mut tx)?;
        }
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

/// Preferred tick-owner entrypoint: push, container pull, then item entity
/// only when no pull source exists. One transfer with one cooldown transition.
pub fn plan_hopper_tick_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
    entities: &EntityStore,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(
        world,
        official,
        pos,
        &[Transfer::Push, Transfer::Pull],
        Some(entities),
    )
}

/// Mutually exclusive alternative to push or tick. Never call two of
/// these builders for the same hopper and tick.
pub fn plan_hopper_pull_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(world, official, pos, &[Transfer::Pull], None)
}

/// Mutually exclusive alternative to pull or tick. Never call two of
/// these builders for the same hopper and tick.
pub fn plan_hopper_push_tx(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> Result<Option<PlannedTx>, ContainerFeatureError> {
    hopper_tick(world, official, pos, &[Transfer::Push], None)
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
