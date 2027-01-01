//! In-memory adapter backed by the actual sealed inventory.

use crate::item::{
    InventoryBox, InventoryContractStore, InventoryError, InventoryRead, ItemStack, SlotIndex,
    ToolDamageResult,
};
use crate::types::InventoryRev;

#[derive(Default)]
pub struct MemoryInventory {
    inner: InventoryBox,
}

impl MemoryInventory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read-only view of the same sealed owner for pure inventory planners.
    pub fn as_box(&self) -> &InventoryBox {
        &self.inner
    }

    pub(super) fn same_state(&self, other: &Self) -> bool {
        self.revision() == other.revision()
            && self.tool_swap_epoch() == other.tool_swap_epoch()
            && self.held_slot() == other.held_slot()
            && self.inner.snapshot_slots() == other.inner.snapshot_slots()
    }

    /// Temporary copy for atomic staging of just one touched inventory.
    pub(super) fn stage_copy(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl InventoryRead for MemoryInventory {
    fn slot(&self, slot: SlotIndex) -> Option<&ItemStack> {
        self.inner.slot(slot)
    }

    fn held_slot(&self) -> SlotIndex {
        self.inner.held_slot()
    }

    fn revision(&self) -> InventoryRev {
        self.inner.revision()
    }

    fn tool_swap_epoch(&self) -> u64 {
        self.inner.tool_swap_epoch()
    }
}

impl InventoryContractStore for MemoryInventory {
    fn set_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
    ) -> Result<bool, InventoryError> {
        self.inner.set_slot(slot, item)
    }

    fn select_hotbar(&mut self, slot: SlotIndex) -> Result<bool, InventoryError> {
        self.inner.select_hotbar(slot)
    }

    fn give_item(
        &mut self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, InventoryError> {
        self.inner.give_item(stack, max_stack)
    }

    fn clear(&mut self) -> Result<u64, InventoryError> {
        self.inner.clear()
    }

    fn damage_held_tool(
        &mut self,
        delta: u32,
        max_damage: u32,
    ) -> Result<ToolDamageResult, InventoryError> {
        self.inner.damage_held_tool(delta, max_damage)
    }
}

#[cfg(test)]
mod tests {
    use super::MemoryInventory;
    use crate::item::run_inventory_contract;

    #[test]
    fn memory_inventory_obeys_shared_inventory_contract() {
        run_inventory_contract(MemoryInventory::new());
    }
}
