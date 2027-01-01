#![forbid(unsafe_code)]
//! Frozen N3 solid-voxel drop motion. The caller owns world reads and live
//! entity state. This is not the full vanilla fluid/shape/restitution system.

use thiserror::Error;

use crate::types::{BlockPos, Vec3d};

const HALF_WIDTH: f64 = 0.125;
const HEIGHT: f64 = 0.25;
const GRAVITY: f64 = 0.04;
const DRAG: f64 = 0.98;
const SNAP: f64 = 1e-5;
const HORIZONTAL_LIMIT: f64 = 30_000_000.0;
const VERTICAL_LIMIT: f64 = 20_000_000.0;
const MAX_SWEEP_CELLS: i64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DropPhysicsError {
    #[error("nonfinite item-drop position or velocity")]
    NonFiniteState,
    #[error("item-drop coordinates outside supported bounds")]
    OutOfBounds,
    #[error("item-drop collision read crossed unavailable world data")]
    UnloadedChunk,
    #[error("invalid supporting-block slipperiness")]
    InvalidSlipperiness,
}

/// Pure solid-voxel and friction view. Missing data is not air.
pub trait DropCollisionRead {
    fn is_solid(&self, pos: BlockPos) -> Option<bool>;
    fn block_slipperiness(&self, pos: BlockPos) -> Option<f64>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropPhysicsInput {
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub on_ground: bool,
    pub has_gravity: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropPhysicsStep {
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub on_ground: bool,
    pub moved: bool,
}

const MIN_OFFSET: [f64; 3] = [-HALF_WIDTH, 0.0, -HALF_WIDTH];
const MAX_OFFSET: [f64; 3] = [HALF_WIDTH, HEIGHT, HALF_WIDTH];

fn vector(v: Vec3d) -> [f64; 3] {
    [v.x, v.y, v.z]
}

fn vec3(v: [f64; 3]) -> Vec3d {
    Vec3d::new(v[0], v[1], v[2])
}

fn validate_bounds(v: [f64; 3]) -> Result<(), DropPhysicsError> {
    if v.iter().any(|c| !c.is_finite()) {
        return Err(DropPhysicsError::NonFiniteState);
    }
    if v[0].abs() > HORIZONTAL_LIMIT || v[2].abs() > HORIZONTAL_LIMIT || v[1].abs() > VERTICAL_LIMIT
    {
        return Err(DropPhysicsError::OutOfBounds);
    }
    Ok(())
}

/// Conversion only after finite/range validation; no saturated float cast.
fn cell(value: f64) -> Result<i32, DropPhysicsError> {
    if !value.is_finite() {
        return Err(DropPhysicsError::NonFiniteState);
    }
    let floored = value.floor();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&floored) {
        return Err(DropPhysicsError::OutOfBounds);
    }
    Ok(floored as i32)
}

#[derive(Clone, Copy)]
struct CellBox {
    min: [i32; 3],
    max: [i32; 3],
}

impl CellBox {
    /// Half-open AABB occupancy: a face touching an adjacent voxel without
    /// overlap is not inside that voxel. The support check is separate.
    fn at(pos: [f64; 3]) -> Result<Self, DropPhysicsError> {
        let mut min = [0; 3];
        let mut max = [0; 3];
        for (axis, coordinate) in pos.into_iter().enumerate() {
            min[axis] = cell(coordinate + MIN_OFFSET[axis])?;
            max[axis] = cell((coordinate + MAX_OFFSET[axis]).ceil() - 1.0)?;
        }
        Ok(Self { min, max })
    }

    fn plane(mut self, axis: usize, coordinate: i32) -> Self {
        self.min[axis] = coordinate;
        self.max[axis] = coordinate;
        self
    }

    /// Read the complete cross section, even after seeing a solid cell:
    /// an unavailable cell in the touched plane must still fail closed.
    fn any_solid(self, world: &dyn DropCollisionRead) -> Result<bool, DropPhysicsError> {
        let mut solid = false;
        for x in self.min[0]..=self.max[0] {
            for y in self.min[1]..=self.max[1] {
                for z in self.min[2]..=self.max[2] {
                    solid |= world
                        .is_solid(BlockPos::new(x, y, z))
                        .ok_or(DropPhysicsError::UnloadedChunk)?;
                }
            }
        }
        Ok(solid)
    }

    /// A block already intersecting the box is not a newly entered face.
    /// In this narrow model an overlap can exit toward the nearer face, but
    /// may not move deeper into the solid; no synthetic push-out velocity.
    fn blocks_overlap_motion(
        self,
        pos: [f64; 3],
        axis: usize,
        delta: f64,
        world: &dyn DropCollisionRead,
    ) -> Result<bool, DropPhysicsError> {
        let center = pos[axis] + (MIN_OFFSET[axis] + MAX_OFFSET[axis]) * 0.5;
        let mut blocked = false;
        for x in self.min[0]..=self.max[0] {
            for y in self.min[1]..=self.max[1] {
                for z in self.min[2]..=self.max[2] {
                    let solid = world
                        .is_solid(BlockPos::new(x, y, z))
                        .ok_or(DropPhysicsError::UnloadedChunk)?;
                    if solid {
                        let block_center = f64::from([x, y, z][axis]) + 0.5;
                        blocked |= (center < block_center && delta > 0.0)
                            || (center > block_center && delta < 0.0);
                    }
                }
            }
        }
        Ok(blocked)
    }
}

/// Bound the full requested half-open swept footprint per axis, including
/// the initial occupied cells, before querying the world. A nearby obstacle
/// cannot make an otherwise excessive displacement admissible.
fn validate_sweep(start: [f64; 3], target: [f64; 3]) -> Result<(), DropPhysicsError> {
    let start = CellBox::at(start)?;
    let target = CellBox::at(target)?;
    for (axis, start_min) in start.min.into_iter().enumerate() {
        let first = i64::from(start_min.min(target.min[axis]));
        let last = i64::from(start.max[axis].max(target.max[axis]));
        if last - first + 1 > MAX_SWEEP_CELLS {
            return Err(DropPhysicsError::OutOfBounds);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct AxisStep {
    position: f64,
    collided: bool,
}

/// Sweep only the newly entered face planes, nearest first, at the current
/// orthogonal footprint. This is linear in traveled cells and cannot tunnel
/// across solid or unavailable intermediate voxels when the destination is air.
/// Every plane is fully checked before stopping at the first solid plane.
fn resolve_axis(
    pos: [f64; 3],
    axis: usize,
    delta: f64,
    world: &dyn DropCollisionRead,
) -> Result<AxisStep, DropPhysicsError> {
    let target = pos[axis] + delta;
    let footprint = CellBox::at(pos)?;
    if footprint.blocks_overlap_motion(pos, axis, delta, world)? {
        return Ok(AxisStep {
            position: pos[axis],
            collided: true,
        });
    }
    if target == pos[axis] {
        return Ok(AxisStep {
            position: target,
            collided: false,
        });
    }

    let positive = delta > 0.0;
    let offset = if positive {
        MAX_OFFSET[axis]
    } else {
        MIN_OFFSET[axis]
    };
    let edge = pos[axis] + offset;
    let target_edge = target + offset;
    let (mut plane, last, direction) = if positive {
        (cell(edge.ceil())?, cell(target_edge.ceil() - 1.0)?, 1)
    } else {
        (cell(edge.floor() - 1.0)?, cell(target_edge)?, -1)
    };

    while (positive && plane <= last) || (!positive && plane >= last) {
        if footprint.plane(axis, plane).any_solid(world)? {
            let contact = if positive {
                f64::from(plane) - offset
            } else {
                f64::from(plane) + 1.0 - offset
            };
            let position = if positive {
                contact.max(pos[axis]).min(target)
            } else {
                contact.min(pos[axis]).max(target)
            };
            return Ok(AxisStep {
                position,
                collided: position != target,
            });
        }
        if plane == last {
            break;
        }
        plane = plane
            .checked_add(direction)
            .ok_or(DropPhysicsError::OutOfBounds)?;
    }
    Ok(AxisStep {
        position: target,
        collided: false,
    })
}

fn resting_support(pos: [f64; 3], world: &dyn DropCollisionRead) -> Result<bool, DropPhysicsError> {
    // A full solid cell supports feet only at its top face, not from an
    // arbitrarily distant block below an airborne drop.
    if pos[1] != pos[1].floor() {
        return Ok(false);
    }
    let below = cell(pos[1] - 1.0)?;
    CellBox::at(pos)?.plane(1, below).any_solid(world)
}

/// Pure deterministic motion for the frozen N3 full-solid voxel contract.
pub fn step_drop_physics(
    input: &DropPhysicsInput,
    world: &dyn DropCollisionRead,
) -> Result<DropPhysicsStep, DropPhysicsError> {
    let mut pos = vector(input.pos);
    let mut velocity = vector(input.velocity);
    validate_bounds(pos)?;
    validate_bounds(velocity)?;
    if input.has_gravity {
        velocity[1] -= GRAVITY;
    }
    // Validate the proposed center before any coordinate conversion.
    let target = [
        pos[0] + velocity[0],
        pos[1] + velocity[1],
        pos[2] + velocity[2],
    ];
    validate_bounds(target)?;
    validate_sweep(pos, target)?;

    let downward = velocity[1] < 0.0;
    let mut hit_down = false;
    for axis in [1, 0, 2] {
        let step = resolve_axis(pos, axis, velocity[axis], world)?;
        pos[axis] = step.position;
        if step.collided {
            hit_down |= axis == 1 && downward;
            velocity[axis] = 0.0;
        }
    }
    let on_ground = hit_down || (velocity[1] <= 0.0 && resting_support(pos, world)?);
    if on_ground {
        let support = BlockPos::new(cell(pos[0])?, cell(pos[1] - 0.500001)?, cell(pos[2])?);
        let slipperiness = world
            .block_slipperiness(support)
            .ok_or(DropPhysicsError::UnloadedChunk)?;
        if !slipperiness.is_finite() || slipperiness <= 0.0 || slipperiness > 1.0 {
            return Err(DropPhysicsError::InvalidSlipperiness);
        }
        let friction = DRAG * slipperiness;
        velocity[0] *= friction;
        velocity[2] *= friction;
        // R426: ordinary full-solid collision already zeroed its normal
        // velocity; no synthetic bounce from the pre-impact velocity.
        velocity[1] = 0.0;
    } else {
        for component in &mut velocity {
            *component *= DRAG;
        }
    }
    for component in &mut velocity {
        if component.abs() < SNAP {
            *component = 0.0;
        }
    }

    let pos = vec3(pos);
    let velocity = vec3(velocity);
    Ok(DropPhysicsStep {
        pos,
        velocity,
        on_ground,
        moved: pos != input.pos || velocity != input.velocity || on_ground != input.on_ground,
    })
}
