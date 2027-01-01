//! Chest menu storage transfers. Physical double-chest pairing and primary/
//! secondary orientation are supplied by the world/menu owner, never guessed.
use super::{
    ContainerItemRead, ContainerPlanError, ContainerTarget, ContainerTransferPlan, ContainerView,
    PLAYER_CAPACITY, PLAYER_STORAGE, merge_slot, remaining, stack_limit,
};

pub const CHEST_CAPACITY: usize = 27;

#[derive(Clone, Copy)]
pub struct ChestView<'a> {
    primary: ContainerView<'a>,
    secondary: Option<ContainerView<'a>>,
}

impl<'a> ChestView<'a> {
    pub fn single(primary: ContainerView<'a>) -> Result<Self, ContainerPlanError> {
        Self::check_half(primary)?;
        Ok(Self {
            primary,
            secondary: None,
        })
    }

    /// Generic 3x3 storage (dispenser/dropper), without chest pairing.
    pub fn single_3x3(primary: ContainerView<'a>) -> Result<Self, ContainerPlanError> {
        if !matches!(primary.target, ContainerTarget::Container(_)) {
            return Err(ContainerPlanError::InvalidTarget);
        }
        primary.require_capacity(9)?;
        Ok(Self {
            primary,
            secondary: None,
        })
    }

    /// Caller supplies the canonical menu ordering of its actual paired halves.
    /// Only distinct, horizontally adjacent, same-height block positions qualify.
    pub fn double(
        primary: ContainerView<'a>,
        secondary: ContainerView<'a>,
    ) -> Result<Self, ContainerPlanError> {
        Self::check_half(primary)?;
        Self::check_half(secondary)?;
        let (ContainerTarget::Container(a), ContainerTarget::Container(b)) =
            (primary.target, secondary.target)
        else {
            return Err(ContainerPlanError::InvalidTarget);
        };
        if a.y != b.y
            || i64::from(a.x).abs_diff(i64::from(b.x)) + i64::from(a.z).abs_diff(i64::from(b.z))
                != 1
        {
            return Err(ContainerPlanError::InvalidPair);
        }
        Ok(Self {
            primary,
            secondary: Some(secondary),
        })
    }

    fn check_half(view: ContainerView<'_>) -> Result<(), ContainerPlanError> {
        if !matches!(view.target, ContainerTarget::Container(_)) {
            return Err(ContainerPlanError::InvalidTarget);
        }
        view.require_capacity(CHEST_CAPACITY)
    }

    pub fn capacity(&self) -> usize {
        if self.secondary.is_some() {
            2 * CHEST_CAPACITY
        } else {
            self.primary.slots.capacity()
        }
    }

    pub(super) fn locate(
        &self,
        logical: usize,
    ) -> Result<(ContainerView<'a>, usize), ContainerPlanError> {
        let primary_capacity = self.primary.slots.capacity();
        if logical < primary_capacity {
            return Ok((self.primary, logical));
        }
        if let Some(secondary) = self.secondary
            && logical < self.capacity()
        {
            return Ok((secondary, logical - primary_capacity));
        }
        Err(ContainerPlanError::SlotOutOfBounds {
            target: self.primary.target,
            index: logical,
        })
    }

    pub(super) fn fence(&self, plan: &mut ContainerTransferPlan) -> Result<(), ContainerPlanError> {
        plan.expect(self.primary)?;
        if let Some(secondary) = self.secondary {
            plan.expect(secondary)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChestSlot {
    /// InventoryBox coordinates, ordinary storage only (0..36).
    Player(usize),
    /// Logical storage menu coordinate; the primary slots precede the paired half.
    Chest(usize),
}

fn validate_player(player: ContainerView<'_>) -> Result<(), ContainerPlanError> {
    if player.target != ContainerTarget::PlayerMain {
        return Err(ContainerPlanError::InvalidTarget);
    }
    player.require_capacity(PLAYER_CAPACITY)
}

fn locate<'a>(
    chest: &ChestView<'a>,
    player: ContainerView<'a>,
    slot: ChestSlot,
) -> Result<(ContainerView<'a>, usize), ContainerPlanError> {
    match slot {
        ChestSlot::Chest(index) => chest.locate(index),
        ChestSlot::Player(index) if index < PLAYER_STORAGE => Ok((player, index)),
        ChestSlot::Player(index) => Err(ContainerPlanError::SlotOutOfBounds {
            target: player.target,
            index,
        }),
    }
}

/// Vanilla ChestMenu.quickMoveStack uses forward menu slots player->chest
/// and reverse generic-container menu slots chest->player. Player menu order
/// is storage 9..35 then hotbar 0..8, so reverse is hotbar 8..0 then 35..9.
pub fn plan_chest_shift_click(
    chest: &ChestView<'_>,
    player: ContainerView<'_>,
    source: ChestSlot,
    rules: &(impl ContainerItemRead + ?Sized),
) -> Result<ContainerTransferPlan, ContainerPlanError> {
    validate_player(player)?;
    let (src, index) = locate(chest, player, source)?;
    let mut plan = ContainerTransferPlan::default();
    plan.expect(player)?;
    chest.fence(&mut plan)?;
    let Some(stack) = src.read(index)? else {
        return Ok(plan);
    };
    let max = stack_limit(rules, stack)?;
    let mut left = stack.count;
    let mut destinations = Vec::with_capacity(chest.capacity().max(PLAYER_STORAGE));
    match source {
        ChestSlot::Player(_) => {
            for slot in 0..chest.capacity() {
                destinations.push(chest.locate(slot)?);
            }
        }
        ChestSlot::Chest(_) => {
            for slot in (0..9).rev().chain((9..PLAYER_STORAGE).rev()) {
                destinations.push((player, slot));
            }
        }
    }
    // First compatible present stacks, then empty slots. Each destination is
    // read from the one immutable owner snapshot; no duplicate write or view.
    for empty_pass in [false, true] {
        for &(dst, slot) in &destinations {
            if left == 0 {
                break;
            }
            let old = dst.read(slot)?;
            if old.is_none() != empty_pass {
                continue;
            }
            if let Some((moved, replacement)) = merge_slot(old, stack, left, max)? {
                plan.write(dst, slot, Some(replacement))?;
                left -= moved;
            }
        }
    }
    if left != stack.count {
        plan.write(src, index, remaining(stack, stack.count - left)?)?;
    }
    Ok(plan)
}

/// Explicit slot-to-slot transfer, not a cursor/menu protocol operation.
/// Move up to count from source to a compatible destination or empty slot.
/// The owner's cursor, swap and menu generation policies are outside this API.
pub fn plan_chest_slot_click(
    chest: &ChestView<'_>,
    player: ContainerView<'_>,
    source: ChestSlot,
    destination: ChestSlot,
    count: u16,
    rules: &(impl ContainerItemRead + ?Sized),
) -> Result<ContainerTransferPlan, ContainerPlanError> {
    validate_player(player)?;
    if count == 0 {
        return Err(ContainerPlanError::InvalidCount);
    }
    let (src, from) = locate(chest, player, source)?;
    let (dst, to) = locate(chest, player, destination)?;
    let mut plan = ContainerTransferPlan::default();
    plan.expect(player)?;
    chest.fence(&mut plan)?;
    if src.target == dst.target && from == to {
        return Ok(plan);
    }
    let Some(stack) = src.read(from)? else {
        return Ok(plan);
    };
    let max = stack_limit(rules, stack)?;
    if let Some((moved, updated)) = merge_slot(dst.read(to)?, stack, count.min(stack.count), max)? {
        plan.write(dst, to, Some(updated))?;
        plan.write(src, from, remaining(stack, moved)?)?;
    }
    Ok(plan)
}
