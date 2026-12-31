use crate::item::ItemStack;
use crate::types::{DeterministicRng, EntityKey, Rotation, Vec3d};
pub use crate::types::{block_drop_velocity, player_toss_velocity};

/// Read-only item entity snapshot; never retained by the rules layer as game state.
#[derive(Clone, Debug, PartialEq)]
pub struct DropEntitySnapshot {
    pub entity: EntityKey,
    pub stack: ItemStack,
    pub position: Vec3d,
    pub velocity: Vec3d,
    pub pickup_delay: u16,
    pub age: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropSpawnKind {
    BlockBreak,
    PlayerToss { rotation: Rotation },
}

/// Produce a drop snapshot for a reserved entity key. The caller must resolve the
/// effective item limit from official data before passing the stack here.
/// The seeded RNG is borrowed so random draws remain deterministic and ordered.
pub fn plan_drop_spawn(
    entity: EntityKey,
    stack: ItemStack,
    position: Vec3d,
    kind: DropSpawnKind,
    max_stack: u16,
    rng: &mut DeterministicRng,
) -> Option<DropEntitySnapshot> {
    if !position.is_finite() || stack.count == 0 || stack.count > max_stack {
        return None;
    }
    let (velocity, pickup_delay) = match kind {
        DropSpawnKind::BlockBreak => (block_drop_velocity(rng), 10),
        DropSpawnKind::PlayerToss { rotation } => (player_toss_velocity(rotation, rng)?, 40),
    };
    Some(DropEntitySnapshot {
        entity,
        stack,
        position,
        velocity,
        pickup_delay,
        age: 0,
    })
}
