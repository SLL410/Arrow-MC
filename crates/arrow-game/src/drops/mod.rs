//! Pure drop entity snapshots and N2 drop plans. The engine owns all live entities.

mod merge;
pub mod physics;
mod pickup;
mod spawn;

pub use merge::{DropMergePlan, plan_drop_merge};
pub use physics::{
    DropCollisionRead, DropPhysicsError, DropPhysicsInput, DropPhysicsStep, step_drop_physics,
};
pub use pickup::{DropPickupInput, plan_drop_pickup};
pub use spawn::{
    DropEntitySnapshot, DropSpawnKind, block_drop_velocity, plan_drop_spawn, player_toss_velocity,
};

#[cfg(test)]
mod tests;
