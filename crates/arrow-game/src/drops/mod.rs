//! Pure drop entity snapshots and N2 drop plans. The engine owns all live entities.

mod merge;
mod pickup;
mod spawn;

pub use merge::{plan_drop_merge, DropMergePlan};
pub use pickup::{plan_drop_pickup, DropPickupInput};
pub use spawn::{
    block_drop_velocity, plan_drop_spawn, player_toss_velocity, DropEntitySnapshot, DropSpawnKind,
};

#[cfg(test)]
mod tests;
