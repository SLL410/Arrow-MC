//! Pure, ordered NC/PP neighbor work. The single tick owner runs callbacks
//! outside transactions; this module never invokes a rule or mutates terrain.

#![forbid(unsafe_code)]

use crate::types::BlockPos;

mod queue;
pub use queue::{NeighborEnqueueError, NeighborQueue};

/// Block-change (NC) and shape-change (PP) remain distinct work kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeighborKind {
    BlockChanged,
    ShapeChanged,
}

/// One explicitly addressed neighbor job, not a committed transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeighborUpdate {
    pub source: BlockPos,
    pub target: BlockPos,
    pub kind: NeighborKind,
    pub depth: u16,
}

/// Bounds on a flat tick-owned queue; no recursive rule execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeighborPumpConfig {
    pub max_depth: u16,
    pub max_updates_per_tick: usize,
    pub max_queue_capacity: usize,
}

impl Default for NeighborPumpConfig {
    fn default() -> Self {
        Self {
            max_depth: 512,
            max_updates_per_tick: 1024,
            max_queue_capacity: 65_536,
        }
    }
}

/// MC 26.3 NeighborUpdater.UPDATE_ORDER: WEST, EAST, DOWN, UP, NORTH, SOUTH.
/// Verified from the pinned official class initializer, not enum ordinal order.
const UPDATE_OFFSETS: [(i32, i32, i32); 6] = [
    (-1, 0, 0),
    (1, 0, 0),
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
];

/// A representable source may have an unrepresentable adjacent coordinate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeighborExpandError {
    CoordinateOverflow { source: BlockPos },
}

/// Expand all six targets atomically. If any coordinate cannot be represented,
/// the caller receives no targets and may reject the operation explicitly.
pub fn expand_neighbors(
    source: BlockPos,
    kind: NeighborKind,
    next_depth: u16,
) -> Result<[NeighborUpdate; 6], NeighborExpandError> {
    let offsets = UPDATE_OFFSETS.map(|(dx, dy, dz)| {
        source.offset(dx, dy, dz).map(|target| NeighborUpdate {
            source,
            target,
            kind,
            depth: next_depth,
        })
    });
    let [
        Some(west),
        Some(east),
        Some(down),
        Some(up),
        Some(north),
        Some(south),
    ] = offsets
    else {
        return Err(NeighborExpandError::CoordinateOverflow { source });
    };
    Ok([west, east, down, up, north, south])
}
