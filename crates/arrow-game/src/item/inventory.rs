use super::{DamageOutcome, ItemStack};
use crate::types::InventoryRev;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const SLOTS: usize = 41;
const STORAGE_SLOTS: usize = 36;
const HOTBAR_SLOTS: u8 = 9;

/// Player inventory coordinates: 0..=8 hotbar, 9..=35 other storage,
/// 36..=39 armor, 40 offhand. Mutating APIs verify public indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SlotIndex(pub u8);

impl SlotIndex {
    pub fn new(index: u8) -> Result<Self, InventoryError> {
        let slot = Self(index);
        slot.checked()?;
        Ok(slot)
    }

    fn checked(self) -> Result<usize, InventoryError> {
        let index = usize::from(self.0);
        if index >= SLOTS {
            return Err(InventoryError::InvalidSlot(self));
        }
        Ok(index)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum InventoryError {
    #[error("invalid player inventory slot {0:?}")]
    InvalidSlot(SlotIndex),
    #[error("invalid hotbar selection {0:?}")]
    InvalidHotbar(SlotIndex),
    #[error("a present item must have a nonzero count")]
    EmptyStack,
    #[error("stack limit must be nonzero")]
    InvalidStackLimit,
    #[error("inventory content revision exhausted")]
    RevisionExhausted,
    #[error("held tool selection epoch exhausted")]
    ToolEpochExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolDamageResult {
    Survived,
    Broken,
    Unchanged,
}

/// Changed slots and exact unsatisfied remainder from a pure give plan.
pub type GiveItemPlan = (Vec<(SlotIndex, ItemStack)>, Option<ItemStack>);

pub trait InventoryRead {
    fn slot(&self, slot: SlotIndex) -> Option<&ItemStack>;
    fn held_slot(&self) -> SlotIndex;
    fn held_item(&self) -> Option<&ItemStack> {
        self.slot(self.held_slot())
    }
    fn revision(&self) -> InventoryRev;
    fn tool_swap_epoch(&self) -> u64;
}

/// The only inventory content owner. No mutable references to slots are
/// exported. Mutations must have been validated by the transaction owner;
/// capacity/equipment admissibility of set_slot is an upstream rule.
/// Clone is reserved strictly for isolated atomic TransactionBackend staging;
/// never retain a second persistent inventory or shadow authority (R1).
#[derive(Clone, Debug)]
pub struct InventoryBox {
    slots: [Option<ItemStack>; SLOTS],
    held: SlotIndex,
    revision: InventoryRev,
    tool_swap_epoch: u64,
}

enum SlotWriteKind {
    Replacement,
    SurvivingWear,
}

impl Default for InventoryBox {
    fn default() -> Self {
        Self::new()
    }
}

impl InventoryRead for InventoryBox {
    fn slot(&self, slot: SlotIndex) -> Option<&ItemStack> {
        self.slots.get(usize::from(slot.0)).and_then(Option::as_ref)
    }

    fn held_slot(&self) -> SlotIndex {
        self.held
    }

    fn revision(&self) -> InventoryRev {
        self.revision
    }

    fn tool_swap_epoch(&self) -> u64 {
        self.tool_swap_epoch
    }
}

impl InventoryBox {
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            held: SlotIndex(0),
            revision: InventoryRev(0),
            tool_swap_epoch: 0,
        }
    }

    fn next_revision(&self) -> Result<InventoryRev, InventoryError> {
        if self.revision.0 == u64::MAX {
            return Err(InventoryError::RevisionExhausted);
        }
        Ok(self.revision.next())
    }

    pub fn set_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
    ) -> Result<bool, InventoryError> {
        self.replace_slot(slot, item, SlotWriteKind::Replacement)
    }

    fn next_tool_epoch(&self) -> Result<u64, InventoryError> {
        self.tool_swap_epoch
            .checked_add(1)
            .ok_or(InventoryError::ToolEpochExhausted)
    }

    /// The only wear exception is invoked by damage_held_tool, not arbitrary
    /// callers setting slots. Identical writes never advance either version.
    fn replace_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
        kind: SlotWriteKind,
    ) -> Result<bool, InventoryError> {
        let index = slot.checked()?;
        if item.as_ref().is_some_and(|stack| stack.count == 0) {
            return Err(InventoryError::EmptyStack);
        }
        if self.slots[index] == item {
            return Ok(false);
        }
        let revision = self.next_revision()?;
        let epoch = if matches!(kind, SlotWriteKind::Replacement) && slot == self.held {
            self.next_tool_epoch()?
        } else {
            self.tool_swap_epoch
        };
        self.slots[index] = item;
        self.revision = revision;
        self.tool_swap_epoch = epoch;
        Ok(true)
    }

    /// Selection changes do not change inventory contents. Even a round trip
    /// back to the old tool increments the selection epoch twice.
    pub fn select_hotbar(&mut self, slot: SlotIndex) -> Result<bool, InventoryError> {
        if slot.0 >= HOTBAR_SLOTS {
            return Err(InventoryError::InvalidHotbar(slot));
        }
        if self.held == slot {
            return Ok(false);
        }
        let epoch = self.next_tool_epoch()?;
        self.held = slot;
        self.tool_swap_epoch = epoch;
        Ok(true)
    }

    /// Read-only insertion plan for command, pickup and direct inventory
    /// application. The caller resolves the item's real effective max stack
    /// size from official data. The plan lists only changed slots, not a copy
    /// of the inventory, and the exact unsatisfied remainder.
    ///
    /// Pinned 26.3 Inventory.getSlotWithRemainingSpace: compatible selected
    /// slot first, compatible offhand next, then ordinary storage. Empty slots
    /// are allocated in ordinary storage only. A damaged item cannot merge.
    pub fn plan_give_item(
        &self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<GiveItemPlan, InventoryError> {
        if stack.count == 0 {
            return Err(InventoryError::EmptyStack);
        }
        if max_stack == 0 {
            return Err(InventoryError::InvalidStackLimit);
        }

        let mut remaining = stack.count;
        let mut updates = Vec::new();
        let merge_order = std::iter::once(self.held)
            .chain(std::iter::once(SlotIndex(40)))
            .chain(
                (0..STORAGE_SLOTS as u8)
                    .map(SlotIndex)
                    .filter(|slot| *slot != self.held),
            );
        for slot in merge_order {
            if remaining == 0 {
                break;
            }
            let Some(existing) = self.slot(slot) else {
                continue;
            };
            if existing.can_stack_with(&stack) && existing.count < max_stack {
                let accepted = remaining.min(max_stack - existing.count);
                let mut replacement = existing.clone();
                replacement.count += accepted;
                remaining -= accepted;
                updates.push((slot, replacement));
            }
        }
        for (index, slot) in self.slots[..STORAGE_SLOTS].iter().enumerate() {
            if remaining == 0 {
                break;
            }
            if slot.is_none() {
                let accepted = remaining.min(max_stack);
                let mut replacement = stack.clone();
                replacement.count = accepted;
                remaining -= accepted;
                updates.push((SlotIndex(index as u8), replacement));
            }
        }
        let remainder = if remaining == 0 {
            None
        } else {
            Some(ItemStack {
                count: remaining,
                ..stack
            })
        };
        Ok((updates, remainder))
    }

    /// Commit the same slot plan used by pickup and give, with a single content
    /// revision. A leftover is never silently disposed of; callers decide its
    /// authoritative destination as part of their transaction.
    pub fn give_item(
        &mut self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, InventoryError> {
        let (updates, remainder) = self.plan_give_item(stack, max_stack)?;
        if !updates.is_empty() {
            // All indexes and replacements originate from our private plan.
            // Check both sequence counters before applying any slot change.
            let revision = self.next_revision()?;
            let epoch = if updates.iter().any(|(slot, _)| *slot == self.held) {
                self.next_tool_epoch()?
            } else {
                self.tool_swap_epoch
            };
            for (slot, replacement) in updates {
                self.slots[usize::from(slot.0)] = Some(replacement);
            }
            self.revision = revision;
            self.tool_swap_epoch = epoch;
        }
        Ok(remainder)
    }

    /// Remove all player inventory slots, including equipped and offhand items.
    /// Returns the number of removed items, not the number of slots.
    pub fn clear(&mut self) -> Result<u64, InventoryError> {
        let removed = self
            .slots
            .iter()
            .flatten()
            .map(|s| u64::from(s.count))
            .sum();
        if removed == 0 {
            return Ok(0);
        }
        let revision = self.next_revision()?;
        let epoch = if self.held_item().is_some() {
            self.next_tool_epoch()?
        } else {
            self.tool_swap_epoch
        };
        self.slots.fill(None);
        self.revision = revision;
        self.tool_swap_epoch = epoch;
        Ok(removed)
    }

    /// Apply an already-approved wear operation to the selected tool.
    pub fn damage_held_tool(
        &mut self,
        delta: u32,
        max_damage: u32,
    ) -> Result<ToolDamageResult, InventoryError> {
        let Some(item) = self.held_item() else {
            return Ok(ToolDamageResult::Unchanged);
        };
        match item.apply_damage(delta, max_damage) {
            DamageOutcome::Unchanged => Ok(ToolDamageResult::Unchanged),
            DamageOutcome::Survived(updated) => {
                self.replace_slot(self.held, Some(updated), SlotWriteKind::SurvivingWear)?;
                Ok(ToolDamageResult::Survived)
            }
            DamageOutcome::Broken => {
                // Break one item, never delete any further items in a stack.
                // Normally damageable vanilla items have a stack limit of one.
                let replacement = if item.count > 1 {
                    let mut rest = item.clone();
                    rest.count -= 1;
                    rest.set_damage(item.effective_max_damage(max_damage));
                    Some(rest)
                } else {
                    None
                };
                self.set_slot(self.held, replacement)?;
                Ok(ToolDamageResult::Broken)
            }
        }
    }

    pub fn snapshot_slots(&self) -> Vec<Option<ItemStack>> {
        self.slots.to_vec()
    }
}
