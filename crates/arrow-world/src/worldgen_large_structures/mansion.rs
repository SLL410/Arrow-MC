use super::*;
use crate::block_props::{BlockMirror, BlockRotation};
use crate::worldgen::{AssetResult, LegacyWorldgenRandom, WorldgenAssets, WorldgenRandom};
use crate::worldgen_p1::{P1Box, TemplateTransform};

// WoodlandMansionPieces.MansionGrid's 11x11 integer grid; out-of-bounds
// always returns the native blocked value 5, and writes outside are ignored.
#[derive(Debug, Clone)]
pub struct MansionSimpleGrid {
    cells: [[u32; 11]; 11],
}
impl MansionSimpleGrid {
    fn new() -> Self {
        Self {
            cells: [[0; 11]; 11],
        }
    }
    pub fn get(&self, x: i32, z: i32) -> u32 {
        if (0..11).contains(&x) && (0..11).contains(&z) {
            self.cells[z as usize][x as usize]
        } else {
            5
        }
    }
    fn set(&mut self, x: i32, z: i32, value: u32) {
        if (0..11).contains(&x) && (0..11).contains(&z) {
            self.cells[z as usize][x as usize] = value;
        }
    }
    fn rect(&mut self, x: i32, z: i32, x2: i32, z2: i32, value: u32) {
        for j in z..=z2 {
            for i in x..=x2 {
                self.set(i, j, value);
            }
        }
    }
    fn set_if(&mut self, x: i32, z: i32, expected: u32, value: u32) {
        if self.get(x, z) == expected {
            self.set(x, z, value);
        }
    }
    fn house(&self, x: i32, z: i32) -> bool {
        (1..=4).contains(&self.get(x, z))
    }
    fn edges_to(&self, x: i32, z: i32, value: u32) -> bool {
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .into_iter()
            .any(|(a, b)| self.get(x + a, z + b) == value)
    }
}
pub const MANSION_ROOM_ID_MASK: u32 = 65_535;
pub const MANSION_ROOM_SIZE_MASK: u32 = 983_040;
pub const MANSION_ROOM_1X1: u32 = 65_536;
pub const MANSION_ROOM_1X2: u32 = 131_072;
pub const MANSION_ROOM_2X2: u32 = 262_144;
pub const MANSION_ROOM_ORIGIN: u32 = 1_048_576;
pub const MANSION_ROOM_DOOR: u32 = 2_097_152;
pub const MANSION_ROOM_STAIRS: u32 = 4_194_304;
pub const MANSION_ROOM_LANDING: u32 = 8_388_608;
#[derive(Debug)]
pub struct MansionGridTopology {
    pub rotation: BlockRotation,
    pub base_grid: MansionSimpleGrid,
    pub third_floor_grid: MansionSimpleGrid,
    pub floor_rooms: [MansionSimpleGrid; 3],
    rng_after_grid: LegacyWorldgenRandom,
}
impl MansionGridTopology {
    /// Exact continuing start stream after the three floor room pairing
    /// passes. A native-equivalent MansionPiecePlacer must consume this
    /// stream in the source order, not reseed it or guess template names.
    pub fn into_placement_rng(self) -> LegacyWorldgenRandom {
        self.rng_after_grid
    }
    /// Run Mojang's `MansionPiecePlacer::createMansion` across the 3-floor
    /// `MansionGrid` to emit exact chunk-clippable template intents.
    pub fn into_placement_plan(
        self,
        assets: &WorldgenAssets,
        start_pos: [i32; 3],
    ) -> AssetResult<LargeStructurePlacementPlan> {
        place_woodland_mansion(assets, self, start_pos)
    }
}
pub(super) fn mansion_counterclockwise(dir: LargeDirection) -> LargeDirection {
    match dir {
        LargeDirection::North => LargeDirection::West,
        LargeDirection::West => LargeDirection::South,
        LargeDirection::South => LargeDirection::East,
        LargeDirection::East => LargeDirection::North,
    }
}
pub(super) fn mansion_rotate_dir(rot: BlockRotation, dir: LargeDirection) -> LargeDirection {
    match rot {
        BlockRotation::None => dir,
        BlockRotation::Clockwise90 => mansion_clockwise(dir),
        BlockRotation::Clockwise180 => mansion_opposite(dir),
        BlockRotation::Counterclockwise90 => mansion_counterclockwise(dir),
    }
}
pub(super) fn mansion_combine_rot(a: BlockRotation, b: BlockRotation) -> BlockRotation {
    let idx = |r| match r {
        BlockRotation::None => 0usize,
        BlockRotation::Clockwise90 => 1,
        BlockRotation::Clockwise180 => 2,
        BlockRotation::Counterclockwise90 => 3,
    };
    [
        BlockRotation::None,
        BlockRotation::Clockwise90,
        BlockRotation::Clockwise180,
        BlockRotation::Counterclockwise90,
    ][(idx(a) + idx(b)) % 4]
}
pub(super) fn mansion_pos_rel(
    pos: [i32; 3],
    dir: LargeDirection,
    dist: i32,
) -> AssetResult<[i32; 3]> {
    let [dx, dz] = mansion_step(dir);
    let ox = dx
        .checked_mul(dist)
        .ok_or_else(|| fail("mansion relative x overflow"))?;
    let oz = dz
        .checked_mul(dist)
        .ok_or_else(|| fail("mansion relative z overflow"))?;
    Ok([add(pos[0], ox)?, pos[1], add(pos[2], oz)?])
}
pub(super) fn mansion_pos_above(pos: [i32; 3], dy: i32) -> AssetResult<[i32; 3]> {
    Ok([pos[0], add(pos[1], dy)?, pos[2]])
}
pub(super) fn mansion_pos_rotate(pos: [i32; 3], rot: BlockRotation) -> AssetResult<[i32; 3]> {
    let neg = |v: i32| {
        v.checked_neg()
            .ok_or_else(|| fail("mansion rotate overflow"))
    };
    match rot {
        BlockRotation::None => Ok(pos),
        BlockRotation::Clockwise90 => Ok([neg(pos[2])?, pos[1], pos[0]]),
        BlockRotation::Clockwise180 => Ok([neg(pos[0])?, pos[1], neg(pos[2])?]),
        BlockRotation::Counterclockwise90 => Ok([pos[2], pos[1], neg(pos[0])?]),
    }
}
pub(super) fn mansion_zero_with_transform(
    pos: [i32; 3],
    mirror: BlockMirror,
    rot: BlockRotation,
    size_x: i32,
    size_z: i32,
) -> AssetResult<[i32; 3]> {
    let sx = size_x - 1;
    let sz = size_z - 1;
    let mx = if mirror == BlockMirror::FrontBack {
        sx
    } else {
        0
    };
    let mz = if mirror == BlockMirror::LeftRight {
        sz
    } else {
        0
    };
    let (dx, dz) = match rot {
        BlockRotation::None => (mx, mz),
        BlockRotation::Clockwise90 => (sz - mz, mx),
        BlockRotation::Clockwise180 => (sx - mx, sz - mz),
        BlockRotation::Counterclockwise90 => (mz, sx - mx),
    };
    Ok([add(pos[0], dx)?, pos[1], add(pos[2], dz)?])
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MansionDoorDir {
    Horizontal(LargeDirection),
    Up,
}
pub(super) struct MansionPlacementData {
    pos: [i32; 3],
    rot: BlockRotation,
    wall_type: &'static str,
}
pub(super) struct MansionPlacer<'a> {
    assets: &'a WorldgenAssets,
    rng: LegacyWorldgenRandom,
    start_x: i32,
    start_y: i32,
    pieces: Vec<PlannedLargePiece>,
}
impl<'a> MansionPlacer<'a> {
    fn add_piece(
        &mut self,
        name: &str,
        origin: [i32; 3],
        rotation: BlockRotation,
        mirror: BlockMirror,
    ) -> AssetResult<()> {
        let full = format!("minecraft:woodland_mansion/{name}");
        let piece = PlannedLargePiece::mansion_template(
            self.assets,
            &full,
            TemplateTransform {
                origin,
                pivot: [0; 3],
                mirror,
                rotation,
            },
        )?;
        self.pieces.push(piece);
        Ok(())
    }
    fn entrance(&mut self, data: &mut MansionPlacementData) -> AssetResult<()> {
        let west = mansion_rotate_dir(data.rot, LargeDirection::West);
        self.add_piece(
            "entrance",
            mansion_pos_rel(data.pos, west, 9)?,
            data.rot,
            BlockMirror::None,
        )?;
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::South),
            16,
        )?;
        Ok(())
    }
    fn traverse_wall_piece(&mut self, data: &mut MansionPlacementData) -> AssetResult<()> {
        let pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::East),
            7,
        )?;
        self.add_piece(data.wall_type, pos, data.rot, BlockMirror::None)?;
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::South),
            8,
        )?;
        Ok(())
    }
    fn traverse_turn(&mut self, data: &mut MansionPlacementData) -> AssetResult<()> {
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::South),
            -1,
        )?;
        self.add_piece("wall_corner", data.pos, data.rot, BlockMirror::None)?;
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::South),
            -7,
        )?;
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::West),
            -6,
        )?;
        data.rot = mansion_combine_rot(data.rot, BlockRotation::Clockwise90);
        Ok(())
    }
    fn traverse_inner_turn(&mut self, data: &mut MansionPlacementData) -> AssetResult<()> {
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::South),
            6,
        )?;
        data.pos = mansion_pos_rel(
            data.pos,
            mansion_rotate_dir(data.rot, LargeDirection::East),
            8,
        )?;
        data.rot = mansion_combine_rot(data.rot, BlockRotation::Counterclockwise90);
        Ok(())
    }
    fn traverse_outer_walls(
        &mut self,
        data: &mut MansionPlacementData,
        grid: &MansionSimpleGrid,
        start_dir: LargeDirection,
        start: [i32; 2],
        end: [i32; 2],
    ) -> AssetResult<()> {
        let [sx, sy] = start;
        let [end_x, end_y] = end;
        let mut x = sx;
        let mut y = sy;
        let mut dir = start_dir;
        for _ in 0..4096 {
            let [dx, dz] = mansion_step(dir);
            if !grid.house(x + dx, y + dz) {
                self.traverse_turn(data)?;
                dir = mansion_clockwise(dir);
                if x != end_x || y != end_y || dir != start_dir {
                    self.traverse_wall_piece(data)?;
                }
            } else {
                let ccw = mansion_counterclockwise(dir);
                let [cx, cz] = mansion_step(ccw);
                if grid.house(x + dx + cx, y + dz + cz) {
                    self.traverse_inner_turn(data)?;
                    x += dx;
                    y += dz;
                    dir = ccw;
                } else {
                    x += dx;
                    y += dz;
                    if x != end_x || y != end_y || dir != start_dir {
                        self.traverse_wall_piece(data)?;
                    }
                }
            }
            if x == end_x && y == end_y && dir == start_dir {
                return Ok(());
            }
        }
        Err(fail("mansion outer wall traversal did not close"))
    }
    fn grid_cell_pos(
        &self,
        origin: [i32; 3],
        rot: BlockRotation,
        gx: i32,
        gy: i32,
    ) -> AssetResult<[i32; 3]> {
        let p = mansion_pos_rel(
            origin,
            mansion_rotate_dir(rot, LargeDirection::South),
            8 + (gy - self.start_y) * 8,
        )?;
        mansion_pos_rel(
            p,
            mansion_rotate_dir(rot, LargeDirection::East),
            (gx - self.start_x) * 8,
        )
    }
    fn create_roof(
        &mut self,
        origin: [i32; 3],
        rot: BlockRotation,
        grid: &MansionSimpleGrid,
        above: Option<&MansionSimpleGrid>,
    ) -> AssetResult<()> {
        use BlockRotation::{
            Clockwise90 as CW90, Clockwise180 as CW180, Counterclockwise90 as CCW90,
        };
        use LargeDirection::{East, North, South, West};
        let rot_e = mansion_rotate_dir(rot, East);
        let rot_w = mansion_rotate_dir(rot, West);
        let rot_s = mansion_rotate_dir(rot, South);
        let rot_n = mansion_rotate_dir(rot, North);
        for y in 0..11 {
            for x in 0..11 {
                let p = self.grid_cell_pos(origin, rot, x, y)?;
                let has_above = above.is_some_and(|g| g.house(x, y));
                if grid.house(x, y) && !has_above {
                    self.add_piece("roof", mansion_pos_above(p, 3)?, rot, BlockMirror::None)?;
                    if !grid.house(x + 1, y) {
                        self.add_piece(
                            "roof_front",
                            mansion_pos_rel(p, rot_e, 6)?,
                            rot,
                            BlockMirror::None,
                        )?;
                    }
                    if !grid.house(x - 1, y) {
                        let q = mansion_pos_rel(p, rot_s, 7)?;
                        self.add_piece(
                            "roof_front",
                            q,
                            mansion_combine_rot(rot, CW180),
                            BlockMirror::None,
                        )?;
                    }
                    if !grid.house(x, y - 1) {
                        self.add_piece(
                            "roof_front",
                            mansion_pos_rel(p, rot_w, 1)?,
                            mansion_combine_rot(rot, CCW90),
                            BlockMirror::None,
                        )?;
                    }
                    if !grid.house(x, y + 1) {
                        let q = mansion_pos_rel(mansion_pos_rel(p, rot_e, 6)?, rot_s, 6)?;
                        self.add_piece(
                            "roof_front",
                            q,
                            mansion_combine_rot(rot, CW90),
                            BlockMirror::None,
                        )?;
                    }
                }
            }
        }
        if let Some(above_grid) = above {
            for y in 0..11 {
                for x in 0..11 {
                    let p = self.grid_cell_pos(origin, rot, x, y)?;
                    if grid.house(x, y) && above_grid.house(x, y) {
                        if !grid.house(x + 1, y) {
                            self.add_piece(
                                "small_wall",
                                mansion_pos_rel(p, rot_e, 7)?,
                                rot,
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x - 1, y) {
                            let q = mansion_pos_rel(mansion_pos_rel(p, rot_w, 1)?, rot_s, 6)?;
                            self.add_piece(
                                "small_wall",
                                q,
                                mansion_combine_rot(rot, CW180),
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x, y - 1) {
                            self.add_piece(
                                "small_wall",
                                mansion_pos_rel(p, rot_n, 1)?,
                                mansion_combine_rot(rot, CCW90),
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x, y + 1) {
                            let q = mansion_pos_rel(mansion_pos_rel(p, rot_e, 6)?, rot_s, 7)?;
                            self.add_piece(
                                "small_wall",
                                q,
                                mansion_combine_rot(rot, CW90),
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x + 1, y) {
                            if !grid.house(x, y - 1) {
                                let q = mansion_pos_rel(mansion_pos_rel(p, rot_e, 7)?, rot_n, 2)?;
                                self.add_piece("small_wall_corner", q, rot, BlockMirror::None)?;
                            }
                            if !grid.house(x, y + 1) {
                                let q = mansion_pos_rel(mansion_pos_rel(p, rot_e, 8)?, rot_s, 7)?;
                                self.add_piece(
                                    "small_wall_corner",
                                    q,
                                    mansion_combine_rot(rot, CW90),
                                    BlockMirror::None,
                                )?;
                            }
                        }
                        if !grid.house(x - 1, y) {
                            if !grid.house(x, y - 1) {
                                let q = mansion_pos_rel(mansion_pos_rel(p, rot_w, 2)?, rot_n, 1)?;
                                self.add_piece(
                                    "small_wall_corner",
                                    q,
                                    mansion_combine_rot(rot, CCW90),
                                    BlockMirror::None,
                                )?;
                            }
                            if !grid.house(x, y + 1) {
                                let q = mansion_pos_rel(mansion_pos_rel(p, rot_w, 1)?, rot_s, 8)?;
                                self.add_piece(
                                    "small_wall_corner",
                                    q,
                                    mansion_combine_rot(rot, CW180),
                                    BlockMirror::None,
                                )?;
                            }
                        }
                    }
                }
            }
        }
        for y in 0..11 {
            for x in 0..11 {
                let p = self.grid_cell_pos(origin, rot, x, y)?;
                let has_above = above.is_some_and(|g| g.house(x, y));
                if grid.house(x, y) && !has_above {
                    if !grid.house(x + 1, y) {
                        let q = mansion_pos_rel(p, rot_e, 6)?;
                        if !grid.house(x, y + 1) {
                            self.add_piece(
                                "roof_corner",
                                mansion_pos_rel(q, rot_s, 6)?,
                                rot,
                                BlockMirror::None,
                            )?;
                        } else if grid.house(x + 1, y + 1) {
                            self.add_piece(
                                "roof_inner_corner",
                                mansion_pos_rel(q, rot_s, 5)?,
                                rot,
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x, y - 1) {
                            self.add_piece(
                                "roof_corner",
                                q,
                                mansion_combine_rot(rot, CCW90),
                                BlockMirror::None,
                            )?;
                        } else if grid.house(x + 1, y - 1) {
                            let r = mansion_pos_rel(mansion_pos_rel(p, rot_e, 9)?, rot_n, 2)?;
                            self.add_piece(
                                "roof_inner_corner",
                                r,
                                mansion_combine_rot(rot, CW90),
                                BlockMirror::None,
                            )?;
                        }
                    }
                    if !grid.house(x - 1, y) {
                        if !grid.house(x, y + 1) {
                            self.add_piece(
                                "roof_corner",
                                mansion_pos_rel(p, rot_s, 6)?,
                                mansion_combine_rot(rot, CW90),
                                BlockMirror::None,
                            )?;
                        } else if grid.house(x - 1, y + 1) {
                            let r = mansion_pos_rel(mansion_pos_rel(p, rot_s, 8)?, rot_w, 3)?;
                            self.add_piece(
                                "roof_inner_corner",
                                r,
                                mansion_combine_rot(rot, CCW90),
                                BlockMirror::None,
                            )?;
                        }
                        if !grid.house(x, y - 1) {
                            self.add_piece(
                                "roof_corner",
                                p,
                                mansion_combine_rot(rot, CW180),
                                BlockMirror::None,
                            )?;
                        } else if grid.house(x - 1, y - 1) {
                            self.add_piece(
                                "roof_inner_corner",
                                mansion_pos_rel(p, rot_s, 1)?,
                                mansion_combine_rot(rot, CW180),
                                BlockMirror::None,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn room_1x1_name(&mut self, floor: usize) -> AssetResult<String> {
        let n = 1 + self.rng.next_bounded(5)?;
        Ok(if floor == 0 {
            format!("1x1_a{n}")
        } else {
            format!("1x1_b{n}")
        })
    }
    fn room_1x1_secret_name(&mut self) -> AssetResult<String> {
        Ok(format!("1x1_as{}", 1 + self.rng.next_bounded(4)?))
    }
    fn room_1x2_side_name(&mut self, floor: usize, is_stairs: bool) -> AssetResult<String> {
        if floor == 0 {
            Ok(format!("1x2_a{}", 1 + self.rng.next_bounded(9)?))
        } else if is_stairs {
            Ok("1x2_c_stairs".to_owned())
        } else {
            Ok(format!("1x2_c{}", 1 + self.rng.next_bounded(4)?))
        }
    }
    fn room_1x2_front_name(&mut self, floor: usize, is_stairs: bool) -> AssetResult<String> {
        if floor == 0 {
            Ok(format!("1x2_b{}", 1 + self.rng.next_bounded(5)?))
        } else if is_stairs {
            Ok("1x2_d_stairs".to_owned())
        } else {
            Ok(format!("1x2_d{}", 1 + self.rng.next_bounded(5)?))
        }
    }
    fn room_1x2_secret_name(&mut self, floor: usize) -> AssetResult<String> {
        if floor == 0 {
            Ok(format!("1x2_s{}", 1 + self.rng.next_bounded(2)?))
        } else {
            Ok(format!("1x2_se{}", 1 + self.rng.next_bounded(1)?))
        }
    }
    fn room_2x2_name(&mut self, floor: usize) -> AssetResult<String> {
        if floor == 0 {
            Ok(format!("2x2_a{}", 1 + self.rng.next_bounded(4)?))
        } else {
            Ok(format!("2x2_b{}", 1 + self.rng.next_bounded(5)?))
        }
    }
    fn add_room_1x1(
        &mut self,
        pos: [i32; 3],
        rot: BlockRotation,
        door: Option<MansionDoorDir>,
        floor: usize,
    ) -> AssetResult<()> {
        let mut r = BlockRotation::None;
        let mut name = self.room_1x1_name(floor)?;
        match door {
            Some(MansionDoorDir::Horizontal(LargeDirection::East)) => {}
            Some(MansionDoorDir::Horizontal(LargeDirection::North)) => {
                r = mansion_combine_rot(r, BlockRotation::Counterclockwise90);
            }
            Some(MansionDoorDir::Horizontal(LargeDirection::West)) => {
                r = mansion_combine_rot(r, BlockRotation::Clockwise180);
            }
            Some(MansionDoorDir::Horizontal(LargeDirection::South)) => {
                r = mansion_combine_rot(r, BlockRotation::Clockwise90);
            }
            Some(MansionDoorDir::Up) | None => {
                name = self.room_1x1_secret_name()?;
            }
        }
        let off = mansion_zero_with_transform([1, 0, 0], BlockMirror::None, r, 7, 7)?;
        r = mansion_combine_rot(r, rot);
        let off = mansion_pos_rotate(off, rot)?;
        let out = [add(pos[0], off[0])?, pos[1], add(pos[2], off[2])?];
        self.add_piece(&name, out, r, BlockMirror::None)
    }
    fn add_room_1x2(
        &mut self,
        pos: [i32; 3],
        rot: BlockRotation,
        dir2: LargeDirection,
        door: MansionDoorDir,
        floor: usize,
        is_stairs: bool,
    ) -> AssetResult<()> {
        use BlockMirror::{FrontBack, LeftRight, None as MNone};
        use BlockRotation::{
            Clockwise90 as CW90, Clockwise180 as CW180, Counterclockwise90 as CCW90,
        };
        use LargeDirection::{East, North, South, West};
        let rot_e = mansion_rotate_dir(rot, East);
        let rot_w = mansion_rotate_dir(rot, West);
        let rot_s = mansion_rotate_dir(rot, South);
        let rot_n = mansion_rotate_dir(rot, North);
        match (door, dir2) {
            (MansionDoorDir::Horizontal(East), South) => {
                let p = mansion_pos_rel(pos, rot_e, 1)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, rot, MNone)?;
            }
            (MansionDoorDir::Horizontal(East), North) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 1)?, rot_s, 6)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, rot, LeftRight)?;
            }
            (MansionDoorDir::Horizontal(West), North) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 7)?, rot_s, 6)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW180), MNone)?;
            }
            (MansionDoorDir::Horizontal(West), South) => {
                let p = mansion_pos_rel(pos, rot_e, 7)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, rot, FrontBack)?;
            }
            (MansionDoorDir::Horizontal(South), East) => {
                let p = mansion_pos_rel(pos, rot_e, 1)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW90), LeftRight)?;
            }
            (MansionDoorDir::Horizontal(South), West) => {
                let p = mansion_pos_rel(pos, rot_e, 7)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW90), MNone)?;
            }
            (MansionDoorDir::Horizontal(North), West) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 7)?, rot_s, 6)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW90), FrontBack)?;
            }
            (MansionDoorDir::Horizontal(North), East) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 1)?, rot_s, 6)?;
                let name = self.room_1x2_side_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CCW90), MNone)?;
            }
            (MansionDoorDir::Horizontal(South), North) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 1)?, rot_n, 8)?;
                let name = self.room_1x2_front_name(floor, is_stairs)?;
                self.add_piece(&name, p, rot, MNone)?;
            }
            (MansionDoorDir::Horizontal(North), South) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_e, 7)?, rot_s, 14)?;
                let name = self.room_1x2_front_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW180), MNone)?;
            }
            (MansionDoorDir::Horizontal(West), East) => {
                let p = mansion_pos_rel(pos, rot_e, 15)?;
                let name = self.room_1x2_front_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW90), MNone)?;
            }
            (MansionDoorDir::Horizontal(East), West) => {
                let p = mansion_pos_rel(mansion_pos_rel(pos, rot_w, 7)?, rot_s, 6)?;
                let name = self.room_1x2_front_name(floor, is_stairs)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CCW90), MNone)?;
            }
            (MansionDoorDir::Up, East) => {
                let p = mansion_pos_rel(pos, rot_e, 15)?;
                let name = self.room_1x2_secret_name(floor)?;
                self.add_piece(&name, p, mansion_combine_rot(rot, CW90), MNone)?;
            }
            (MansionDoorDir::Up, South) => {
                let p = mansion_pos_rel(pos, rot_e, 1)?;
                let name = self.room_1x2_secret_name(floor)?;
                self.add_piece(&name, p, rot, MNone)?;
            }
            (MansionDoorDir::Horizontal(North), North)
            | (MansionDoorDir::Horizontal(South), South)
            | (MansionDoorDir::Horizontal(East), East)
            | (MansionDoorDir::Horizontal(West), West)
            | (MansionDoorDir::Up, North)
            | (MansionDoorDir::Up, West) => {}
        }
        Ok(())
    }
    fn add_room_2x2(
        &mut self,
        pos: [i32; 3],
        rot: BlockRotation,
        dir2: LargeDirection,
        door: LargeDirection,
        floor: usize,
    ) -> AssetResult<()> {
        use BlockMirror::{FrontBack, LeftRight, None as MNone};
        use BlockRotation::{
            Clockwise90 as CW90, Clockwise180 as CW180, Counterclockwise90 as CCW90,
        };
        use LargeDirection::{East, North, South, West};
        let (dx, dz, out_rot, mirror) = match (door, dir2) {
            (East, South) => (-7, 0, rot, MNone),
            (East, North) => (-7, 6, rot, LeftRight),
            (North, East) => (1, 14, mansion_combine_rot(rot, CCW90), MNone),
            (North, West) => (7, 14, mansion_combine_rot(rot, CCW90), LeftRight),
            (South, West) => (7, -8, mansion_combine_rot(rot, CW90), MNone),
            (South, East) => (1, -8, mansion_combine_rot(rot, CW90), LeftRight),
            (West, North) => (15, 6, mansion_combine_rot(rot, CW180), MNone),
            (West, South) => (15, 0, rot, FrontBack),
            (North, North)
            | (North, South)
            | (South, North)
            | (South, South)
            | (East, East)
            | (East, West)
            | (West, East)
            | (West, West) => (0, 0, rot, MNone),
        };
        let p = mansion_pos_rel(
            mansion_pos_rel(pos, mansion_rotate_dir(rot, East), dx)?,
            mansion_rotate_dir(rot, South),
            dz,
        )?;
        let name = self.room_2x2_name(floor)?;
        self.add_piece(&name, p, out_rot, mirror)
    }
    fn add_room_2x2_secret(&mut self, pos: [i32; 3], rot: BlockRotation) -> AssetResult<()> {
        let p = mansion_pos_rel(pos, mansion_rotate_dir(rot, LargeDirection::East), 1)?;
        self.add_piece("2x2_s1", p, rot, BlockMirror::None)
    }
}
/// Run Mojang's `WoodlandMansionPieces::MansionPiecePlacer::createMansion`
/// across a seeded 3-floor `MansionGridTopology` starting at `start_pos`.
pub fn place_woodland_mansion(
    assets: &WorldgenAssets,
    topology: MansionGridTopology,
    start_pos: [i32; 3],
) -> AssetResult<LargeStructurePlacementPlan> {
    use LargeDirection::{East, North, South, West};
    let rot = topology.rotation;
    let base = topology.base_grid;
    let third = topology.third_floor_grid;
    let floors = topology.floor_rooms;
    let mut placer = MansionPlacer {
        assets,
        rng: topology.rng_after_grid,
        start_x: 8,
        start_y: 5,
        pieces: Vec::new(),
    };
    let mut data1 = MansionPlacementData {
        pos: start_pos,
        rot,
        wall_type: "wall_flat",
    };
    placer.entrance(&mut data1)?;
    let mut data2 = MansionPlacementData {
        pos: mansion_pos_above(data1.pos, 8)?,
        rot: data1.rot,
        wall_type: "wall_window",
    };
    let (end_x, end_y) = (8, 4);
    placer.traverse_outer_walls(
        &mut data1,
        &base,
        South,
        [placer.start_x, placer.start_y],
        [end_x, end_y],
    )?;
    placer.traverse_outer_walls(
        &mut data2,
        &base,
        South,
        [placer.start_x, placer.start_y],
        [end_x, end_y],
    )?;
    let mut data3 = MansionPlacementData {
        pos: mansion_pos_above(data1.pos, 19)?,
        rot: data1.rot,
        wall_type: "wall_window",
    };
    let mut found_third = false;
    for y in 0..11 {
        if found_third {
            break;
        }
        for x in (0..11).rev() {
            if found_third {
                break;
            }
            if third.house(x, y) {
                data3.pos = mansion_pos_rel(
                    data3.pos,
                    mansion_rotate_dir(rot, South),
                    8 + (y - placer.start_y) * 8,
                )?;
                data3.pos = mansion_pos_rel(
                    data3.pos,
                    mansion_rotate_dir(rot, East),
                    (x - placer.start_x) * 8,
                )?;
                placer.traverse_wall_piece(&mut data3)?;
                placer.traverse_outer_walls(&mut data3, &third, South, [x, y], [x, y])?;
                found_third = true;
            }
        }
    }
    placer.create_roof(mansion_pos_above(start_pos, 16)?, rot, &base, Some(&third))?;
    placer.create_roof(mansion_pos_above(start_pos, 27)?, rot, &third, None)?;
    let rot_e = mansion_rotate_dir(rot, East);
    let rot_w = mansion_rotate_dir(rot, West);
    let rot_s = mansion_rotate_dir(rot, South);
    let rot_n = mansion_rotate_dir(rot, North);
    for (floor, rooms) in floors.iter().enumerate() {
        let floor_pos = mansion_pos_above(
            start_pos,
            8 * (floor as i32) + if floor == 2 { 3 } else { 0 },
        )?;
        let grid = if floor == 2 { &third } else { &base };
        let carpet_south = if floor == 0 {
            "carpet_south_1"
        } else {
            "carpet_south_2"
        };
        let carpet_west = if floor == 0 {
            "carpet_west_1"
        } else {
            "carpet_west_2"
        };
        for y in 0..11 {
            for x in 0..11 {
                if grid.get(x, y) == 1 {
                    let p = placer.grid_cell_pos(floor_pos, rot, x, y)?;
                    placer.add_piece("corridor_floor", p, rot, BlockMirror::None)?;
                    if grid.get(x, y - 1) == 1
                        || (rooms.get(x, y - 1) & MANSION_ROOM_LANDING) == MANSION_ROOM_LANDING
                    {
                        placer.add_piece(
                            "carpet_north",
                            mansion_pos_above(mansion_pos_rel(p, rot_e, 1)?, 1)?,
                            rot,
                            BlockMirror::None,
                        )?;
                    }
                    if grid.get(x + 1, y) == 1
                        || (rooms.get(x + 1, y) & MANSION_ROOM_LANDING) == MANSION_ROOM_LANDING
                    {
                        let q = mansion_pos_above(
                            mansion_pos_rel(mansion_pos_rel(p, rot_s, 1)?, rot_e, 5)?,
                            1,
                        )?;
                        placer.add_piece("carpet_east", q, rot, BlockMirror::None)?;
                    }
                    if grid.get(x, y + 1) == 1
                        || (rooms.get(x, y + 1) & MANSION_ROOM_LANDING) == MANSION_ROOM_LANDING
                    {
                        let q = mansion_pos_rel(mansion_pos_rel(p, rot_s, 5)?, rot_w, 1)?;
                        placer.add_piece(carpet_south, q, rot, BlockMirror::None)?;
                    }
                    if grid.get(x - 1, y) == 1
                        || (rooms.get(x - 1, y) & MANSION_ROOM_LANDING) == MANSION_ROOM_LANDING
                    {
                        let q = mansion_pos_rel(mansion_pos_rel(p, rot_w, 1)?, rot_n, 1)?;
                        placer.add_piece(carpet_west, q, rot, BlockMirror::None)?;
                    }
                }
            }
        }
        let wall_t = if floor == 0 {
            "indoors_wall_1"
        } else {
            "indoors_wall_2"
        };
        let door_t = if floor == 0 {
            "indoors_door_1"
        } else {
            "indoors_door_2"
        };
        let is_room_id = |gx: i32, gy: i32, rid: u32| -> bool {
            (rooms.get(gx, gy) & MANSION_ROOM_ID_MASK) == rid
        };
        for y in 0..11 {
            for x in 0..11 {
                let mut is_third_landing = floor == 2 && grid.get(x, y) == 3;
                if grid.get(x, y) != 2 && !is_third_landing {
                    continue;
                }
                let rdata = rooms.get(x, y);
                let rsize = rdata & MANSION_ROOM_SIZE_MASK;
                let rid = rdata & MANSION_ROOM_ID_MASK;
                is_third_landing =
                    is_third_landing && (rdata & MANSION_ROOM_LANDING) == MANSION_ROOM_LANDING;
                let mut candidates = Vec::new();
                if (rdata & MANSION_ROOM_DOOR) == MANSION_ROOM_DOOR {
                    for d in [North, East, South, West] {
                        let [dx, dz] = mansion_step(d);
                        if grid.get(x + dx, y + dz) == 1 {
                            candidates.push(d);
                        }
                    }
                }
                let door_dir = if !candidates.is_empty() {
                    let pick = placer.rng.next_bounded(candidates.len() as u32)? as usize;
                    Some(MansionDoorDir::Horizontal(candidates[pick]))
                } else if (rdata & MANSION_ROOM_ORIGIN) == MANSION_ROOM_ORIGIN {
                    Some(MansionDoorDir::Up)
                } else {
                    None
                };
                let room_pos = mansion_pos_rel(
                    mansion_pos_rel(floor_pos, rot_s, 8 + (y - placer.start_y) * 8)?,
                    rot_e,
                    -1 + (x - placer.start_x) * 8,
                )?;
                if grid.house(x - 1, y) && !is_room_id(x - 1, y, rid) {
                    let t = if door_dir == Some(MansionDoorDir::Horizontal(West)) {
                        door_t
                    } else {
                        wall_t
                    };
                    placer.add_piece(t, room_pos, rot, BlockMirror::None)?;
                }
                if grid.get(x + 1, y) == 1 && !is_third_landing {
                    let t = if door_dir == Some(MansionDoorDir::Horizontal(East)) {
                        door_t
                    } else {
                        wall_t
                    };
                    placer.add_piece(
                        t,
                        mansion_pos_rel(room_pos, rot_e, 8)?,
                        rot,
                        BlockMirror::None,
                    )?;
                }
                if grid.house(x, y + 1) && !is_room_id(x, y + 1, rid) {
                    let q = mansion_pos_rel(mansion_pos_rel(room_pos, rot_s, 7)?, rot_e, 7)?;
                    let t = if door_dir == Some(MansionDoorDir::Horizontal(South)) {
                        door_t
                    } else {
                        wall_t
                    };
                    placer.add_piece(
                        t,
                        q,
                        mansion_combine_rot(rot, BlockRotation::Clockwise90),
                        BlockMirror::None,
                    )?;
                }
                if grid.get(x, y - 1) == 1 && !is_third_landing {
                    let q = mansion_pos_rel(mansion_pos_rel(room_pos, rot_n, 1)?, rot_e, 7)?;
                    let t = if door_dir == Some(MansionDoorDir::Horizontal(North)) {
                        door_t
                    } else {
                        wall_t
                    };
                    placer.add_piece(
                        t,
                        q,
                        mansion_combine_rot(rot, BlockRotation::Clockwise90),
                        BlockMirror::None,
                    )?;
                }
                if rsize == MANSION_ROOM_1X1 {
                    placer.add_room_1x1(room_pos, rot, door_dir, floor)?;
                } else if rsize == MANSION_ROOM_1X2 {
                    if let Some(dd) = door_dir {
                        let dir2 = [North, East, South, West]
                            .into_iter()
                            .find(|&d| {
                                let [dx, dz] = mansion_step(d);
                                is_room_id(x + dx, y + dz, rid)
                            })
                            .ok_or_else(|| fail("mansion 1x2 room missing partner cell"))?;
                        let is_stairs = (rdata & MANSION_ROOM_STAIRS) == MANSION_ROOM_STAIRS;
                        placer.add_room_1x2(room_pos, rot, dir2, dd, floor, is_stairs)?;
                    }
                } else if rsize == MANSION_ROOM_2X2 {
                    match door_dir {
                        Some(MansionDoorDir::Horizontal(d)) => {
                            let mut dir2 = mansion_clockwise(d);
                            let [dx, dz] = mansion_step(dir2);
                            if !is_room_id(x + dx, y + dz, rid) {
                                dir2 = mansion_opposite(dir2);
                            }
                            placer.add_room_2x2(room_pos, rot, dir2, d, floor)?;
                        }
                        Some(MansionDoorDir::Up) => {
                            placer.add_room_2x2_secret(room_pos, rot)?;
                        }
                        None => {}
                    }
                }
            }
        }
    }
    LargeStructurePlacementPlan::from_selected_pieces(assets, "minecraft:mansion", placer.pieces)
}
/// Derive a complete Woodland Mansion placement plan for an eligible chunk at
/// `start_y` (`WoodlandMansionStructure::findGenerationPoint` places the root
/// at `(chunk_x * 16 + 7, start_y, chunk_z * 16 + 7)` with native seeded rotation).
pub fn generate_woodland_mansion(
    assets: &WorldgenAssets,
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    start_y: i32,
) -> AssetResult<LargeStructurePlacementPlan> {
    let [x, z] = root_chunk_origin(chunk_x, chunk_z)?;
    let mut probe = WorldgenRandom::legacy(0);
    probe.set_large_feature_seed(world_seed, chunk_x, chunk_z);
    let rotation = [
        BlockRotation::None,
        BlockRotation::Clockwise90,
        BlockRotation::Clockwise180,
        BlockRotation::Counterclockwise90,
    ][probe.next_bounded(4)? as usize];
    let topology = generate_woodland_mansion_topology(world_seed, chunk_x, chunk_z, rotation)?;
    place_woodland_mansion(assets, topology, [add(x, 7)?, start_y, add(z, 7)?])
}
pub(super) fn mansion_step(dir: LargeDirection) -> [i32; 2] {
    match dir {
        LargeDirection::North => [0, -1],
        LargeDirection::East => [1, 0],
        LargeDirection::South => [0, 1],
        LargeDirection::West => [-1, 0],
    }
}
pub(super) fn mansion_clockwise(dir: LargeDirection) -> LargeDirection {
    match dir {
        LargeDirection::North => LargeDirection::East,
        LargeDirection::East => LargeDirection::South,
        LargeDirection::South => LargeDirection::West,
        LargeDirection::West => LargeDirection::North,
    }
}
pub(super) fn mansion_opposite(dir: LargeDirection) -> LargeDirection {
    mansion_clockwise(mansion_clockwise(dir))
}
pub(super) fn mansion_corridor(
    grid: &mut MansionSimpleGrid,
    rng: &mut LegacyWorldgenRandom,
    x: i32,
    z: i32,
    dir: LargeDirection,
    depth: u32,
) -> AssetResult<()> {
    if depth == 0 {
        return Ok(());
    }
    let [dx, dz] = mansion_step(dir);
    grid.set(x, z, 1);
    grid.set_if(x + dx, z + dz, 0, 1);
    for _ in 0..8 {
        // Direction.from2DDataValue order differs from Plane.HORIZONTAL.
        let next = [
            LargeDirection::South,
            LargeDirection::West,
            LargeDirection::North,
            LargeDirection::East,
        ][rng.next_bounded(4)? as usize];
        if next == mansion_opposite(dir) {
            continue;
        }
        if next == LargeDirection::East && rng.next_boolean() {
            continue;
        }
        let [nx, nz] = mansion_step(next);
        if grid.get(x + dx + nx, z + dz + nz) == 0
            && grid.get(x + dx + 2 * nx, z + dz + 2 * nz) == 0
        {
            mansion_corridor(grid, rng, x + dx + nx, z + dz + nz, next, depth - 1)?;
            break;
        }
    }
    let [cx, cz] = mansion_step(mansion_clockwise(dir));
    let ax = -cx;
    let az = -cz;
    for (a, b) in [
        (cx, cz),
        (ax, az),
        (dx + cx, dz + cz),
        (dx + ax, dz + az),
        (2 * dx, 2 * dz),
        (2 * cx, 2 * cz),
        (2 * ax, 2 * az),
    ] {
        grid.set_if(x + a, z + b, 0, 2);
    }
    Ok(())
}
pub(super) fn mansion_clean_edges(grid: &mut MansionSimpleGrid) -> bool {
    let mut changed = false;
    for z in 0..11 {
        for x in 0..11 {
            if grid.get(x, z) != 0 {
                continue;
            }
            let n = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .into_iter()
                .filter(|&(a, b)| grid.house(x + a, z + b))
                .count();
            let diagonal = [(1, 1), (-1, 1), (1, -1), (-1, -1)]
                .into_iter()
                .filter(|&(a, b)| grid.house(x + a, z + b))
                .count();
            if n >= 3 || (n == 2 && diagonal <= 1) {
                grid.set(x, z, 2);
                changed = true;
            }
        }
    }
    changed
}
pub(super) fn mansion_identify_rooms(
    grid: &MansionSimpleGrid,
    rooms: &mut MansionSimpleGrid,
    rng: &mut LegacyWorldgenRandom,
) -> AssetResult<()> {
    let mut positions = Vec::new();
    for z in 0..11 {
        for x in 0..11 {
            if grid.get(x, z) == 2 {
                positions.push((x, z));
            }
        }
    }
    for n in (2..=positions.len()).rev() {
        let i = rng.next_bounded(n as u32)? as usize;
        positions.swap(n - 1, i);
    }
    let mut id = 10;
    for (x, z) in positions {
        if rooms.get(x, z) != 0 {
            continue;
        }
        let (mut x0, mut x1, mut z0, mut z1) = (x, x, z, z);
        let free = |a, b| rooms.get(a, b) == 0 && grid.get(a, b) == 2;
        let size = if free(x + 1, z) && free(x, z + 1) && free(x + 1, z + 1) {
            x1 += 1;
            z1 += 1;
            MANSION_ROOM_2X2
        } else if free(x - 1, z) && free(x, z + 1) && free(x - 1, z + 1) {
            x0 -= 1;
            z1 += 1;
            MANSION_ROOM_2X2
        } else if free(x - 1, z) && free(x, z - 1) && free(x - 1, z - 1) {
            x0 -= 1;
            z0 -= 1;
            MANSION_ROOM_2X2
        } else if free(x + 1, z) {
            x1 += 1;
            MANSION_ROOM_1X2
        } else if free(x, z + 1) {
            z1 += 1;
            MANSION_ROOM_1X2
        } else if free(x - 1, z) {
            x0 -= 1;
            MANSION_ROOM_1X2
        } else if free(x, z - 1) {
            z0 -= 1;
            MANSION_ROOM_1X2
        } else {
            MANSION_ROOM_1X1
        };
        let mut a = if rng.next_boolean() { x0 } else { x1 };
        let mut b = if rng.next_boolean() { z0 } else { z1 };
        let mut door = MANSION_ROOM_DOOR;
        let flip = |n, lo, hi| if n == lo { hi } else { lo };
        if !grid.edges_to(a, b, 1) {
            a = flip(a, x0, x1);
            b = flip(b, z0, z1);
            if !grid.edges_to(a, b, 1) {
                b = flip(b, z0, z1);
                if !grid.edges_to(a, b, 1) {
                    a = flip(a, x0, x1);
                    b = flip(b, z0, z1);
                    if !grid.edges_to(a, b, 1) {
                        door = 0;
                        a = x0;
                        b = z0;
                    }
                }
            }
        }
        for j in z0..=z1 {
            for i in x0..=x1 {
                rooms.set(
                    i,
                    j,
                    size | id
                        | if i == a && j == b {
                            MANSION_ROOM_ORIGIN | door
                        } else {
                            0
                        },
                );
            }
        }
        id += 1;
    }
    Ok(())
}
pub(super) fn mansion_setup_third(
    base: &MansionSimpleGrid,
    third: &mut MansionSimpleGrid,
    floors: &mut [MansionSimpleGrid; 3],
    rng: &mut LegacyWorldgenRandom,
) -> AssetResult<()> {
    let mut candidates = Vec::new();
    for z in 0..11 {
        for x in 0..11 {
            let room = floors[1].get(x, z);
            if room & MANSION_ROOM_SIZE_MASK == MANSION_ROOM_1X2 && room & MANSION_ROOM_DOOR != 0 {
                candidates.push((x, z));
            }
        }
    }
    if candidates.is_empty() {
        third.rect(0, 0, 11, 11, 5);
        return Ok(());
    }
    let (x, z) = candidates[rng.next_bounded(candidates.len() as u32)? as usize];
    let prior = floors[1].get(x, z);
    floors[1].set(x, z, prior | MANSION_ROOM_STAIRS);
    let dirs = [
        LargeDirection::North,
        LargeDirection::East,
        LargeDirection::South,
        LargeDirection::West,
    ];
    let other = dirs
        .into_iter()
        .find_map(|d| {
            let [a, b] = mansion_step(d);
            let p = (x + a, z + b);
            (floors[1].get(p.0, p.1) & MANSION_ROOM_ID_MASK == prior & MANSION_ROOM_ID_MASK)
                .then_some(p)
        })
        .ok_or_else(|| fail("mansion stair room has no matching 1x2 partner"))?;
    for j in 0..11 {
        for i in 0..11 {
            if !base.house(i, j) {
                third.set(i, j, 5);
            } else if (i, j) == (x, z) {
                third.set(i, j, 3);
            } else if (i, j) == other {
                third.set(i, j, 3);
                floors[2].set(i, j, MANSION_ROOM_LANDING);
            }
        }
    }
    let mut directions = Vec::new();
    for d in dirs {
        let [a, b] = mansion_step(d);
        if third.get(other.0 + a, other.1 + b) == 0 {
            directions.push(d);
        }
    }
    if directions.is_empty() {
        third.rect(0, 0, 11, 11, 5);
        floors[1].set(x, z, prior);
        return Ok(());
    }
    let d = directions[rng.next_bounded(directions.len() as u32)? as usize];
    let [a, b] = mansion_step(d);
    mansion_corridor(third, rng, other.0 + a, other.1 + b, d, 4)?;
    while mansion_clean_edges(third) {}
    Ok(())
}
/// Seeded native MansionGrid: actual selected rotation draw, 11x11
/// corridor carving, edge cleaning, 1x1/1x2/2x2 pairing on all three
/// floors, optional stairs and third-floor landing. This is not the
/// MansionPiecePlacer's roof/wall/template emission program.
pub fn generate_woodland_mansion_topology(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    rotation: BlockRotation,
) -> AssetResult<MansionGridTopology> {
    let mut rng = WorldgenRandom::legacy(0);
    rng.set_large_feature_seed(world_seed, chunk_x, chunk_z);
    let native = [
        BlockRotation::None,
        BlockRotation::Clockwise90,
        BlockRotation::Clockwise180,
        BlockRotation::Counterclockwise90,
    ][rng.next_bounded(4)? as usize];
    require(
        rotation == native,
        "requested mansion rotation differs from native start seed",
    )?;
    let mut base = MansionSimpleGrid::new();
    base.rect(7, 4, 8, 5, 3);
    base.rect(6, 4, 6, 5, 2);
    base.rect(9, 2, 10, 7, 5);
    base.rect(8, 2, 8, 3, 1);
    base.rect(8, 6, 8, 7, 1);
    base.set(6, 3, 1);
    base.set(6, 6, 1);
    base.rect(0, 0, 11, 1, 5);
    base.rect(0, 9, 11, 11, 5);
    for (x, z, depth) in [(7, 2, 6), (7, 7, 6), (5, 3, 3), (5, 6, 3)] {
        mansion_corridor(&mut base, &mut rng, x, z, LargeDirection::West, depth)?;
    }
    while mansion_clean_edges(&mut base) {}
    let mut floors = std::array::from_fn(|_| MansionSimpleGrid::new());
    mansion_identify_rooms(&base, &mut floors[0], &mut rng)?;
    mansion_identify_rooms(&base, &mut floors[1], &mut rng)?;
    floors[0].rect(8, 4, 8, 5, MANSION_ROOM_LANDING);
    floors[1].rect(8, 4, 8, 5, MANSION_ROOM_LANDING);
    let mut third = MansionSimpleGrid::new();
    mansion_setup_third(&base, &mut third, &mut floors, &mut rng)?;
    mansion_identify_rooms(&third, &mut floors[2], &mut rng)?;
    Ok(MansionGridTopology {
        rotation,
        base_grid: base,
        third_floor_grid: third,
        floor_rooms: floors,
        rng_after_grid: rng,
    })
}

#[derive(Debug, Clone)]
pub(super) enum PieceProgram {
    Fortress(FortressPiece, FortressPieceState),
    PortalRoom {
        spawner_placed: bool,
    },
    StrongholdSelected(StrongholdTopologyPiece, bool),
    MineshaftRoom {
        kind: MineshaftType,
        entrances: Vec<P1Box>,
    },
    MineshaftCorridor {
        kind: MineshaftType,
        has_rails: bool,
        spider_corridor: bool,
        spawner_placed: bool,
        sections: u8,
    },
    MineshaftCrossing {
        kind: MineshaftType,
        two_floors: bool,
    },
    MineshaftStairs(MineshaftType),
    MonumentBuilding,
    MonumentRoom(MonumentRoom),
    MonumentFitted(MonumentFittedSpec),
    MansionTemplate {
        template: String,
        transform: TemplateTransform,
    },
}
