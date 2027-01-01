//! Conversion of authoritative mining preimage facts to the actual SDK ABI.
//! The live actor/world generations and XP/drop decisions come from owners.

use arrow_game::{
    item::InventoryRead,
    types::{BlockPos, BlockStateId, ConnGen, ItemRead, PlayerId},
};
use arrow_protocol::packets::play::InteractionHand;
use arrow_sdk::{
    HostEvent, PlayerRef,
    abi::{BlockBreakEvent, BlockCoord, EncodeError, NamespacedId, PlayerInteractEvent, WorldRef},
};
use thiserror::Error;

use crate::{
    flow::FlowReadView,
    official::OfficialData,
    sdk::{INTERACT_ACTION_RIGHT_CLICK_BLOCK, SdkHostError, project_item_stack_spec},
};

use super::ingress::TransformCandidate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockBreakFacts {
    pub world: WorldRef,
    pub player: PlayerRef,
    pub pos: BlockPos,
    pub state: BlockStateId,
    pub exp_to_drop: i32,
    pub drop_items: bool,
}

#[derive(Debug, Error)]
pub enum MiningEventError {
    #[error("SDK event block state has no official block: {0:?}")]
    UnknownBlockState(BlockStateId),
    #[error("negative planned block experience")]
    InvalidExperience,
    #[error("XP-bearing block break is outside N2 scope")]
    UnsupportedExperience,
    #[error("mining event world incarnation does not match the real live world")]
    WorldIncarnationMismatch,
    #[error("transform actor {0:?} is missing or has a stale connection")]
    StaleActor(PlayerId),
    #[error("the assigned standalone transform requires the main hand")]
    UnsupportedTransformHand,
    #[error("the assigned standalone transform has no current held item")]
    NoHeldTransformItem,
    #[error("actual SDK held-item projection failed: {0:?}")]
    ItemProjection(SdkHostError),
    #[error("invalid mining event ABI fields: {0}")]
    Abi(#[from] EncodeError),
}

/// This conversion never guesses an event world/player, block name or XP.
/// The caller must bind facts from the actual planned transaction and live
/// identity before firing the hook.
pub fn block_break_event(
    official: &OfficialData,
    facts: BlockBreakFacts,
) -> Result<HostEvent, MiningEventError> {
    if facts.exp_to_drop < 0 {
        return Err(MiningEventError::InvalidExperience);
    }
    if facts.exp_to_drop != 0 {
        return Err(MiningEventError::UnsupportedExperience);
    }
    let block = official
        .block_id(facts.state)
        .ok_or(MiningEventError::UnknownBlockState(facts.state))?;
    let name = official
        .block_name(block)
        .ok_or(MiningEventError::UnknownBlockState(facts.state))?;
    // The actual W8 official owner admits only non-XP blocks in N2; even a
    // caller's zero numeric projection cannot override the block metadata.
    if official.block_drops_experience(block) {
        return Err(MiningEventError::UnsupportedExperience);
    }
    Ok(HostEvent::BlockBreakEvent(BlockBreakEvent {
        world: facts.world,
        pos: BlockCoord::new(facts.pos.x, facts.pos.y, facts.pos.z)?,
        block_id: NamespacedId::new(name)?,
        state_id: facts.state.0,
        player: facts.player,
        exp_to_drop: facts.exp_to_drop,
        drop_items: facts.drop_items,
    }))
}

/// WorldState::new is structural/unregistered. The actual W9 allocator
/// provides Some(NonZeroU64) for a live owner. Scope ID registration remains
/// the caller's live-world owner responsibility, never a fabricated number.
pub(super) fn world_incarnation_matches(view: FlowReadView<'_>, world: WorldRef) -> bool {
    view.world
        .world_incarnation()
        .is_some_and(|current| current.get() == world.generation())
}

/// Convert an actual, supported W4 main-hand transform candidate into its
/// single pre-event (R194/R274). Call only after plan_transform returns a
/// real plan. The runtime owner supplies its registered WorldRef; no new
/// world ID or incarnation is allocated here. The current admitted player
/// and held item are read from the actual owner, not a client assertion.
pub fn tool_transform_interact_event(
    official: &OfficialData,
    view: FlowReadView<'_>,
    world: WorldRef,
    player: PlayerId,
    conn_gen: ConnGen,
    candidate: TransformCandidate,
) -> Result<HostEvent, MiningEventError> {
    if !world_incarnation_matches(view, world) {
        return Err(MiningEventError::WorldIncarnationMismatch);
    }
    if candidate.hand != InteractionHand::MainHand {
        return Err(MiningEventError::UnsupportedTransformHand);
    }
    let record = view
        .players
        .get(player)
        .filter(|record| record.conn_gen() == conn_gen)
        .ok_or(MiningEventError::StaleActor(player))?;
    let held = record
        .inventory()
        .held_item()
        .ok_or(MiningEventError::NoHeldTransformItem)?;
    // Actual W6 owner R301/seq203 projection handles NamespacedId, damage,
    // bounds and all explicit component patch entries; do not duplicate it.
    let item =
        project_item_stack_spec(Some(held), official).map_err(MiningEventError::ItemProjection)?;
    let player = PlayerRef::from_host(*record.uuid().as_bytes(), record.conn_gen().0);
    Ok(HostEvent::PlayerInteractEvent(PlayerInteractEvent {
        player,
        world,
        action: INTERACT_ACTION_RIGHT_CLICK_BLOCK,
        hand: candidate.hand as u8,
        clicked_block: BlockCoord::new(candidate.target.x, candidate.target.y, candidate.target.z)?,
        block_face: candidate.face as u8,
        item,
    }))
}
