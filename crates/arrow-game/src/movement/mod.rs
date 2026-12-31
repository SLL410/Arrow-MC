//! Pure, bounded player movement planning.

mod plan;

pub use plan::{
    FALL_FLYING_MAX_STEP_SQUARED, MoveInput, MovementRead, WALKING_MAX_STEP_SQUARED, plan_move,
};

#[cfg(test)]
mod tests;
