use super::*;
use crate::block_props::resolve_block_state_id;

#[test]
fn s11n_collision_shapes_fence_slab_soul_sand_and_nonsolid_263() {
    let state = |name, props: &[(&str, &str)]| resolve_block_state_id(name, props).unwrap();
    let mut chunk = DecodedChunk::empty(0, 0);
    let cases = [
        (0, state("minecraft:stone", &[])),
        (1, state("minecraft:stone_slab", &[("type", "bottom")])),
        (2, state("minecraft:stone_slab", &[("type", "top")])),
        (3, state("minecraft:stone_slab", &[("type", "double")])),
        (
            4,
            state(
                "minecraft:oak_fence",
                &[
                    ("north", "true"),
                    ("south", "false"),
                    ("east", "false"),
                    ("west", "false"),
                ],
            ),
        ),
        (
            5,
            state(
                "minecraft:cobblestone_wall",
                &[
                    ("up", "false"),
                    ("north", "low"),
                    ("south", "none"),
                    ("east", "none"),
                    ("west", "none"),
                ],
            ),
        ),
        (
            6,
            state(
                "minecraft:cobblestone_wall",
                &[
                    ("up", "false"),
                    ("north", "none"),
                    ("south", "none"),
                    ("east", "none"),
                    ("west", "none"),
                ],
            ),
        ),
        (7, state("minecraft:soul_sand", &[])),
        (8, state("minecraft:honey_block", &[])),
        (9, state("minecraft:poppy", &[])),
        (10, state("minecraft:water", &[("level", "0")])),
        (11, state("minecraft:torch", &[])),
        (12, state("minecraft:oak_sign", &[])),
        (13, state("minecraft:oak_fence_gate", &[("open", "true")])),
        (14, state("minecraft:oak_leaves", &[])),
        (15, state("minecraft:scaffolding", &[])),
    ];
    for (x, id) in cases {
        chunk.set_block(x, 65, 0, id);
    }
    let mut grid = WorldCollisionGrid::new();
    grid.insert_chunk(0, 0, ChunkCollisionData::from_decoded_chunk(&chunk));
    let boxes = |x| {
        let mut boxes = Vec::new();
        grid.block_aabbs(x, 65, 0, &mut boxes);
        boxes
    };
    let one = |x, min: DVec3, max: DVec3| {
        let b = boxes(x);
        assert_eq!(b.len(), 1, "x={x}");
        let offset = DVec3::new(f64::from(x), 65.0, 0.0);
        assert_eq!(b[0].min - offset, min);
        assert_eq!(b[0].max - offset, max);
    };
    one(0, DVec3::ZERO, DVec3::ONE);
    one(1, DVec3::ZERO, DVec3::new(1.0, 0.5, 1.0));
    one(2, DVec3::new(0.0, 0.5, 0.0), DVec3::ONE);
    one(3, DVec3::ZERO, DVec3::ONE);
    assert_eq!(
        boxes(4).iter().map(|b| b.max.y).reduce(f64::max),
        Some(66.5)
    );
    one(
        5,
        DVec3::new(5.0 / 16.0, 0.0, 0.0),
        DVec3::new(11.0 / 16.0, 1.5, 11.0 / 16.0),
    );
    assert!(boxes(6).is_empty() && !grid.is_solid(6, 65, 0));
    one(7, DVec3::ZERO, DVec3::new(1.0, 14.0 / 16.0, 1.0));
    one(
        8,
        DVec3::new(1.0 / 16.0, 0.0, 1.0 / 16.0),
        DVec3::new(15.0 / 16.0, 15.0 / 16.0, 15.0 / 16.0),
    );
    for x in [9, 10, 11, 12, 13] {
        assert!(boxes(x).is_empty() && !grid.is_solid(x, 65, 0));
    }
    // Leaves have ordinary collision; scaffolding is context-sensitive
    // in Java and the current context-free API cannot model standing.
    one(14, DVec3::ZERO, DVec3::ONE);
    assert!(boxes(15).is_empty());
    assert!(
        grid.raycast_los(DVec3::new(8.01, 66.0, 0.5), DVec3::new(8.01, 64.9, 0.5))
            .is_none()
    );
    let hit = grid
        .raycast_los(DVec3::new(8.5, 66.0, 0.5), DVec3::new(8.5, 64.9, 0.5))
        .unwrap();
    assert_eq!(hit.pos.y, 65.0 + 15.0 / 16.0);
    assert!(
        grid.raycast_los(DVec3::splat(f64::NAN), DVec3::ZERO)
            .is_none()
    );
    assert!(
        grid.raycast_los(
            DVec3::new(f64::from(i32::MAX) + 0.25, 70.0, 0.0),
            DVec3::new(f64::from(i32::MAX) + 0.75, 70.0, 0.0)
        )
        .is_none()
    );
}
