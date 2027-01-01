//! Drop timers, same-tick merge and player pickup through the common Flow.
//! Read-only N3 solid-voxel motion planning is separate from its authoritative
//! transaction and committed movement delivery.
mod motion;
mod tick;

pub use tick::{DropTickInterruption, DropTickReport, run_drop_tick};

use crate::{
    official::OfficialData,
    state::{entity::DropEntityRecord, world::WorldState},
};
use arrow_game::drops::physics::{
    DropCollisionRead, DropPhysicsError, DropPhysicsInput, DropPhysicsStep, step_drop_physics,
};
use arrow_game::types::{BlockId, BlockPos, BlockRead, EntityKey, ItemRead};
use arrow_world::block_props::{
    official_26_3::official_block_props_26_3, official_block_physics_26_3,
};

/// Authoritative block-level 26.3 friction read capability, keyed by the
/// actual resolved official block ID. No default or guessed value is supplied
/// by the drop feature.
pub trait DropSlipperinessRead {
    fn slipperiness(&self, block: BlockId) -> Option<f64>;
}

/// Borrow the pinned official block-level slipperiness table.
#[derive(Clone, Copy)]
pub struct OfficialDropSlipperiness<'a> {
    official: &'a OfficialData,
}

impl<'a> OfficialDropSlipperiness<'a> {
    pub const fn new(official: &'a OfficialData) -> Self {
        Self { official }
    }
}

impl DropSlipperinessRead for OfficialDropSlipperiness<'_> {
    fn slipperiness(&self, block: BlockId) -> Option<f64> {
        self.official.block_slipperiness(block)
    }
}

impl DropSlipperinessRead for OfficialData {
    fn slipperiness(&self, block: BlockId) -> Option<f64> {
        self.block_slipperiness(block)
    }
}

/// The pure N3 full-solid-voxel subset of the current world. Fluids and
/// partial/dynamic geometry are unavailable rather than treated as full
/// cubes or air. The pinned collision evidence is distinct from heightmap
/// motion tags and the older heuristic geometric classifier.
pub struct WorldCollisionRead<'a> {
    world: &'a WorldState,
    official: &'a OfficialData,
    slipperiness: &'a dyn DropSlipperinessRead,
}

impl<'a> WorldCollisionRead<'a> {
    pub fn new(
        world: &'a WorldState,
        official: &'a OfficialData,
        slipperiness: &'a dyn DropSlipperinessRead,
    ) -> Self {
        Self {
            world,
            official,
            slipperiness,
        }
    }

    pub fn from_official(world: &'a WorldState, official: &'a OfficialData) -> Self {
        Self::new(world, official, official)
    }

    fn collision_facts(&self, pos: BlockPos) -> Option<(BlockId, bool)> {
        // Missing chunk, outside world height, or unknown registered state is
        // not empty. Only a real WorldState read can supply the numeric ID.
        let state = self.world.block_state(pos)?;
        let block = self.official.block_id(state)?;
        let physics = official_block_physics_26_3(state.0)?;
        if physics.has_fluid() {
            return None;
        }
        if physics.is_air() {
            return Some((block, false));
        }
        let collision = official_block_props_26_3(usize::try_from(state.0).ok()?)?;
        // The compiled support cache proves a non-dynamic state. The full
        // shape evidence must agree with the independent pinned collision
        // flag; neither a false full-shape bit nor heightmap motion alone
        // proves an empty or full voxel.
        if !physics.has_cached_support() {
            return None;
        }
        match (
            collision.has_collision(),
            collision.is_full_cube_collision(),
            physics.full_collision_in_empty_context(),
        ) {
            (false, false, false) => Some((block, false)),
            (true, true, true) => Some((block, true)),
            _ => None,
        }
    }
}

impl DropCollisionRead for WorldCollisionRead<'_> {
    fn is_solid(&self, pos: BlockPos) -> Option<bool> {
        self.collision_facts(pos).map(|(_, solid)| solid)
    }

    fn block_slipperiness(&self, pos: BlockPos) -> Option<f64> {
        let (block, _) = self.collision_facts(pos)?;
        self.slipperiness.slipperiness(block)
    }
}

/// Candidate only: the exact live key, motion preimage and pure postimage.
/// These values are not a prepared transaction, receipt or durable change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DropMotionPlan {
    pub entity: EntityKey,
    pub before: DropPhysicsInput,
    pub after: DropPhysicsStep,
}

/// Plan from the actual borrowed drop record and explicit motion flags.
/// N3 ordinary item drops use the stored collision result and always have
/// gravity; restored drops rederive ground contact on their first motion tick.
/// Unknown world or friction remains unavailable. A fresh single-owner plan
/// must enter the generation-fenced CommitExecutor before any other mutation.
pub fn plan_drop_motion(
    world: &WorldCollisionRead<'_>,
    drop: &DropEntityRecord,
    on_ground: bool,
    has_gravity: bool,
) -> Result<Option<DropMotionPlan>, DropPhysicsError> {
    let before = DropPhysicsInput {
        pos: drop.pos,
        velocity: drop.velocity,
        on_ground,
        has_gravity,
    };
    let after = step_drop_physics(&before, world)?;
    Ok(after.moved.then_some(DropMotionPlan {
        entity: drop.key,
        before,
        after,
    }))
}

#[cfg(test)]
mod tests;
