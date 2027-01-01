//! Pure Minecraft 26.3 mining rules; authoritative state remains in the
//! player owner and all committed mutations pass through change transactions.

mod harvest;
mod input;
mod plan;
mod progress;
mod state;
mod tool_transform;

pub use harvest::{
    DurabilityCost, HeldToolDamage, LootRead, MiningEnchantments, MiningLootCondition,
    MiningLootCount, MiningLootEntry, MiningLootError, MiningLootPool, MiningLootTable,
    apply_unbreaking, correct_for_drops, evaluate_mining_loot, mining_durability_cost, should_drop,
};
pub use input::{
    ClickedFace, DigCancelInput, DigFinishInput, DigStartInput, DigTickInput, MiningActor,
    MiningHarvestInput, MiningSpeedInput, ToolTransformInput,
};
pub use plan::{
    advance_progress, block_drop_position, plan_break, plan_cancel, plan_start, plan_start_metered,
};
pub use progress::{destroy_progress, destroy_speed, progress_at_tick, within_reach};
pub use state::{MiningSession, MiningState};
pub use tool_transform::{ResolvedTransform, TransformRead, plan_tool_transform};

#[cfg(test)]
mod tests;
