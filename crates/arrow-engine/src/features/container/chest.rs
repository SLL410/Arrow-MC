use super::{
    BoundContainer, ContainerFeatureError, ContainerFence, ContainerProposal, OfficialData,
    SlotPreimage, StoredContainer, WorldState, bind_storage, block_at, capture,
    effective_max_stack, player_view, stored_container_from_world,
};
use crate::{
    features::inventory::{game_to_wire_stack, menu::within_reach},
    state::player::{PlayerRecord, PlayerStore},
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
        StateOp,
    },
    container::{
        CHEST_CAPACITY, ChestSlot, ChestView, ContainerItemRead, ContainerPlanError,
        ContainerSlots, ContainerTarget, ContainerTransferPlan, SlotWrite, plan_chest_shift_click,
        plan_chest_slot_click,
    },
    item::{InventoryBox, InventoryRead, ItemStack, SlotIndex},
    types::{BlockEntityGen, BlockPos, BlockStateId, ConnGen, GameMode, PlayerId},
};

struct OfficialItemRules<'a>(&'a OfficialData);

impl ContainerItemRead for OfficialItemRules<'_> {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        effective_max_stack(stack, self.0).ok()
    }
}

fn horizontal(value: &str) -> Option<(i32, i32)> {
    match value {
        "north" => Some((0, -1)),
        "south" => Some((0, 1)),
        "west" => Some((-1, 0)),
        "east" => Some((1, 0)),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Half {
    Single,
    Left,
    Right,
}

struct ChestState<'a> {
    state: BlockStateId,
    name: &'a str,
    half: Half,
    facing: (i32, i32),
}

fn chest_state<'a>(
    world: &WorldState,
    official: &'a OfficialData,
    pos: BlockPos,
) -> Result<ChestState<'a>, ContainerFeatureError> {
    let (state, name) = block_at(world, official, pos)?;
    if !matches!(name, "minecraft:chest" | "minecraft:trapped_chest") {
        return Err(ContainerFeatureError::UnsupportedContainer(pos));
    }
    let bad = || ContainerFeatureError::InvalidProperties(pos);
    let properties = official.block_state_properties(state).ok_or_else(bad)?;
    let facing = properties
        .get("facing")
        .and_then(|facing| horizontal(facing))
        .ok_or_else(bad)?;
    let half = match properties.get("type").map(String::as_str) {
        Some("single") => Half::Single,
        Some("left") => Half::Left,
        Some("right") => Half::Right,
        _ => return Err(bad()),
    };
    Ok(ChestState {
        state,
        name,
        half,
        facing,
    })
}

/// Pinned MC 26.3 ChestBlock.getConnectedDirection: LEFT rotates clockwise,
/// RIGHT counterclockwise. Both results use the block's actual facing.
fn partner(pos: BlockPos, chest: &ChestState<'_>) -> Option<BlockPos> {
    let (x, z) = chest.facing;
    let (dx, dz) = match chest.half {
        Half::Left => (-z, x),
        Half::Right => (z, -x),
        Half::Single => return None,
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
    // Standalone storage uses the same transfer order, but never chest
    // properties, pairing, or lid obstruction.
    let (state, name) = block_at(world, official, pos)?;
    let single_capacity = match name {
        "minecraft:barrel" => Some(CHEST_CAPACITY),
        "minecraft:dispenser" | "minecraft:dropper" => Some(9),
        _ => None,
    };
    if let Some(capacity) = single_capacity {
        let primary = bind_storage(world, official, lookup, pos, state, capacity)?;
        return Ok(ChestSelection {
            primary,
            secondary: None,
        });
    }
    let chest = chest_state(world, official, pos)?;
    let current = bind_storage(world, official, lookup, pos, chest.state, CHEST_CAPACITY)?;
    let result = if chest.half == Half::Single {
        ChestSelection {
            primary: current,
            secondary: None,
        }
    } else {
        let other_pos =
            partner(pos, &chest).ok_or(ContainerFeatureError::InvalidProperties(pos))?;
        let other = chest_state(world, official, other_pos)?;
        if other.name != chest.name
            || other.half == Half::Single
            || other.half == chest.half
            || other.facing != chest.facing
            || partner(other_pos, &other) != Some(pos)
        {
            return Err(ContainerFeatureError::InvalidProperties(other_pos));
        }
        let adjacent = bind_storage(
            world,
            official,
            lookup,
            other_pos,
            other.state,
            CHEST_CAPACITY,
        )?;
        if chest.half == Half::Right {
            ChestSelection {
                primary: current,
                secondary: Some(adjacent),
            }
        } else {
            ChestSelection {
                primary: adjacent,
                secondary: Some(current),
            }
        }
    };
    result.view()?;
    Ok(result)
}

impl ChestSelection<'_> {
    pub fn view(&self) -> Result<ChestView<'_>, ContainerFeatureError> {
        Ok(match &self.secondary {
            Some(other) => ChestView::double(self.primary.view(), other.view())?,
            None if self.primary.capacity() == 9 => ChestView::single_3x3(self.primary.view())?,
            None => ChestView::single(self.primary.view())?,
        })
    }

    pub fn primary_pos(&self) -> BlockPos {
        self.primary.storage.pos
    }
    pub fn secondary_pos(&self) -> Option<BlockPos> {
        self.secondary.as_ref().map(|other| other.storage.pos)
    }

    /// Pinned ChestBlock.isChestBlockedAt and DoubleBlockCombiner: the
    /// block directly above either half gates new openings only. Sitting
    /// cats and animated shulker shape authority are deferred to N4.
    pub(crate) fn blocked_for_open(
        &self,
        world: &WorldState,
        official: &OfficialData,
    ) -> Result<bool, ContainerFeatureError> {
        for half in std::iter::once(self.primary_pos()).chain(self.secondary_pos()) {
            let above = half
                .offset(0, 1, 0)
                .ok_or(ContainerFeatureError::InvalidProperties(half))?;
            // Vanilla reads air outside the world height; horizontal position
            // is unchanged, so a loaded top-layer chest needs no extra chunk.
            if above.y == arrow_world::types::MAX_Y_EXCLUSIVE {
                continue;
            }
            let (state, _) = block_at(world, official, above)?;
            let conductor = official
                .block_redstone_conductor(state, world.block_entity(above).is_some())
                .ok_or(ContainerFeatureError::UnsupportedEffect(above))?;
            if conductor {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn blocks(&self) -> Vec<&BoundContainer<'_>> {
        std::iter::once(&self.primary)
            .chain(self.secondary.iter())
            .collect()
    }

    pub fn plan_shift_click(
        &self,
        player: &InventoryBox,
        source: ChestSlot,
        official: &OfficialData,
    ) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
        let plan = plan_chest_shift_click(
            &self.view()?,
            player_view(player),
            source,
            &OfficialItemRules(official),
        )?;
        let (block_fences, slot_preimages) = capture(&plan, &self.blocks(), Some(player))?;
        Ok(ContainerProposal {
            plan,
            block_fences,
            slot_preimages,
        })
    }

    pub fn plan_slot_click(
        &self,
        player: &InventoryBox,
        source: ChestSlot,
        destination: ChestSlot,
        count: u16,
        official: &OfficialData,
    ) -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError> {
        let plan = plan_chest_slot_click(
            &self.view()?,
            player_view(player),
            source,
            destination,
            count,
            &OfficialItemRules(official),
        )?;
        let (block_fences, slot_preimages) = capture(&plan, &self.blocks(), Some(player))?;
        Ok(ContainerProposal {
            plan,
            block_fences,
            slot_preimages,
        })
    }
}

/// Exact BE identities retained by the synchronous menu owner at admission.
/// Primary/secondary use canonical physical menu order, never client hashes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChestClickActor {
    pub player: PlayerId,
    pub generation: ConnGen,
    pub primary: (BlockPos, BlockEntityGen),
    pub secondary: Option<(BlockPos, BlockEntityGen)>,
}

/// Internal owner action, not raw wire input. Resolve client menu slot indices
/// to ChestSlot (internal player 0..36; logical container 0..capacity).
/// Only Pickup/QuickMove are ordinary packet routes; SlotTransfer is an
/// explicitly authorized two-address operation, never derived from predictions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChestClick {
    QuickMove {
        source: ChestSlot,
    },
    SlotTransfer {
        source: ChestSlot,
        destination: ChestSlot,
        count: u16,
    },
    Pickup {
        slot: ChestSlot,
        button: i8,
    },
}

pub fn plan_chest_click_tx(
    world: &WorldState,
    official: &OfficialData,
    players: &PlayerStore,
    pos: BlockPos,
    actor: ChestClickActor,
    click: ChestClick,
) -> Result<PlannedTx, Reject> {
    let chest = discover_chest(world, official, pos, &stored_container_from_world)
        .map_err(|error| menu_error(actor.player, error))?;
    plan_storage_click(
        official,
        players,
        actor,
        &chest.blocks(),
        click,
        |inventory, action| match action {
            ChestClick::QuickMove { source } => chest.plan_shift_click(inventory, source, official),
            ChestClick::SlotTransfer {
                source,
                destination,
                count,
            } => chest.plan_slot_click(inventory, source, destination, count, official),
            ChestClick::Pickup { .. } => {
                Err(arrow_game::container::ContainerPlanError::InvalidTarget.into())
            }
        },
    )
}

// All adapters bind the pure proposal to actual owners before constructing
// one move-only transaction; only FlowRunner/CommitExecutor may install it.
pub(super) fn require_container_fence(tx: &mut PlannedTxBuilder, fence: &ContainerFence) {
    tx.require(Precondition::BlockStateIs {
        pos: fence.pos,
        expected: fence.state,
    })
    .require(Precondition::BlockEntityGenIs {
        pos: fence.pos,
        expected: fence.generation,
    })
    .require(Precondition::ContainerRevIs {
        pos: fence.pos,
        expected: fence.container_rev,
    });
}

fn player_slot(index: usize) -> Result<SlotIndex, ContainerFeatureError> {
    u8::try_from(index)
        .ok()
        .filter(|&slot| slot < 36)
        .map(SlotIndex)
        .ok_or(ContainerFeatureError::InvalidOwner(
            ContainerTarget::PlayerMain,
        ))
}

pub(super) fn append_transfer(
    tx: &mut PlannedTxBuilder,
    fences: &[ContainerFence],
    preimages: Vec<SlotPreimage>,
    writes: Vec<SlotWrite>,
    player: Option<(PlayerId, &InventoryBox)>,
) -> Result<(), ContainerFeatureError> {
    for fence in fences {
        require_container_fence(tx, fence);
    }
    if writes.len() != preimages.len() {
        return Err(ContainerPlanError::InvalidTarget.into());
    }
    for (write, before) in writes.into_iter().zip(preimages) {
        let target = write.container_id;
        if before.target != target || before.index != write.slot_index {
            return Err(ContainerFeatureError::InvalidOwner(target));
        }
        let op = match target {
            ContainerTarget::Container(pos) if fences.iter().any(|fence| fence.pos == pos) => {
                tx.require(Precondition::ContainerSlotIs {
                    pos,
                    slot: before.index,
                    expected: before.stack,
                });
                StateOp::SetContainerSlot {
                    pos,
                    slot: write.slot_index,
                    item: write.new_stack,
                }
            }
            ContainerTarget::PlayerMain => {
                let (id, inventory) = player.ok_or(ContainerFeatureError::InvalidOwner(target))?;
                let slot = player_slot(before.index)?;
                if InventoryRead::slot(inventory, slot) != before.stack.as_ref() {
                    return Err(ContainerFeatureError::InvalidOwner(target));
                }
                StateOp::SetPlayerSlot {
                    player: id,
                    slot,
                    item: write.new_stack,
                }
            }
            _ => return Err(ContainerFeatureError::InvalidOwner(target)),
        };
        tx.push(op).map_err(ContainerFeatureError::Transaction)?;
    }
    Ok(())
}

pub(super) fn menu_error(player: PlayerId, error: ContainerFeatureError) -> Reject {
    match error {
        ContainerFeatureError::Transaction(reject) => reject,
        other => Reject::new(
            RejectCode::InvalidInput,
            other.to_string(),
            Some(ResyncHint::PlayerInventory(player)),
        ),
    }
}

pub(super) fn menu_slot<'a>(
    blocks: &[&'a BoundContainer<'_>],
    inventory: &'a InventoryBox,
    slot: ChestSlot,
) -> Result<(ContainerTarget, usize, Option<&'a ItemStack>), ContainerFeatureError> {
    match slot {
        ChestSlot::Player(index) => {
            let slot = player_slot(index)?;
            Ok((
                ContainerTarget::PlayerMain,
                index,
                InventoryRead::slot(inventory, slot),
            ))
        }
        ChestSlot::Chest(mut index) => {
            for &block in blocks {
                let capacity = block.capacity();
                if index < capacity {
                    return Ok((
                        ContainerTarget::Container(block.storage.pos),
                        index,
                        block.slot(index),
                    ));
                }
                index -= capacity;
            }
            Err(ContainerPlanError::InvalidTarget.into())
        }
    }
}

pub(super) fn menu_plan(
    blocks: &[&BoundContainer<'_>],
    inventory: &InventoryBox,
) -> ContainerTransferPlan {
    let mut expected_revisions = vec![(
        ContainerTarget::PlayerMain,
        InventoryRead::revision(inventory).0,
    )];
    expected_revisions.extend(blocks.iter().map(|block| {
        (
            ContainerTarget::Container(block.storage.pos),
            block.revision(),
        )
    }));
    ContainerTransferPlan {
        expected_revisions,
        writes: Vec::new(),
    }
}

pub(super) fn valid_menu_stack(
    stack: &ItemStack,
    official: &OfficialData,
) -> Result<u16, ContainerFeatureError> {
    // Same supported ordinary-stack boundary as the existing player pickup:
    // unsupported wire patches or bundle-specific click overrides fail closed.
    game_to_wire_stack(Some(stack), official).map_err(|_| ContainerPlanError::InvalidStack)?;
    if official
        .item_components(stack.item)
        .is_some_and(|components| components.contains_key("minecraft:bundle_contents"))
        || stack
            .components
            .unknown_raw
            .contains_key("minecraft:bundle_contents")
    {
        return Err(ContainerPlanError::InvalidStack.into());
    }
    let max = effective_max_stack(stack, official).map_err(|_| ContainerPlanError::InvalidStack)?;
    if stack.count == 0 || stack.count > max {
        return Err(ContainerPlanError::InvalidStack.into());
    }
    Ok(max)
}

pub(super) fn counted_stack(stack: &ItemStack, count: u16) -> Option<ItemStack> {
    (count != 0).then(|| ItemStack {
        count,
        ..stack.clone()
    })
}

fn pickup_proposal(
    blocks: &[&BoundContainer<'_>],
    inventory: &InventoryBox,
    cursor: Option<&ItemStack>,
    slot: ChestSlot,
    button: i8,
    official: &OfficialData,
) -> Result<(ContainerProposal<ContainerTransferPlan>, Option<ItemStack>), ContainerFeatureError> {
    if !matches!(button, 0 | 1) {
        return Err(ContainerPlanError::InvalidCount.into());
    }
    let (target, index, before) = menu_slot(blocks, inventory, slot)?;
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
    let mut plan = menu_plan(blocks, inventory);
    if before != new_slot.as_ref() {
        plan.writes.push(SlotWrite {
            container_id: target,
            slot_index: index,
            new_stack: new_slot,
        });
    }
    let (block_fences, slot_preimages) = capture(&plan, blocks, Some(inventory))?;
    Ok((
        ContainerProposal {
            plan,
            block_fences,
            slot_preimages,
        },
        new_cursor,
    ))
}

fn authorized_menu_player<'a>(
    players: &'a PlayerStore,
    actor: ChestClickActor,
    blocks: &[&BoundContainer<'_>],
) -> Result<&'a PlayerRecord, Reject> {
    let player = actor.player;
    let reject =
        |code, message| Reject::new(code, message, Some(ResyncHint::PlayerInventory(player)));
    let actual = |block: &&BoundContainer<'_>| (block.storage.pos, block.storage.generation);
    if blocks.first().map(actual) != Some(actor.primary)
        || blocks.get(1).map(actual) != actor.secondary
        || blocks.len() > 2
    {
        return Err(reject(
            RejectCode::StalePrecondition,
            "stale container menu identity",
        ));
    }
    let record = players
        .get(player)
        .filter(|record| record.conn_gen() == actor.generation)
        .ok_or_else(|| reject(RejectCode::StalePrecondition, "stale container click actor"))?;
    if record.mode() == GameMode::Spectator
        || !within_reach(
            record.position(),
            actor.primary.0,
            actor.secondary.map(|entry| entry.0),
        )
    {
        return Err(reject(
            RejectCode::PermissionDenied,
            "container click actor not permitted",
        ));
    }
    Ok(record)
}

pub(super) fn plan_storage_click(
    official: &OfficialData,
    players: &PlayerStore,
    actor: ChestClickActor,
    blocks: &[&BoundContainer<'_>],
    click: ChestClick,
    transfer: impl FnOnce(
        &InventoryBox,
        ChestClick,
    )
        -> Result<ContainerProposal<ContainerTransferPlan>, ContainerFeatureError>,
) -> Result<PlannedTx, Reject> {
    let record = authorized_menu_player(players, actor, blocks)?;
    let player = actor.player;
    let inventory = record.inventory();
    let cursor = record.cursor_item();
    let (proposal, new_cursor) = match click {
        ChestClick::Pickup { slot, button } => {
            pickup_proposal(blocks, inventory, cursor, slot, button, official)
                .map_err(|error| menu_error(player, error))?
        }
        other => (
            transfer(inventory, other).map_err(|error| menu_error(player, error))?,
            cursor.cloned(),
        ),
    };
    for stack in proposal
        .slot_preimages
        .iter()
        .filter_map(|preimage| preimage.stack.as_ref())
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
        valid_menu_stack(stack, official).map_err(|error| menu_error(player, error))?;
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::PlayerAction);
    let resync = std::iter::once(ResyncHint::PlayerInventory(player))
        .chain(
            blocks
                .iter()
                .map(|block| ResyncHint::Block(block.storage.pos)),
        )
        .collect();
    tx.resync(ResyncHint::Batch(resync))
        .require(Precondition::ConnGenIs {
            player,
            expected: actor.generation,
        })
        .require(Precondition::InventoryRevIs {
            player,
            expected: InventoryRead::revision(inventory),
        })
        .require(Precondition::PlayerCursorIs {
            player,
            expected: cursor.cloned(),
        });
    append_transfer(
        &mut tx,
        &proposal.block_fences,
        proposal.slot_preimages,
        proposal.plan.writes,
        Some((player, inventory)),
    )
    .map_err(|error| menu_error(player, error))?;
    if cursor != new_cursor.as_ref() {
        tx.push(StateOp::SetPlayerCursor {
            player,
            item: new_cursor,
        })?;
    }
    Ok(tx.build())
}
