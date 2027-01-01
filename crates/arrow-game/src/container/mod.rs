//! Pure container proposals. The engine owns identities, menu generations,
//! slot preimages, validation, atomic commit and viewer publication.
mod break_contents;
mod chest;
mod furnace;
mod hopper;

pub use break_contents::{
    ContainerBreakContents, ContainerContentDrop, plan_container_break_contents,
};
pub use chest::*;
pub use furnace::*;
pub use hopper::*;

use crate::{
    item::{InventoryBox, InventoryRead, ItemStack, SlotIndex},
    types::{BlockPos, ItemId},
};
use thiserror::Error;

const PLAYER_CAPACITY: usize = 41;
const PLAYER_STORAGE: usize = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContainerTarget {
    PlayerMain,
    Container(BlockPos),
}

pub trait ContainerSlots {
    fn capacity(&self) -> usize;
    fn revision(&self) -> u64;
    fn slot(&self, index: usize) -> Option<&ItemStack>;
}

impl ContainerSlots for InventoryBox {
    fn capacity(&self) -> usize {
        PLAYER_CAPACITY
    }
    fn revision(&self) -> u64 {
        InventoryRead::revision(self).0
    }
    fn slot(&self, index: usize) -> Option<&ItemStack> {
        InventoryRead::slot(self, SlotIndex(u8::try_from(index).ok()?))
    }
}

/// Effective stack limit resolved from official data and actual components.
/// None is unknown, never a guessed default.
pub trait ContainerItemRead {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16>;
}

#[derive(Clone, Copy)]
pub struct ContainerView<'a> {
    pub target: ContainerTarget,
    pub slots: &'a dyn ContainerSlots,
}

impl<'a> ContainerView<'a> {
    pub fn new(target: ContainerTarget, slots: &'a dyn ContainerSlots) -> Self {
        Self { target, slots }
    }
    fn require_capacity(self, expected: usize) -> Result<(), ContainerPlanError> {
        let actual = self.slots.capacity();
        if actual != expected {
            return Err(ContainerPlanError::Capacity {
                target: self.target,
                expected,
                actual,
            });
        }
        Ok(())
    }
    fn read(self, index: usize) -> Result<Option<&'a ItemStack>, ContainerPlanError> {
        if index >= self.slots.capacity() {
            return Err(ContainerPlanError::SlotOutOfBounds {
                target: self.target,
                index,
            });
        }
        let item = self.slots.slot(index);
        if item.is_some_and(|stack| stack.count == 0) {
            return Err(ContainerPlanError::InvalidStack);
        }
        Ok(item)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotWrite {
    pub container_id: ContainerTarget,
    pub slot_index: usize,
    pub new_stack: Option<ItemStack>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerTransferPlan {
    pub expected_revisions: Vec<(ContainerTarget, u64)>,
    pub writes: Vec<SlotWrite>,
}

impl ContainerTransferPlan {
    fn expect(&mut self, view: ContainerView<'_>) -> Result<(), ContainerPlanError> {
        let revision = view.slots.revision();
        if let Some((_, old)) = self
            .expected_revisions
            .iter()
            .find(|(target, _)| *target == view.target)
        {
            if *old != revision {
                return Err(ContainerPlanError::ConflictingRevision);
            }
        } else {
            self.expected_revisions.push((view.target, revision));
        }
        Ok(())
    }

    fn write(
        &mut self,
        view: ContainerView<'_>,
        index: usize,
        stack: Option<ItemStack>,
    ) -> Result<(), ContainerPlanError> {
        self.expect(view)?;
        if stack.as_ref().is_some_and(|item| item.count == 0) {
            return Err(ContainerPlanError::InvalidStack);
        }
        if view.read(index)? == stack.as_ref() {
            return Ok(());
        }
        if self
            .writes
            .iter()
            .any(|w| w.container_id == view.target && w.slot_index == index)
        {
            return Err(ContainerPlanError::DuplicateWrite);
        }
        let count = self
            .writes
            .iter()
            .filter(|w| w.container_id == view.target)
            .count() as u64;
        view.slots
            .revision()
            .checked_add(count + 1)
            .ok_or(ContainerPlanError::RevisionExhausted)?;
        self.writes.push(SlotWrite {
            container_id: view.target,
            slot_index: index,
            new_stack: stack,
        });
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ContainerPlanError {
    #[error("unexpected capacity for {target:?}: expected {expected}, got {actual}")]
    Capacity {
        target: ContainerTarget,
        expected: usize,
        actual: usize,
    },
    #[error("slot {index} outside {target:?}")]
    SlotOutOfBounds {
        target: ContainerTarget,
        index: usize,
    },
    #[error("invalid container target")]
    InvalidTarget,
    #[error("aliased container targets or invalid paired chest")]
    InvalidPair,
    #[error("conflicting revision for same target")]
    ConflictingRevision,
    #[error("duplicate proposed slot write")]
    DuplicateWrite,
    #[error("owner revision exhausted")]
    RevisionExhausted,
    #[error("invalid stack count or stack limit")]
    InvalidStack,
    #[error("missing effective stack limit for {0:?}")]
    UnknownStackLimit(ItemId),
    #[error("invalid transfer count")]
    InvalidCount,
    #[error("invalid or unrepresentable furnace state")]
    InvalidFurnaceState,
    #[error("invalid resolved furnace recipe or fuel")]
    InvalidFurnaceRule,
    #[error("item is not admissible in destination slot")]
    InvalidPlacement,
    #[error("fuel remainder needs additional atomic output")]
    ExternalRemainderRequired,
    #[error("unsupported furnace fuel speed or recipe side effect")]
    UnsupportedFurnaceEffect,
}

fn stack_limit(
    rules: &(impl ContainerItemRead + ?Sized),
    stack: &ItemStack,
) -> Result<u16, ContainerPlanError> {
    let max = rules
        .max_stack(stack)
        .ok_or(ContainerPlanError::UnknownStackLimit(stack.item))?;
    if max == 0 || stack.count == 0 || stack.count > max {
        return Err(ContainerPlanError::InvalidStack);
    }
    Ok(max)
}

fn remaining(stack: &ItemStack, removed: u16) -> Result<Option<ItemStack>, ContainerPlanError> {
    let count = stack
        .count
        .checked_sub(removed)
        .ok_or(ContainerPlanError::InvalidCount)?;
    Ok((count != 0).then(|| ItemStack {
        count,
        ..stack.clone()
    }))
}

/// Merge at most the requested count. Incompatible/full is a valid no-op.
fn merge_slot(
    dest: Option<&ItemStack>,
    item: &ItemStack,
    count: u16,
    max: u16,
) -> Result<Option<(u16, ItemStack)>, ContainerPlanError> {
    let used = match dest {
        Some(stack) if stack.can_stack_with(item) => stack.count,
        Some(_) => return Ok(None),
        None => 0,
    };
    if used > max {
        return Err(ContainerPlanError::InvalidStack);
    }
    let moved = count.min(max - used);
    Ok((moved != 0).then(|| {
        (
            moved,
            ItemStack {
                count: used + moved,
                ..item.clone()
            },
        )
    }))
}
