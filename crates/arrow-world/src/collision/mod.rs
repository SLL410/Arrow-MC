//! Shared AABB collision detection, fluid contact checks, and 3D raycast LOS engine.
//!
//! Used uniformly by player movement validation, mob physics/pathfinding, and
//! combat line-of-sight wall occlusion checks.

mod grid;
mod shapes;
mod sweep;
#[cfg(test)]
mod tests;

pub use grid::{ChunkCollisionData, CollisionSection, WorldCollisionGrid};
pub use shapes::push_shape_aabbs;
pub use sweep::{
    BlockStateRead, block_aabbs_in, check_fluid_contacts_in, is_solid_in, move_aabb_in,
    raycast_los_in,
};

use shapes::*;

use std::collections::HashMap;

use glam::{DVec3, IVec3};
use rayon::prelude::*;

use crate::anvil::{DecodedBlockSection, DecodedChunk};
use crate::block_props::{
    BlockAxis, BlockCollisionShape, CardinalDir, SlabKind, StairShape, block_meta,
};
use crate::types::{
    MAX_Y, MIN_SECTION_Y, MIN_Y, SECTION_COUNT, SECTION_VOLUME, section_block_index,
};

pub(super) const COLLISION_EPS: f64 = 1e-7;
pub(super) const PX: f64 = 1.0 / 16.0;

// ============================================================================
// Public Collision & Raycast Data Types
// ============================================================================

/// Axis-aligned bounding box in world-space coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldAabb {
    pub min: DVec3,
    pub max: DVec3,
}

impl WorldAabb {
    #[inline]
    #[must_use]
    pub const fn new(min: DVec3, max: DVec3) -> Self {
        Self { min, max }
    }

    /// Creates a standard standing Minecraft player AABB (`0.6 x 1.8 x 0.6`) centered at foot `pos`.
    #[inline]
    #[must_use]
    pub fn from_player_pos(pos: DVec3) -> Self {
        Self {
            min: DVec3::new(pos.x - 0.3, pos.y, pos.z - 0.3),
            max: DVec3::new(pos.x + 0.3, pos.y + 1.8, pos.z + 0.3),
        }
    }

    /// Creates an AABB centered horizontally on `foot_pos` with given `width` and `height`.
    #[inline]
    #[must_use]
    pub fn from_foot_pos(foot_pos: DVec3, width: f64, height: f64) -> Self {
        let half = width * 0.5;
        Self {
            min: DVec3::new(foot_pos.x - half, foot_pos.y, foot_pos.z - half),
            max: DVec3::new(foot_pos.x + half, foot_pos.y + height, foot_pos.z + half),
        }
    }

    /// Bottom-center foot position of this AABB.
    #[inline]
    #[must_use]
    pub fn foot_position(&self) -> DVec3 {
        DVec3::new(
            (self.min.x + self.max.x) * 0.5,
            self.min.y,
            (self.min.z + self.max.z) * 0.5,
        )
    }

    #[inline]
    #[must_use]
    pub fn translated(&self, delta: DVec3) -> Self {
        Self {
            min: self.min + delta,
            max: self.max + delta,
        }
    }

    #[inline]
    #[must_use]
    pub fn deflated(&self, margin: f64) -> Self {
        let v = DVec3::splat(margin);
        Self {
            min: self.min + v,
            max: self.max - v,
        }
    }

    #[inline]
    #[must_use]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min.x < other.max.x
            && self.max.x > other.min.x
            && self.min.y < other.max.y
            && self.max.y > other.min.y
            && self.min.z < other.max.z
            && self.max.z > other.min.z
    }
}

/// Outcome of a swept AABB movement query (`WorldCollisionGrid::move_aabb`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveOutcome {
    /// Resulting entity foot position (`aabb.foot_position() + delta_applied`).
    pub position: DVec3,
    /// Actual displacement applied after collision clipping and optional step-up.
    pub delta_applied: DVec3,
    /// True if resting on a solid surface beneath the AABB.
    pub on_ground: bool,
    pub collided_x: bool,
    pub collided_y: bool,
    pub collided_z: bool,
    /// True if the entity automatically stepped onto a low ledge (`<= step_height`).
    pub stepped_up: bool,
}

/// Fluid overlap summary for an entity AABB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FluidContacts {
    pub in_water: bool,
    pub in_lava: bool,
}

/// Nearest solid collision surface intersected by a line-of-sight raycast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaycastHit {
    /// Distance from ray `origin` to intersection point.
    pub distance: f64,
    /// World-space intersection coordinates.
    pub pos: DVec3,
    /// Integer coordinates `(x, y, z)` of the hit block.
    pub block: (i32, i32, i32),
    /// Outward integer unit face normal of the hit box surface.
    pub normal: IVec3,
}

// ============================================================================
// Compact Immutable Collision Grid
// ============================================================================
