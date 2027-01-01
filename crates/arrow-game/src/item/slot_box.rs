#![forbid(unsafe_code)]
//! Shared fixed-capacity slot contents. Container-specific admissibility and
//! effective stack limits remain with the validated transaction/official owner.

use std::collections::BTreeMap;
use thiserror::Error;

use super::ItemStack;
use crate::types::ItemId;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SlotBoxError {
    #[error("slot-box capacity must be in 1..=256")]
    InvalidCapacity,
    #[error("slot index {index} is outside capacity {capacity}")]
    OutOfBounds { index: usize, capacity: usize },
    #[error("a present item must have a nonzero count")]
    InvalidCount,
    #[error("effective stack limit must be nonzero")]
    InvalidStackLimit,
    #[error("stack count overflow")]
    StackOverflow,
    #[error("destination item is not stack-compatible")]
    IncompatibleStack,
    #[error("slot-box content revision exhausted")]
    RevisionExhausted,
}

/// Sealed slot contents shared by container owners. Clone is for isolated
/// transaction staging, not a second live authority. There are no mutable
/// slot or item references, and each successful content change bumps exactly
/// one checked revision per affected box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotBox {
    slots: Box<[Option<ItemStack>]>,
    revision: u64,
}

impl SlotBox {
    pub fn new(capacity: usize) -> Result<Self, SlotBoxError> {
        if !(1..=256).contains(&capacity) {
            return Err(SlotBoxError::InvalidCapacity);
        }
        Ok(Self {
            slots: vec![None; capacity].into_boxed_slice(),
            revision: 0,
        })
    }

    /// Restore an exact validated content image without consuming a revision.
    /// Container-specific item admissibility remains with the restore owner.
    pub fn from_restored(
        capacity: usize,
        revision: u64,
        slots: BTreeMap<usize, ItemStack>,
    ) -> Result<Self, SlotBoxError> {
        let mut restored = Self::new(capacity)?;
        for (index, stack) in slots {
            Self::validate_stack(&stack)?;
            let target = restored
                .slots
                .get_mut(index)
                .ok_or(SlotBoxError::OutOfBounds { index, capacity })?;
            *target = Some(stack);
        }
        restored.revision = revision;
        Ok(restored)
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Read convenience: an empty or invalid index returns None. Use get
    /// when the distinction is significant.
    pub fn slot(&self, index: usize) -> Option<&ItemStack> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    pub fn get(&self, index: usize) -> Result<Option<&ItemStack>, SlotBoxError> {
        self.slots
            .get(index)
            .map(Option::as_ref)
            .ok_or(SlotBoxError::OutOfBounds {
                index,
                capacity: self.capacity(),
            })
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, &ItemStack)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| slot.as_ref().map(|stack| (index, stack)))
    }

    pub fn count_item(&self, item: ItemId) -> u32 {
        // 256 * u16::MAX fits in u32.
        self.iter()
            .filter(|(_, stack)| stack.item == item)
            .map(|(_, stack)| u32::from(stack.count))
            .sum()
    }

    fn next_revision(&self) -> Result<u64, SlotBoxError> {
        self.revision
            .checked_add(1)
            .ok_or(SlotBoxError::RevisionExhausted)
    }

    fn validate_limit(max_stack: u16) -> Result<(), SlotBoxError> {
        if max_stack == 0 {
            return Err(SlotBoxError::InvalidStackLimit);
        }
        Ok(())
    }

    fn validate_stack(stack: &ItemStack) -> Result<(), SlotBoxError> {
        if stack.count == 0 {
            return Err(SlotBoxError::InvalidCount);
        }
        Ok(())
    }

    /// Whether this single destination can accept the whole incoming stack
    /// under the caller's resolved effective limit, without changing state.
    pub fn can_accept_exact(
        &self,
        index: usize,
        incoming: &ItemStack,
        max_stack: u16,
    ) -> Result<bool, SlotBoxError> {
        let existing = self.get(index)?;
        Self::validate_stack(incoming)?;
        Self::validate_limit(max_stack)?;
        Ok(match existing {
            None => incoming.count <= max_stack,
            Some(existing) => {
                existing.can_stack_with(incoming)
                    && existing
                        .count
                        .checked_add(incoming.count)
                        .is_some_and(|count| count <= max_stack)
            }
        })
    }

    /// Replace an already validated slot value. The container/official owner
    /// decides admissibility and effective stack limits; zero-count values
    /// are never admitted by this core.
    pub fn set_slot(
        &mut self,
        index: usize,
        stack: Option<ItemStack>,
    ) -> Result<bool, SlotBoxError> {
        let current = self.get(index)?;
        if let Some(stack) = &stack {
            Self::validate_stack(stack)?;
        }
        if current == stack.as_ref() {
            return Ok(false);
        }
        let revision = self.next_revision()?;
        self.slots[index] = stack;
        self.revision = revision;
        Ok(true)
    }

    pub fn take_slot(&mut self, index: usize) -> Result<Option<ItemStack>, SlotBoxError> {
        if self.get(index)?.is_none() {
            return Ok(None);
        }
        let revision = self.next_revision()?;
        let removed = self.slots[index].take();
        self.revision = revision;
        Ok(removed)
    }

    /// Take ceil(count/2), leaving floor(count/2). Division avoids overflow
    /// even for the largest valid u16 count.
    pub fn split_half(&mut self, index: usize) -> Result<Option<ItemStack>, SlotBoxError> {
        let Some(current) = self.get(index)? else {
            return Ok(None);
        };
        let revision = self.next_revision()?;
        let taken_count = current.count.div_ceil(2);
        let left = current.count - taken_count;
        let taken = ItemStack {
            count: taken_count,
            ..current.clone()
        };
        let remainder = (left != 0).then(|| ItemStack {
            count: left,
            ..current.clone()
        });
        self.slots[index] = remainder;
        self.revision = revision;
        Ok(Some(taken))
    }

    /// Merge compatible partial stacks in ascending slot order first, then
    /// occupy empty slots in the same order. Plan only changed slots, check
    /// the revision, then publish the whole plan with one content revision.
    /// Any exact unsatisfied remainder remains owned by the caller.
    pub fn insert_stack(
        &mut self,
        incoming: &ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, SlotBoxError> {
        Self::validate_stack(incoming)?;
        Self::validate_limit(max_stack)?;
        let mut remaining = incoming.count;
        let mut updates = Vec::new();
        for (index, existing) in self.iter() {
            if remaining == 0 {
                break;
            }
            if !existing.can_stack_with(incoming) || existing.count >= max_stack {
                continue;
            }
            let accepted = remaining.min(max_stack - existing.count);
            let count = existing
                .count
                .checked_add(accepted)
                .ok_or(SlotBoxError::StackOverflow)?;
            updates.push((
                index,
                ItemStack {
                    count,
                    ..existing.clone()
                },
            ));
            remaining -= accepted;
        }
        for (index, slot) in self.slots.iter().enumerate() {
            if remaining == 0 {
                break;
            }
            if slot.is_none() {
                let accepted = remaining.min(max_stack);
                updates.push((
                    index,
                    ItemStack {
                        count: accepted,
                        ..incoming.clone()
                    },
                ));
                remaining -= accepted;
            }
        }
        let remainder = (remaining != 0).then(|| ItemStack {
            count: remaining,
            ..incoming.clone()
        });
        if !updates.is_empty() {
            let revision = self.next_revision()?;
            for (index, replacement) in updates {
                self.slots[index] = Some(replacement);
            }
            self.revision = revision;
        }
        Ok(remainder)
    }

    /// Transfer up to count into one destination. Both preimages, effective
    /// limit, compatibility, arithmetic, and both next revisions are checked
    /// before either box changes; a full compatible destination moves zero.
    pub fn move_between(
        &mut self,
        src_index: usize,
        dst: &mut SlotBox,
        dst_index: usize,
        count: u16,
        max_stack: u16,
    ) -> Result<u16, SlotBoxError> {
        let source = self.get(src_index)?;
        let target = dst.get(dst_index)?;
        Self::validate_limit(max_stack)?;
        if count == 0 {
            return Ok(0);
        }
        let Some(source) = source else {
            return Ok(0);
        };
        let space = match target {
            Some(target) => {
                if !target.can_stack_with(source) {
                    return Err(SlotBoxError::IncompatibleStack);
                }
                max_stack.saturating_sub(target.count)
            }
            None => max_stack,
        };
        let moved = count.min(source.count).min(space);
        if moved == 0 {
            return Ok(0);
        }

        let src_revision = self.next_revision()?;
        let dst_revision = dst.next_revision()?;
        let left = source.count - moved;
        let remainder = (left != 0).then(|| ItemStack {
            count: left,
            ..source.clone()
        });
        let destination = match target {
            Some(target) => {
                let count = target
                    .count
                    .checked_add(moved)
                    .ok_or(SlotBoxError::StackOverflow)?;
                ItemStack {
                    count,
                    ..target.clone()
                }
            }
            None => ItemStack {
                count: moved,
                ..source.clone()
            },
        };
        self.slots[src_index] = remainder;
        dst.slots[dst_index] = Some(destination);
        self.revision = src_revision;
        dst.revision = dst_revision;
        Ok(moved)
    }

    pub fn snapshot_slots(&self) -> Vec<Option<ItemStack>> {
        self.slots.to_vec()
    }
}
