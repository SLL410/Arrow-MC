use super::*;

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn push_px_box(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    x0: f64,
    y0: f64,
    z0: f64,
    x1: f64,
    y1: f64,
    z1: f64,
) {
    let fx = f64::from(bx);
    let fy = f64::from(by);
    let fz = f64::from(bz);
    out.push(WorldAabb::new(
        DVec3::new(fx + x0 * PX, fy + y0 * PX, fz + z0 * PX),
        DVec3::new(fx + x1 * PX, fy + y1 * PX, fz + z1 * PX),
    ));
}

/// Expands a [`BlockCollisionShape`] at integer block `(bx, by, bz)` into world-space AABBs.
pub fn push_shape_aabbs(
    bx: i32,
    by: i32,
    bz: i32,
    shape: BlockCollisionShape,
    out: &mut Vec<WorldAabb>,
) {
    match shape {
        BlockCollisionShape::Empty => {}
        BlockCollisionShape::FullCube => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Bottom) => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 8.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Top) => {
            push_px_box(out, bx, by, bz, 0.0, 8.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::Slab(SlabKind::Double) => {
            push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 16.0);
        }
        BlockCollisionShape::PartialColumn { height_sixteenths } => {
            push_px_box(
                out,
                bx,
                by,
                bz,
                0.0,
                0.0,
                0.0,
                16.0,
                f64::from(height_sixteenths),
                16.0,
            );
        }
        BlockCollisionShape::Snow { layers } => {
            // Verified against 26.3 SnowLayerBlock.getCollisionShape: SHAPES[layers - 1]
            // (layers=1 is passable; layers=2..=8 is (layers-1)*2/16).
            if layers > 1 {
                let h = f64::from((layers.min(8) - 1) * 2);
                push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, h, 16.0);
            }
        }
        BlockCollisionShape::Lantern { hanging } => {
            // Verified against 26.3 LanternBlock.SHAPE_STANDING / SHAPE_HANGING.
            let y_off = if hanging { 1.0 } else { 0.0 };
            push_px_box(out, bx, by, bz, 5.0, y_off, 5.0, 11.0, 7.0 + y_off, 11.0);
            push_px_box(
                out,
                bx,
                by,
                bz,
                6.0,
                7.0 + y_off,
                6.0,
                10.0,
                9.0 + y_off,
                10.0,
            );
        }
        BlockCollisionShape::Chain { axis } => {
            // Verified against 26.3 ChainBlock: centered 3x3x16 rod.
            match axis {
                BlockAxis::Y => push_px_box(out, bx, by, bz, 6.5, 0.0, 6.5, 9.5, 16.0, 9.5),
                BlockAxis::X => push_px_box(out, bx, by, bz, 0.0, 6.5, 6.5, 16.0, 9.5, 9.5),
                BlockAxis::Z => push_px_box(out, bx, by, bz, 6.5, 6.5, 0.0, 9.5, 9.5, 16.0),
            }
        }
        BlockCollisionShape::Fence {
            north,
            south,
            east,
            west,
        } => {
            // Verified against 26.3 FenceBlock: 4px post + 4px arms, 1.5 blocks (24px) tall.
            push_px_box(out, bx, by, bz, 6.0, 0.0, 6.0, 10.0, 24.0, 10.0);
            if north {
                push_px_box(out, bx, by, bz, 6.0, 0.0, 0.0, 10.0, 24.0, 6.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 6.0, 0.0, 10.0, 10.0, 24.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 6.0, 6.0, 24.0, 10.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 10.0, 0.0, 6.0, 16.0, 24.0, 10.0);
            }
        }
        BlockCollisionShape::FenceGate { facing, open } => {
            if !open {
                match facing {
                    CardinalDir::North | CardinalDir::South => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 6.0, 16.0, 24.0, 10.0);
                    }
                    CardinalDir::East | CardinalDir::West => {
                        push_px_box(out, bx, by, bz, 6.0, 0.0, 0.0, 10.0, 24.0, 16.0);
                    }
                }
            }
        }
        BlockCollisionShape::Wall {
            up,
            north,
            south,
            east,
            west,
        } => {
            // Official WallBlock.makeShapes(24,24): optional 8px
            // center post and each 6px arm extends 11px from its edge.
            // Do not shorten an arm to the center: UP=false is a real
            // state and no post fills the omitted half-width.
            if up {
                push_px_box(out, bx, by, bz, 4.0, 0.0, 4.0, 12.0, 24.0, 12.0);
            }
            if north {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 0.0, 11.0, 24.0, 11.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 5.0, 11.0, 24.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 5.0, 11.0, 24.0, 11.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 5.0, 0.0, 5.0, 16.0, 24.0, 11.0);
            }
        }
        BlockCollisionShape::Door {
            facing,
            open,
            hinge_right,
        } => {
            // Verified against 26.3 DoorBlock.getShape: 3/16 thin slab rotated by facing/open/hinge.
            let dir = if open {
                if hinge_right {
                    facing.counter_clockwise()
                } else {
                    facing.clockwise()
                }
            } else {
                facing
            };
            match dir {
                CardinalDir::North => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 13.0, 16.0, 16.0, 16.0);
                }
                CardinalDir::South => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 3.0);
                }
                CardinalDir::East => {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 3.0, 16.0, 16.0);
                }
                CardinalDir::West => {
                    push_px_box(out, bx, by, bz, 13.0, 0.0, 0.0, 16.0, 16.0, 16.0);
                }
            }
        }
        BlockCollisionShape::Trapdoor { facing, top, open } => {
            if !open {
                if top {
                    push_px_box(out, bx, by, bz, 0.0, 13.0, 0.0, 16.0, 16.0, 16.0);
                } else {
                    push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 3.0, 16.0);
                }
            } else {
                match facing {
                    CardinalDir::North => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 13.0, 16.0, 16.0, 16.0);
                    }
                    CardinalDir::South => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 16.0, 16.0, 3.0);
                    }
                    CardinalDir::East => {
                        push_px_box(out, bx, by, bz, 0.0, 0.0, 0.0, 3.0, 16.0, 16.0);
                    }
                    CardinalDir::West => {
                        push_px_box(out, bx, by, bz, 13.0, 0.0, 0.0, 16.0, 16.0, 16.0);
                    }
                }
            }
        }
        BlockCollisionShape::ThinCross {
            north,
            south,
            east,
            west,
        } => {
            push_px_box(out, bx, by, bz, 7.0, 0.0, 7.0, 9.0, 16.0, 9.0);
            if north {
                push_px_box(out, bx, by, bz, 7.0, 0.0, 0.0, 9.0, 16.0, 7.0);
            }
            if south {
                push_px_box(out, bx, by, bz, 7.0, 0.0, 9.0, 9.0, 16.0, 16.0);
            }
            if west {
                push_px_box(out, bx, by, bz, 0.0, 0.0, 7.0, 7.0, 16.0, 9.0);
            }
            if east {
                push_px_box(out, bx, by, bz, 9.0, 0.0, 7.0, 16.0, 16.0, 9.0);
            }
        }
        BlockCollisionShape::Stairs { facing, top, shape } => {
            // Base half slab
            let (base_y0, base_y1, step_y0, step_y1) = if top {
                (8.0, 16.0, 0.0, 8.0)
            } else {
                (0.0, 8.0, 8.0, 16.0)
            };
            push_px_box(out, bx, by, bz, 0.0, base_y0, 0.0, 16.0, base_y1, 16.0);

            match shape {
                StairShape::Straight => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                }
                StairShape::InnerLeft => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                    push_stair_half(
                        out,
                        bx,
                        by,
                        bz,
                        facing.counter_clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
                StairShape::InnerRight => {
                    push_stair_half(out, bx, by, bz, facing, step_y0, step_y1);
                    push_stair_half(out, bx, by, bz, facing.clockwise(), step_y0, step_y1);
                }
                StairShape::OuterLeft => {
                    push_stair_octant(
                        out,
                        bx,
                        by,
                        bz,
                        facing,
                        facing.counter_clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
                StairShape::OuterRight => {
                    push_stair_octant(
                        out,
                        bx,
                        by,
                        bz,
                        facing,
                        facing.clockwise(),
                        step_y0,
                        step_y1,
                    );
                }
            }
        }
    }
}

pub(super) fn push_stair_half(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    dir: CardinalDir,
    y0: f64,
    y1: f64,
) {
    match dir {
        CardinalDir::North => push_px_box(out, bx, by, bz, 0.0, y0, 0.0, 16.0, y1, 8.0),
        CardinalDir::South => push_px_box(out, bx, by, bz, 0.0, y0, 8.0, 16.0, y1, 16.0),
        CardinalDir::West => push_px_box(out, bx, by, bz, 0.0, y0, 0.0, 8.0, y1, 16.0),
        CardinalDir::East => push_px_box(out, bx, by, bz, 8.0, y0, 0.0, 16.0, y1, 16.0),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_stair_octant(
    out: &mut Vec<WorldAabb>,
    bx: i32,
    by: i32,
    bz: i32,
    dir_a: CardinalDir,
    dir_b: CardinalDir,
    y0: f64,
    y1: f64,
) {
    let (mut x0, mut x1, mut z0, mut z1) = (0.0, 16.0, 0.0, 16.0);
    for dir in [dir_a, dir_b] {
        match dir {
            CardinalDir::North => z1 = 8.0,
            CardinalDir::South => z0 = 8.0,
            CardinalDir::West => x1 = 8.0,
            CardinalDir::East => x0 = 8.0,
        }
    }
    push_px_box(out, bx, by, bz, x0, y0, z0, x1, y1, z1);
}
