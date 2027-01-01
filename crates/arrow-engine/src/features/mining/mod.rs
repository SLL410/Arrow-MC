//! N2 mining vertical slice: startup data, packet ingress, SDK facts and
//! authoritative publication. Commit/state mutation belongs to generic flow.

mod adapter;
mod events;
mod ingress;
mod publish;
mod sdk;

pub use adapter::{
    MiningData, MiningDataError, MiningDataStats, MiningEquipment, MiningTables,
    derive_n2_mining_dig_facts, derive_n2_mining_transform_facts, n2_mining_reach,
};
pub use events::{
    BlockBreakFacts, MiningEventError, block_break_event, tool_transform_interact_event,
};
pub use ingress::{
    DigAction, DigPacket, MiningDigFacts, MiningPlanningRead, MiningTransformFacts,
    TransformCandidate, decode_player_action, decode_use_item_on,
};
pub use publish::{
    CrackStage, MiningAckOutcome, MiningPublishError, MiningResyncAckReport, block_ack,
    block_destruction, block_update, publish_crack, publish_current_block, publish_resync_then_ack,
    publish_sequence_ack,
};
pub use sdk::{
    MiningFlowDispatch, MiningPostDispatch, MiningPreDispatch, MiningSdkError,
    dispatch_committed_break_post_event, dispatch_planned_pre_event, run_mining_plan,
};

#[cfg(test)]
mod tests;
