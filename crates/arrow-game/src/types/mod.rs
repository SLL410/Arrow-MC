//! Shared value types, narrow read-only views, and deterministic rule helpers.

mod footprint;
mod id;
mod rng;
mod velocity;
mod views;

pub use footprint::Footprint;
pub use id::{
    BlockEntityGen, BlockId, BlockPos, BlockStateId, ChunkPos, ChunkRev, ConnGen, EnchantId,
    EntityGen, EntityId, EntityKey, EntityTypeId, GameMode, InventoryRev, ItemId, LocalPos,
    MobEffectId, PlayerId, Rotation, SaveGen, Vec3d, WorldRev,
};
pub use rng::DeterministicRng;
pub use velocity::{block_drop_velocity, player_toss_velocity};
pub use views::{BlockRead, CountingBlockRead, ItemRead, PlayerRead, ToolInfo, ToolKind, ToolTier};

#[cfg(test)]
mod tests;
