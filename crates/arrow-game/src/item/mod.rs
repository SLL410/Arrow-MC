//! Pure item values and the sealed inventory owner. Official defaults and stack
//! limits are resolved by callers using the immutable official-data view.
//! Inventory writes are applied only by the engine's validated commit path.

mod components;
mod contract_tests;
mod inventory;
mod stack;
pub mod slot_box;

pub use components::{
    ComponentPatchEntry, EnchantmentLevels, ItemComponents, ResourceKey, TextComponent,
};
pub use contract_tests::{InventoryContractStore, run_inventory_contract};
pub use inventory::{
    GiveItemPlan, InventoryBox, InventoryError, InventoryRead, SlotIndex, ToolDamageResult,
};
pub use stack::{DamageOutcome, ItemStack};
pub use slot_box::{SlotBox, SlotBoxError};
