//! Single-tick-thread world owner. Validated transaction operations stage
//! here; snapshots are immutable inputs for background work. No receipt is
//! issued here, and no mutable chunk/section reference leaves the owner.
//! Verify with `cargo test --locked -p arrow-engine --lib state::world::`.

mod chunk;
mod metrics;
mod spatial;
mod stager;

pub use chunk::{
    BlockEntityData, Chunk, ChunkSection, ChunkSnapshot, LightResult, LightRevisionStamp,
    SECTION_COUNT, SECTION_VOLUME,
};
pub use metrics::ChunkMetrics;
pub use spatial::{
    SpatialCellGrid, SpatialChange, SpatialEntry, SpatialError, SpatialId, SpatialQuery,
};
pub use stager::{ChunkTickStager, PreparedWorldAndSpatial, StagedWorldChange};

mod background;
mod store;

pub use background::{
    BackgroundCompletion, BackgroundJob, BackgroundKind, BackgroundRequest, BackgroundTicket,
    LightSection, LightSections,
};
pub use store::{ChunkWireSnapshot, WorldIncarnationAllocator, WorldState};

use arrow_game::types::BlockStateId;
#[cfg(test)]
use arrow_game::types::LocalPos;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldError {
    InvalidBlockPosition,
    InvalidSectionCount,
    InvalidLightData,
    UnloadedChunk,
    AlreadyLoaded,
    MissingBlockEntityDisposition,
    MissingBlockEntity,
    NotAContainer,
    InvalidContainerSlot,
    RevisionExhausted,
    IncarnationExhausted,
    StartupRestoreClosed,
    DuplicateChunkRestore,
    InvalidPersistenceSchema,
    InvalidChunkPosition,
    InvalidFlatLayers,
    InvalidBiomeRegistryId,
    UnknownOfficialBlockState(BlockStateId),
    UnsupportedBaseBlockEntity,
    Spatial(SpatialError),
}

#[cfg(test)]
mod tests;
