use super::*;
use crate::worldgen::{AssetResult, LegacyWorldgenRandom, WorldgenAssets, WorldgenRandom};
use crate::worldgen_p1::{P1Box, TemplateTransform};
use std::collections::{BTreeMap, BTreeSet};

/// Source-native saved piece fields, not inferred from a bounding box.
/// Filler carries its actual Java selfSeed; chest/spawner flags are native.
#[derive(Debug, Clone, Copy)]
pub enum FortressPieceState {
    Plain,
    Chest { needed: bool },
    Spawner { placed: bool },
    EndFiller { self_seed: i32 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MineshaftType {
    Normal,
    Mesa,
}
impl MineshaftType {
    pub fn support_blocks(self) -> [&'static str; 3] {
        match self {
            Self::Normal => [
                "minecraft:oak_log",
                "minecraft:oak_planks",
                "minecraft:oak_fence",
            ],
            Self::Mesa => [
                "minecraft:dark_oak_log",
                "minecraft:dark_oak_planks",
                "minecraft:dark_oak_fence",
            ],
        }
    }
}
/// Mineshaft topology fields from the native recursive constructor. The
/// selected staircase has a concrete projector; room/corridor/crossing
/// postProcess are separate work and are not mislabeled as full placement.
#[derive(Debug, Clone)]
pub enum MineshaftTopologyKind {
    Room {
        entrances: Vec<P1Box>,
    },
    Corridor {
        has_rails: bool,
        spider_corridor: bool,
        spawner_placed: bool,
        sections: u8,
    },
    Crossing {
        two_floors: bool,
    },
    Stairs,
}
#[derive(Debug, Clone)]
pub struct MineshaftTopologyPiece {
    pub bounds: P1Box,
    pub depth: u32,
    pub orientation: Option<LargeDirection>,
    pub kind: MineshaftTopologyKind,
}
#[derive(Debug)]
pub struct MineshaftTopology {
    pub kind: MineshaftType,
    pub pieces: Vec<MineshaftTopologyPiece>,
    pub vertical_offset: i32,
}
impl MineshaftTopology {
    pub fn staircase_placement(&self, i: usize) -> AssetResult<PlannedLargePiece> {
        let p = self
            .pieces
            .get(i)
            .ok_or_else(|| fail("mineshaft piece index out of bounds"))?;
        require(
            matches!(p.kind, MineshaftTopologyKind::Stairs),
            "selected mineshaft piece is not stairs",
        )?;
        PlannedLargePiece::mineshaft_stairs(
            p.bounds,
            p.depth,
            p.orientation
                .ok_or_else(|| fail("stairs missing direction"))?,
            self.kind,
        )
    }
    pub fn selected_piece(&self, i: usize) -> AssetResult<PlannedLargePiece> {
        let p = self
            .pieces
            .get(i)
            .ok_or_else(|| fail("mineshaft piece index out of bounds"))?;
        match &p.kind {
            MineshaftTopologyKind::Room { entrances } => {
                PlannedLargePiece::mineshaft_room(p.bounds, p.depth, self.kind, entrances.clone())
            }
            MineshaftTopologyKind::Corridor {
                has_rails,
                spider_corridor,
                spawner_placed,
                sections,
            } => {
                let dir = p
                    .orientation
                    .ok_or_else(|| fail("mineshaft corridor missing direction"))?;
                PlannedLargePiece::mineshaft_corridor(
                    p.bounds,
                    p.depth,
                    dir,
                    self.kind,
                    MineshaftCorridorSpec {
                        has_rails: *has_rails,
                        spider_corridor: *spider_corridor,
                        spawner_placed: *spawner_placed,
                        sections: *sections,
                    },
                )
            }
            MineshaftTopologyKind::Crossing { two_floors } => {
                PlannedLargePiece::mineshaft_crossing(p.bounds, p.depth, self.kind, *two_floors)
            }
            MineshaftTopologyKind::Stairs => {
                let dir = p
                    .orientation
                    .ok_or_else(|| fail("mineshaft stairs missing direction"))?;
                PlannedLargePiece::mineshaft_stairs(p.bounds, p.depth, dir, self.kind)
            }
        }
    }
    pub fn into_placement_plan(
        &self,
        assets: &WorldgenAssets,
    ) -> AssetResult<LargeStructurePlacementPlan> {
        let mut pieces = Vec::with_capacity(self.pieces.len());
        for i in 0..self.pieces.len() {
            pieces.push(self.selected_piece(i)?);
        }
        let structure_id = match self.kind {
            MineshaftType::Normal => "minecraft:mineshaft",
            MineshaftType::Mesa => "minecraft:mineshaft_mesa",
        };
        LargeStructurePlacementPlan::from_selected_pieces(assets, structure_id, pieces)
    }
}
pub(super) struct MineshaftBuilder {
    rng: LegacyWorldgenRandom,
    pieces: Vec<MineshaftTopologyPiece>,
}
impl MineshaftBuilder {
    fn clear(&self, b: P1Box) -> bool {
        !self
            .pieces
            .iter()
            .any(|p| p.bounds.intersection(b).is_some())
    }
    fn child(
        &mut self,
        anchor: [i32; 3],
        dir: LargeDirection,
        parent_depth: u32,
    ) -> AssetResult<Option<P1Box>> {
        if parent_depth > 8 {
            return Ok(None);
        }
        let root = P1Box::min(&self.pieces[0].bounds);
        if (i64::from(anchor[0]) - i64::from(root[0])).abs() > 80
            || (i64::from(anchor[2]) - i64::from(root[2])).abs() > 80
        {
            return Ok(None);
        }
        let roll = self.rng.next_bounded(100)?;
        let (bounds, kind) = if roll >= 80 {
            let tall = self.rng.next_bounded(4)? == 0;
            let b = dir.oriented_bounds(anchor, [-1, 0, 0], [5, if tall { 7 } else { 3 }, 5])?;
            if !self.clear(b) {
                return Ok(None);
            }
            (b, MineshaftTopologyKind::Crossing { two_floors: tall })
        } else if roll >= 70 {
            let b = dir.oriented_bounds(anchor, [0, -5, 0], [3, 8, 9])?;
            if !self.clear(b) {
                return Ok(None);
            }
            (b, MineshaftTopologyKind::Stairs)
        } else {
            let max = 2 + self.rng.next_bounded(3)?;
            let mut selected = None;
            for sections in (1..=max).rev() {
                let b = dir.oriented_bounds(anchor, [0, 0, 0], [3, 3, (sections * 5) as i32])?;
                if self.clear(b) {
                    selected = Some((b, sections as u8));
                    break;
                }
            }
            let Some((b, sections)) = selected else {
                return Ok(None);
            };
            let has_rails = self.rng.next_bounded(3)? == 0;
            let spider_corridor = !has_rails && self.rng.next_bounded(23)? == 0;
            (
                b,
                MineshaftTopologyKind::Corridor {
                    has_rails,
                    spider_corridor,
                    spawner_placed: false,
                    sections,
                },
            )
        };
        require(
            self.pieces.len() < 65_536,
            "mineshaft generation exceeds bounded piece inventory",
        )?;
        let index = self.pieces.len();
        self.pieces.push(MineshaftTopologyPiece {
            bounds,
            depth: parent_depth + 1,
            orientation: Some(dir),
            kind,
        });
        // Native expands a successful child immediately before returning
        // to its parent (not a shuffled pending queue).
        self.expand(index)?;
        Ok(Some(bounds))
    }
    fn expand(&mut self, i: usize) -> AssetResult<()> {
        use LargeDirection as D;
        let p = self.pieces[i].clone();
        let lo = P1Box::min(&p.bounds);
        let hi = p.bounds.max_exclusive();
        let [x, y, z] = lo;
        let x_left = add(x, -1)?;
        let z_north = add(z, -1)?;
        match p.kind {
            MineshaftTopologyKind::Room { .. } => {
                let mut entrances = Vec::new();
                let span_y = (hi[1] - y - 4).max(1);
                for dir in [D::North, D::South, D::West, D::East] {
                    let span = if matches!(dir, D::North | D::South) {
                        hi[0] - x
                    } else {
                        hi[2] - z
                    };
                    let mut n = 0;
                    while n < span {
                        n += self.rng.next_bounded(span as u32)? as i32;
                        if n + 3 > span {
                            break;
                        }
                        let entry_y =
                            add(add(y, 1)?, self.rng.next_bounded(span_y as u32)? as i32)?;
                        let anchor = match dir {
                            D::North => [add(x, n)?, entry_y, z_north],
                            D::South => [add(x, n)?, entry_y, hi[2]],
                            D::West => [x_left, entry_y, add(z, n)?],
                            D::East => [hi[0], entry_y, add(z, n)?],
                        };
                        if let Some(b) = self.child(anchor, dir, p.depth)? {
                            let mut a = P1Box::min(&b);
                            let mut h = b.max_exclusive();
                            match dir {
                                D::North => {
                                    a[2] = z;
                                    h[2] = add(z, 2)?;
                                }
                                D::South => {
                                    a[2] = add(hi[2], -2)?;
                                    h[2] = hi[2];
                                }
                                D::West => {
                                    a[0] = x;
                                    h[0] = add(x, 2)?;
                                }
                                D::East => {
                                    a[0] = add(hi[0], -2)?;
                                    h[0] = hi[0];
                                }
                            };
                            entrances.push(P1Box::half_open(a, h)?);
                        }
                        n += 4;
                    }
                }
                self.pieces[i].kind = MineshaftTopologyKind::Room { entrances };
            }
            MineshaftTopologyKind::Corridor { .. } => {
                let turn = self.rng.next_bounded(4)?;
                let dir = p
                    .orientation
                    .ok_or_else(|| fail("corridor missing direction"))?;
                let yy = add(add(y, -1)?, self.rng.next_bounded(3)? as i32)?;
                let (anchor, child_dir) = match (dir, turn) {
                    (D::North, 0 | 1) => ([x, yy, z_north], D::North),
                    (D::South, 0 | 1) => ([x, yy, hi[2]], D::South),
                    (D::West, 0 | 1) => ([x_left, yy, z], D::West),
                    (D::East, 0 | 1) => ([hi[0], yy, z], D::East),
                    (D::North, 2) => ([x_left, yy, z], D::West),
                    (D::North, 3) => ([hi[0], yy, z], D::East),
                    (D::South, 2) => ([x_left, yy, add(hi[2], -4)?], D::West),
                    (D::South, 3) => ([hi[0], yy, add(hi[2], -4)?], D::East),
                    (D::West, 2) => ([x, yy, z_north], D::North),
                    (D::West, 3) => ([x, yy, hi[2]], D::South),
                    (D::East, 2) => ([add(hi[0], -4)?, yy, z_north], D::North),
                    (D::East, 3) => ([add(hi[0], -4)?, yy, hi[2]], D::South),
                    (_, n) => {
                        return Err(fail(format!(
                            "native mineshaft turn draw outside bound: {n}"
                        )));
                    }
                };
                self.child(anchor, child_dir, p.depth)?;
                if p.depth < 8 {
                    if matches!(dir, D::North | D::South) {
                        let mut n = add(z, 3)?;
                        while i64::from(n) + 3 < i64::from(hi[2]) {
                            let side = self.rng.next_bounded(5)?;
                            if side == 0 {
                                self.child([x_left, y, n], D::West, p.depth + 1)?;
                            }
                            if side == 1 {
                                self.child([hi[0], y, n], D::East, p.depth + 1)?;
                            }
                            n = add(n, 5)?;
                        }
                    } else {
                        let mut n = add(x, 3)?;
                        while i64::from(n) + 3 < i64::from(hi[0]) {
                            let side = self.rng.next_bounded(5)?;
                            if side == 0 {
                                self.child([n, y, z_north], D::North, p.depth + 1)?;
                            }
                            if side == 1 {
                                self.child([n, y, hi[2]], D::South, p.depth + 1)?;
                            }
                            n = add(n, 5)?;
                        }
                    }
                }
            }
            MineshaftTopologyKind::Crossing { two_floors } => {
                let dir = p
                    .orientation
                    .ok_or_else(|| fail("crossing missing direction"))?;
                let north = ([add(x, 1)?, y, z_north], D::North);
                let south = ([add(x, 1)?, y, hi[2]], D::South);
                let west = ([x_left, y, add(z, 1)?], D::West);
                let east = ([hi[0], y, add(z, 1)?], D::East);
                let branches = match dir {
                    D::North => [north, west, east],
                    D::South => [south, west, east],
                    D::West => [north, south, west],
                    D::East => [north, south, east],
                };
                for (anchor, dir) in branches {
                    self.child(anchor, dir, p.depth)?;
                }
                if two_floors {
                    for (mut anchor, dir) in [north, west, east, south] {
                        if self.rng.next_boolean() {
                            anchor[1] = add(y, 4)?;
                            self.child(anchor, dir, p.depth)?;
                        }
                    }
                }
            }
            MineshaftTopologyKind::Stairs => {
                let dir = p
                    .orientation
                    .ok_or_else(|| fail("stairs missing direction"))?;
                let anchor = match dir {
                    D::North => [x, y, z_north],
                    D::South => [x, y, hi[2]],
                    D::West => [x_left, y, z],
                    D::East => [hi[0], y, z],
                };
                self.child(anchor, dir, p.depth)?;
            }
        }
        Ok(())
    }
}
/// Generate the selected native mineshaft start graph for Normal or Mesa.
/// The Mesa height callback must be the chunk generator's actual
/// WORLD_SURFACE_WG base height at the generated aggregate box center.
pub fn generate_mineshaft_topology(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    kind: MineshaftType,
    sea_level: i32,
    min_y: i32,
    mut world_surface_wg: impl FnMut(i32, i32) -> AssetResult<i32>,
) -> AssetResult<MineshaftTopology> {
    require(
        sea_level > min_y && i64::from(sea_level) - i64::from(min_y) <= 4096,
        "invalid mineshaft generator height context",
    )?;
    let [x, z] = root_chunk_origin(chunk_x, chunk_z)?;
    let mut rng = WorldgenRandom::legacy(0);
    rng.set_large_feature_seed(world_seed, chunk_x, chunk_z);
    // findGenerationPoint consumes a double before constructing the room.
    rng.next_double();
    let lo = [add(x, 2)?, 50, add(z, 2)?];
    let size = [
        8 + rng.next_bounded(6)? as i32,
        5 + rng.next_bounded(6)? as i32,
        8 + rng.next_bounded(6)? as i32,
    ];
    let root = P1Box::half_open(lo, offset(lo, size)?)?;
    let mut b = MineshaftBuilder {
        rng,
        pieces: vec![MineshaftTopologyPiece {
            bounds: root,
            depth: 0,
            orientation: None,
            kind: MineshaftTopologyKind::Room {
                entrances: Vec::new(),
            },
        }],
    };
    b.expand(0)?;
    let mut lo = P1Box::min(&root);
    let mut hi = root.max_exclusive();
    for p in &b.pieces {
        let l = P1Box::min(&p.bounds);
        let h = p.bounds.max_exclusive();
        for i in 0..3 {
            lo[i] = lo[i].min(l[i]);
            hi[i] = hi[i].max(h[i]);
        }
    }
    let dy = match kind {
        MineshaftType::Normal => {
            let max_top = add(sea_level, -10)?;
            let mut top = add(add(min_y, hi[1] - lo[1])?, 1)?;
            if top < max_top {
                top = add(top, b.rng.next_bounded((max_top - top) as u32)? as i32)?;
            }
            top.checked_sub(hi[1] - 1)
                .ok_or_else(|| fail("mineshaft vertical offset overflow"))?
        }
        MineshaftType::Mesa => {
            let center = std::array::from_fn::<_, 3, _>(|i| lo[i] + (hi[i] - lo[i]) / 2);
            let height = world_surface_wg(center[0], center[2])?;
            require(
                height >= min_y && i64::from(height) - i64::from(min_y) <= 4096,
                "mesa height outside actual dimension context",
            )?;
            let surface = if height <= sea_level {
                sea_level
            } else {
                add(
                    sea_level,
                    b.rng.next_bounded((height - sea_level + 1) as u32)? as i32,
                )?
            };
            surface
                .checked_sub(center[1])
                .ok_or_else(|| fail("mesa vertical offset overflow"))?
        }
    };
    for p in &mut b.pieces {
        p.bounds = P1Box::half_open(
            offset(P1Box::min(&p.bounds), [0, dy, 0])?,
            offset(p.bounds.max_exclusive(), [0, dy, 0])?,
        )?;
        if let MineshaftTopologyKind::Room { entrances } = &mut p.kind {
            for e in entrances {
                *e = P1Box::half_open(
                    offset(P1Box::min(e), [0, dy, 0])?,
                    offset(e.max_exclusive(), [0, dy, 0])?,
                )?;
            }
        }
    }
    Ok(MineshaftTopology {
        kind,
        pieces: b.pieces,
        vertical_offset: dy,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonumentRoom {
    Core,
    Penthouse,
    Wing { main_design: bool },
}
impl MonumentRoom {
    pub(super) fn size(self) -> [i32; 3] {
        match self {
            Self::Core => [16, 8, 16],
            Self::Penthouse => [14, 5, 14],
            Self::Wing { .. } => [23, 8, 21],
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Core => "OceanMonumentCoreRoom",
            Self::Penthouse => "OceanMonumentPenthouse",
            Self::Wing { .. } => "OceanMonumentWingRoom",
        }
    }
}
/// Native Monument room connection indices (Direction.get3DDataValue):
/// Down, Up, North, South, West, East. Z is reversed by the room graph.
#[derive(Debug, Clone)]
pub struct MonumentGraphRoom {
    pub index: u16,
    pub connections: [Option<u16>; 6],
    pub openings: [bool; 6],
    pub claimed: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonumentFittedRoom {
    Entry,
    Core,
    DoubleXY,
    DoubleYZ,
    DoubleZ,
    DoubleX,
    DoubleY,
    SimpleTop,
    Simple { main_design: u8 },
    Wing { main_design: bool },
    Penthouse,
}
#[derive(Debug, Clone)]
pub struct MonumentTopologyPiece {
    pub kind: MonumentFittedRoom,
    pub bounds: P1Box,
    pub room_indices: Vec<u16>,
}
#[derive(Debug)]
pub struct MonumentTopology {
    pub building_bounds: P1Box,
    pub orientation: LargeDirection,
    pub rooms: BTreeMap<u16, MonumentGraphRoom>,
    pub pieces: Vec<MonumentTopologyPiece>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonumentCellState {
    pub index: u16,
    pub openings: [bool; 6],
    pub has_up_connection: bool,
}
impl MonumentCellState {
    fn from_graph(rooms: &BTreeMap<u16, MonumentGraphRoom>, id: u16) -> AssetResult<Self> {
        let r = rooms
            .get(&id)
            .ok_or_else(|| fail("missing monument room definition"))?;
        Ok(Self {
            index: r.index,
            openings: r.openings,
            has_up_connection: r.connections[MUP].is_some(),
        })
    }
    pub(super) fn count_openings(self) -> usize {
        self.openings.into_iter().filter(|&v| v).count()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonumentFittedSpec {
    Entry(MonumentCellState),
    Simple {
        cell: MonumentCellState,
        main_design: u8,
    },
    SimpleTop(MonumentCellState),
    DoubleX {
        base: MonumentCellState,
        east: MonumentCellState,
    },
    DoubleY {
        base: MonumentCellState,
        up: MonumentCellState,
    },
    DoubleZ {
        base: MonumentCellState,
        north: MonumentCellState,
    },
    DoubleXY {
        base: MonumentCellState,
        east: MonumentCellState,
        up: MonumentCellState,
        east_up: MonumentCellState,
    },
    DoubleYZ {
        base: MonumentCellState,
        north: MonumentCellState,
        up: MonumentCellState,
        north_up: MonumentCellState,
    },
}
impl MonumentFittedSpec {
    pub(super) fn size(self) -> [i32; 3] {
        match self {
            Self::Entry(_) | Self::Simple { .. } | Self::SimpleTop(_) => [8, 4, 8],
            Self::DoubleX { .. } => [16, 4, 8],
            Self::DoubleY { .. } => [8, 8, 8],
            Self::DoubleZ { .. } => [8, 4, 16],
            Self::DoubleXY { .. } => [16, 8, 8],
            Self::DoubleYZ { .. } => [8, 8, 16],
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Entry(_) => "OceanMonumentEntryRoom",
            Self::Simple { .. } => "OceanMonumentSimpleRoom",
            Self::SimpleTop(_) => "OceanMonumentSimpleTopRoom",
            Self::DoubleX { .. } => "OceanMonumentDoubleXRoom",
            Self::DoubleY { .. } => "OceanMonumentDoubleYRoom",
            Self::DoubleZ { .. } => "OceanMonumentDoubleZRoom",
            Self::DoubleXY { .. } => "OceanMonumentDoubleXYRoom",
            Self::DoubleYZ { .. } => "OceanMonumentDoubleYZRoom",
        }
    }
}
impl MonumentTopology {
    pub fn building_placement(&self) -> AssetResult<PlannedLargePiece> {
        PlannedLargePiece::monument_building(self.building_bounds, self.orientation)
    }
    /// Exact native projector for every fitted room, core, wing, and penthouse.
    pub fn selected_piece(&self, i: usize) -> AssetResult<PlannedLargePiece> {
        let p = self
            .pieces
            .get(i)
            .ok_or_else(|| fail("monument selected room index out of bounds"))?;
        let cell = |slot: usize| -> AssetResult<MonumentCellState> {
            let id = *p
                .room_indices
                .get(slot)
                .ok_or_else(|| fail("monument room index slot missing"))?;
            MonumentCellState::from_graph(&self.rooms, id)
        };
        match p.kind {
            MonumentFittedRoom::Core => {
                PlannedLargePiece::monument_room(p.bounds, 1, self.orientation, MonumentRoom::Core)
            }
            MonumentFittedRoom::Wing { main_design } => PlannedLargePiece::monument_room(
                p.bounds,
                1,
                self.orientation,
                MonumentRoom::Wing { main_design },
            ),
            MonumentFittedRoom::Penthouse => PlannedLargePiece::monument_room(
                p.bounds,
                1,
                self.orientation,
                MonumentRoom::Penthouse,
            ),
            MonumentFittedRoom::Entry => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::Entry(cell(0)?),
            ),
            MonumentFittedRoom::Simple { main_design } => {
                require(main_design < 3, "monument simple room design out of range")?;
                PlannedLargePiece::monument_fitted(
                    p.bounds,
                    1,
                    self.orientation,
                    MonumentFittedSpec::Simple {
                        cell: cell(0)?,
                        main_design,
                    },
                )
            }
            MonumentFittedRoom::SimpleTop => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::SimpleTop(cell(0)?),
            ),
            MonumentFittedRoom::DoubleX => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::DoubleX {
                    base: cell(0)?,
                    east: cell(1)?,
                },
            ),
            MonumentFittedRoom::DoubleY => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::DoubleY {
                    base: cell(0)?,
                    up: cell(1)?,
                },
            ),
            MonumentFittedRoom::DoubleZ => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::DoubleZ {
                    base: cell(0)?,
                    north: cell(1)?,
                },
            ),
            MonumentFittedRoom::DoubleXY => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::DoubleXY {
                    base: cell(0)?,
                    east: cell(1)?,
                    up: cell(2)?,
                    east_up: cell(3)?,
                },
            ),
            MonumentFittedRoom::DoubleYZ => PlannedLargePiece::monument_fitted(
                p.bounds,
                1,
                self.orientation,
                MonumentFittedSpec::DoubleYZ {
                    base: cell(0)?,
                    north: cell(1)?,
                    up: cell(2)?,
                    north_up: cell(3)?,
                },
            ),
        }
    }
    /// Complete Ocean Monument placement plan: outer MonumentBuilding shell
    /// followed by all fitted interior rooms, both wings, and penthouse.
    pub fn into_placement_plan(
        &self,
        assets: &WorldgenAssets,
    ) -> AssetResult<LargeStructurePlacementPlan> {
        let mut pieces = Vec::with_capacity(self.pieces.len() + 1);
        pieces.push(self.building_placement()?);
        for i in 0..self.pieces.len() {
            pieces.push(self.selected_piece(i)?);
        }
        LargeStructurePlacementPlan::from_selected_pieces(assets, "minecraft:monument", pieces)
    }
}
pub(super) const MDOWN: usize = 0;
pub(super) const MUP: usize = 1;
pub(super) const MNORTH: usize = 2;
pub(super) const MSOUTH: usize = 3;
pub(super) const MWEST: usize = 4;
pub(super) const MEAST: usize = 5;
pub(super) const MOPPOSITE: [usize; 6] = [MUP, MDOWN, MSOUTH, MNORTH, MEAST, MWEST];
pub(super) fn monument_room_index(x: u16, y: u16, z: u16) -> u16 {
    25 * y + 5 * z + x
}
pub(super) fn monument_add_room(
    rooms: &mut BTreeMap<u16, MonumentGraphRoom>,
    index: u16,
    claimed: bool,
) {
    rooms.insert(
        index,
        MonumentGraphRoom {
            index,
            connections: [None; 6],
            openings: [false; 6],
            claimed,
        },
    );
}
pub(super) fn monument_connect(
    rooms: &mut BTreeMap<u16, MonumentGraphRoom>,
    a: u16,
    dir: usize,
    b: u16,
) -> AssetResult<()> {
    rooms
        .get_mut(&a)
        .ok_or_else(|| fail("missing monument room endpoint"))?
        .connections[dir] = Some(b);
    rooms
        .get_mut(&b)
        .ok_or_else(|| fail("missing monument room endpoint"))?
        .connections[MOPPOSITE[dir]] = Some(a);
    Ok(())
}
pub(super) fn monument_open(
    rooms: &mut BTreeMap<u16, MonumentGraphRoom>,
    a: u16,
    dir: usize,
    b: u16,
    value: bool,
) -> AssetResult<()> {
    rooms
        .get_mut(&a)
        .ok_or_else(|| fail("missing monument room endpoint"))?
        .openings[dir] = value;
    rooms
        .get_mut(&b)
        .ok_or_else(|| fail("missing monument room endpoint"))?
        .openings[MOPPOSITE[dir]] = value;
    Ok(())
}
pub(super) fn monument_room_bounds(
    transform: TemplateTransform,
    anchor: u16,
    size: [i32; 3],
) -> AssetResult<P1Box> {
    let lo = [
        9 + i32::from(anchor % 5) * 8,
        i32::from(anchor / 25) * 4,
        22 + i32::from((anchor / 5) % 5) * 8,
    ];
    monument_corners(
        transform,
        lo,
        offset(lo, [size[0] * 8 - 1, size[1] * 4 - 1, size[2] * 8 - 1])?,
    )
}
pub(super) fn monument_corners(
    transform: TemplateTransform,
    a: [i32; 3],
    b: [i32; 3],
) -> AssetResult<P1Box> {
    let a = transform.block(a)?;
    let b = transform.block(b)?;
    P1Box::from_inclusive(
        std::array::from_fn(|i| a[i].min(b[i])),
        std::array::from_fn(|i| a[i].max(b[i])),
    )
}
pub(super) fn monument_find_source(
    rooms: &BTreeMap<u16, MonumentGraphRoom>,
    start: u16,
) -> AssetResult<bool> {
    // Native DFS is a directed opening reachability query with a fresh
    // scan index per call. BFS gives the identical predicate, no RNG.
    let mut queue = vec![start];
    let mut seen = BTreeSet::new();
    while let Some(i) = queue.pop() {
        if i == 2 {
            return Ok(true);
        }
        if !seen.insert(i) {
            continue;
        }
        let r = rooms
            .get(&i)
            .ok_or_else(|| fail("dangling monument connection"))?;
        for d in 0..6 {
            if r.openings[d] {
                queue.push(
                    r.connections[d].ok_or_else(|| fail("open monument door lacks neighbor"))?,
                );
            }
        }
    }
    Ok(false)
}
pub(super) fn monument_link(
    rooms: &BTreeMap<u16, MonumentGraphRoom>,
    i: u16,
    dir: usize,
) -> Option<u16> {
    let r = rooms.get(&i)?;
    if !r.openings[dir] {
        return None;
    }
    let n = r.connections[dir]?;
    (!rooms.get(&n)?.claimed).then_some(n)
}
pub(super) fn monument_fit(
    rooms: &BTreeMap<u16, MonumentGraphRoom>,
    i: u16,
) -> (MonumentFittedRoom, [i32; 3], Vec<u16>) {
    use MonumentFittedRoom as F;
    let east = monument_link(rooms, i, MEAST);
    let north = monument_link(rooms, i, MNORTH);
    let up = monument_link(rooms, i, MUP);
    if let (Some(e), Some(u)) = (east, up)
        && let Some(eu) = monument_link(rooms, e, MUP)
    {
        return (F::DoubleXY, [2, 2, 1], vec![i, e, u, eu]);
    }
    if let (Some(n), Some(u)) = (north, up)
        && let Some(nu) = monument_link(rooms, n, MUP)
    {
        return (F::DoubleYZ, [1, 2, 2], vec![i, n, u, nu]);
    }
    if let Some(n) = north {
        return (F::DoubleZ, [1, 1, 2], vec![i, n]);
    }
    if let Some(e) = east {
        return (F::DoubleX, [2, 1, 1], vec![i, e]);
    }
    if let Some(u) = up {
        return (F::DoubleY, [1, 2, 1], vec![i, u]);
    }
    // The seventh fitter always fits; its constructor alone consumes
    // the main-design RNG draw. Down may be open in a sponge top room.
    if [MWEST, MEAST, MNORTH, MSOUTH, MUP]
        .into_iter()
        .all(|d| !rooms[&i].openings[d])
    {
        return (F::SimpleTop, [1, 1, 1], vec![i]);
    }
    (F::Simple { main_design: 0 }, [1, 1, 1], vec![i])
}
/// Native selected-chunk Monument constructor: build room graph, preserve
/// source reachability when closing openings, apply the seven fitters in
/// their constructor order, then append both wings and penthouse. Caller
/// must have admitted the actual surrounding required biome tag and
/// native generation-point predicate. This returns topology, not all
/// MonumentBuilding.postProcess writes.
pub fn generate_ocean_monument_topology(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
) -> AssetResult<MonumentTopology> {
    let [x, z] = root_chunk_origin(chunk_x, chunk_z)?;
    let mut rng = WorldgenRandom::legacy(0);
    rng.set_large_feature_seed(world_seed, chunk_x, chunk_z);
    let orientation = horizontal_direction(&mut rng)?;
    let lo = [add(x, -29)?, 39, add(z, -29)?];
    let building_bounds = P1Box::half_open(lo, offset(lo, [58, 23, 58])?)?;
    let transform = orientation.coordinate_transform(building_bounds);
    let mut rooms = BTreeMap::new();
    for y in 0..=1 {
        for x in 0..5 {
            for z in 0..4 {
                monument_add_room(&mut rooms, monument_room_index(x, y, z), false);
            }
        }
    }
    for x in 1..4 {
        for z in 0..2 {
            monument_add_room(&mut rooms, monument_room_index(x, 2, z), false);
        }
    }
    let order = rooms.keys().copied().collect::<Vec<_>>();
    for &i in &order {
        let x = i32::from(i % 5);
        let y = i32::from(i / 25);
        let z = i32::from((i / 5) % 5);
        for (d, delta) in [
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, 1],
            [0, 0, -1],
            [-1, 0, 0],
            [1, 0, 0],
        ]
        .into_iter()
        .enumerate()
        {
            let [a, b, c] = [x + delta[0], y + delta[1], z + delta[2]];
            if !(0..5).contains(&a) || !(0..3).contains(&b) || !(0..5).contains(&c) {
                continue;
            }
            let n = monument_room_index(a as u16, b as u16, c as u16);
            if rooms.contains_key(&n) {
                monument_connect(&mut rooms, i, d, n)?;
            }
        }
    }
    for i in [1003, 1001, 1002] {
        monument_add_room(&mut rooms, i, true);
    }
    monument_connect(&mut rooms, 52, MUP, 1003)?;
    monument_connect(&mut rooms, 25, MSOUTH, 1001)?;
    monument_connect(&mut rooms, 29, MSOUTH, 1002)?;
    let core = monument_room_index(rng.next_bounded(4)? as u16, 0, 2);
    let core_rooms = vec![
        core,
        core + 1,
        core + 5,
        core + 6,
        core + 25,
        core + 26,
        core + 30,
        core + 31,
    ];
    for &i in &core_rooms {
        rooms
            .get_mut(&i)
            .ok_or_else(|| fail("missing monument core room"))?
            .claimed = true;
    }
    // Native updates all grid openings and the special top connector,
    // not the two wing connectors' reverse opening arrays.
    for i in order.iter().copied().chain(std::iter::once(1003)) {
        let r = rooms
            .get_mut(&i)
            .ok_or_else(|| fail("missing graph room"))?;
        r.openings = r.connections.map(|n| n.is_some());
    }
    let mut shuffled = order;
    for n in (2..=shuffled.len()).rev() {
        let j = rng.next_bounded(n as u32)? as usize;
        shuffled.swap(n - 1, j);
    }
    for &i in &shuffled {
        let mut removed = 0;
        for _ in 0..5 {
            if removed >= 2 {
                break;
            }
            let d = rng.next_bounded(6)? as usize;
            let r = &rooms[&i];
            if !r.openings[d] {
                continue;
            }
            let n = r.connections[d].ok_or_else(|| fail("opening lacks monument room"))?;
            monument_open(&mut rooms, i, d, n, false)?;
            if monument_find_source(&rooms, i)? && monument_find_source(&rooms, n)? {
                removed += 1;
            } else {
                monument_open(&mut rooms, i, d, n, true)?;
            }
        }
    }
    rooms
        .get_mut(&2)
        .ok_or_else(|| fail("missing monument entry"))?
        .claimed = true;
    let mut pieces = vec![
        MonumentTopologyPiece {
            kind: MonumentFittedRoom::Entry,
            bounds: monument_room_bounds(transform, 2, [1, 1, 1])?,
            room_indices: vec![2],
        },
        MonumentTopologyPiece {
            kind: MonumentFittedRoom::Core,
            bounds: monument_room_bounds(transform, core, [2, 2, 2])?,
            room_indices: core_rooms,
        },
    ];
    for i in shuffled {
        if rooms[&i].claimed {
            continue;
        }
        let (mut kind, size, ids) = monument_fit(&rooms, i);
        if matches!(kind, MonumentFittedRoom::Simple { .. }) {
            kind = MonumentFittedRoom::Simple {
                main_design: rng.next_bounded(3)? as u8,
            };
        }
        for &n in &ids {
            let r = rooms
                .get_mut(&n)
                .ok_or_else(|| fail("missing fitted monument room"))?;
            require(!r.claimed, "overlapping monument room fit")?;
            r.claimed = true;
        }
        pieces.push(MonumentTopologyPiece {
            kind,
            bounds: monument_room_bounds(transform, i, size)?,
            room_indices: ids,
        });
    }
    let wing = rng.next_int();
    for (n, a, b) in [
        (wing, [1, 1, 1], [23, 8, 21]),
        (wing.wrapping_add(1), [34, 1, 1], [56, 8, 21]),
    ] {
        pieces.push(MonumentTopologyPiece {
            kind: MonumentFittedRoom::Wing {
                main_design: n & 1 != 0,
            },
            bounds: monument_corners(transform, a, b)?,
            room_indices: Vec::new(),
        });
    }
    pieces.push(MonumentTopologyPiece {
        kind: MonumentFittedRoom::Penthouse,
        bounds: monument_corners(transform, [22, 13, 22], [35, 17, 35])?,
        room_indices: Vec::new(),
    });
    require(
        rooms.values().all(|r| r.claimed),
        "monument fitter left unclaimed rooms",
    )?;
    Ok(MonumentTopology {
        building_bounds,
        orientation,
        rooms,
        pieces,
    })
}
