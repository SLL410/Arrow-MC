use super::*;
use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms};
use crate::worldgen::{
    AssetError, AssetResult, LegacyWorldgenRandom, WorldgenAssets, WorldgenRandom,
};
use crate::worldgen_p1::{P1Box, TemplateTransform};
use arrow_protocol::generated::blocks;

pub(super) fn fail(s: impl Into<String>) -> AssetError {
    AssetError::Invalid(s.into())
}
pub(super) fn require(ok: bool, msg: &str) -> AssetResult<()> {
    if ok { Ok(()) } else { Err(fail(msg)) }
}
pub(super) fn add(a: i32, b: i32) -> AssetResult<i32> {
    a.checked_add(b)
        .ok_or_else(|| fail("large structure coordinate overflow"))
}
pub(super) fn offset(a: [i32; 3], b: [i32; 3]) -> AssetResult<[i32; 3]> {
    Ok([add(a[0], b[0])?, add(a[1], b[1])?, add(a[2], b[2])?])
}
pub(super) fn default_state(t: &BlockStateTransforms, name: &str) -> AssetResult<u32> {
    let id = blocks::default_state_id(name)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| fail(format!("unknown block {name}")))?;
    require(
        t.describe(id).is_some_and(|v| v.name == name),
        "large piece default registry mismatch",
    )?;
    Ok(id)
}
pub(super) fn state(
    t: &BlockStateTransforms,
    name: &str,
    props: &[(&str, &str)],
) -> AssetResult<u32> {
    let mut key = t
        .describe(default_state(t, name)?)
        .ok_or_else(|| fail("unknown default state"))?
        .clone();
    for &(k, v) in props {
        let property = key
            .properties
            .get_mut(k)
            .ok_or_else(|| fail(format!("unknown {name} property {k}")))?;
        *property = v.to_owned();
    }
    t.resolve_exact(&key)
        .ok_or_else(|| fail(format!("missing exact {name} state {:?}", key.properties)))
}
pub(super) fn state_name(t: &BlockStateTransforms, id: u32) -> AssetResult<&str> {
    t.describe(id)
        .map(|b| b.name.as_str())
        .ok_or_else(|| fail("unknown large structure block state"))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LargeDirection {
    North,
    East,
    South,
    West,
}
impl LargeDirection {
    pub(super) fn state_transform(self) -> (BlockMirror, BlockRotation) {
        match self {
            Self::North => (BlockMirror::None, BlockRotation::None),
            Self::South => (BlockMirror::LeftRight, BlockRotation::None),
            Self::East => (BlockMirror::None, BlockRotation::Clockwise90),
            Self::West => (BlockMirror::LeftRight, BlockRotation::Clockwise90),
        }
    }
    pub(super) fn coordinate_transform(self, b: P1Box) -> TemplateTransform {
        let lo = P1Box::min(&b);
        let hi = b.max_inclusive();
        let (origin, mirror, rotation) = match self {
            Self::North => (
                [lo[0], lo[1], hi[2]],
                BlockMirror::LeftRight,
                BlockRotation::None,
            ),
            Self::South => (lo, BlockMirror::None, BlockRotation::None),
            Self::East => (lo, BlockMirror::LeftRight, BlockRotation::Clockwise90),
            Self::West => (
                [hi[0], lo[1], lo[2]],
                BlockMirror::None,
                BlockRotation::Clockwise90,
            ),
        };
        TemplateTransform {
            origin,
            pivot: [0; 3],
            mirror,
            rotation,
        }
    }
    pub(super) fn oriented_bounds(
        self,
        anchor: [i32; 3],
        off: [i32; 3],
        size: [i32; 3],
    ) -> AssetResult<P1Box> {
        // Actual inclusive BoundingBox.orientBox cases, represented using
        // the shared P1Box half-open primitive.
        let [x, y, z] = anchor;
        let [ox, oy, oz] = off;
        let [w, h, d] = size;
        let y0 = add(y, oy)?;
        let y1 = add(y0, h - 1)?;
        let (x0, z0, x1, z1) = match self {
            Self::North => (
                add(x, ox)?,
                add(add(z, -d + 1)?, oz)?,
                add(add(x, ox)?, w - 1)?,
                add(z, oz)?,
            ),
            Self::South => (
                add(x, ox)?,
                add(z, oz)?,
                add(add(x, ox)?, w - 1)?,
                add(add(z, oz)?, d - 1)?,
            ),
            Self::West => (
                add(add(x, -d + 1)?, oz)?,
                add(z, ox)?,
                add(x, oz)?,
                add(add(z, ox)?, w - 1)?,
            ),
            Self::East => (
                add(x, oz)?,
                add(z, ox)?,
                add(add(x, oz)?, d - 1)?,
                add(add(z, ox)?, w - 1)?,
            ),
        };
        P1Box::from_inclusive([x0, y0, z0], [x1, y1, z1])
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FortressPiece {
    Start,
    BridgeCrossing,
    BridgeStraight,
    BridgeEndFiller,
    CastleEntrance,
    CastleSmallCorridor,
    CastleSmallCorridorLeftTurn,
    CastleSmallCorridorRightTurn,
    CastleStalkRoom,
    MonsterThrone,
    StairsRoom,
    CastleCorridorTBalcony,
    CastleCorridorStairs,
    CastleSmallCorridorCrossing,
    RoomCrossing,
}
impl FortressPiece {
    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "StartPiece",
            Self::BridgeCrossing => "BridgeCrossing",
            Self::BridgeStraight => "BridgeStraight",
            Self::BridgeEndFiller => "BridgeEndFiller",
            Self::CastleEntrance => "CastleEntrance",
            Self::CastleSmallCorridor => "CastleSmallCorridorPiece",
            Self::CastleSmallCorridorLeftTurn => "CastleSmallCorridorLeftTurnPiece",
            Self::CastleSmallCorridorRightTurn => "CastleSmallCorridorRightTurnPiece",
            Self::CastleStalkRoom => "CastleStalkRoom",
            Self::MonsterThrone => "MonsterThrone",
            Self::StairsRoom => "StairsRoom",
            Self::CastleCorridorTBalcony => "CastleCorridorTBalconyPiece",
            Self::CastleCorridorStairs => "CastleCorridorStairsPiece",
            Self::CastleSmallCorridorCrossing => "CastleSmallCorridorCrossingPiece",
            Self::RoomCrossing => "RoomCrossing",
        }
    }
    pub(super) fn spec(self) -> ([i32; 3], [i32; 3]) {
        match self {
            Self::Start => ([0, 0, 0], [19, 10, 19]),
            Self::BridgeCrossing => ([-8, -3, 0], [19, 10, 19]),
            Self::BridgeStraight => ([-1, -3, 0], [5, 10, 19]),
            Self::BridgeEndFiller => ([-1, -3, 0], [5, 10, 8]),
            Self::CastleEntrance | Self::CastleStalkRoom => ([-5, -3, 0], [13, 14, 13]),
            Self::CastleSmallCorridor
            | Self::CastleSmallCorridorLeftTurn
            | Self::CastleSmallCorridorRightTurn
            | Self::CastleSmallCorridorCrossing => ([-1, 0, 0], [5, 7, 5]),
            Self::MonsterThrone => ([-2, 0, 0], [7, 8, 9]),
            Self::StairsRoom => ([-2, 0, 0], [7, 11, 7]),
            Self::CastleCorridorTBalcony => ([-3, 0, 0], [9, 7, 9]),
            Self::CastleCorridorStairs => ([-1, -7, 0], [5, 14, 10]),
            Self::RoomCrossing => ([-2, 0, 0], [7, 9, 7]),
        }
    }
    pub fn candidate_bounds(
        self,
        anchor: [i32; 3],
        direction: LargeDirection,
        existing: &[P1Box],
    ) -> AssetResult<Option<P1Box>> {
        if self == Self::Start {
            return Err(fail("start uses selected root bounding box"));
        }
        let (off, size) = self.spec();
        let b = direction.oriented_bounds(anchor, off, size)?;
        Ok((P1Box::min(&b)[1] > 10
            && !existing
                .iter()
                .any(|candidate| candidate.intersection(b).is_some()))
        .then_some(b))
    }
}
#[derive(Debug, Clone, Copy)]
pub struct FortressWeight {
    pub piece: FortressPiece,
    pub weight: u32,
    pub max_count: Option<u32>,
    pub repeat: bool,
}
pub const FORTRESS_BRIDGE_WEIGHTS: [FortressWeight; 6] = [
    FortressWeight {
        piece: FortressPiece::BridgeStraight,
        weight: 30,
        max_count: None,
        repeat: true,
    },
    FortressWeight {
        piece: FortressPiece::BridgeCrossing,
        weight: 10,
        max_count: Some(4),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::RoomCrossing,
        weight: 10,
        max_count: Some(4),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::StairsRoom,
        weight: 10,
        max_count: Some(3),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::MonsterThrone,
        weight: 5,
        max_count: Some(2),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::CastleEntrance,
        weight: 5,
        max_count: Some(1),
        repeat: false,
    },
];
pub const FORTRESS_CASTLE_WEIGHTS: [FortressWeight; 7] = [
    FortressWeight {
        piece: FortressPiece::CastleSmallCorridor,
        weight: 25,
        max_count: None,
        repeat: true,
    },
    FortressWeight {
        piece: FortressPiece::CastleSmallCorridorCrossing,
        weight: 15,
        max_count: Some(5),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::CastleSmallCorridorRightTurn,
        weight: 5,
        max_count: Some(10),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::CastleSmallCorridorLeftTurn,
        weight: 5,
        max_count: Some(10),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::CastleCorridorStairs,
        weight: 10,
        max_count: Some(3),
        repeat: true,
    },
    FortressWeight {
        piece: FortressPiece::CastleCorridorTBalcony,
        weight: 7,
        max_count: Some(2),
        repeat: false,
    },
    FortressWeight {
        piece: FortressPiece::CastleStalkRoom,
        weight: 5,
        max_count: Some(2),
        repeat: false,
    },
];

// MC 26.3 NetherFortressStructure.generatePieces, StartPiece and
// NetherBridgePiece.generatePiece/generateAndAddPiece. Placement selection
// deliberately starts from an already eligible structure chunk. Placement-set
// selection and biome admission precede this generator in the native owner.
#[derive(Clone, Copy)]
pub(super) enum ChildSide {
    Forward,
    Left,
    Right,
}
pub(super) fn root_chunk_origin(chunk_x: i32, chunk_z: i32) -> AssetResult<[i32; 2]> {
    Ok([
        chunk_x
            .checked_mul(16)
            .ok_or_else(|| fail("structure chunk x overflow"))?,
        chunk_z
            .checked_mul(16)
            .ok_or_else(|| fail("structure chunk z overflow"))?,
    ])
}
pub(super) fn horizontal_direction(
    random: &mut LegacyWorldgenRandom,
) -> AssetResult<LargeDirection> {
    // Direction.Plane.HORIZONTAL declaration order.
    Ok([
        LargeDirection::North,
        LargeDirection::East,
        LargeDirection::South,
        LargeDirection::West,
    ][random.next_bounded(4)? as usize])
}
pub(super) fn child_anchor(
    bounds: P1Box,
    orientation: LargeDirection,
    side: ChildSide,
    a: i32,
    b: i32,
) -> AssetResult<([i32; 3], LargeDirection)> {
    use LargeDirection as D;
    let lo = P1Box::min(&bounds);
    let hi = bounds.max_exclusive();
    match side {
        ChildSide::Forward => match orientation {
            D::North => Ok(([add(lo[0], a)?, add(lo[1], b)?, add(lo[2], -1)?], D::North)),
            D::South => Ok(([add(lo[0], a)?, add(lo[1], b)?, hi[2]], D::South)),
            D::West => Ok(([add(lo[0], -1)?, add(lo[1], b)?, add(lo[2], a)?], D::West)),
            D::East => Ok(([hi[0], add(lo[1], b)?, add(lo[2], a)?], D::East)),
        },
        ChildSide::Left => match orientation {
            D::North | D::South => Ok(([add(lo[0], -1)?, add(lo[1], a)?, add(lo[2], b)?], D::West)),
            D::West | D::East => Ok(([add(lo[0], b)?, add(lo[1], a)?, add(lo[2], -1)?], D::North)),
        },
        ChildSide::Right => match orientation {
            D::North | D::South => Ok(([hi[0], add(lo[1], a)?, add(lo[2], b)?], D::East)),
            D::West | D::East => Ok(([add(lo[0], b)?, add(lo[1], a)?, hi[2]], D::South)),
        },
    }
}
pub(super) fn move_piece_y(piece: &mut PlannedLargePiece, dy: i32) -> AssetResult<()> {
    piece.bounds = P1Box::half_open(
        offset(P1Box::min(&piece.bounds), [0, dy, 0])?,
        offset(piece.bounds.max_exclusive(), [0, dy, 0])?,
    )?;
    Ok(())
}
pub(super) struct FortressBuilder {
    random: LegacyWorldgenRandom,
    pieces: Vec<PlannedLargePiece>,
    bounds: Vec<P1Box>,
    pending: Vec<usize>,
    bridge: Vec<(FortressWeight, u32)>,
    castle: Vec<(FortressWeight, u32)>,
    previous: Option<FortressPiece>,
}
impl FortressBuilder {
    fn create(
        random: &mut LegacyWorldgenRandom,
        bounds: &[P1Box],
        kind: FortressPiece,
        anchor: [i32; 3],
        dir: LargeDirection,
        depth: u32,
    ) -> AssetResult<Option<PlannedLargePiece>> {
        let Some(b) = kind.candidate_bounds(anchor, dir, bounds)? else {
            return Ok(None);
        };
        let state = match kind {
            FortressPiece::BridgeEndFiller => FortressPieceState::EndFiller {
                self_seed: random.next_int(),
            },
            FortressPiece::CastleSmallCorridorLeftTurn
            | FortressPiece::CastleSmallCorridorRightTurn => FortressPieceState::Chest {
                needed: random.next_bounded(3)? == 0,
            },
            FortressPiece::MonsterThrone => FortressPieceState::Spawner { placed: false },
            FortressPiece::Start
            | FortressPiece::BridgeCrossing
            | FortressPiece::BridgeStraight
            | FortressPiece::CastleEntrance
            | FortressPiece::CastleSmallCorridor
            | FortressPiece::CastleStalkRoom
            | FortressPiece::StairsRoom
            | FortressPiece::CastleCorridorTBalcony
            | FortressPiece::CastleCorridorStairs
            | FortressPiece::CastleSmallCorridorCrossing
            | FortressPiece::RoomCrossing => FortressPieceState::Plain,
        };
        Ok(Some(PlannedLargePiece::fortress(
            kind, b, depth, dir, state,
        )?))
    }
    fn push(&mut self, p: PlannedLargePiece) -> AssetResult<()> {
        require(
            self.pieces.len() < 65_536,
            "fortress generation exceeds bounded piece inventory",
        )?;
        self.pending.push(self.pieces.len());
        self.bounds.push(p.bounds);
        self.pieces.push(p);
        Ok(())
    }
    fn child(
        &mut self,
        parent: &PlannedLargePiece,
        side: ChildSide,
        a: i32,
        b: i32,
        castle: bool,
    ) -> AssetResult<()> {
        let orientation = parent
            .orientation
            .ok_or_else(|| fail("fortress piece missing direction"))?;
        let (anchor, dir) = child_anchor(parent.bounds, orientation, side, a, b)?;
        let root = P1Box::min(&self.bounds[0]);
        if (i64::from(anchor[0]) - i64::from(root[0])).abs() > 112
            || (i64::from(anchor[2]) - i64::from(root[2])).abs() > 112
        {
            // Native generateAndAddPiece returns this candidate without
            // adding it to the builder. A valid candidate still consumes its
            // saved selfSeed at the parent's depth.
            drop(Self::create(
                &mut self.random,
                &self.bounds,
                FortressPiece::BridgeEndFiller,
                anchor,
                dir,
                parent.depth,
            )?);
            return Ok(());
        }
        let depth = parent.depth + 1;
        let entries = if castle {
            &mut self.castle
        } else {
            &mut self.bridge
        };
        // updatePieceWeight is -1 once all limited entries are exhausted,
        // even when an unlimited straight corridor remains in the list.
        let can_place = entries
            .iter()
            .any(|(w, n)| w.max_count.is_some_and(|max| *n < max));
        if can_place && depth <= 30 {
            let total = entries.iter().map(|(w, _)| w.weight).sum::<u32>();
            for _ in 0..5 {
                let mut selected = self.random.next_bounded(total)? as i32;
                for i in 0..entries.len() {
                    let (w, count) = entries[i];
                    selected -= w.weight as i32;
                    if selected >= 0 {
                        continue;
                    }
                    if w.max_count.is_some_and(|max| count >= max)
                        || (self.previous == Some(w.piece) && !w.repeat)
                    {
                        break;
                    }
                    // Failed collision leaves the residual negative so
                    // the next weight is attempted, as in native iterator.
                    if let Some(p) =
                        Self::create(&mut self.random, &self.bounds, w.piece, anchor, dir, depth)?
                    {
                        self.previous = Some(w.piece);
                        entries[i].1 += 1;
                        if w.max_count == Some(entries[i].1) {
                            entries.remove(i);
                        }
                        return self.push(p);
                    }
                }
            }
        }
        if let Some(p) = Self::create(
            &mut self.random,
            &self.bounds,
            FortressPiece::BridgeEndFiller,
            anchor,
            dir,
            depth,
        )? {
            self.push(p)?;
        }
        Ok(())
    }
    fn expand(&mut self, index: usize) -> AssetResult<()> {
        use ChildSide::{Forward, Left, Right};
        use FortressPiece as F;
        let p = self.pieces[index].clone();
        let PieceProgram::Fortress(kind, _) = p.program else {
            return Err(fail("non-fortress piece in builder"));
        };
        match kind {
            F::Start | F::BridgeCrossing => {
                self.child(&p, Forward, 8, 3, false)?;
                self.child(&p, Left, 3, 8, false)?;
                self.child(&p, Right, 3, 8, false)?;
            }
            F::BridgeStraight => self.child(&p, Forward, 1, 3, false)?,
            F::RoomCrossing => {
                self.child(&p, Forward, 2, 0, false)?;
                self.child(&p, Left, 0, 2, false)?;
                self.child(&p, Right, 0, 2, false)?;
            }
            F::StairsRoom => self.child(&p, Right, 6, 2, false)?,
            F::CastleEntrance => self.child(&p, Forward, 5, 3, true)?,
            F::CastleSmallCorridor | F::CastleCorridorStairs => {
                self.child(&p, Forward, 1, 0, true)?
            }
            F::CastleSmallCorridorCrossing => {
                self.child(&p, Forward, 1, 0, true)?;
                self.child(&p, Left, 0, 1, true)?;
                self.child(&p, Right, 0, 1, true)?;
            }
            F::CastleSmallCorridorLeftTurn => self.child(&p, Left, 0, 1, true)?,
            F::CastleSmallCorridorRightTurn => self.child(&p, Right, 0, 1, true)?,
            F::CastleStalkRoom => {
                self.child(&p, Forward, 5, 3, true)?;
                self.child(&p, Forward, 5, 11, true)?;
            }
            F::CastleCorridorTBalcony => {
                let side = if matches!(
                    p.orientation,
                    Some(LargeDirection::West | LargeDirection::North)
                ) {
                    5
                } else {
                    1
                };
                let castle = self.random.next_bounded(8)? > 0;
                self.child(&p, Left, 0, side, castle)?;
                let castle = self.random.next_bounded(8)? > 0;
                self.child(&p, Right, 0, side, castle)?;
            }
            F::BridgeEndFiller | F::MonsterThrone => {}
        }
        Ok(())
    }
}
/// Derive the complete selected-chunk fortress start and its ordered pieces
/// using the native legacy seed and pending-child queue. This is a plan,
/// not a receipt that a native world has applied the projected blocks.
pub fn generate_nether_fortress(
    assets: &WorldgenAssets,
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
) -> AssetResult<LargeStructurePlacementPlan> {
    let [x, z] = root_chunk_origin(chunk_x, chunk_z)?;
    let mut random = WorldgenRandom::legacy(0);
    random.set_large_feature_seed(world_seed, chunk_x, chunk_z);
    let dir = horizontal_direction(&mut random)?;
    let lo = [add(x, 2)?, 64, add(z, 2)?];
    let root = P1Box::half_open(lo, offset(lo, [19, 10, 19])?)?;
    let start = PlannedLargePiece::fortress(
        FortressPiece::Start,
        root,
        0,
        dir,
        FortressPieceState::Plain,
    )?;
    let mut builder = FortressBuilder {
        random,
        pieces: vec![start],
        bounds: vec![root],
        pending: Vec::new(),
        bridge: FORTRESS_BRIDGE_WEIGHTS
            .into_iter()
            .map(|w| (w, 0))
            .collect(),
        castle: FORTRESS_CASTLE_WEIGHTS
            .into_iter()
            .map(|w| (w, 0))
            .collect(),
        previous: None,
    };
    builder.expand(0)?;
    while !builder.pending.is_empty() {
        let selected = builder.random.next_bounded(builder.pending.len() as u32)? as usize;
        let i = builder.pending.remove(selected);
        builder.expand(i)?;
    }
    // StructurePiecesBuilder.moveInsideHeights(48,70) uses an exclusive
    // bound for spare height, and consumes no draw when spare <= 1.
    let lo = builder
        .bounds
        .iter()
        .map(|b| P1Box::min(b)[1])
        .min()
        .ok_or_else(|| fail("empty fortress bounds"))?;
    let hi = builder
        .bounds
        .iter()
        .map(|b| b.max_exclusive()[1])
        .max()
        .ok_or_else(|| fail("empty fortress bounds"))?;
    let spare = 23 - (hi - lo);
    let target = if spare > 1 {
        48 + builder.random.next_bounded(spare as u32)? as i32
    } else {
        48
    };
    for p in &mut builder.pieces {
        move_piece_y(p, target - lo)?;
    }
    LargeStructurePlacementPlan::from_selected_pieces(assets, "minecraft:fortress", builder.pieces)
}

/// Stronghold start graph and native constructor fields. This inventory is
/// separate from a complete rasterizable placement plan. The selected
/// piece API admits only the implemented exact programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrongholdDoor {
    Opening,
    Wood,
    Grates,
    Iron,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrongholdPieceKind {
    Start,
    Straight,
    PrisonHall,
    LeftTurn,
    RightTurn,
    RoomCrossing,
    StraightStairsDown,
    StairsDown,
    FiveCrossing,
    ChestCorridor,
    Library,
    PortalRoom,
    FillerCorridor,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrongholdPieceFields {
    Plain,
    Straight {
        left: bool,
        right: bool,
    },
    RoomCrossing {
        variant: u8,
    },
    FiveCrossing {
        left_low: bool,
        left_high: bool,
        right_low: bool,
        right_high: bool,
    },
    Library {
        tall: bool,
    },
    Filler {
        steps: u8,
    },
    ChestCorridor {
        placed: bool,
    },
    PortalRoom {
        spawner_placed: bool,
    },
}
#[derive(Debug, Clone, Copy)]
pub struct StrongholdTopologyPiece {
    pub kind: StrongholdPieceKind,
    pub bounds: P1Box,
    pub depth: u32,
    pub orientation: LargeDirection,
    pub door: StrongholdDoor,
    pub fields: StrongholdPieceFields,
}
#[derive(Debug)]
pub struct StrongholdTopology {
    pub pieces: Vec<StrongholdTopologyPiece>,
    pub portal_index: usize,
    pub attempts: u32,
}
impl StrongholdTopology {
    /// Convert an implemented topology piece to a native-ready selected
    /// piece projector; other programs cannot be represented as success.
    pub fn selected_piece(&self, i: usize) -> AssetResult<PlannedLargePiece> {
        use StrongholdPieceKind as K;
        let p = *self
            .pieces
            .get(i)
            .ok_or_else(|| fail("stronghold piece index out of bounds"))?;
        let (name, size, chest_placed) = match (p.kind, p.fields) {
            (K::Start, StrongholdPieceFields::Plain) => ("StartPiece", [5, 11, 5], false),
            (K::Straight, StrongholdPieceFields::Straight { .. }) => ("Straight", [5, 5, 7], false),
            (K::PrisonHall, StrongholdPieceFields::Plain) => ("PrisonHall", [9, 5, 11], false),
            (K::LeftTurn, StrongholdPieceFields::Plain) => ("LeftTurn", [5, 5, 5], false),
            (K::RightTurn, StrongholdPieceFields::Plain) => ("RightTurn", [5, 5, 5], false),
            (K::StraightStairsDown, StrongholdPieceFields::Plain) => {
                ("StraightStairsDown", [5, 11, 8], false)
            }
            (K::StairsDown, StrongholdPieceFields::Plain) => ("StairsDown", [5, 11, 5], false),
            (K::ChestCorridor, StrongholdPieceFields::ChestCorridor { placed }) => {
                ("ChestCorridor", [5, 5, 7], placed)
            }
            (K::FillerCorridor, StrongholdPieceFields::Filler { steps }) => {
                require(
                    (2..=3).contains(&steps),
                    "native stronghold filler steps outside bound",
                )?;
                ("FillerCorridor", [5, 5, i32::from(steps)], false)
            }
            (K::PortalRoom, StrongholdPieceFields::PortalRoom { spawner_placed }) => {
                return PlannedLargePiece::portal_room(
                    p.bounds,
                    p.depth,
                    p.orientation,
                    spawner_placed,
                );
            }
            (K::RoomCrossing, StrongholdPieceFields::RoomCrossing { variant }) => {
                require(variant <= 4, "native room crossing design out of range")?;
                ("RoomCrossing", [11, 7, 11], false)
            }
            (K::FiveCrossing, StrongholdPieceFields::FiveCrossing { .. }) => {
                ("FiveCrossing", [10, 9, 11], false)
            }
            (K::Library, StrongholdPieceFields::Library { tall }) => {
                ("Library", [14, if tall { 11 } else { 6 }, 15], false)
            }
            (kind, fields) => {
                return Err(fail(format!(
                    "stronghold constructor field mismatch {kind:?}/{fields:?}"
                )));
            }
        };
        require(
            p.depth <= 51,
            "stronghold selected depth outside native bound",
        )?;
        verify_size(p.bounds, p.orientation, size)?;
        let (mirror, rotation) = p.orientation.state_transform();
        Ok(PlannedLargePiece {
            name: name.to_owned(),
            bounds: p.bounds,
            depth: p.depth,
            orientation: Some(p.orientation),
            template_name: None,
            mirror,
            rotation,
            program: PieceProgram::StrongholdSelected(p, chest_placed),
        })
    }
    pub fn portal_placement(&self) -> AssetResult<PlannedLargePiece> {
        let p = self
            .pieces
            .get(self.portal_index)
            .ok_or_else(|| fail("stronghold portal index out of bounds"))?;
        let StrongholdPieceFields::PortalRoom { spawner_placed } = p.fields else {
            return Err(fail("stronghold portal index is not a portal room"));
        };
        PlannedLargePiece::portal_room(p.bounds, p.depth, p.orientation, spawner_placed)
    }
    /// Convert all 13 Stronghold piece kinds in this topology into a complete
    /// chunk-clippable placement plan.
    pub fn into_placement_plan(
        &self,
        assets: &WorldgenAssets,
    ) -> AssetResult<LargeStructurePlacementPlan> {
        let mut pieces = Vec::with_capacity(self.pieces.len());
        for i in 0..self.pieces.len() {
            pieces.push(self.selected_piece(i)?);
        }
        LargeStructurePlacementPlan::from_selected_pieces(assets, "minecraft:stronghold", pieces)
    }
}
// Root Start and collision Filler are not weighted constructors. A
// distinct input type prevents either from entering the native weighted
// factory rather than accepting them and returning a grouped rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StrongholdWeightedKind {
    Straight,
    PrisonHall,
    LeftTurn,
    RightTurn,
    RoomCrossing,
    StraightStairsDown,
    StairsDown,
    FiveCrossing,
    ChestCorridor,
    Library,
    PortalRoom,
}
impl StrongholdWeightedKind {
    fn kind(self) -> StrongholdPieceKind {
        match self {
            Self::Straight => StrongholdPieceKind::Straight,
            Self::PrisonHall => StrongholdPieceKind::PrisonHall,
            Self::LeftTurn => StrongholdPieceKind::LeftTurn,
            Self::RightTurn => StrongholdPieceKind::RightTurn,
            Self::RoomCrossing => StrongholdPieceKind::RoomCrossing,
            Self::StraightStairsDown => StrongholdPieceKind::StraightStairsDown,
            Self::StairsDown => StrongholdPieceKind::StairsDown,
            Self::FiveCrossing => StrongholdPieceKind::FiveCrossing,
            Self::ChestCorridor => StrongholdPieceKind::ChestCorridor,
            Self::Library => StrongholdPieceKind::Library,
            Self::PortalRoom => StrongholdPieceKind::PortalRoom,
        }
    }
}
pub(super) const STRONGHOLD_WEIGHTS: [(StrongholdWeightedKind, u32, u32, u32); 11] = [
    (StrongholdWeightedKind::Straight, 40, 0, 0),
    (StrongholdWeightedKind::PrisonHall, 5, 5, 0),
    (StrongholdWeightedKind::LeftTurn, 20, 0, 0),
    (StrongholdWeightedKind::RightTurn, 20, 0, 0),
    (StrongholdWeightedKind::RoomCrossing, 10, 6, 0),
    (StrongholdWeightedKind::StraightStairsDown, 5, 5, 0),
    (StrongholdWeightedKind::StairsDown, 5, 5, 0),
    (StrongholdWeightedKind::FiveCrossing, 5, 4, 0),
    (StrongholdWeightedKind::ChestCorridor, 5, 4, 0),
    (StrongholdWeightedKind::Library, 10, 2, 5),
    (StrongholdWeightedKind::PortalRoom, 20, 1, 6),
];
pub(super) fn stronghold_door(random: &mut LegacyWorldgenRandom) -> AssetResult<StrongholdDoor> {
    Ok([
        StrongholdDoor::Opening,
        StrongholdDoor::Opening,
        StrongholdDoor::Wood,
        StrongholdDoor::Grates,
        StrongholdDoor::Iron,
    ][random.next_bounded(5)? as usize])
}
pub(super) struct StrongholdBuilder {
    rng: LegacyWorldgenRandom,
    pieces: Vec<StrongholdTopologyPiece>,
    pending: Vec<usize>,
    weights: Vec<((StrongholdWeightedKind, u32, u32, u32), u32)>,
    previous: Option<StrongholdWeightedKind>,
    imposed: Option<StrongholdWeightedKind>,
    portal: Option<usize>,
}
impl StrongholdBuilder {
    fn intersects(&self, b: P1Box) -> bool {
        self.pieces
            .iter()
            .any(|p| p.bounds.intersection(b).is_some())
    }
    fn create(
        &mut self,
        k: StrongholdWeightedKind,
        anchor: [i32; 3],
        dir: LargeDirection,
        depth: u32,
    ) -> AssetResult<Option<StrongholdTopologyPiece>> {
        use StrongholdWeightedKind as K;
        let (off, size) = match k {
            K::Straight | K::ChestCorridor => ([-1, -1, 0], [5, 5, 7]),
            K::PrisonHall => ([-1, -1, 0], [9, 5, 11]),
            K::LeftTurn | K::RightTurn => ([-1, -1, 0], [5, 5, 5]),
            K::RoomCrossing => ([-4, -1, 0], [11, 7, 11]),
            K::StraightStairsDown => ([-1, -7, 0], [5, 11, 8]),
            K::StairsDown => ([-1, -7, 0], [5, 11, 5]),
            K::FiveCrossing => ([-4, -3, 0], [10, 9, 11]),
            K::Library => ([-4, -1, 0], [14, 11, 15]),
            K::PortalRoom => ([-4, -1, 0], [11, 8, 16]),
        };
        let mut bounds = dir.oriented_bounds(anchor, off, size)?;
        if P1Box::min(&bounds)[1] <= 10 || self.intersects(bounds) {
            if k != K::Library {
                return Ok(None);
            }
            bounds = dir.oriented_bounds(anchor, off, [14, 6, 15])?;
            if P1Box::min(&bounds)[1] <= 10 || self.intersects(bounds) {
                return Ok(None);
            }
        }
        let door = if k == K::PortalRoom {
            StrongholdDoor::Opening
        } else {
            stronghold_door(&mut self.rng)?
        };
        let fields = match k {
            K::Straight => StrongholdPieceFields::Straight {
                left: self.rng.next_bounded(2)? == 0,
                right: self.rng.next_bounded(2)? == 0,
            },
            K::RoomCrossing => StrongholdPieceFields::RoomCrossing {
                variant: self.rng.next_bounded(5)? as u8,
            },
            K::FiveCrossing => StrongholdPieceFields::FiveCrossing {
                left_low: self.rng.next_boolean(),
                left_high: self.rng.next_boolean(),
                right_low: self.rng.next_boolean(),
                right_high: self.rng.next_bounded(3)? > 0,
            },
            K::Library => StrongholdPieceFields::Library {
                tall: bounds.max_exclusive()[1] - P1Box::min(&bounds)[1] > 6,
            },
            K::ChestCorridor => StrongholdPieceFields::ChestCorridor { placed: false },
            K::PortalRoom => StrongholdPieceFields::PortalRoom {
                spawner_placed: false,
            },
            K::PrisonHall | K::LeftTurn | K::RightTurn | K::StraightStairsDown | K::StairsDown => {
                StrongholdPieceFields::Plain
            }
        };
        Ok(Some(StrongholdTopologyPiece {
            kind: k.kind(),
            bounds,
            depth,
            orientation: dir,
            door,
            fields,
        }))
    }
    fn filler(
        &self,
        anchor: [i32; 3],
        dir: LargeDirection,
        depth: u32,
    ) -> AssetResult<Option<StrongholdTopologyPiece>> {
        let b = dir.oriented_bounds(anchor, [-1, -1, 0], [5, 5, 4])?;
        let Some(hit) = self
            .pieces
            .iter()
            .find(|p| p.bounds.intersection(b).is_some())
        else {
            return Ok(None);
        };
        if P1Box::min(&hit.bounds)[1] != P1Box::min(&b)[1] {
            return Ok(None);
        }
        for n in [2, 1] {
            let shorter = dir.oriented_bounds(anchor, [-1, -1, 0], [5, 5, n])?;
            if hit.bounds.intersection(shorter).is_none() {
                let bounds = dir.oriented_bounds(anchor, [-1, -1, 0], [5, 5, n + 1])?;
                if P1Box::min(&bounds)[1] <= 1 {
                    return Ok(None);
                }
                return Ok(Some(StrongholdTopologyPiece {
                    kind: StrongholdPieceKind::FillerCorridor,
                    bounds,
                    depth,
                    orientation: dir,
                    door: StrongholdDoor::Opening,
                    fields: StrongholdPieceFields::Filler {
                        steps: (n + 1) as u8,
                    },
                }));
            }
        }
        Ok(None)
    }
    fn choose(
        &mut self,
        anchor: [i32; 3],
        dir: LargeDirection,
        depth: u32,
    ) -> AssetResult<Option<StrongholdTopologyPiece>> {
        if !self
            .weights
            .iter()
            .any(|((_, _, max, _), n)| *max > 0 && n < max)
        {
            return Ok(None);
        }
        if let Some(k) = self.imposed.take()
            && let Some(p) = self.create(k, anchor, dir, depth)?
        {
            return Ok(Some(p));
        }
        let total = self.weights.iter().map(|((_, w, _, _), _)| *w).sum::<u32>();
        for _ in 0..5 {
            let mut selected = self.rng.next_bounded(total)? as i32;
            for i in 0..self.weights.len() {
                let ((kind, w, max, min_depth), count) = self.weights[i];
                selected -= w as i32;
                if selected >= 0 {
                    continue;
                }
                if (max > 0 && count >= max) || depth < min_depth || self.previous == Some(kind) {
                    break;
                }
                if let Some(p) = self.create(kind, anchor, dir, depth)? {
                    self.weights[i].1 += 1;
                    self.previous = Some(kind);
                    if max > 0 && self.weights[i].1 == max {
                        self.weights.remove(i);
                    }
                    return Ok(Some(p));
                }
            }
        }
        self.filler(anchor, dir, depth)
    }
    fn child(
        &mut self,
        p: StrongholdTopologyPiece,
        side: ChildSide,
        a: i32,
        b: i32,
    ) -> AssetResult<()> {
        if p.depth > 50 {
            return Ok(());
        }
        let (anchor, dir) = child_anchor(p.bounds, p.orientation, side, a, b)?;
        let root = P1Box::min(&self.pieces[0].bounds);
        if (i64::from(anchor[0]) - i64::from(root[0])).abs() > 112
            || (i64::from(anchor[2]) - i64::from(root[2])).abs() > 112
        {
            return Ok(());
        }
        if let Some(next) = self.choose(anchor, dir, p.depth + 1)? {
            require(
                self.pieces.len() < 65_536,
                "stronghold generation exceeds bounded piece inventory",
            )?;
            self.pending.push(self.pieces.len());
            self.pieces.push(next);
        }
        Ok(())
    }
    fn expand(&mut self, i: usize) -> AssetResult<()> {
        use ChildSide::{Forward, Left, Right};
        use StrongholdPieceKind as K;
        let p = self.pieces[i];
        match p.kind {
            K::Start => {
                self.imposed = Some(StrongholdWeightedKind::FiveCrossing);
                self.child(p, Forward, 1, 1)?;
            }
            K::StairsDown | K::StraightStairsDown | K::ChestCorridor | K::PrisonHall => {
                self.child(p, Forward, 1, 1)?
            }
            K::Straight => {
                let StrongholdPieceFields::Straight { left, right } = p.fields else {
                    return Err(fail("missing straight flags"));
                };
                self.child(p, Forward, 1, 1)?;
                if left {
                    self.child(p, Left, 1, 2)?;
                }
                if right {
                    self.child(p, Right, 1, 2)?;
                }
            }
            K::LeftTurn | K::RightTurn => {
                let left = matches!(p.orientation, LargeDirection::North | LargeDirection::East)
                    == (p.kind == K::LeftTurn);
                self.child(p, if left { Left } else { Right }, 1, 1)?;
            }
            K::RoomCrossing => {
                self.child(p, Forward, 4, 1)?;
                self.child(p, Left, 1, 4)?;
                self.child(p, Right, 1, 4)?;
            }
            K::FiveCrossing => {
                let StrongholdPieceFields::FiveCrossing {
                    left_low,
                    left_high,
                    right_low,
                    right_high,
                } = p.fields
                else {
                    return Err(fail("missing five-crossing flags"));
                };
                let (low, high) =
                    if matches!(p.orientation, LargeDirection::North | LargeDirection::West) {
                        (5, 3)
                    } else {
                        (3, 5)
                    };
                self.child(p, Forward, 5, 1)?;
                if left_low {
                    self.child(p, Left, low, 1)?;
                }
                if left_high {
                    self.child(p, Left, high, 7)?;
                }
                if right_low {
                    self.child(p, Right, low, 1)?;
                }
                if right_high {
                    self.child(p, Right, high, 7)?;
                }
            }
            K::PortalRoom => self.portal = Some(i),
            K::Library | K::FillerCorridor => {}
        }
        Ok(())
    }
}
/// Build an already eligible Stronghold chunk's start topology with the
/// native retry/vertical-shift order. No portal is forced into a failed
/// attempt. The finite limit is a fail-closed resource bound, not a Java
/// placement rule. Sea level and min Y must be the actual generator values.
pub fn generate_stronghold_topology(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    sea_level: i32,
    min_y: i32,
) -> AssetResult<StrongholdTopology> {
    require(
        sea_level > min_y && i64::from(sea_level) - i64::from(min_y) <= 4096,
        "invalid stronghold generator height context",
    )?;
    let [x, z] = root_chunk_origin(chunk_x, chunk_z)?;
    for attempt in 0..1024u32 {
        let mut rng = WorldgenRandom::legacy(0);
        rng.set_large_feature_seed(
            world_seed.wrapping_add(i64::from(attempt)),
            chunk_x,
            chunk_z,
        );
        let orientation = horizontal_direction(&mut rng)?;
        let lo = [add(x, 2)?, 64, add(z, 2)?];
        let root = P1Box::half_open(lo, offset(lo, [5, 11, 5])?)?;
        let start = StrongholdTopologyPiece {
            kind: StrongholdPieceKind::Start,
            bounds: root,
            depth: 0,
            orientation,
            door: StrongholdDoor::Opening,
            fields: StrongholdPieceFields::Plain,
        };
        let mut b = StrongholdBuilder {
            rng,
            pieces: vec![start],
            pending: Vec::new(),
            weights: STRONGHOLD_WEIGHTS.into_iter().map(|w| (w, 0)).collect(),
            previous: None,
            imposed: None,
            portal: None,
        };
        b.expand(0)?;
        while !b.pending.is_empty() {
            let n = b.rng.next_bounded(b.pending.len() as u32)? as usize;
            let i = b.pending.remove(n);
            b.expand(i)?;
        }
        // Native performs moveBelowSeaLevel even on a discarded attempt.
        let lo = b
            .pieces
            .iter()
            .map(|p| P1Box::min(&p.bounds)[1])
            .min()
            .ok_or_else(|| fail("empty stronghold bounds"))?;
        let hi = b
            .pieces
            .iter()
            .map(|p| p.bounds.max_exclusive()[1])
            .max()
            .ok_or_else(|| fail("empty stronghold bounds"))?;
        let max_top = add(sea_level, -10)?;
        let mut top = add(add(min_y, hi - lo)?, 1)?;
        if top < max_top {
            top = add(top, b.rng.next_bounded((max_top - top) as u32)? as i32)?;
        }
        let dy = top
            .checked_sub(hi - 1)
            .ok_or_else(|| fail("stronghold vertical offset overflow"))?;
        for p in &mut b.pieces {
            p.bounds = P1Box::half_open(
                offset(P1Box::min(&p.bounds), [0, dy, 0])?,
                offset(p.bounds.max_exclusive(), [0, dy, 0])?,
            )?;
        }
        if let Some(portal_index) = b.portal {
            return Ok(StrongholdTopology {
                pieces: b.pieces,
                portal_index,
                attempts: attempt + 1,
            });
        }
    }
    Err(fail(
        "stronghold portal not selected after bounded 1024 native attempts",
    ))
}
