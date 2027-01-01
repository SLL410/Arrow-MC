//! Generic transaction order and post-commit recovery. Feature rules belong
//! in arrow-game and the vertical feature adapters, never in this pipeline.

mod executor;
mod pipeline;
mod post_commit;

pub use executor::CommitExecutor;
pub use pipeline::{FlowApplied, FlowOutcome, FlowRunner, PreEventHook};
pub use post_commit::{
    DispatchReport, IsolatedCommit, NeighborDelivery, PostCommitDispatcher, PostCommitSink,
    PostEventDelivery, PostEventHook, PostEventInvocation, PostEventReport, PublicationOrigin,
};

#[cfg(test)]
mod tests;

use crate::state::{
    entity::EntityStore,
    player::PlayerStore,
    shared::{SharedStore, SpatialChange},
    world::{ChunkTickStager, PreparedWorldAndSpatial, StagedWorldChange, WorldError, WorldState},
};
use arrow_game::{
    change::CommitMint,
    types::{BlockPos, BlockStateId},
};

/// The actual world owner provides move-only staged touched sections and
/// spatial buckets. R284 keeps the forwarding bridge in flow, not world.
pub type SpatialEdit = SpatialChange;

pub trait WorldSpatialStage {
    type Prepared: PreparedWorldSpatialCommit;
    fn set_block(&mut self, pos: BlockPos, state: BlockStateId) -> Result<(), WorldError>;
    fn stage_spatial_change(&mut self, edit: SpatialEdit) -> Result<(), WorldError>;
    fn prepare(self) -> Result<Self::Prepared, WorldError>;
}

pub trait PreparedWorldSpatialCommit {
    fn commit(self, mint: &CommitMint) -> StagedWorldChange;
}

impl<'a> WorldSpatialStage for ChunkTickStager<'a> {
    type Prepared = PreparedWorldAndSpatial<'a>;

    fn set_block(&mut self, pos: BlockPos, state: BlockStateId) -> Result<(), WorldError> {
        ChunkTickStager::set_block(self, pos, state)
    }

    fn stage_spatial_change(&mut self, edit: SpatialEdit) -> Result<(), WorldError> {
        ChunkTickStager::stage_spatial_change(self, edit)
    }

    fn prepare(self) -> Result<Self::Prepared, WorldError> {
        ChunkTickStager::prepare(self)
    }
}

impl PreparedWorldSpatialCommit for PreparedWorldAndSpatial<'_> {
    fn commit(self, mint: &CommitMint) -> StagedWorldChange {
        PreparedWorldAndSpatial::commit(self, mint)
    }
}

/// Short-lived immutable borrows of the real owners for callback snapshots.
#[derive(Clone, Copy)]
pub struct FlowReadView<'a> {
    pub world: &'a WorldState,
    pub players: &'a PlayerStore,
    pub entities: &'a EntityStore,
    pub shared: &'a SharedStore,
}
