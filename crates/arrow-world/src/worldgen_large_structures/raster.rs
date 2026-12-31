use super::*;
use crate::block_props::{
    BlockMirror, BlockRotation, BlockStateTransforms, SturdyFace263, SturdySupport263, block_meta,
    official_26_3, official_block_physics_26_3,
};
use crate::worldgen::{AssetResult, LegacyWorldgenRandom, WorldgenAssets, WorldgenRandom};
use crate::worldgen_p1::{P1Box, TemplateTransform};
use arrow_protocol::{
    generated::registries::entity_type,
    nbt::{NbtCompound, NbtTag},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct PlannedLargePiece {
    pub name: String,
    pub bounds: P1Box,
    pub depth: u32,
    pub orientation: Option<LargeDirection>,
    pub template_name: Option<String>,
    pub rotation: BlockRotation,
    pub mirror: BlockMirror,
    pub(super) program: PieceProgram,
}
pub(super) fn verify_size(b: P1Box, dir: LargeDirection, size: [i32; 3]) -> AssetResult<()> {
    let min = P1Box::min(&b);
    let max = b.max_exclusive();
    let actual = std::array::from_fn::<_, 3, _>(|i| i64::from(max[i]) - i64::from(min[i]));
    let expected = if matches!(dir, LargeDirection::East | LargeDirection::West) {
        [size[2], size[1], size[0]]
    } else {
        size
    };
    require(
        actual == expected.map(i64::from),
        "selected piece extent differs from official constructor",
    )
}
#[derive(Debug, Clone, Copy)]
pub struct MineshaftCorridorSpec {
    pub has_rails: bool,
    pub spider_corridor: bool,
    pub spawner_placed: bool,
    pub sections: u8,
}
#[derive(Debug, Clone, Copy)]
pub struct LargeRasterChunk {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub min_y: i32,
    pub height: i32,
}
pub(super) struct MineshaftBoxFill {
    chance: f32,
    a: [i32; 3],
    b: [i32; 3],
    outer: u32,
    inner: u32,
    inside_only: bool,
}
impl PlannedLargePiece {
    pub fn fortress(
        kind: FortressPiece,
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        state: FortressPieceState,
    ) -> AssetResult<Self> {
        verify_size(bounds, orientation, kind.spec().1)?;
        require(
            depth <= 31,
            "fortress selected piece depth outside native limit",
        )?;
        let valid = match kind {
            FortressPiece::BridgeEndFiller => matches!(state, FortressPieceState::EndFiller { .. }),
            FortressPiece::CastleSmallCorridorLeftTurn
            | FortressPiece::CastleSmallCorridorRightTurn => {
                matches!(state, FortressPieceState::Chest { .. })
            }
            FortressPiece::MonsterThrone => matches!(state, FortressPieceState::Spawner { .. }),
            _ => matches!(state, FortressPieceState::Plain),
        };
        require(valid, "fortress native state does not match piece type")?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: kind.name().to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::Fortress(kind, state),
        })
    }
    pub fn portal_room(
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        spawner_placed: bool,
    ) -> AssetResult<Self> {
        verify_size(bounds, orientation, [11, 8, 16])?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: "PortalRoom".to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::PortalRoom { spawner_placed },
        })
    }
    pub fn mineshaft_room(
        bounds: P1Box,
        depth: u32,
        kind: MineshaftType,
        entrances: Vec<P1Box>,
    ) -> AssetResult<Self> {
        let lo = P1Box::min(&bounds);
        let hi = bounds.max_exclusive();
        let ex = [
            i64::from(hi[0]) - i64::from(lo[0]),
            i64::from(hi[1]) - i64::from(lo[1]),
            i64::from(hi[2]) - i64::from(lo[2]),
        ];
        require(
            (8..=13).contains(&ex[0])
                && (5..=10).contains(&ex[1])
                && (8..=13).contains(&ex[2])
                && depth == 0,
            "mineshaft room extent/depth outside native bound",
        )?;
        Ok(Self {
            name: "MineShaftRoom".to_owned(),
            bounds,
            depth,
            orientation: None,
            template_name: None,
            rotation: BlockRotation::None,
            mirror: BlockMirror::None,
            program: PieceProgram::MineshaftRoom { kind, entrances },
        })
    }
    pub fn mineshaft_corridor(
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        kind: MineshaftType,
        spec: MineshaftCorridorSpec,
    ) -> AssetResult<Self> {
        let MineshaftCorridorSpec {
            has_rails,
            spider_corridor,
            spawner_placed,
            sections,
        } = spec;
        require(
            (1..=4).contains(&sections) && depth <= 9,
            "mineshaft corridor sections/depth outside native bound",
        )?;
        verify_size(bounds, orientation, [3, 3, i32::from(sections) * 5])?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: "MineShaftCorridor".to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::MineshaftCorridor {
                kind,
                has_rails,
                spider_corridor,
                spawner_placed,
                sections,
            },
        })
    }
    pub fn mineshaft_crossing(
        bounds: P1Box,
        depth: u32,
        kind: MineshaftType,
        two_floors: bool,
    ) -> AssetResult<Self> {
        let lo = P1Box::min(&bounds);
        let hi = bounds.max_exclusive();
        let ex = [
            i64::from(hi[0]) - i64::from(lo[0]),
            i64::from(hi[1]) - i64::from(lo[1]),
            i64::from(hi[2]) - i64::from(lo[2]),
        ];
        require(
            ex == [5, if two_floors { 7 } else { 3 }, 5] && depth <= 9,
            "mineshaft crossing extent/depth outside native bound",
        )?;
        Ok(Self {
            name: "MineShaftCrossing".to_owned(),
            bounds,
            depth,
            orientation: None,
            template_name: None,
            rotation: BlockRotation::None,
            mirror: BlockMirror::None,
            program: PieceProgram::MineshaftCrossing { kind, two_floors },
        })
    }
    pub fn mineshaft_stairs(
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        kind: MineshaftType,
    ) -> AssetResult<Self> {
        verify_size(bounds, orientation, [3, 8, 9])?;
        require(
            depth <= 9,
            "mineshaft selected depth exceeds native generation bound",
        )?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: "MineShaftStairs".to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::MineshaftStairs(kind),
        })
    }
    pub fn monument_building(bounds: P1Box, orientation: LargeDirection) -> AssetResult<Self> {
        verify_size(bounds, orientation, [58, 23, 58])?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: "OceanMonumentBuilding".to_owned(),
            bounds,
            depth: 0,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::MonumentBuilding,
        })
    }
    pub fn monument_room(
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        kind: MonumentRoom,
    ) -> AssetResult<Self> {
        verify_size(bounds, orientation, kind.size())?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: kind.name().to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::MonumentRoom(kind),
        })
    }
    pub fn monument_fitted(
        bounds: P1Box,
        depth: u32,
        orientation: LargeDirection,
        spec: MonumentFittedSpec,
    ) -> AssetResult<Self> {
        verify_size(bounds, orientation, spec.size())?;
        let (mirror, rotation) = orientation.state_transform();
        Ok(Self {
            name: spec.name().to_owned(),
            bounds,
            depth,
            orientation: Some(orientation),
            template_name: None,
            rotation,
            mirror,
            program: PieceProgram::MonumentFitted(spec),
        })
    }
    pub fn mansion_template(
        assets: &WorldgenAssets,
        template: &str,
        transform: TemplateTransform,
    ) -> AssetResult<Self> {
        require(
            template.starts_with("minecraft:woodland_mansion/") && transform.pivot == [0; 3],
            "not pinned mansion piece settings",
        )?;
        let raw = assets.templates.get(template)?;
        require(
            raw.palettes.len() == 1 && !raw.size.contains(&0),
            "unexpected mansion template palette/dimensions",
        )?;
        let bounds = transform.bounds(raw.size)?;
        Ok(Self {
            name: template.to_owned(),
            bounds,
            depth: 0,
            orientation: None,
            template_name: Some(template.to_owned()),
            rotation: transform.rotation,
            mirror: transform.mirror,
            program: PieceProgram::MansionTemplate {
                template: template.to_owned(),
                transform,
            },
        })
    }
}
#[derive(Debug)]
pub struct LargeStructurePlacementPlan {
    pub structure_id: String,
    pub bounding_box: P1Box,
    pub pieces: Vec<PlannedLargePiece>,
}
impl LargeStructurePlacementPlan {
    /// Validate caller's actual selected start pieces. The complete native
    /// selector/topology is NOT synthesized by this constructor.
    pub fn from_selected_pieces(
        assets: &WorldgenAssets,
        structure_id: &str,
        pieces: Vec<PlannedLargePiece>,
    ) -> AssetResult<Self> {
        require(
            !pieces.is_empty() && pieces.len() <= 65_536,
            "invalid selected piece count",
        )?;
        let def = assets
            .structures
            .get(structure_id)
            .ok_or_else(|| fail("missing official structure definition"))?;
        let mut lo = P1Box::min(&pieces[0].bounds);
        let mut hi = pieces[0].bounds.max_exclusive();
        for piece in &pieces {
            let expected = match piece.program {
                PieceProgram::Fortress(..) => "minecraft:fortress",
                PieceProgram::PortalRoom { .. } | PieceProgram::StrongholdSelected(..) => {
                    "minecraft:stronghold"
                }
                PieceProgram::MineshaftRoom { .. }
                | PieceProgram::MineshaftCorridor { .. }
                | PieceProgram::MineshaftCrossing { .. }
                | PieceProgram::MineshaftStairs(..) => "minecraft:mineshaft",
                PieceProgram::MonumentBuilding
                | PieceProgram::MonumentRoom(..)
                | PieceProgram::MonumentFitted(..) => "minecraft:ocean_monument",
                PieceProgram::MansionTemplate { .. } => "minecraft:woodland_mansion",
            };
            require(
                def.kind == expected,
                "selected piece belongs to different structure family",
            )?;
            let p = P1Box::min(&piece.bounds);
            let q = piece.bounds.max_exclusive();
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(q[i]);
            }
        }
        Ok(Self {
            structure_id: structure_id.to_owned(),
            bounding_box: P1Box::half_open(lo, hi)?,
            pieces,
        })
    }
}
#[derive(Debug, Clone, Copy)]
pub struct LargeBlockWrite {
    pub local_x: u8,
    pub y: i32,
    pub local_z: u8,
    pub state_id: u32,
}
#[derive(Debug, Clone)]
pub struct LargeTerrainBlock {
    pub state_id: u32,
    /// Actual BlockState.liquid(), not merely a waterlogged state.
    pub liquid: bool,
    /// Actual BiomeManager.getBiome at requested point when required.
    pub biome: Option<String>,
    /// Actual Heightmap.Types.OCEAN_FLOOR_WG height at requested column when required.
    pub ocean_floor_wg: Option<i32>,
}
#[derive(Debug, Clone)]
pub struct LargeChestIntent {
    pub pos: [i32; 3],
    pub loot_table: &'static str,
    pub loot_seed: Option<i64>,
    pub chest_state: Option<u32>,
    /// Native piece may clear the saved flag when a chest is attempted.
    pub clears_needed_flag: bool,
}
impl LargeChestIntent {
    /// Only a genuine newly created matching BE consumes the native draw.
    pub fn stamp_created_chest(
        &mut self,
        nbt: &mut NbtCompound,
        mut rng: impl FnMut() -> AssetResult<i64>,
    ) -> AssetResult<()> {
        require(
            self.loot_seed.is_none()
                && nbt.get_str("id") == Some("minecraft:chest")
                && nbt.get_int("x") == Some(self.pos[0])
                && nbt.get_int("y") == Some(self.pos[1])
                && nbt.get_int("z") == Some(self.pos[2]),
            "native chest identity",
        )?;
        require(
            nbt.get("LootTable").is_none()
                && nbt.get("LootTableSeed").is_none()
                && nbt
                    .get("Items")
                    .is_none_or(|tag| matches!(tag,NbtTag::List(items) if items.is_empty())),
            "native chest not empty/new",
        )?;
        let seed = rng()?;
        self.loot_seed = Some(seed);
        nbt.insert("LootTable", NbtTag::String(self.loot_table.to_owned()));
        if seed != 0 {
            nbt.insert("LootTableSeed", NbtTag::Long(seed));
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub struct LargeSpawnerIntent {
    pub pos: [i32; 3],
    pub entity_id: &'static str,
    pub mark_attempted_before_create: bool,
}
#[derive(Debug, Clone)]
pub struct LargeEntityIntent {
    pub pos: [i32; 3],
    pub entity_id: &'static str,
    pub persistent: bool,
    pub clear_marker_after_native_creation: bool,
    pub count: NativeEntityCount,
    pub heal_to_max: bool,
}
#[derive(Debug, Clone, Copy)]
pub enum NativeEntityCount {
    One,
    MansionAllayGroup,
}
impl NativeEntityCount {
    /// Resolve only in native marker order; preceding entity owner RNG
    /// consumption must precede the world-specific allay group draw.
    pub fn resolve(self, mut rng: impl FnMut(u32) -> AssetResult<u32>) -> AssetResult<u32> {
        match self {
            Self::One => Ok(1),
            Self::MansionAllayGroup => {
                let n = rng(3)?;
                require(n < 3, "native allay group draw outside bound")?;
                Ok(1 + n)
            }
        }
    }
}
#[derive(Debug, Clone)]
pub struct LargeTemplateIntent {
    pub template: String,
    pub transform: TemplateTransform,
    pub block_entities: Vec<([i32; 3], NbtCompound)>,
}
#[derive(Debug, Clone, Copy)]
pub enum LargePlacementEvent {
    Block(usize),
    Chest(usize),
    Spawner(usize),
    Entity(usize),
    FluidTick([i32; 3]),
}
#[derive(Debug, Default)]
pub struct ChunkLargeStructureWrites {
    pub block_writes: Vec<LargeBlockWrite>,
    pub chest_intents: Vec<LargeChestIntent>,
    pub spawner_intents: Vec<LargeSpawnerIntent>,
    pub entity_intents: Vec<LargeEntityIntent>,
    pub template_intents: Vec<LargeTemplateIntent>,
    pub postprocess: BTreeSet<[i32; 3]>,
    pub events: Vec<LargePlacementEvent>,
}
#[derive(Debug, Clone, Copy)]
pub enum LargeRandomRequest {
    DecorationFloat,
    DecorationBounded(u32),
    DecorationBoolean,
    /// Historical callback request for independently saved filler streams.
    /// Autonomous projection now evaluates that stream with the shared legacy RNG.
    BridgeFillerBound {
        self_seed: i32,
        draw_index: u32,
        bound: u32,
    },
}
#[derive(Debug, Clone, Copy)]
pub enum LargeRandomDraw {
    Float(f32),
    Bounded(u32),
    Boolean(bool),
}
/// Evaluate a `LargeRandomRequest` against a `LegacyWorldgenRandom` stream.
pub fn draw_legacy_random(
    rng: &mut LegacyWorldgenRandom,
    req: LargeRandomRequest,
) -> AssetResult<LargeRandomDraw> {
    match req {
        LargeRandomRequest::DecorationFloat => Ok(LargeRandomDraw::Float(rng.next_float())),
        LargeRandomRequest::DecorationBounded(bound) => {
            Ok(LargeRandomDraw::Bounded(rng.next_bounded(bound)?))
        }
        LargeRandomRequest::DecorationBoolean => Ok(LargeRandomDraw::Boolean(rng.next_boolean())),
        LargeRandomRequest::BridgeFillerBound {
            self_seed,
            draw_index,
            bound,
        } => {
            let mut local = WorldgenRandom::legacy(i64::from(self_seed));
            let mut value = local.next_bounded(bound)?;
            for _ in 0..draw_index {
                value = local.next_bounded(bound)?;
            }
            Ok(LargeRandomDraw::Bounded(value))
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) enum CodeOp {
    Box([i32; 3], [i32; 3], u32, u32, bool),
    Set([i32; 3], u32),
    Support([i32; 3], u32),
    Smooth([i32; 3], [i32; 3], bool),
    Grates([i32; 3]),
    EyeDraws,
    EyeFrame([i32; 3], u32, u32, usize),
    FullPortal([i32; 3]),
    MaybeSet([i32; 3], u32, f32),
    MaybeBox([i32; 3], [i32; 3], u32, u32, f32, bool, bool),
    Chest([i32; 3], &'static str),
    LootChest([i32; 3], &'static str),
    Spawner([i32; 3], &'static str),
    FluidTick([i32; 3]),
    FillOnly([i32; 3], [i32; 3], u32),
    WaterBox([i32; 3], [i32; 3]),
    Elder([i32; 3]),
}

// Exact MC 26.3 NetherFortressPieces source calls. Bounded constant loops
// in the 13 subclasses' postProcess methods were expanded from the local
// pinned JAR javap, including every box, fixture, support column, conditional
// native chest/spawner and entrance lava tick. Start inherits BridgeCrossing.
pub(super) fn fortress_bridge_crossing(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([7, 3, 0], [11, 4, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 3, 7], [18, 4, 11], nether_bricks, nether_bricks, false),
        CodeOp::Box([8, 5, 0], [10, 7, 18], air, air, false),
        CodeOp::Box([0, 5, 8], [18, 7, 10], air, air, false),
        CodeOp::Box([7, 5, 0], [7, 5, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([7, 5, 11], [7, 5, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([11, 5, 0], [11, 5, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [11, 5, 11],
            [11, 5, 18],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([0, 5, 7], [7, 5, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([11, 5, 7], [18, 5, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 5, 11], [7, 5, 11], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [11, 5, 11],
            [18, 5, 11],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([7, 2, 0], [11, 2, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([7, 2, 13], [11, 2, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([7, 0, 0], [11, 1, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([7, 0, 15], [11, 1, 18], nether_bricks, nether_bricks, false),
        CodeOp::Support([7, -1, 0], nether_bricks),
        CodeOp::Support([7, -1, 18], nether_bricks),
        CodeOp::Support([7, -1, 1], nether_bricks),
        CodeOp::Support([7, -1, 17], nether_bricks),
        CodeOp::Support([7, -1, 2], nether_bricks),
        CodeOp::Support([7, -1, 16], nether_bricks),
        CodeOp::Support([8, -1, 0], nether_bricks),
        CodeOp::Support([8, -1, 18], nether_bricks),
        CodeOp::Support([8, -1, 1], nether_bricks),
        CodeOp::Support([8, -1, 17], nether_bricks),
        CodeOp::Support([8, -1, 2], nether_bricks),
        CodeOp::Support([8, -1, 16], nether_bricks),
        CodeOp::Support([9, -1, 0], nether_bricks),
        CodeOp::Support([9, -1, 18], nether_bricks),
        CodeOp::Support([9, -1, 1], nether_bricks),
        CodeOp::Support([9, -1, 17], nether_bricks),
        CodeOp::Support([9, -1, 2], nether_bricks),
        CodeOp::Support([9, -1, 16], nether_bricks),
        CodeOp::Support([10, -1, 0], nether_bricks),
        CodeOp::Support([10, -1, 18], nether_bricks),
        CodeOp::Support([10, -1, 1], nether_bricks),
        CodeOp::Support([10, -1, 17], nether_bricks),
        CodeOp::Support([10, -1, 2], nether_bricks),
        CodeOp::Support([10, -1, 16], nether_bricks),
        CodeOp::Support([11, -1, 0], nether_bricks),
        CodeOp::Support([11, -1, 18], nether_bricks),
        CodeOp::Support([11, -1, 1], nether_bricks),
        CodeOp::Support([11, -1, 17], nether_bricks),
        CodeOp::Support([11, -1, 2], nether_bricks),
        CodeOp::Support([11, -1, 16], nether_bricks),
        CodeOp::Box([0, 2, 7], [5, 2, 11], nether_bricks, nether_bricks, false),
        CodeOp::Box([13, 2, 7], [18, 2, 11], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 0, 7], [3, 1, 11], nether_bricks, nether_bricks, false),
        CodeOp::Box([15, 0, 7], [18, 1, 11], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 7], nether_bricks),
        CodeOp::Support([18, -1, 7], nether_bricks),
        CodeOp::Support([0, -1, 8], nether_bricks),
        CodeOp::Support([18, -1, 8], nether_bricks),
        CodeOp::Support([0, -1, 9], nether_bricks),
        CodeOp::Support([18, -1, 9], nether_bricks),
        CodeOp::Support([0, -1, 10], nether_bricks),
        CodeOp::Support([18, -1, 10], nether_bricks),
        CodeOp::Support([0, -1, 11], nether_bricks),
        CodeOp::Support([18, -1, 11], nether_bricks),
        CodeOp::Support([1, -1, 7], nether_bricks),
        CodeOp::Support([17, -1, 7], nether_bricks),
        CodeOp::Support([1, -1, 8], nether_bricks),
        CodeOp::Support([17, -1, 8], nether_bricks),
        CodeOp::Support([1, -1, 9], nether_bricks),
        CodeOp::Support([17, -1, 9], nether_bricks),
        CodeOp::Support([1, -1, 10], nether_bricks),
        CodeOp::Support([17, -1, 10], nether_bricks),
        CodeOp::Support([1, -1, 11], nether_bricks),
        CodeOp::Support([17, -1, 11], nether_bricks),
        CodeOp::Support([2, -1, 7], nether_bricks),
        CodeOp::Support([16, -1, 7], nether_bricks),
        CodeOp::Support([2, -1, 8], nether_bricks),
        CodeOp::Support([16, -1, 8], nether_bricks),
        CodeOp::Support([2, -1, 9], nether_bricks),
        CodeOp::Support([16, -1, 9], nether_bricks),
        CodeOp::Support([2, -1, 10], nether_bricks),
        CodeOp::Support([16, -1, 10], nether_bricks),
        CodeOp::Support([2, -1, 11], nether_bricks),
        CodeOp::Support([16, -1, 11], nether_bricks),
    ])
}
pub(super) fn fortress_bridge_straight(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_north_true_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true"), ("west", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 3, 0], [4, 4, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 5, 0], [3, 7, 18], air, air, false),
        CodeOp::Box([0, 5, 0], [0, 5, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 5, 0], [4, 5, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [4, 2, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 13], [4, 2, 18], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 0, 0], [4, 1, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 0, 15], [4, 1, 18], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 18], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 17], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 16], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 18], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 17], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 16], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 18], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 17], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 16], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 18], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 17], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 16], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 18], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 17], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 16], nether_bricks),
        CodeOp::Box(
            [0, 1, 1],
            [0, 4, 1],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 4],
            [0, 4, 4],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 14],
            [0, 4, 14],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 1, 17],
            [0, 4, 17],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 1, 1],
            [4, 4, 1],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 4],
            [4, 4, 4],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 14],
            [4, 4, 14],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [4, 1, 17],
            [4, 4, 17],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
    ])
}
pub(super) fn fortress_castle_corridor_stairs(
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_brick_stairs_facing_south =
        state(t, "minecraft:nether_brick_stairs", &[("facing", "south")])?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [4, 7, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 8, 0], [3, 12, 0], air, air, false),
        CodeOp::Set([1, 8, 0], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 8, 0], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 8, 0], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 13, 0], [4, 13, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 8, 0], [0, 12, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 8, 0], [4, 12, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 9, 0],
            [0, 10, 0],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 9, 0],
            [4, 10, 0],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Box([0, 0, 1], [4, 6, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 7, 1], [3, 12, 1], air, air, false),
        CodeOp::Set([1, 7, 1], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 7, 1], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 7, 1], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 13, 1], [4, 13, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 7, 1], [0, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 7, 1], [4, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Box([0, 0, 2], [4, 5, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 6, 2], [3, 11, 2], air, air, false),
        CodeOp::Set([1, 6, 2], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 6, 2], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 6, 2], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 12, 2], [4, 12, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 6, 2], [0, 11, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 6, 2], [4, 11, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 7, 2],
            [0, 8, 2],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 7, 2],
            [4, 8, 2],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Box([0, 0, 3], [4, 4, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 5, 3], [3, 10, 3], air, air, false),
        CodeOp::Set([1, 5, 3], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 5, 3], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 5, 3], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 11, 3], [4, 11, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 5, 3], [0, 10, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 5, 3], [4, 10, 3], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Box([0, 0, 4], [4, 3, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 4, 4], [3, 9, 4], air, air, false),
        CodeOp::Set([1, 4, 4], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 4, 4], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 4, 4], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 10, 4], [4, 10, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 4, 4], [0, 9, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 4, 4], [4, 9, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 5, 4],
            [0, 6, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 5, 4],
            [4, 6, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
        CodeOp::Box([0, 0, 5], [4, 2, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 3, 5], [3, 8, 5], air, air, false),
        CodeOp::Set([1, 3, 5], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 3, 5], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 3, 5], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 9, 5], [4, 9, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 3, 5], [0, 8, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 3, 5], [4, 8, 5], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([3, -1, 5], nether_bricks),
        CodeOp::Support([4, -1, 5], nether_bricks),
        CodeOp::Box([0, 0, 6], [4, 1, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 6], [3, 7, 6], air, air, false),
        CodeOp::Set([1, 2, 6], nether_brick_stairs_facing_south),
        CodeOp::Set([2, 2, 6], nether_brick_stairs_facing_south),
        CodeOp::Set([3, 2, 6], nether_brick_stairs_facing_south),
        CodeOp::Box([0, 8, 6], [4, 8, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 6], [0, 7, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 6], [4, 7, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 3, 6],
            [0, 4, 6],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 6],
            [4, 4, 6],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([3, -1, 6], nether_bricks),
        CodeOp::Support([4, -1, 6], nether_bricks),
        CodeOp::Box([0, 0, 7], [4, 1, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 7], [3, 6, 7], air, air, false),
        CodeOp::Box([0, 7, 7], [4, 7, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 7], [0, 6, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 7], [4, 6, 7], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 7], nether_bricks),
        CodeOp::Support([1, -1, 7], nether_bricks),
        CodeOp::Support([2, -1, 7], nether_bricks),
        CodeOp::Support([3, -1, 7], nether_bricks),
        CodeOp::Support([4, -1, 7], nether_bricks),
        CodeOp::Box([0, 0, 8], [4, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 8], [3, 5, 8], air, air, false),
        CodeOp::Box([0, 6, 8], [4, 6, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 8], [0, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 8], [4, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 3, 8],
            [0, 4, 8],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 8],
            [4, 4, 8],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 8], nether_bricks),
        CodeOp::Support([1, -1, 8], nether_bricks),
        CodeOp::Support([2, -1, 8], nether_bricks),
        CodeOp::Support([3, -1, 8], nether_bricks),
        CodeOp::Support([4, -1, 8], nether_bricks),
        CodeOp::Box([0, 0, 9], [4, 1, 9], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 9], [3, 5, 9], air, air, false),
        CodeOp::Box([0, 6, 9], [4, 6, 9], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 9], [0, 5, 9], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 9], [4, 5, 9], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 9], nether_bricks),
        CodeOp::Support([1, -1, 9], nether_bricks),
        CodeOp::Support([2, -1, 9], nether_bricks),
        CodeOp::Support([3, -1, 9], nether_bricks),
        CodeOp::Support([4, -1, 9], nether_bricks),
    ])
}
pub(super) fn fortress_castle_corridor_t_balcony(
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("south", "true"), ("west", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [8, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [8, 5, 8], air, air, false),
        CodeOp::Box([0, 6, 0], [8, 6, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [2, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 2, 0], [8, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [1, 3, 0],
            [1, 4, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [7, 3, 0],
            [7, 4, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box([0, 2, 4], [8, 2, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 1, 4], [2, 2, 4], air, air, false),
        CodeOp::Box([6, 1, 4], [7, 2, 4], air, air, false),
        CodeOp::Box(
            [1, 3, 8],
            [7, 3, 8],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Set([0, 3, 8], nether_brick_fence_east_true_south_true),
        CodeOp::Set([8, 3, 8], nether_brick_fence_south_true_west_true),
        CodeOp::Box(
            [0, 3, 6],
            [0, 3, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [8, 3, 6],
            [8, 3, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box([0, 3, 4], [0, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([8, 3, 4], [8, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 3, 5], [2, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 3, 5], [7, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [1, 4, 5],
            [1, 5, 5],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [7, 4, 5],
            [7, 5, 5],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([7, -1, 0], nether_bricks),
        CodeOp::Support([8, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([7, -1, 1], nether_bricks),
        CodeOp::Support([8, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([7, -1, 2], nether_bricks),
        CodeOp::Support([8, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([5, -1, 3], nether_bricks),
        CodeOp::Support([6, -1, 3], nether_bricks),
        CodeOp::Support([7, -1, 3], nether_bricks),
        CodeOp::Support([8, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
        CodeOp::Support([5, -1, 4], nether_bricks),
        CodeOp::Support([6, -1, 4], nether_bricks),
        CodeOp::Support([7, -1, 4], nether_bricks),
        CodeOp::Support([8, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([3, -1, 5], nether_bricks),
        CodeOp::Support([4, -1, 5], nether_bricks),
        CodeOp::Support([5, -1, 5], nether_bricks),
        CodeOp::Support([6, -1, 5], nether_bricks),
        CodeOp::Support([7, -1, 5], nether_bricks),
        CodeOp::Support([8, -1, 5], nether_bricks),
    ])
}
pub(super) fn fortress_castle_entrance(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let lava = default_state(t, "minecraft:lava")?;
    let nether_brick_fence = default_state(t, "minecraft:nether_brick_fence")?;
    let nether_brick_fence_east_true_north_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true")],
    )?;
    let nether_brick_fence_east_true_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_north_true_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("south", "true"), ("west", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 3, 0], [12, 4, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 5, 0], [12, 13, 12], air, air, false),
        CodeOp::Box([0, 5, 0], [1, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [11, 5, 0],
            [12, 12, 12],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([2, 5, 11], [4, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [8, 5, 11],
            [10, 12, 12],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([5, 9, 11], [7, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 5, 0], [4, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([8, 5, 0], [10, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 9, 0], [7, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [2, 11, 2],
            [10, 12, 10],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 8, 0],
            [7, 8, 0],
            nether_brick_fence,
            nether_brick_fence,
            false,
        ),
        CodeOp::Box(
            [1, 10, 0],
            [1, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [1, 10, 12],
            [1, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 1],
            [0, 11, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 1],
            [12, 11, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([1, 13, 0], nether_bricks),
        CodeOp::Set([1, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 1], nether_bricks),
        CodeOp::Set([12, 13, 1], nether_bricks),
        CodeOp::Set([2, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([2, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 2], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 2], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [3, 10, 0],
            [3, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [3, 10, 12],
            [3, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 3],
            [0, 11, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 3],
            [12, 11, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([3, 13, 0], nether_bricks),
        CodeOp::Set([3, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 3], nether_bricks),
        CodeOp::Set([12, 13, 3], nether_bricks),
        CodeOp::Set([4, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([4, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 4], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 4], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [5, 10, 0],
            [5, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [5, 10, 12],
            [5, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 5],
            [0, 11, 5],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 5],
            [12, 11, 5],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([5, 13, 0], nether_bricks),
        CodeOp::Set([5, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 5], nether_bricks),
        CodeOp::Set([12, 13, 5], nether_bricks),
        CodeOp::Set([6, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([6, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 6], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 6], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [7, 10, 0],
            [7, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [7, 10, 12],
            [7, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 7],
            [0, 11, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 7],
            [12, 11, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([7, 13, 0], nether_bricks),
        CodeOp::Set([7, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 7], nether_bricks),
        CodeOp::Set([12, 13, 7], nether_bricks),
        CodeOp::Set([8, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([8, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 8], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 8], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [9, 10, 0],
            [9, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [9, 10, 12],
            [9, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 9],
            [0, 11, 9],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 9],
            [12, 11, 9],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([9, 13, 0], nether_bricks),
        CodeOp::Set([9, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 9], nether_bricks),
        CodeOp::Set([12, 13, 9], nether_bricks),
        CodeOp::Set([10, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([10, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 10], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 10], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [11, 10, 0],
            [11, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 10, 12],
            [11, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 11],
            [0, 11, 11],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 11],
            [12, 11, 11],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([11, 13, 0], nether_bricks),
        CodeOp::Set([11, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 11], nether_bricks),
        CodeOp::Set([12, 13, 11], nether_bricks),
        CodeOp::Set([0, 13, 0], nether_brick_fence_east_true_north_true),
        CodeOp::Set([0, 13, 12], nether_brick_fence_east_true_south_true),
        CodeOp::Set([12, 13, 12], nether_brick_fence_south_true_west_true),
        CodeOp::Set([12, 13, 0], nether_brick_fence_north_true_west_true),
        CodeOp::Box(
            [1, 7, 3],
            [1, 8, 3],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 3],
            [11, 8, 3],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 5],
            [1, 8, 5],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 5],
            [11, 8, 5],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 7],
            [1, 8, 7],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 7],
            [11, 8, 7],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 9],
            [1, 8, 9],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 9],
            [11, 8, 9],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box([4, 2, 0], [8, 2, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 4], [12, 2, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 0, 0], [8, 1, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 0, 9], [8, 1, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 0, 4], [3, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([9, 0, 4], [12, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 12], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 11], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 10], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 12], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 11], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 10], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 12], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 11], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 10], nether_bricks),
        CodeOp::Support([7, -1, 0], nether_bricks),
        CodeOp::Support([7, -1, 12], nether_bricks),
        CodeOp::Support([7, -1, 1], nether_bricks),
        CodeOp::Support([7, -1, 11], nether_bricks),
        CodeOp::Support([7, -1, 2], nether_bricks),
        CodeOp::Support([7, -1, 10], nether_bricks),
        CodeOp::Support([8, -1, 0], nether_bricks),
        CodeOp::Support([8, -1, 12], nether_bricks),
        CodeOp::Support([8, -1, 1], nether_bricks),
        CodeOp::Support([8, -1, 11], nether_bricks),
        CodeOp::Support([8, -1, 2], nether_bricks),
        CodeOp::Support([8, -1, 10], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([12, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([12, -1, 5], nether_bricks),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([12, -1, 6], nether_bricks),
        CodeOp::Support([0, -1, 7], nether_bricks),
        CodeOp::Support([12, -1, 7], nether_bricks),
        CodeOp::Support([0, -1, 8], nether_bricks),
        CodeOp::Support([12, -1, 8], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([11, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([11, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([11, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 7], nether_bricks),
        CodeOp::Support([11, -1, 7], nether_bricks),
        CodeOp::Support([1, -1, 8], nether_bricks),
        CodeOp::Support([11, -1, 8], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([10, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([10, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([10, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 7], nether_bricks),
        CodeOp::Support([10, -1, 7], nether_bricks),
        CodeOp::Support([2, -1, 8], nether_bricks),
        CodeOp::Support([10, -1, 8], nether_bricks),
        CodeOp::Box([5, 5, 5], [7, 5, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 1, 6], [6, 4, 6], air, air, false),
        CodeOp::Set([6, 0, 6], nether_bricks),
        CodeOp::Set([6, 5, 6], lava),
        CodeOp::FluidTick([6, 5, 6]),
    ])
}
pub(super) fn fortress_castle_small_corridor_crossing(
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [4, 1, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [4, 5, 4], air, air, false),
        CodeOp::Box([0, 2, 0], [0, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 0], [4, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 4], [0, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 4], [4, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 6, 0], [4, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
    ])
}
pub(super) fn fortress_castle_small_corridor_left_turn(
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [4, 1, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [4, 5, 4], air, air, false),
        CodeOp::Box([4, 2, 0], [4, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [4, 3, 1],
            [4, 4, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 3],
            [4, 4, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box([0, 2, 0], [0, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 4], [3, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [1, 3, 4],
            [1, 4, 4],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [3, 3, 4],
            [3, 4, 4],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Chest([3, 2, 3], "minecraft:chests/nether_bridge"),
        CodeOp::Box([0, 6, 0], [4, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
    ])
}
pub(super) fn fortress_castle_small_corridor(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [4, 1, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [4, 5, 4], air, air, false),
        CodeOp::Box([0, 2, 0], [0, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 2, 0], [4, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 3, 1],
            [0, 4, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 3],
            [0, 4, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 1],
            [4, 4, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 3],
            [4, 4, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box([0, 6, 0], [4, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
    ])
}
pub(super) fn fortress_castle_small_corridor_right_turn(
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [4, 1, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [4, 5, 4], air, air, false),
        CodeOp::Box([0, 2, 0], [0, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 3, 1],
            [0, 4, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 3],
            [0, 4, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box([4, 2, 0], [4, 5, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 4], [4, 5, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [1, 3, 4],
            [1, 4, 4],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [3, 3, 4],
            [3, 4, 4],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Chest([1, 2, 3], "minecraft:chests/nether_bridge"),
        CodeOp::Box([0, 6, 0], [4, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
    ])
}
pub(super) fn fortress_castle_stalk_room(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_north_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true")],
    )?;
    let nether_brick_fence_east_true_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_north_true_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("south", "true"), ("west", "true")],
    )?;
    let nether_brick_stairs_facing_east =
        state(t, "minecraft:nether_brick_stairs", &[("facing", "east")])?;
    let nether_brick_stairs_facing_north =
        state(t, "minecraft:nether_brick_stairs", &[("facing", "north")])?;
    let nether_brick_stairs_facing_west =
        state(t, "minecraft:nether_brick_stairs", &[("facing", "west")])?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    let nether_wart = default_state(t, "minecraft:nether_wart")?;
    let soul_sand = default_state(t, "minecraft:soul_sand")?;
    Ok(vec![
        CodeOp::Box([0, 3, 0], [12, 4, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 5, 0], [12, 13, 12], air, air, false),
        CodeOp::Box([0, 5, 0], [1, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [11, 5, 0],
            [12, 12, 12],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([2, 5, 11], [4, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [8, 5, 11],
            [10, 12, 12],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box([5, 9, 11], [7, 12, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 5, 0], [4, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([8, 5, 0], [10, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 9, 0], [7, 12, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [2, 11, 2],
            [10, 12, 10],
            nether_bricks,
            nether_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 10, 0],
            [1, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [1, 10, 12],
            [1, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 1],
            [0, 11, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 1],
            [12, 11, 1],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([1, 13, 0], nether_bricks),
        CodeOp::Set([1, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 1], nether_bricks),
        CodeOp::Set([12, 13, 1], nether_bricks),
        CodeOp::Set([2, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([2, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 2], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 2], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [3, 10, 0],
            [3, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [3, 10, 12],
            [3, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 3],
            [0, 11, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 3],
            [12, 11, 3],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([3, 13, 0], nether_bricks),
        CodeOp::Set([3, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 3], nether_bricks),
        CodeOp::Set([12, 13, 3], nether_bricks),
        CodeOp::Set([4, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([4, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 4], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 4], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [5, 10, 0],
            [5, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [5, 10, 12],
            [5, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 5],
            [0, 11, 5],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 5],
            [12, 11, 5],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([5, 13, 0], nether_bricks),
        CodeOp::Set([5, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 5], nether_bricks),
        CodeOp::Set([12, 13, 5], nether_bricks),
        CodeOp::Set([6, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([6, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 6], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 6], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [7, 10, 0],
            [7, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [7, 10, 12],
            [7, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 7],
            [0, 11, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 7],
            [12, 11, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([7, 13, 0], nether_bricks),
        CodeOp::Set([7, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 7], nether_bricks),
        CodeOp::Set([12, 13, 7], nether_bricks),
        CodeOp::Set([8, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([8, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 8], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 8], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [9, 10, 0],
            [9, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [9, 10, 12],
            [9, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 9],
            [0, 11, 9],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 9],
            [12, 11, 9],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([9, 13, 0], nether_bricks),
        CodeOp::Set([9, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 9], nether_bricks),
        CodeOp::Set([12, 13, 9], nether_bricks),
        CodeOp::Set([10, 13, 0], nether_brick_fence_east_true_west_true),
        CodeOp::Set([10, 13, 12], nether_brick_fence_east_true_west_true),
        CodeOp::Set([0, 13, 10], nether_brick_fence_north_true_south_true),
        CodeOp::Set([12, 13, 10], nether_brick_fence_north_true_south_true),
        CodeOp::Box(
            [11, 10, 0],
            [11, 11, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 10, 12],
            [11, 11, 12],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [0, 10, 11],
            [0, 11, 11],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [12, 10, 11],
            [12, 11, 11],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([11, 13, 0], nether_bricks),
        CodeOp::Set([11, 13, 12], nether_bricks),
        CodeOp::Set([0, 13, 11], nether_bricks),
        CodeOp::Set([12, 13, 11], nether_bricks),
        CodeOp::Set([0, 13, 0], nether_brick_fence_east_true_north_true),
        CodeOp::Set([0, 13, 12], nether_brick_fence_east_true_south_true),
        CodeOp::Set([12, 13, 12], nether_brick_fence_south_true_west_true),
        CodeOp::Set([12, 13, 0], nether_brick_fence_north_true_west_true),
        CodeOp::Box(
            [1, 7, 3],
            [1, 8, 3],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 3],
            [11, 8, 3],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 5],
            [1, 8, 5],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 5],
            [11, 8, 5],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 7],
            [1, 8, 7],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 7],
            [11, 8, 7],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [1, 7, 9],
            [1, 8, 9],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box(
            [11, 7, 9],
            [11, 8, 9],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Set([5, 5, 4], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 5, 4], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 5, 4], nether_brick_stairs_facing_north),
        CodeOp::Set([5, 6, 5], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 6, 5], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 6, 5], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 5, 5], [7, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 7, 5], [7, 10, 5], air, air, false),
        CodeOp::Set([5, 7, 6], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 7, 6], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 7, 6], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 5, 6], [7, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 8, 6], [7, 11, 6], air, air, false),
        CodeOp::Set([5, 8, 7], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 8, 7], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 8, 7], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 5, 7], [7, 7, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 9, 7], [7, 12, 7], air, air, false),
        CodeOp::Set([5, 9, 8], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 9, 8], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 9, 8], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 5, 8], [7, 8, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 10, 8], [7, 13, 8], air, air, false),
        CodeOp::Set([5, 10, 9], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 10, 9], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 10, 9], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 8, 9], [7, 9, 9], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 11, 9], [7, 14, 9], air, air, false),
        CodeOp::Set([5, 11, 10], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 11, 10], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 11, 10], nether_brick_stairs_facing_north),
        CodeOp::Box([5, 8, 10], [7, 10, 10], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 12, 10], [7, 15, 10], air, air, false),
        CodeOp::Set([5, 12, 11], nether_brick_stairs_facing_north),
        CodeOp::Set([6, 12, 11], nether_brick_stairs_facing_north),
        CodeOp::Set([7, 12, 11], nether_brick_stairs_facing_north),
        CodeOp::Box(
            [5, 6, 7],
            [5, 7, 7],
            nether_brick_fence_east_true_north_true_south_true,
            nether_brick_fence_east_true_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [7, 6, 7],
            [7, 7, 7],
            nether_brick_fence_north_true_south_true_west_true,
            nether_brick_fence_north_true_south_true_west_true,
            false,
        ),
        CodeOp::Box([5, 13, 12], [7, 13, 12], air, air, false),
        CodeOp::Box([2, 5, 2], [3, 5, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 5, 9], [3, 5, 10], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 5, 4], [2, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([9, 5, 2], [10, 5, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([9, 5, 9], [10, 5, 10], nether_bricks, nether_bricks, false),
        CodeOp::Box([10, 5, 4], [10, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Set([4, 5, 2], nether_brick_stairs_facing_west),
        CodeOp::Set([4, 5, 3], nether_brick_stairs_facing_west),
        CodeOp::Set([4, 5, 9], nether_brick_stairs_facing_west),
        CodeOp::Set([4, 5, 10], nether_brick_stairs_facing_west),
        CodeOp::Set([8, 5, 2], nether_brick_stairs_facing_east),
        CodeOp::Set([8, 5, 3], nether_brick_stairs_facing_east),
        CodeOp::Set([8, 5, 9], nether_brick_stairs_facing_east),
        CodeOp::Set([8, 5, 10], nether_brick_stairs_facing_east),
        CodeOp::Box([3, 4, 4], [4, 4, 8], soul_sand, soul_sand, false),
        CodeOp::Box([8, 4, 4], [9, 4, 8], soul_sand, soul_sand, false),
        CodeOp::Box([3, 5, 4], [4, 5, 8], nether_wart, nether_wart, false),
        CodeOp::Box([8, 5, 4], [9, 5, 8], nether_wart, nether_wart, false),
        CodeOp::Box([4, 2, 0], [8, 2, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 4], [12, 2, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 0, 0], [8, 1, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([4, 0, 9], [8, 1, 12], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 0, 4], [3, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([9, 0, 4], [12, 1, 8], nether_bricks, nether_bricks, false),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 12], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 11], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 10], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 12], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 11], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 10], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 12], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 11], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 10], nether_bricks),
        CodeOp::Support([7, -1, 0], nether_bricks),
        CodeOp::Support([7, -1, 12], nether_bricks),
        CodeOp::Support([7, -1, 1], nether_bricks),
        CodeOp::Support([7, -1, 11], nether_bricks),
        CodeOp::Support([7, -1, 2], nether_bricks),
        CodeOp::Support([7, -1, 10], nether_bricks),
        CodeOp::Support([8, -1, 0], nether_bricks),
        CodeOp::Support([8, -1, 12], nether_bricks),
        CodeOp::Support([8, -1, 1], nether_bricks),
        CodeOp::Support([8, -1, 11], nether_bricks),
        CodeOp::Support([8, -1, 2], nether_bricks),
        CodeOp::Support([8, -1, 10], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([12, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([12, -1, 5], nether_bricks),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([12, -1, 6], nether_bricks),
        CodeOp::Support([0, -1, 7], nether_bricks),
        CodeOp::Support([12, -1, 7], nether_bricks),
        CodeOp::Support([0, -1, 8], nether_bricks),
        CodeOp::Support([12, -1, 8], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([11, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([11, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([11, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 7], nether_bricks),
        CodeOp::Support([11, -1, 7], nether_bricks),
        CodeOp::Support([1, -1, 8], nether_bricks),
        CodeOp::Support([11, -1, 8], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([10, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([10, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([10, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 7], nether_bricks),
        CodeOp::Support([10, -1, 7], nether_bricks),
        CodeOp::Support([2, -1, 8], nether_bricks),
        CodeOp::Support([10, -1, 8], nether_bricks),
    ])
}
pub(super) fn fortress_monster_throne(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true =
        state(t, "minecraft:nether_brick_fence", &[("east", "true")])?;
    let nether_brick_fence_east_true_north_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("north", "true")],
    )?;
    let nether_brick_fence_east_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_brick_fence_north_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_south_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("south", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_west_true =
        state(t, "minecraft:nether_brick_fence", &[("west", "true")])?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 2, 0], [6, 7, 7], air, air, false),
        CodeOp::Box([1, 0, 0], [5, 1, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 1], [5, 2, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 3, 2], [5, 3, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 4, 3], [5, 4, 7], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 0], [1, 4, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 2, 0], [5, 4, 2], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 5, 2], [1, 5, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 5, 2], [5, 5, 3], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 5, 3], [0, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 5, 3], [6, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 5, 8], [5, 5, 8], nether_bricks, nether_bricks, false),
        CodeOp::Set([1, 6, 3], nether_brick_fence_west_true),
        CodeOp::Set([5, 6, 3], nether_brick_fence_east_true),
        CodeOp::Set([0, 6, 3], nether_brick_fence_east_true_north_true),
        CodeOp::Set([6, 6, 3], nether_brick_fence_north_true_west_true),
        CodeOp::Box(
            [0, 6, 4],
            [0, 6, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [6, 6, 4],
            [6, 6, 7],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([0, 6, 8], nether_brick_fence_east_true_south_true),
        CodeOp::Set([6, 6, 8], nether_brick_fence_south_true_west_true),
        CodeOp::Box(
            [1, 6, 8],
            [5, 6, 8],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Set([1, 7, 8], nether_brick_fence_east_true),
        CodeOp::Box(
            [2, 7, 8],
            [4, 7, 8],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Set([5, 7, 8], nether_brick_fence_west_true),
        CodeOp::Set([2, 8, 8], nether_brick_fence_east_true),
        CodeOp::Set([3, 8, 8], nether_brick_fence_east_true_west_true),
        CodeOp::Set([4, 8, 8], nether_brick_fence_west_true),
        CodeOp::Spawner([3, 5, 5], "minecraft:blaze"),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 5], nether_bricks),
        CodeOp::Support([3, -1, 6], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 5], nether_bricks),
        CodeOp::Support([4, -1, 6], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 3], nether_bricks),
        CodeOp::Support([5, -1, 4], nether_bricks),
        CodeOp::Support([5, -1, 5], nether_bricks),
        CodeOp::Support([5, -1, 6], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 3], nether_bricks),
        CodeOp::Support([6, -1, 4], nether_bricks),
        CodeOp::Support([6, -1, 5], nether_bricks),
        CodeOp::Support([6, -1, 6], nether_bricks),
    ])
}
pub(super) fn fortress_room_crossing(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [6, 1, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [6, 7, 6], air, air, false),
        CodeOp::Box([0, 2, 0], [1, 6, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 6], [1, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 2, 0], [6, 6, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 2, 6], [6, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [0, 6, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 5], [0, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 2, 0], [6, 6, 1], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 2, 5], [6, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 6, 0], [4, 6, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [2, 5, 0],
            [4, 5, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box([2, 6, 6], [4, 6, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [2, 5, 6],
            [4, 5, 6],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Box([0, 6, 2], [0, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 5, 2],
            [0, 5, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box([6, 6, 2], [6, 6, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [6, 5, 2],
            [6, 5, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 5], nether_bricks),
        CodeOp::Support([3, -1, 6], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 5], nether_bricks),
        CodeOp::Support([4, -1, 6], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 3], nether_bricks),
        CodeOp::Support([5, -1, 4], nether_bricks),
        CodeOp::Support([5, -1, 5], nether_bricks),
        CodeOp::Support([5, -1, 6], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 3], nether_bricks),
        CodeOp::Support([6, -1, 4], nether_bricks),
        CodeOp::Support([6, -1, 5], nether_bricks),
        CodeOp::Support([6, -1, 6], nether_bricks),
    ])
}
pub(super) fn fortress_stairs_room(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let air = default_state(t, "minecraft:air")?;
    let nether_brick_fence_east_true_west_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("east", "true"), ("west", "true")],
    )?;
    let nether_brick_fence_north_true_south_true = state(
        t,
        "minecraft:nether_brick_fence",
        &[("north", "true"), ("south", "true")],
    )?;
    let nether_bricks = default_state(t, "minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0, 0, 0], [6, 1, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 0], [6, 10, 6], air, air, false),
        CodeOp::Box([0, 2, 0], [1, 8, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([5, 2, 0], [6, 8, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box([0, 2, 1], [0, 8, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 2, 1], [6, 8, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 6], [5, 8, 6], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [0, 3, 2],
            [0, 5, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [6, 3, 2],
            [6, 5, 2],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [6, 3, 4],
            [6, 5, 4],
            nether_brick_fence_north_true_south_true,
            nether_brick_fence_north_true_south_true,
            false,
        ),
        CodeOp::Set([5, 2, 5], nether_bricks),
        CodeOp::Box([4, 2, 5], [4, 3, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([3, 2, 5], [3, 4, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([2, 2, 5], [2, 5, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 2, 5], [1, 6, 5], nether_bricks, nether_bricks, false),
        CodeOp::Box([1, 7, 1], [5, 7, 4], nether_bricks, nether_bricks, false),
        CodeOp::Box([6, 8, 2], [6, 8, 4], air, air, false),
        CodeOp::Box([2, 6, 0], [4, 8, 0], nether_bricks, nether_bricks, false),
        CodeOp::Box(
            [2, 5, 0],
            [4, 5, 0],
            nether_brick_fence_east_true_west_true,
            nether_brick_fence_east_true_west_true,
            false,
        ),
        CodeOp::Support([0, -1, 0], nether_bricks),
        CodeOp::Support([0, -1, 1], nether_bricks),
        CodeOp::Support([0, -1, 2], nether_bricks),
        CodeOp::Support([0, -1, 3], nether_bricks),
        CodeOp::Support([0, -1, 4], nether_bricks),
        CodeOp::Support([0, -1, 5], nether_bricks),
        CodeOp::Support([0, -1, 6], nether_bricks),
        CodeOp::Support([1, -1, 0], nether_bricks),
        CodeOp::Support([1, -1, 1], nether_bricks),
        CodeOp::Support([1, -1, 2], nether_bricks),
        CodeOp::Support([1, -1, 3], nether_bricks),
        CodeOp::Support([1, -1, 4], nether_bricks),
        CodeOp::Support([1, -1, 5], nether_bricks),
        CodeOp::Support([1, -1, 6], nether_bricks),
        CodeOp::Support([2, -1, 0], nether_bricks),
        CodeOp::Support([2, -1, 1], nether_bricks),
        CodeOp::Support([2, -1, 2], nether_bricks),
        CodeOp::Support([2, -1, 3], nether_bricks),
        CodeOp::Support([2, -1, 4], nether_bricks),
        CodeOp::Support([2, -1, 5], nether_bricks),
        CodeOp::Support([2, -1, 6], nether_bricks),
        CodeOp::Support([3, -1, 0], nether_bricks),
        CodeOp::Support([3, -1, 1], nether_bricks),
        CodeOp::Support([3, -1, 2], nether_bricks),
        CodeOp::Support([3, -1, 3], nether_bricks),
        CodeOp::Support([3, -1, 4], nether_bricks),
        CodeOp::Support([3, -1, 5], nether_bricks),
        CodeOp::Support([3, -1, 6], nether_bricks),
        CodeOp::Support([4, -1, 0], nether_bricks),
        CodeOp::Support([4, -1, 1], nether_bricks),
        CodeOp::Support([4, -1, 2], nether_bricks),
        CodeOp::Support([4, -1, 3], nether_bricks),
        CodeOp::Support([4, -1, 4], nether_bricks),
        CodeOp::Support([4, -1, 5], nether_bricks),
        CodeOp::Support([4, -1, 6], nether_bricks),
        CodeOp::Support([5, -1, 0], nether_bricks),
        CodeOp::Support([5, -1, 1], nether_bricks),
        CodeOp::Support([5, -1, 2], nether_bricks),
        CodeOp::Support([5, -1, 3], nether_bricks),
        CodeOp::Support([5, -1, 4], nether_bricks),
        CodeOp::Support([5, -1, 5], nether_bricks),
        CodeOp::Support([5, -1, 6], nether_bricks),
        CodeOp::Support([6, -1, 0], nether_bricks),
        CodeOp::Support([6, -1, 1], nether_bricks),
        CodeOp::Support([6, -1, 2], nether_bricks),
        CodeOp::Support([6, -1, 3], nether_bricks),
        CodeOp::Support([6, -1, 4], nether_bricks),
        CodeOp::Support([6, -1, 5], nether_bricks),
        CodeOp::Support([6, -1, 6], nether_bricks),
    ])
}

// Exact PortalRoom: 12 native nextFloat > 0.9 eye trials before all
// frame writes, then conditional nine portal blocks; spawner is separate.
pub(super) fn stronghold_portal_geometry(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let end_portal_frame_eye_false_facing_east = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "false"), ("facing", "east")],
    )?;
    let end_portal_frame_eye_false_facing_north = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "false"), ("facing", "north")],
    )?;
    let end_portal_frame_eye_false_facing_south = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "false"), ("facing", "south")],
    )?;
    let end_portal_frame_eye_false_facing_west = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "false"), ("facing", "west")],
    )?;
    let end_portal_frame_eye_true_facing_east = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "true"), ("facing", "east")],
    )?;
    let end_portal_frame_eye_true_facing_north = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "true"), ("facing", "north")],
    )?;
    let end_portal_frame_eye_true_facing_south = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "true"), ("facing", "south")],
    )?;
    let end_portal_frame_eye_true_facing_west = state(
        t,
        "minecraft:end_portal_frame",
        &[("eye", "true"), ("facing", "west")],
    )?;
    let iron_bars_east_true_west_true = state(
        t,
        "minecraft:iron_bars",
        &[("east", "true"), ("west", "true")],
    )?;
    let iron_bars_north_true_south_true = state(
        t,
        "minecraft:iron_bars",
        &[("north", "true"), ("south", "true")],
    )?;
    let lava = default_state(t, "minecraft:lava")?;
    let stone_brick_stairs_facing_north =
        state(t, "minecraft:stone_brick_stairs", &[("facing", "north")])?;
    Ok(vec![
        CodeOp::Smooth([0, 0, 0], [10, 7, 15], false),
        CodeOp::Grates([4, 1, 0]),
        CodeOp::Smooth([1, 6, 1], [1, 6, 14], false),
        CodeOp::Smooth([9, 6, 1], [9, 6, 14], false),
        CodeOp::Smooth([2, 6, 1], [8, 6, 2], false),
        CodeOp::Smooth([2, 6, 14], [8, 6, 14], false),
        CodeOp::Smooth([1, 1, 1], [2, 1, 4], false),
        CodeOp::Smooth([8, 1, 1], [9, 1, 4], false),
        CodeOp::Box([1, 1, 1], [1, 1, 3], lava, lava, false),
        CodeOp::Box([9, 1, 1], [9, 1, 3], lava, lava, false),
        CodeOp::Smooth([3, 1, 8], [7, 1, 12], false),
        CodeOp::Box([4, 1, 9], [6, 1, 11], lava, lava, false),
        CodeOp::Box(
            [0, 3, 3],
            [0, 4, 3],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 3],
            [10, 4, 3],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 5],
            [0, 4, 5],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 5],
            [10, 4, 5],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 7],
            [0, 4, 7],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 7],
            [10, 4, 7],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 9],
            [0, 4, 9],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 9],
            [10, 4, 9],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 11],
            [0, 4, 11],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 11],
            [10, 4, 11],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [0, 3, 13],
            [0, 4, 13],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [10, 3, 13],
            [10, 4, 13],
            iron_bars_north_true_south_true,
            iron_bars_north_true_south_true,
            false,
        ),
        CodeOp::Box(
            [2, 3, 15],
            [2, 4, 15],
            iron_bars_east_true_west_true,
            iron_bars_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [4, 3, 15],
            [4, 4, 15],
            iron_bars_east_true_west_true,
            iron_bars_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [6, 3, 15],
            [6, 4, 15],
            iron_bars_east_true_west_true,
            iron_bars_east_true_west_true,
            false,
        ),
        CodeOp::Box(
            [8, 3, 15],
            [8, 4, 15],
            iron_bars_east_true_west_true,
            iron_bars_east_true_west_true,
            false,
        ),
        CodeOp::Smooth([4, 1, 5], [6, 1, 7], false),
        CodeOp::Smooth([4, 2, 6], [6, 2, 7], false),
        CodeOp::Smooth([4, 3, 7], [6, 3, 7], false),
        CodeOp::Set([4, 1, 4], stone_brick_stairs_facing_north),
        CodeOp::Set([4, 2, 5], stone_brick_stairs_facing_north),
        CodeOp::Set([4, 3, 6], stone_brick_stairs_facing_north),
        CodeOp::Set([5, 1, 4], stone_brick_stairs_facing_north),
        CodeOp::Set([5, 2, 5], stone_brick_stairs_facing_north),
        CodeOp::Set([5, 3, 6], stone_brick_stairs_facing_north),
        CodeOp::Set([6, 1, 4], stone_brick_stairs_facing_north),
        CodeOp::Set([6, 2, 5], stone_brick_stairs_facing_north),
        CodeOp::Set([6, 3, 6], stone_brick_stairs_facing_north),
        CodeOp::EyeDraws,
        CodeOp::EyeFrame(
            [4, 3, 8],
            end_portal_frame_eye_false_facing_north,
            end_portal_frame_eye_true_facing_north,
            0,
        ),
        CodeOp::EyeFrame(
            [5, 3, 8],
            end_portal_frame_eye_false_facing_north,
            end_portal_frame_eye_true_facing_north,
            1,
        ),
        CodeOp::EyeFrame(
            [6, 3, 8],
            end_portal_frame_eye_false_facing_north,
            end_portal_frame_eye_true_facing_north,
            2,
        ),
        CodeOp::EyeFrame(
            [4, 3, 12],
            end_portal_frame_eye_false_facing_south,
            end_portal_frame_eye_true_facing_south,
            3,
        ),
        CodeOp::EyeFrame(
            [5, 3, 12],
            end_portal_frame_eye_false_facing_south,
            end_portal_frame_eye_true_facing_south,
            4,
        ),
        CodeOp::EyeFrame(
            [6, 3, 12],
            end_portal_frame_eye_false_facing_south,
            end_portal_frame_eye_true_facing_south,
            5,
        ),
        CodeOp::EyeFrame(
            [3, 3, 9],
            end_portal_frame_eye_false_facing_east,
            end_portal_frame_eye_true_facing_east,
            6,
        ),
        CodeOp::EyeFrame(
            [3, 3, 10],
            end_portal_frame_eye_false_facing_east,
            end_portal_frame_eye_true_facing_east,
            7,
        ),
        CodeOp::EyeFrame(
            [3, 3, 11],
            end_portal_frame_eye_false_facing_east,
            end_portal_frame_eye_true_facing_east,
            8,
        ),
        CodeOp::EyeFrame(
            [7, 3, 9],
            end_portal_frame_eye_false_facing_west,
            end_portal_frame_eye_true_facing_west,
            9,
        ),
        CodeOp::EyeFrame(
            [7, 3, 10],
            end_portal_frame_eye_false_facing_west,
            end_portal_frame_eye_true_facing_west,
            10,
        ),
        CodeOp::EyeFrame(
            [7, 3, 11],
            end_portal_frame_eye_false_facing_west,
            end_portal_frame_eye_true_facing_west,
            11,
        ),
        CodeOp::FullPortal([4, 3, 9]),
        CodeOp::FullPortal([5, 3, 9]),
        CodeOp::FullPortal([6, 3, 9]),
        CodeOp::FullPortal([4, 3, 10]),
        CodeOp::FullPortal([5, 3, 10]),
        CodeOp::FullPortal([6, 3, 10]),
        CodeOp::FullPortal([4, 3, 11]),
        CodeOp::FullPortal([5, 3, 11]),
        CodeOp::FullPortal([6, 3, 11]),
        CodeOp::Spawner([5, 3, 6], "minecraft:silverfish"),
    ])
}

pub(super) fn next_float(
    random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
) -> AssetResult<f32> {
    let LargeRandomDraw::Float(v) = random(LargeRandomRequest::DecorationFloat)? else {
        return Err(fail("native decoration RNG type mismatch"));
    };
    require(
        v.is_finite() && (0.0..1.0).contains(&v),
        "native decoration RNG float bounds",
    )?;
    Ok(v)
}
pub(super) fn next_bounded(
    random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    bound: u32,
) -> AssetResult<u32> {
    require(bound > 0, "native decoration RNG bound must be positive")?;
    let LargeRandomDraw::Bounded(v) = random(LargeRandomRequest::DecorationBounded(bound))? else {
        return Err(fail("native decoration RNG bounded type mismatch"));
    };
    require(v < bound, "native decoration RNG bounded draw out of range")?;
    Ok(v)
}
pub(super) fn next_boolean(
    random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
) -> AssetResult<bool> {
    let LargeRandomDraw::Boolean(v) = random(LargeRandomRequest::DecorationBoolean)? else {
        return Err(fail("native decoration RNG boolean type mismatch"));
    };
    Ok(v)
}
pub(super) fn fortress_filler(t: &BlockStateTransforms, seed: i32) -> AssetResult<Vec<CodeOp>> {
    let brick = default_state(t, "minecraft:nether_bricks")?;
    let mut random = WorldgenRandom::legacy(i64::from(seed));
    let mut end = |bound: u32| -> AssetResult<i32> { Ok(random.next_bounded(bound)? as i32) };
    let mut ops = Vec::new();
    // BridgeEndFiller.postProcess creates a legacy random using its saved
    // selfSeed, then these 27 draws, including every out-of-clip column.
    for x in 0..=4 {
        for y in 3..=4 {
            ops.push(CodeOp::Box([x, y, 0], [x, y, end(8)?], brick, brick, false));
        }
    }
    for x in [0, 4] {
        ops.push(CodeOp::Box([x, 5, 0], [x, 5, end(8)?], brick, brick, false));
    }
    for x in 0..=4 {
        ops.push(CodeOp::Box([x, 2, 0], [x, 2, end(5)?], brick, brick, false));
    }
    for x in 0..=4 {
        for y in 0..=1 {
            ops.push(CodeOp::Box([x, y, 0], [x, y, end(3)?], brick, brick, false));
        }
    }
    Ok(ops)
}
pub(super) fn fortress_geometry(
    kind: FortressPiece,
    flags: FortressPieceState,
    t: &BlockStateTransforms,
) -> AssetResult<Vec<CodeOp>> {
    match kind {
        FortressPiece::Start | FortressPiece::BridgeCrossing => fortress_bridge_crossing(t),
        FortressPiece::BridgeStraight => fortress_bridge_straight(t),
        FortressPiece::BridgeEndFiller => {
            let FortressPieceState::EndFiller { self_seed } = flags else {
                return Err(fail("saved filler seed required"));
            };
            fortress_filler(t, self_seed)
        }
        FortressPiece::CastleEntrance => fortress_castle_entrance(t),
        FortressPiece::CastleSmallCorridor => fortress_castle_small_corridor(t),
        FortressPiece::CastleSmallCorridorLeftTurn => fortress_castle_small_corridor_left_turn(t),
        FortressPiece::CastleSmallCorridorRightTurn => fortress_castle_small_corridor_right_turn(t),
        FortressPiece::CastleStalkRoom => fortress_castle_stalk_room(t),
        FortressPiece::MonsterThrone => fortress_monster_throne(t),
        FortressPiece::StairsRoom => fortress_stairs_room(t),
        FortressPiece::CastleCorridorTBalcony => fortress_castle_corridor_t_balcony(t),
        FortressPiece::CastleCorridorStairs => fortress_castle_corridor_stairs(t),
        FortressPiece::CastleSmallCorridorCrossing => fortress_castle_small_corridor_crossing(t),
        FortressPiece::RoomCrossing => fortress_room_crossing(t),
    }
}
// StrongholdPiece.generateSmallDoor exact frame/door/pressure-button
// order. Opening and Grates are the same native branch used by PortalRoom.
pub(super) fn stronghold_small_door(
    t: &BlockStateTransforms,
    ops: &mut Vec<CodeOp>,
    door: StrongholdDoor,
    origin: [i32; 3],
) -> AssetResult<()> {
    match door {
        StrongholdDoor::Opening => {
            let air = default_state(t, "minecraft:cave_air")?;
            ops.push(CodeOp::Box(
                origin,
                offset(origin, [2, 2, 0])?,
                air,
                air,
                false,
            ));
        }
        StrongholdDoor::Grates => ops.push(CodeOp::Grates(origin)),
        StrongholdDoor::Wood | StrongholdDoor::Iron => {
            let brick = default_state(t, "minecraft:stone_bricks")?;
            for local in [
                [0, 0, 0],
                [0, 1, 0],
                [0, 2, 0],
                [1, 2, 0],
                [2, 2, 0],
                [2, 1, 0],
                [2, 0, 0],
            ] {
                ops.push(CodeOp::Set(offset(origin, local)?, brick));
            }
            let block = if door == StrongholdDoor::Wood {
                "minecraft:oak_door"
            } else {
                "minecraft:iron_door"
            };
            ops.push(CodeOp::Set(
                offset(origin, [1, 0, 0])?,
                default_state(t, block)?,
            ));
            ops.push(CodeOp::Set(
                offset(origin, [1, 1, 0])?,
                state(t, block, &[("half", "upper")])?,
            ));
            if door == StrongholdDoor::Iron {
                ops.push(CodeOp::Set(
                    offset(origin, [2, 1, 1])?,
                    state(t, "minecraft:stone_button", &[("facing", "north")])?,
                ));
                ops.push(CodeOp::Set(
                    offset(origin, [2, 1, -1])?,
                    state(t, "minecraft:stone_button", &[("facing", "south")])?,
                ));
            }
        }
    }
    Ok(())
}
pub(super) fn stronghold_selected_geometry(
    t: &BlockStateTransforms,
    p: StrongholdTopologyPiece,
) -> AssetResult<Vec<CodeOp>> {
    use StrongholdPieceKind as K;
    let brick = default_state(t, "minecraft:stone_bricks")?;
    let air = default_state(t, "minecraft:cave_air")?;
    let mut ops = Vec::new();
    match (p.kind, p.fields) {
        (K::Start | K::StairsDown, StrongholdPieceFields::Plain) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [4, 10, 4], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 7, 0])?;
            stronghold_small_door(t, &mut ops, StrongholdDoor::Opening, [1, 1, 4])?;
            let slab = default_state(t, "minecraft:smooth_stone_slab")?;
            for (pos, id) in [
                ([2, 6, 1], brick),
                ([1, 5, 1], brick),
                ([1, 6, 1], slab),
                ([1, 5, 2], brick),
                ([1, 4, 3], brick),
                ([1, 5, 3], slab),
                ([2, 4, 3], brick),
                ([3, 3, 3], brick),
                ([3, 4, 3], slab),
                ([3, 3, 2], brick),
                ([3, 2, 1], brick),
                ([3, 3, 1], slab),
                ([2, 2, 1], brick),
                ([1, 1, 1], brick),
                ([1, 2, 1], slab),
                ([1, 1, 2], brick),
                ([1, 1, 3], slab),
            ] {
                ops.push(CodeOp::Set(pos, id));
            }
        }
        (K::StraightStairsDown, StrongholdPieceFields::Plain) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [4, 10, 7], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 7, 0])?;
            stronghold_small_door(t, &mut ops, StrongholdDoor::Opening, [1, 1, 7])?;
            let stairs = state(t, "minecraft:cobblestone_stairs", &[("facing", "south")])?;
            for i in 0..6 {
                for x in 1..=3 {
                    ops.push(CodeOp::Set([x, 6 - i, 1 + i], stairs));
                }
                if i < 5 {
                    for x in 1..=3 {
                        ops.push(CodeOp::Set([x, 5 - i, 1 + i], brick));
                    }
                }
            }
        }
        (K::LeftTurn | K::RightTurn, StrongholdPieceFields::Plain) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [4, 4, 4], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 1, 0])?;
            let left = matches!(p.orientation, LargeDirection::North | LargeDirection::East)
                == (p.kind == K::LeftTurn);
            let x = if left { 0 } else { 4 };
            ops.push(CodeOp::Box([x, 1, 1], [x, 3, 3], air, air, false));
        }
        (K::Straight, StrongholdPieceFields::Straight { left, right }) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [4, 4, 6], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 1, 0])?;
            stronghold_small_door(t, &mut ops, StrongholdDoor::Opening, [1, 1, 6])?;
            let east = state(t, "minecraft:wall_torch", &[("facing", "east")])?;
            let west = state(t, "minecraft:wall_torch", &[("facing", "west")])?;
            for (pos, id) in [
                ([1, 2, 1], east),
                ([3, 2, 1], west),
                ([1, 2, 5], east),
                ([3, 2, 5], west),
            ] {
                ops.push(CodeOp::MaybeSet(pos, id, 0.1));
            }
            if left {
                ops.push(CodeOp::Box([0, 1, 2], [0, 3, 4], air, air, false));
            }
            if right {
                ops.push(CodeOp::Box([4, 1, 2], [4, 3, 4], air, air, false));
            }
        }
        (K::ChestCorridor, StrongholdPieceFields::ChestCorridor { placed }) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [4, 4, 6], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 1, 0])?;
            stronghold_small_door(t, &mut ops, StrongholdDoor::Opening, [1, 1, 6])?;
            ops.push(CodeOp::Box([3, 1, 2], [3, 1, 4], brick, brick, false));
            let slab = default_state(t, "minecraft:stone_brick_slab")?;
            for pos in [[3, 1, 1], [3, 1, 5], [3, 2, 2], [3, 2, 4]] {
                ops.push(CodeOp::Set(pos, slab));
            }
            for z in 2..=4 {
                ops.push(CodeOp::Set([2, 1, z], slab));
            }
            if !placed {
                ops.push(CodeOp::Chest(
                    [3, 2, 3],
                    "minecraft:chests/stronghold_corridor",
                ));
            }
        }
        (K::PrisonHall, StrongholdPieceFields::Plain) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [8, 4, 10], true));
            stronghold_small_door(t, &mut ops, p.door, [1, 1, 0])?;
            ops.push(CodeOp::Box([1, 1, 10], [3, 3, 10], air, air, false));
            for z in [1, 3, 7, 9] {
                ops.push(CodeOp::Smooth([4, 1, z], [4, 3, z], false));
            }
            let ns = state(
                t,
                "minecraft:iron_bars",
                &[("north", "true"), ("south", "true")],
            )?;
            let nse = state(
                t,
                "minecraft:iron_bars",
                &[("north", "true"), ("south", "true"), ("east", "true")],
            )?;
            let we = state(
                t,
                "minecraft:iron_bars",
                &[("west", "true"), ("east", "true")],
            )?;
            for y in 1..=3 {
                for (pos, id) in [
                    ([4, y, 4], ns),
                    ([4, y, 5], nse),
                    ([4, y, 6], ns),
                    ([5, y, 5], we),
                    ([6, y, 5], we),
                    ([7, y, 5], we),
                ] {
                    ops.push(CodeOp::Set(pos, id));
                }
            }
            for z in [2, 8] {
                ops.push(CodeOp::Set([4, 3, z], ns));
            }
            let lower = state(t, "minecraft:iron_door", &[("facing", "west")])?;
            let upper = state(
                t,
                "minecraft:iron_door",
                &[("facing", "west"), ("half", "upper")],
            )?;
            for z in [2, 8] {
                ops.push(CodeOp::Set([4, 1, z], lower));
                ops.push(CodeOp::Set([4, 2, z], upper));
            }
        }
        (
            K::FiveCrossing,
            StrongholdPieceFields::FiveCrossing {
                left_low,
                left_high,
                right_low,
                right_high,
            },
        ) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [9, 8, 10], true));
            stronghold_small_door(t, &mut ops, p.door, [4, 3, 0])?;
            for (open, a, b) in [
                (left_low, [0, 3, 1], [0, 5, 3]),
                (right_low, [9, 3, 1], [9, 5, 3]),
                (left_high, [0, 5, 7], [0, 7, 9]),
                (right_high, [9, 5, 7], [9, 7, 9]),
                (true, [5, 1, 10], [7, 3, 10]),
            ] {
                if open {
                    ops.push(CodeOp::Box(a, b, air, air, false));
                }
            }
            for (a, b) in [
                ([1, 2, 1], [8, 2, 6]),
                ([4, 1, 5], [4, 4, 9]),
                ([8, 1, 5], [8, 4, 9]),
                ([1, 4, 7], [3, 4, 9]),
                ([1, 3, 5], [3, 3, 6]),
            ] {
                ops.push(CodeOp::Smooth(a, b, false));
            }
            let slab = default_state(t, "minecraft:smooth_stone_slab")?;
            for (a, b) in [([1, 3, 4], [3, 3, 4]), ([1, 4, 6], [3, 4, 6])] {
                ops.push(CodeOp::Box(a, b, slab, slab, false));
            }
            ops.push(CodeOp::Smooth([5, 1, 7], [7, 1, 8], false));
            for (a, b) in [
                ([5, 1, 9], [7, 1, 9]),
                ([5, 2, 7], [7, 2, 7]),
                ([4, 5, 7], [4, 5, 9]),
                ([8, 5, 7], [8, 5, 9]),
            ] {
                ops.push(CodeOp::Box(a, b, slab, slab, false));
            }
            let double = state(t, "minecraft:smooth_stone_slab", &[("type", "double")])?;
            ops.push(CodeOp::Box([5, 5, 7], [7, 5, 9], double, double, false));
            ops.push(CodeOp::Set(
                [6, 5, 6],
                state(t, "minecraft:wall_torch", &[("facing", "south")])?,
            ));
        }
        (K::RoomCrossing, StrongholdPieceFields::RoomCrossing { variant }) => {
            ops.push(CodeOp::Smooth([0, 0, 0], [10, 6, 10], true));
            stronghold_small_door(t, &mut ops, p.door, [4, 1, 0])?;
            for (a, b) in [
                ([4, 1, 10], [6, 3, 10]),
                ([0, 1, 4], [0, 3, 6]),
                ([10, 1, 4], [10, 3, 6]),
            ] {
                ops.push(CodeOp::Box(a, b, air, air, false));
            }
            match variant {
                0 => {
                    for y in 1..=3 {
                        ops.push(CodeOp::Set([5, y, 5], brick));
                    }
                    // Bytecode uses south at z=4 and north at z=6.
                    for (pos, facing) in [
                        ([4, 3, 5], "west"),
                        ([6, 3, 5], "east"),
                        ([5, 3, 4], "south"),
                        ([5, 3, 6], "north"),
                    ] {
                        ops.push(CodeOp::Set(
                            pos,
                            state(t, "minecraft:wall_torch", &[("facing", facing)])?,
                        ));
                    }
                    let slab = default_state(t, "minecraft:smooth_stone_slab")?;
                    for pos in [
                        [4, 1, 4],
                        [4, 1, 5],
                        [4, 1, 6],
                        [6, 1, 4],
                        [6, 1, 5],
                        [6, 1, 6],
                        [5, 1, 4],
                        [5, 1, 6],
                    ] {
                        ops.push(CodeOp::Set(pos, slab));
                    }
                }
                1 => {
                    for i in 0..5 {
                        for pos in [[3, 1, 3 + i], [7, 1, 3 + i], [3 + i, 1, 3], [3 + i, 1, 7]] {
                            ops.push(CodeOp::Set(pos, brick));
                        }
                    }
                    for y in 1..=3 {
                        ops.push(CodeOp::Set([5, y, 5], brick));
                    }
                    ops.push(CodeOp::Set([5, 4, 5], default_state(t, "minecraft:water")?));
                }
                2 => {
                    let cobble = default_state(t, "minecraft:cobblestone")?;
                    let planks = default_state(t, "minecraft:oak_planks")?;
                    for z in 1..=9 {
                        for pos in [[1, 3, z], [9, 3, z]] {
                            ops.push(CodeOp::Set(pos, cobble));
                        }
                    }
                    for x in 1..=9 {
                        for pos in [[x, 3, 1], [x, 3, 9]] {
                            ops.push(CodeOp::Set(pos, cobble));
                        }
                    }
                    for pos in [
                        [5, 1, 4],
                        [5, 1, 6],
                        [5, 3, 4],
                        [5, 3, 6],
                        [4, 1, 5],
                        [6, 1, 5],
                        [4, 3, 5],
                        [6, 3, 5],
                    ] {
                        ops.push(CodeOp::Set(pos, cobble));
                    }
                    for y in 1..=3 {
                        for pos in [[4, y, 4], [6, y, 4], [4, y, 6], [6, y, 6]] {
                            ops.push(CodeOp::Set(pos, cobble));
                        }
                    }
                    ops.push(CodeOp::Set(
                        [5, 3, 5],
                        default_state(t, "minecraft:wall_torch")?,
                    ));
                    for z in 2..=8 {
                        for x in [2, 3] {
                            ops.push(CodeOp::Set([x, 3, z], planks));
                        }
                        if z <= 3 || z >= 7 {
                            for x in 4..=6 {
                                ops.push(CodeOp::Set([x, 3, z], planks));
                            }
                        }
                        for x in [7, 8] {
                            ops.push(CodeOp::Set([x, 3, z], planks));
                        }
                    }
                    let ladder = state(t, "minecraft:ladder", &[("facing", "west")])?;
                    for y in 1..=3 {
                        ops.push(CodeOp::Set([9, y, 3], ladder));
                    }
                    ops.push(CodeOp::LootChest(
                        [3, 4, 8],
                        "minecraft:chests/stronghold_crossing",
                    ));
                }
                // Native random type 3 and 4 have no extra decoration.
                3 | 4 => {}
                n => return Err(fail(format!("invalid room crossing variant {n}"))),
            }
        }
        (K::Library, StrongholdPieceFields::Library { tall }) => {
            let height = if tall { 11 } else { 6 };
            ops.push(CodeOp::Smooth([0, 0, 0], [13, height - 1, 14], true));
            stronghold_small_door(t, &mut ops, p.door, [4, 1, 0])?;
            let cobweb = default_state(t, "minecraft:cobweb")?;
            ops.push(CodeOp::MaybeBox(
                [2, 1, 1],
                [11, 4, 13],
                cobweb,
                cobweb,
                0.07,
                false,
                false,
            ));
            let planks = default_state(t, "minecraft:oak_planks")?;
            let bookshelf = default_state(t, "minecraft:bookshelf")?;
            let torch_east = state(t, "minecraft:wall_torch", &[("facing", "east")])?;
            let torch_west = state(t, "minecraft:wall_torch", &[("facing", "west")])?;
            for z in 1..=13 {
                if (z - 1) % 4 == 0 {
                    ops.push(CodeOp::Box([1, 1, z], [1, 4, z], planks, planks, false));
                    ops.push(CodeOp::Box([12, 1, z], [12, 4, z], planks, planks, false));
                    ops.push(CodeOp::Set([2, 3, z], torch_east));
                    ops.push(CodeOp::Set([11, 3, z], torch_west));
                    if tall {
                        ops.push(CodeOp::Box([1, 6, z], [1, 9, z], planks, planks, false));
                        ops.push(CodeOp::Box([12, 6, z], [12, 9, z], planks, planks, false));
                    }
                } else {
                    ops.push(CodeOp::Box(
                        [1, 1, z],
                        [1, 4, z],
                        bookshelf,
                        bookshelf,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [12, 1, z],
                        [12, 4, z],
                        bookshelf,
                        bookshelf,
                        false,
                    ));
                    if tall {
                        ops.push(CodeOp::Box(
                            [1, 6, z],
                            [1, 9, z],
                            bookshelf,
                            bookshelf,
                            false,
                        ));
                        ops.push(CodeOp::Box(
                            [12, 6, z],
                            [12, 9, z],
                            bookshelf,
                            bookshelf,
                            false,
                        ));
                    }
                }
            }
            for z in (3..12).step_by(2) {
                ops.push(CodeOp::Box(
                    [3, 1, z],
                    [4, 3, z],
                    bookshelf,
                    bookshelf,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [6, 1, z],
                    [7, 3, z],
                    bookshelf,
                    bookshelf,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [9, 1, z],
                    [10, 3, z],
                    bookshelf,
                    bookshelf,
                    false,
                ));
            }
            if tall {
                ops.push(CodeOp::Box([1, 5, 1], [3, 5, 13], planks, planks, false));
                ops.push(CodeOp::Box([10, 5, 1], [12, 5, 13], planks, planks, false));
                ops.push(CodeOp::Box([4, 5, 1], [9, 5, 2], planks, planks, false));
                ops.push(CodeOp::Box([4, 5, 12], [9, 5, 13], planks, planks, false));
                for pos in [[9, 5, 11], [8, 5, 11], [9, 5, 10]] {
                    ops.push(CodeOp::Set(pos, planks));
                }
                let f_we = state(
                    t,
                    "minecraft:oak_fence",
                    &[("west", "true"), ("east", "true")],
                )?;
                let f_ns = state(
                    t,
                    "minecraft:oak_fence",
                    &[("north", "true"), ("south", "true")],
                )?;
                let f_ne = state(
                    t,
                    "minecraft:oak_fence",
                    &[("north", "true"), ("east", "true")],
                )?;
                let f_se = state(
                    t,
                    "minecraft:oak_fence",
                    &[("south", "true"), ("east", "true")],
                )?;
                let f_nw = state(
                    t,
                    "minecraft:oak_fence",
                    &[("north", "true"), ("west", "true")],
                )?;
                let f_sw = state(
                    t,
                    "minecraft:oak_fence",
                    &[("south", "true"), ("west", "true")],
                )?;
                ops.push(CodeOp::Box([3, 6, 3], [3, 6, 11], f_ns, f_ns, false));
                ops.push(CodeOp::Box([10, 6, 3], [10, 6, 9], f_ns, f_ns, false));
                ops.push(CodeOp::Box([4, 6, 2], [9, 6, 2], f_we, f_we, false));
                ops.push(CodeOp::Box([4, 6, 12], [7, 6, 12], f_we, f_we, false));
                ops.push(CodeOp::Set([3, 6, 2], f_ne));
                ops.push(CodeOp::Set([3, 6, 12], f_se));
                ops.push(CodeOp::Set([10, 6, 2], f_nw));
                for i in 0..=2 {
                    ops.push(CodeOp::Set([8 + i, 6, 12 - i], f_sw));
                    if i != 2 {
                        ops.push(CodeOp::Set([8 + i, 6, 11 - i], f_ne));
                    }
                }
                let ladder = state(t, "minecraft:ladder", &[("facing", "south")])?;
                for y in 1..=7 {
                    ops.push(CodeOp::Set([10, y, 13], ladder));
                }
                let f_e = state(t, "minecraft:oak_fence", &[("east", "true")])?;
                let f_w = state(t, "minecraft:oak_fence", &[("west", "true")])?;
                let f_all = state(
                    t,
                    "minecraft:oak_fence",
                    &[
                        ("north", "true"),
                        ("south", "true"),
                        ("west", "true"),
                        ("east", "true"),
                    ],
                )?;
                ops.push(CodeOp::Set([6, 9, 7], f_e));
                ops.push(CodeOp::Set([7, 9, 7], f_w));
                ops.push(CodeOp::Set([6, 8, 7], f_e));
                ops.push(CodeOp::Set([7, 8, 7], f_w));
                ops.push(CodeOp::Set([6, 7, 7], f_all));
                ops.push(CodeOp::Set([7, 7, 7], f_all));
                ops.push(CodeOp::Set([5, 7, 7], f_e));
                ops.push(CodeOp::Set([8, 7, 7], f_w));
                ops.push(CodeOp::Set([6, 7, 6], f_ne));
                ops.push(CodeOp::Set([6, 7, 8], f_se));
                ops.push(CodeOp::Set([7, 7, 6], f_nw));
                ops.push(CodeOp::Set([7, 7, 8], f_sw));
                let torch = default_state(t, "minecraft:torch")?;
                for pos in [
                    [5, 8, 7],
                    [8, 8, 7],
                    [6, 8, 6],
                    [6, 8, 8],
                    [7, 8, 6],
                    [7, 8, 8],
                ] {
                    ops.push(CodeOp::Set(pos, torch));
                }
            }
            ops.push(CodeOp::LootChest(
                [3, 3, 5],
                "minecraft:chests/stronghold_library",
            ));
            if tall {
                ops.push(CodeOp::Set([12, 9, 1], air));
                ops.push(CodeOp::LootChest(
                    [12, 8, 1],
                    "minecraft:chests/stronghold_library",
                ));
            }
        }
        (K::FillerCorridor, StrongholdPieceFields::Filler { steps }) => {
            for z in 0..i32::from(steps) {
                for x in 0..=4 {
                    ops.push(CodeOp::Set([x, 0, z], brick));
                }
                for y in 1..=3 {
                    for x in 0..=4 {
                        ops.push(CodeOp::Set(
                            [x, y, z],
                            if x == 0 || x == 4 { brick } else { air },
                        ));
                    }
                }
                for x in 0..=4 {
                    ops.push(CodeOp::Set([x, 4, z], brick));
                }
            }
        }
        (kind, fields) => {
            return Err(fail(format!(
                "no selected stronghold program for {kind:?}/{fields:?}"
            )));
        }
    }
    Ok(ops)
}
pub(super) fn grates(
    t: &BlockStateTransforms,
    origin: [i32; 3],
) -> AssetResult<Vec<([i32; 3], u32)>> {
    let cave_air = default_state(t, "minecraft:cave_air")?;
    let west = state(t, "minecraft:iron_bars", &[("west", "true")])?;
    let east = state(t, "minecraft:iron_bars", &[("east", "true")])?;
    let both = state(
        t,
        "minecraft:iron_bars",
        &[("east", "true"), ("west", "true")],
    )?;
    // StrongholdPiece.generateSmallDoor(GRATES), actual 9 ordered writes.
    [
        [[1, 0, 0], [1, 1, 0]],
        [[0, 0, 0], [0, 1, 0]],
        [[0, 2, 0], [1, 2, 0]],
        [[2, 2, 0], [2, 1, 0]],
    ]
    .into_iter()
    .flatten()
    .zip([cave_air, cave_air, west, west, both, both, both, east])
    .map(|(p, state)| Ok((offset(origin, p)?, state)))
    .chain(std::iter::once(Ok((offset(origin, [2, 0, 0])?, east))))
    .collect()
}
pub(super) struct Projection<'a> {
    assets: &'a WorldgenAssets,
    clip: P1Box,
    geometry: TemplateTransform,
    rotation: BlockRotation,
    mirror: BlockMirror,
    staged: BTreeMap<[i32; 3], u32>,
    out: ChunkLargeStructureWrites,
}
impl<'a> Projection<'a> {
    fn state(&self, id: u32) -> AssetResult<u32> {
        let t = &self.assets.transforms;
        let m = t
            .mirror(id, self.mirror)
            .ok_or_else(|| fail("large piece mirror state"))?;
        t.rotate(m, self.rotation)
            .ok_or_else(|| fail("large piece rotate state"))
    }
    fn absolute(&self, p: [i32; 3]) -> AssetResult<[i32; 3]> {
        self.geometry.block(p)
    }
    fn put_world(&mut self, p: [i32; 3], state: u32) -> AssetResult<()> {
        if !self.clip.contains(p) {
            return Ok(());
        }
        let name = state_name(&self.assets.transforms, state)?;
        let id = self.out.block_writes.len();
        self.out.block_writes.push(LargeBlockWrite {
            local_x: p[0].rem_euclid(16) as u8,
            y: p[1],
            local_z: p[2].rem_euclid(16) as u8,
            state_id: state,
        });
        self.out.events.push(LargePlacementEvent::Block(id));
        self.staged.insert(p, state);
        if matches!(
            name,
            "minecraft:nether_brick_fence"
                | "minecraft:torch"
                | "minecraft:wall_torch"
                | "minecraft:oak_fence"
                | "minecraft:spruce_fence"
                | "minecraft:dark_oak_fence"
                | "minecraft:pale_oak_fence"
                | "minecraft:acacia_fence"
                | "minecraft:birch_fence"
                | "minecraft:jungle_fence"
                | "minecraft:ladder"
                | "minecraft:iron_bars"
        ) {
            self.out.postprocess.insert(p);
        }
        Ok(())
    }
    fn put(&mut self, p: [i32; 3], state: u32) -> AssetResult<()> {
        self.put_world(self.absolute(p)?, self.state(state)?)
    }
    fn read(
        &self,
        p: [i32; 3],
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<LargeTerrainBlock> {
        if let Some(&state_id) = self.staged.get(&p) {
            return Ok(LargeTerrainBlock {
                state_id,
                liquid: matches!(
                    state_name(&self.assets.transforms, state_id)?,
                    "minecraft:water" | "minecraft:lava"
                ),
                biome: None,
                ocean_floor_wg: None,
            });
        }
        let old = terrain(p)?;
        state_name(&self.assets.transforms, old.state_id)?;
        Ok(old)
    }
    fn is_interior(
        &self,
        local: [i32; 3],
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<bool> {
        let p = self.absolute([local[0], add(local[1], 1)?, local[2]])?;
        if !self.clip.contains(p) {
            return Ok(false);
        }
        let height = terrain(p)?
            .ocean_floor_wg
            .ok_or_else(|| fail("native mineshaft OCEAN_FLOOR_WG height unavailable"))?;
        Ok(p[1] < height)
    }
    fn chest(
        &mut self,
        p: [i32; 3],
        loot_table: &'static str,
        chest_state: Option<u32>,
        clears_flag: bool,
    ) {
        if !self.clip.contains(p) {
            return;
        }
        let i = self.out.chest_intents.len();
        self.out.chest_intents.push(LargeChestIntent {
            pos: p,
            loot_table,
            loot_seed: None,
            chest_state,
            clears_needed_flag: clears_flag,
        });
        self.out.events.push(LargePlacementEvent::Chest(i));
    }
    fn spawner(&mut self, p: [i32; 3], entity_id: &'static str) -> AssetResult<()> {
        if !self.clip.contains(p) {
            return Ok(());
        }
        require(
            entity_type::by_name(entity_id).is_some(),
            "unregistered spawner entity",
        )?;
        let i = self.out.spawner_intents.len();
        self.out.spawner_intents.push(LargeSpawnerIntent {
            pos: p,
            entity_id,
            mark_attempted_before_create: true,
        });
        self.out.events.push(LargePlacementEvent::Spawner(i));
        Ok(())
    }
    fn entity(
        &mut self,
        p: [i32; 3],
        entity_id: &'static str,
        count: NativeEntityCount,
        elder: bool,
    ) -> AssetResult<()> {
        require(
            self.clip.contains(p) && entity_type::by_name(entity_id).is_some(),
            "unregistered or out-of-clip native entity intent",
        )?;
        let i = self.out.entity_intents.len();
        self.out.entity_intents.push(LargeEntityIntent {
            pos: p,
            entity_id,
            persistent: !elder,
            clear_marker_after_native_creation: !elder,
            count,
            heal_to_max: elder,
        });
        self.out.events.push(LargePlacementEvent::Entity(i));
        Ok(())
    }
    fn run(
        &mut self,
        ops: Vec<CodeOp>,
        chest_needed: bool,
        spawner_placed: bool,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let t = &self.assets.transforms;
        let mut eyes = None;
        for op in ops {
            match op {
                CodeOp::Set(p, id) => self.put(p, id)?,
                CodeOp::Box(a, b, outer, inner, skip_air) => {
                    let outer = self.state(outer)?;
                    let inner = self.state(inner)?;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let p = self.absolute([x, y, z])?;
                                if !self.clip.contains(p) {
                                    continue;
                                }
                                if skip_air && block_meta(self.read(p, terrain)?.state_id).is_air()
                                {
                                    continue;
                                }
                                let edge = x == a[0]
                                    || x == b[0]
                                    || y == a[1]
                                    || y == b[1]
                                    || z == a[2]
                                    || z == b[2];
                                self.put_world(p, if edge { outer } else { inner })?;
                            }
                        }
                    }
                }
                CodeOp::Support(local, id) => {
                    let mut p = self.absolute(local)?;
                    // fillColumnDown first checks that the highest local
                    // point is inside current clip, then descends actual
                    // air, liquid, glow lichen or sea grass to minY+1.
                    if !self.clip.contains(p) {
                        continue;
                    }
                    while p[1] > P1Box::min(&self.clip)[1] + 1 {
                        let old = self.read(p, terrain)?;
                        let name = state_name(t, old.state_id)?;
                        if !old.liquid
                            && !matches!(
                                name,
                                "minecraft:air"
                                    | "minecraft:cave_air"
                                    | "minecraft:void_air"
                                    | "minecraft:glow_lichen"
                                    | "minecraft:seagrass"
                                    | "minecraft:tall_seagrass"
                            )
                        {
                            break;
                        }
                        self.put_world(p, id)?;
                        p[1] -= 1;
                    }
                }
                CodeOp::Smooth(a, b, skip_air) => {
                    let cracked = default_state(t, "minecraft:cracked_stone_bricks")?;
                    let mossy = default_state(t, "minecraft:mossy_stone_bricks")?;
                    let infested = default_state(t, "minecraft:infested_stone_bricks")?;
                    let brick = default_state(t, "minecraft:stone_bricks")?;
                    let cave = default_state(t, "minecraft:cave_air")?;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let p = self.absolute([x, y, z])?;
                                // Native getBlock outside clip returns air. With
                                // skipAir false, selector draws even outside clip.
                                if skip_air
                                    && (!self.clip.contains(p)
                                        || block_meta(self.read(p, terrain)?.state_id).is_air())
                                {
                                    continue;
                                }
                                let edge = x == a[0]
                                    || x == b[0]
                                    || y == a[1]
                                    || y == b[1]
                                    || z == a[2]
                                    || z == b[2];
                                let id = if edge {
                                    let f = next_float(random)?;
                                    if f < 0.2 {
                                        cracked
                                    } else if f < 0.5 {
                                        mossy
                                    } else if f < 0.55 {
                                        infested
                                    } else {
                                        brick
                                    }
                                } else {
                                    cave
                                };
                                self.put_world(p, id)?;
                            }
                        }
                    }
                }
                CodeOp::Grates(p) => {
                    for (q, id) in grates(t, p)? {
                        self.put(q, id)?;
                    }
                }
                CodeOp::EyeDraws => {
                    require(eyes.is_none(), "duplicate portal-eye trial group")?;
                    let mut e = [false; 12];
                    for eye in &mut e {
                        *eye = next_float(random)? > 0.9;
                    }
                    eyes = Some(e);
                }
                CodeOp::EyeFrame(p, no, yes, i) => {
                    let yes_trial = eyes
                        .as_ref()
                        .and_then(|e| e.get(i))
                        .copied()
                        .ok_or_else(|| fail("missing portal eye draw"))?;
                    self.put(p, if yes_trial { yes } else { no })?;
                }
                CodeOp::FullPortal(p) => {
                    if eyes
                        .ok_or_else(|| fail("missing portal eye trials"))?
                        .iter()
                        .all(|&e| e)
                    {
                        self.put(p, default_state(t, "minecraft:end_portal")?)?;
                    }
                }
                CodeOp::MaybeSet(p, id, chance) => {
                    if next_float(random)? < chance {
                        self.put(p, id)?;
                    }
                }
                CodeOp::MaybeBox(a, b, outer, inner, chance, skip_air, inside_only) => {
                    let outer = self.state(outer)?;
                    let inner = self.state(inner)?;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                if next_float(random)? > chance {
                                    continue;
                                }
                                let p = self.absolute([x, y, z])?;
                                if skip_air
                                    && (!self.clip.contains(p)
                                        || block_meta(self.read(p, terrain)?.state_id).is_air())
                                {
                                    continue;
                                }
                                if inside_only && !self.is_interior([x, y, z], terrain)? {
                                    continue;
                                }
                                let edge = x == a[0]
                                    || x == b[0]
                                    || y == a[1]
                                    || y == b[1]
                                    || z == a[2]
                                    || z == b[2];
                                self.put_world(p, if edge { outer } else { inner })?;
                            }
                        }
                    }
                }
                CodeOp::Chest(p, table) => {
                    if chest_needed {
                        self.chest(self.absolute(p)?, table, None, true);
                    }
                }
                CodeOp::LootChest(p, table) => self.chest(self.absolute(p)?, table, None, false),
                CodeOp::Spawner(p, entity) => {
                    if !spawner_placed {
                        self.spawner(self.absolute(p)?, entity)?;
                    }
                }
                CodeOp::FluidTick(p) => {
                    let p = self.absolute(p)?;
                    if self.clip.contains(p) {
                        self.out.events.push(LargePlacementEvent::FluidTick(p));
                    }
                }
                CodeOp::FillOnly(a, b, id) => {
                    let water = default_state(t, "minecraft:water")?;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let p = self.absolute([x, y, z])?;
                                if self.clip.contains(p) && self.read(p, terrain)?.state_id == water
                                {
                                    self.put_world(p, id)?;
                                }
                            }
                        }
                    }
                }
                CodeOp::WaterBox(a, b) => {
                    let water = default_state(t, "minecraft:water")?;
                    let air = default_state(t, "minecraft:air")?;
                    let sea = self
                        .assets
                        .noise_settings
                        .get("minecraft:overworld")
                        .ok_or_else(|| fail("missing monument sea level settings"))?
                        .sea_level;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let p = self.absolute([x, y, z])?;
                                if !self.clip.contains(p) {
                                    continue;
                                }
                                let old = self.read(p, terrain)?.state_id;
                                if matches!(
                                    state_name(t, old)?,
                                    "minecraft:ice"
                                        | "minecraft:packed_ice"
                                        | "minecraft:blue_ice"
                                        | "minecraft:water"
                                ) {
                                    continue;
                                }
                                self.put_world(
                                    p,
                                    if p[1] >= sea && old != water {
                                        air
                                    } else {
                                        water
                                    },
                                )?;
                            }
                        }
                    }
                }
                CodeOp::Elder(p) => {
                    let p = self.absolute(p)?;
                    if self.clip.contains(p) {
                        self.entity(p, "minecraft:elder_guardian", NativeEntityCount::One, true)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn mansion(&mut self, template: &str, transform: TemplateTransform) -> AssetResult<()> {
        use crate::worldgen_p1::{TemplateGeometryMode, prepare_template_geometry};
        let raw = self.assets.templates.get(template)?;
        // All 73 pinned mansion templates have one palette and no raw
        // entities. Native makeSettings ignores entities, ignores structure
        // blocks only (not air), and has no jigsaw replacement processors.
        require(
            raw.palettes.len() == 1 && raw.entities.is_empty(),
            "mansion template differs from pinned inventory",
        )?;
        let geometry = prepare_template_geometry(
            self.assets,
            template,
            0,
            transform,
            TemplateGeometryMode::Single,
            true,
        )?;
        let mut nbt = Vec::new();
        for block in geometry.blocks {
            if !self.clip.contains(block.position) {
                continue;
            }
            self.put_world(block.position, block.state)?;
            if let Some(value) = block.nbt {
                nbt.push((block.position, value));
            }
        }
        self.out.template_intents.push(LargeTemplateIntent {
            template: template.to_owned(),
            transform,
            block_entities: nbt,
        });
        for marker in geometry.data_markers {
            let p = marker.position;
            if !self.clip.contains(p) {
                continue;
            }
            let data = marker
                .nbt
                .as_ref()
                .and_then(|v| v.get_str("metadata"))
                .ok_or_else(|| fail("missing mansion marker metadata"))?;
            if data.starts_with("Chest") {
                let facing = match data {
                    "ChestWest" => "west",
                    "ChestEast" => "east",
                    "ChestSouth" => "south",
                    "ChestNorth" => "north",
                    other => return Err(fail(format!("unknown mansion chest marker {other}"))),
                };
                // Source rotates marker facing ONLY, not the template mirror.
                let id = state(
                    &self.assets.transforms,
                    "minecraft:chest",
                    &[("facing", facing)],
                )?;
                let id = self
                    .assets
                    .transforms
                    .rotate(id, transform.rotation)
                    .ok_or_else(|| fail("mansion chest marker rotation"))?;
                self.chest(p, "minecraft:chests/woodland_mansion", Some(id), false);
            } else if data == "Mage" {
                self.entity(p, "minecraft:evoker", NativeEntityCount::One, false)?;
            } else if data == "Warrior" {
                self.entity(p, "minecraft:vindicator", NativeEntityCount::One, false)?;
            } else if data == "Group of Allays" {
                self.entity(
                    p,
                    "minecraft:allay",
                    NativeEntityCount::MansionAllayGroup,
                    false,
                )?;
            } else {
                return Err(fail(format!("unknown pinned mansion marker {data}")));
            }
        }
        Ok(())
    }
}
impl LargeStructurePlacementPlan {
    /// Generate one selected piece's exact chunk-clipped data. The owner
    /// uses the supplied real decoration RNG and preimage; between pieces
    /// it must apply the previous ordered events and consume native BE/
    /// entity RNG outcomes before proceeding. No synthesized loot seed.
    pub fn rasterize_piece_chunk(
        &self,
        assets: &WorldgenAssets,
        piece_index: usize,
        target: LargeRasterChunk,
        mut terrain: impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        mut random: impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<ChunkLargeStructureWrites> {
        let LargeRasterChunk {
            chunk_x,
            chunk_z,
            min_y,
            height,
        } = target;
        require(
            height > 0 && height <= 4096,
            "invalid native dimension range",
        )?;
        let x = chunk_x
            .checked_mul(16)
            .ok_or_else(|| fail("chunk x overflow"))?;
        let z = chunk_z
            .checked_mul(16)
            .ok_or_else(|| fail("chunk z overflow"))?;
        let clip = P1Box::half_open(
            [x, min_y, z],
            [add(x, 16)?, add(min_y, height)?, add(z, 16)?],
        )?;
        let piece = self
            .pieces
            .get(piece_index)
            .ok_or_else(|| fail("selected piece index out of bounds"))?;
        if piece.bounds.intersection(clip).is_none() {
            return Ok(ChunkLargeStructureWrites::default());
        }
        let geometry = if let Some(d) = piece.orientation {
            d.coordinate_transform(piece.bounds)
        } else {
            TemplateTransform {
                origin: [0; 3],
                pivot: [0; 3],
                rotation: BlockRotation::None,
                mirror: BlockMirror::None,
            }
        };
        let mut p = Projection {
            assets,
            clip,
            geometry,
            rotation: piece.rotation,
            mirror: piece.mirror,
            staged: BTreeMap::new(),
            out: ChunkLargeStructureWrites::default(),
        };
        match &piece.program {
            PieceProgram::Fortress(kind, flags) => {
                let ops = fortress_geometry(*kind, *flags, &assets.transforms)?;
                p.run(
                    ops,
                    matches!(flags, FortressPieceState::Chest { needed: true }),
                    matches!(flags, FortressPieceState::Spawner { placed: true }),
                    &mut terrain,
                    &mut random,
                )?;
            }
            PieceProgram::PortalRoom { spawner_placed } => {
                p.run(
                    stronghold_portal_geometry(&assets.transforms)?,
                    false,
                    *spawner_placed,
                    &mut terrain,
                    &mut random,
                )?;
            }
            PieceProgram::StrongholdSelected(piece, chest_placed) => {
                p.run(
                    stronghold_selected_geometry(&assets.transforms, *piece)?,
                    !*chest_placed,
                    false,
                    &mut terrain,
                    &mut random,
                )?;
            }
            PieceProgram::MineshaftRoom { kind, entrances } => {
                p.mineshaft_room(piece.bounds, *kind, entrances, &mut terrain)?
            }
            PieceProgram::MineshaftCorridor {
                kind,
                has_rails,
                spider_corridor,
                spawner_placed,
                sections,
            } => {
                p.mineshaft_corridor(
                    piece.bounds,
                    *kind,
                    MineshaftCorridorSpec {
                        has_rails: *has_rails,
                        spider_corridor: *spider_corridor,
                        spawner_placed: *spawner_placed,
                        sections: *sections,
                    },
                    &mut terrain,
                    &mut random,
                )?;
            }
            PieceProgram::MineshaftCrossing { kind, two_floors } => {
                p.mineshaft_crossing(piece.bounds, *kind, *two_floors, &mut terrain)?
            }
            PieceProgram::MineshaftStairs(kind) => {
                p.mineshaft_stairs(piece.bounds, *kind, &mut terrain)?
            }
            PieceProgram::MonumentBuilding => {
                p.monument_building(piece.bounds, &mut terrain, &mut random)?
            }
            PieceProgram::MonumentRoom(kind) => {
                let ops = monument_geometry(&assets.transforms, *kind)?;
                p.run(ops, false, false, &mut terrain, &mut random)?;
            }
            PieceProgram::MonumentFitted(spec) => {
                p.monument_fitted(*spec, &mut terrain, &mut random)?
            }
            PieceProgram::MansionTemplate {
                template,
                transform,
            } => p.mansion(template, *transform)?,
        }
        Ok(p.out)
    }
    /// Concrete ordered chunk projection for selected pieces. after_piece
    /// must reconcile that piece's actual native writes/receipts and RNG
    /// with the read/random owner before the following piece's draws.
    /// This API is not wired to the native runtime by this module.
    pub fn rasterize_chunk(
        &self,
        assets: &WorldgenAssets,
        target: LargeRasterChunk,
        mut terrain: impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        mut random: impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
        mut after_piece: impl FnMut(usize, &mut ChunkLargeStructureWrites) -> AssetResult<()>,
    ) -> AssetResult<ChunkLargeStructureWrites> {
        let mut result = ChunkLargeStructureWrites::default();
        for i in 0..self.pieces.len() {
            let mut writes =
                self.rasterize_piece_chunk(assets, i, target, &mut terrain, &mut random)?;
            after_piece(i, &mut writes)?;
            let b = result.block_writes.len();
            let c = result.chest_intents.len();
            let s = result.spawner_intents.len();
            let e = result.entity_intents.len();
            for event in writes.events {
                result.events.push(match event {
                    LargePlacementEvent::Block(i) => LargePlacementEvent::Block(b + i),
                    LargePlacementEvent::Chest(i) => LargePlacementEvent::Chest(c + i),
                    LargePlacementEvent::Spawner(i) => LargePlacementEvent::Spawner(s + i),
                    LargePlacementEvent::Entity(i) => LargePlacementEvent::Entity(e + i),
                    LargePlacementEvent::FluidTick(pos) => LargePlacementEvent::FluidTick(pos),
                });
            }
            result.block_writes.extend(writes.block_writes);
            result.chest_intents.extend(writes.chest_intents);
            result.spawner_intents.extend(writes.spawner_intents);
            result.entity_intents.extend(writes.entity_intents);
            result.template_intents.extend(writes.template_intents);
            result.postprocess.extend(writes.postprocess);
        }
        Ok(result)
    }
}

// Pin: OceanMonumentCoreRoom, Penthouse and both saved WingRoom mainDesign
// postProcess sequences. Source constant loops expanded; water and fill-
// only conditions use the actual owner/preimage state.
pub(super) fn monument_core(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let dark_prismarine = default_state(t, "minecraft:dark_prismarine")?;
    let gold_block = default_state(t, "minecraft:gold_block")?;
    let prismarine = default_state(t, "minecraft:prismarine")?;
    let prismarine_bricks = default_state(t, "minecraft:prismarine_bricks")?;
    let sea_lantern = default_state(t, "minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::FillOnly([1, 8, 0], [14, 8, 14], prismarine),
        CodeOp::Box(
            [0, 7, 0],
            [0, 7, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 7, 0],
            [15, 7, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 7, 0],
            [15, 7, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 7, 15],
            [14, 7, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 1, 0],
            [0, 1, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 1, 6],
            [0, 1, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 1, 14],
            [0, 1, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 1, 0],
            [15, 1, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 1, 6],
            [15, 1, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 1, 14],
            [15, 1, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 1, 0],
            [1, 1, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 1, 0],
            [9, 1, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 1, 0],
            [14, 1, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 1, 15],
            [14, 1, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box([0, 2, 0], [0, 2, 1], prismarine, prismarine, false),
        CodeOp::Box([0, 2, 6], [0, 2, 9], prismarine, prismarine, false),
        CodeOp::Box([0, 2, 14], [0, 2, 15], prismarine, prismarine, false),
        CodeOp::Box([15, 2, 0], [15, 2, 1], prismarine, prismarine, false),
        CodeOp::Box([15, 2, 6], [15, 2, 9], prismarine, prismarine, false),
        CodeOp::Box([15, 2, 14], [15, 2, 15], prismarine, prismarine, false),
        CodeOp::Box([1, 2, 0], [1, 2, 0], prismarine, prismarine, false),
        CodeOp::Box([6, 2, 0], [9, 2, 0], prismarine, prismarine, false),
        CodeOp::Box([14, 2, 0], [14, 2, 0], prismarine, prismarine, false),
        CodeOp::Box([1, 2, 15], [14, 2, 15], prismarine, prismarine, false),
        CodeOp::Box(
            [0, 3, 0],
            [0, 3, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 3, 6],
            [0, 3, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 3, 14],
            [0, 3, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 3, 0],
            [15, 3, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 3, 6],
            [15, 3, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 3, 14],
            [15, 3, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 3, 0],
            [1, 3, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 3, 0],
            [9, 3, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 3, 0],
            [14, 3, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 3, 15],
            [14, 3, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 4, 0],
            [0, 4, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 4, 6],
            [0, 4, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 4, 14],
            [0, 4, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 4, 0],
            [15, 4, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 4, 6],
            [15, 4, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 4, 14],
            [15, 4, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 4, 0],
            [1, 4, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 4, 0],
            [9, 4, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 4, 0],
            [14, 4, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 4, 15],
            [14, 4, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 5, 0],
            [0, 5, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 5, 6],
            [0, 5, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [0, 5, 14],
            [0, 5, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 5, 0],
            [15, 5, 1],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 5, 6],
            [15, 5, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 5, 14],
            [15, 5, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 5, 0],
            [1, 5, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 5, 0],
            [9, 5, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 5, 0],
            [14, 5, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 5, 15],
            [14, 5, 15],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box([0, 6, 0], [0, 6, 1], prismarine, prismarine, false),
        CodeOp::Box([0, 6, 6], [0, 6, 9], prismarine, prismarine, false),
        CodeOp::Box([0, 6, 14], [0, 6, 15], prismarine, prismarine, false),
        CodeOp::Box([15, 6, 0], [15, 6, 1], prismarine, prismarine, false),
        CodeOp::Box([15, 6, 6], [15, 6, 9], prismarine, prismarine, false),
        CodeOp::Box([15, 6, 14], [15, 6, 15], prismarine, prismarine, false),
        CodeOp::Box([1, 6, 0], [1, 6, 0], prismarine, prismarine, false),
        CodeOp::Box([6, 6, 0], [9, 6, 0], prismarine, prismarine, false),
        CodeOp::Box([14, 6, 0], [14, 6, 0], prismarine, prismarine, false),
        CodeOp::Box([1, 6, 15], [14, 6, 15], prismarine, prismarine, false),
        CodeOp::Box(
            [6, 3, 6],
            [9, 6, 9],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box([7, 4, 7], [8, 5, 8], gold_block, gold_block, false),
        CodeOp::Set([6, 3, 6], sea_lantern),
        CodeOp::Set([6, 3, 9], sea_lantern),
        CodeOp::Set([9, 3, 6], sea_lantern),
        CodeOp::Set([9, 3, 9], sea_lantern),
        CodeOp::Set([6, 6, 6], sea_lantern),
        CodeOp::Set([6, 6, 9], sea_lantern),
        CodeOp::Set([9, 6, 6], sea_lantern),
        CodeOp::Set([9, 6, 9], sea_lantern),
        CodeOp::Box(
            [5, 1, 6],
            [5, 2, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 1, 9],
            [5, 2, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 1, 6],
            [10, 2, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 1, 9],
            [10, 2, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 1, 5],
            [6, 2, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 1, 5],
            [9, 2, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 1, 10],
            [6, 2, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 1, 10],
            [9, 2, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 2, 5],
            [5, 6, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 2, 10],
            [5, 6, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 2, 5],
            [10, 6, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 2, 10],
            [10, 6, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 7, 1],
            [5, 7, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 7, 1],
            [10, 7, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 7, 9],
            [5, 7, 14],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 7, 9],
            [10, 7, 14],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 7, 5],
            [6, 7, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 7, 10],
            [6, 7, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 7, 5],
            [14, 7, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 7, 10],
            [14, 7, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [2, 1, 2],
            [2, 1, 3],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [3, 1, 2],
            [3, 1, 2],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 1, 2],
            [13, 1, 3],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [12, 1, 2],
            [12, 1, 2],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [2, 1, 12],
            [2, 1, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [3, 1, 13],
            [3, 1, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 1, 12],
            [13, 1, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [12, 1, 13],
            [12, 1, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
    ])
}
pub(super) fn monument_penthouse(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let dark_prismarine = default_state(t, "minecraft:dark_prismarine")?;
    let prismarine = default_state(t, "minecraft:prismarine")?;
    let prismarine_bricks = default_state(t, "minecraft:prismarine_bricks")?;
    let sea_lantern = default_state(t, "minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box(
            [2, -1, 2],
            [11, -1, 11],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box([0, -1, 0], [1, -1, 11], prismarine, prismarine, false),
        CodeOp::Box([12, -1, 0], [13, -1, 11], prismarine, prismarine, false),
        CodeOp::Box([2, -1, 0], [11, -1, 1], prismarine, prismarine, false),
        CodeOp::Box([2, -1, 12], [11, -1, 13], prismarine, prismarine, false),
        CodeOp::Box(
            [0, 0, 0],
            [0, 0, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 0, 0],
            [13, 0, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 0, 0],
            [12, 0, 0],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [1, 0, 13],
            [12, 0, 13],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Set([0, 0, 2], sea_lantern),
        CodeOp::Set([13, 0, 2], sea_lantern),
        CodeOp::Set([2, 0, 0], sea_lantern),
        CodeOp::Set([0, 0, 5], sea_lantern),
        CodeOp::Set([13, 0, 5], sea_lantern),
        CodeOp::Set([5, 0, 0], sea_lantern),
        CodeOp::Set([0, 0, 8], sea_lantern),
        CodeOp::Set([13, 0, 8], sea_lantern),
        CodeOp::Set([8, 0, 0], sea_lantern),
        CodeOp::Set([0, 0, 11], sea_lantern),
        CodeOp::Set([13, 0, 11], sea_lantern),
        CodeOp::Set([11, 0, 0], sea_lantern),
        CodeOp::Box(
            [2, 0, 3],
            [4, 0, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 0, 3],
            [11, 0, 9],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [4, 0, 9],
            [9, 0, 11],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Set([5, 0, 8], prismarine_bricks),
        CodeOp::Set([8, 0, 8], prismarine_bricks),
        CodeOp::Set([10, 0, 10], prismarine_bricks),
        CodeOp::Set([3, 0, 10], prismarine_bricks),
        CodeOp::Box(
            [3, 0, 3],
            [3, 0, 7],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [10, 0, 3],
            [10, 0, 7],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [6, 0, 10],
            [7, 0, 10],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [3, 0, 2],
            [3, 2, 2],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [3, 0, 5],
            [3, 2, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [3, 0, 8],
            [3, 2, 8],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 2],
            [10, 2, 2],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 5],
            [10, 2, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 8],
            [10, 2, 8],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [5, 0, 10],
            [5, 2, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [8, 0, 10],
            [8, 2, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, -1, 7],
            [7, -1, 8],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::WaterBox([6, -1, 3], [7, -1, 4]),
        CodeOp::Elder([6, 1, 6]),
    ])
}
pub(super) fn monument_wing_zero(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let dark_prismarine = default_state(t, "minecraft:dark_prismarine")?;
    let prismarine_bricks = default_state(t, "minecraft:prismarine_bricks")?;
    let sea_lantern = default_state(t, "minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box(
            [10, 3, 20],
            [12, 3, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 2, 19],
            [13, 2, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [8, 1, 18],
            [14, 1, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [7, 0, 17],
            [15, 0, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [7, 0, 6],
            [15, 0, 16],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [6, 0, 6],
            [6, 3, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [16, 0, 6],
            [16, 3, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [7, 1, 7],
            [7, 1, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 1, 7],
            [15, 1, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [7, 1, 6],
            [9, 3, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 1, 6],
            [15, 3, 6],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [8, 1, 7],
            [9, 1, 7],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 1, 7],
            [14, 1, 7],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 0, 5],
            [13, 0, 5],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 7],
            [12, 0, 7],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [8, 0, 10],
            [8, 0, 12],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [14, 0, 10],
            [14, 0, 12],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Set([6, 3, 18], sea_lantern),
        CodeOp::Set([16, 3, 18], sea_lantern),
        CodeOp::Set([6, 3, 15], sea_lantern),
        CodeOp::Set([16, 3, 15], sea_lantern),
        CodeOp::Set([6, 3, 12], sea_lantern),
        CodeOp::Set([16, 3, 12], sea_lantern),
        CodeOp::Set([6, 3, 9], sea_lantern),
        CodeOp::Set([16, 3, 9], sea_lantern),
        CodeOp::Set([10, 0, 10], sea_lantern),
        CodeOp::Set([12, 0, 10], sea_lantern),
        CodeOp::Set([10, 0, 12], sea_lantern),
        CodeOp::Set([12, 0, 12], sea_lantern),
        CodeOp::Set([8, 3, 6], sea_lantern),
        CodeOp::Set([14, 3, 6], sea_lantern),
        CodeOp::Set([4, 2, 4], prismarine_bricks),
        CodeOp::Set([4, 1, 4], sea_lantern),
        CodeOp::Set([4, 0, 4], prismarine_bricks),
        CodeOp::Set([18, 2, 4], prismarine_bricks),
        CodeOp::Set([18, 1, 4], sea_lantern),
        CodeOp::Set([18, 0, 4], prismarine_bricks),
        CodeOp::Set([4, 2, 18], prismarine_bricks),
        CodeOp::Set([4, 1, 18], sea_lantern),
        CodeOp::Set([4, 0, 18], prismarine_bricks),
        CodeOp::Set([18, 2, 18], prismarine_bricks),
        CodeOp::Set([18, 1, 18], sea_lantern),
        CodeOp::Set([18, 0, 18], prismarine_bricks),
        CodeOp::Set([9, 7, 20], prismarine_bricks),
        CodeOp::Set([13, 7, 20], prismarine_bricks),
        CodeOp::Box(
            [6, 0, 21],
            [7, 4, 21],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [15, 0, 21],
            [16, 4, 21],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Elder([11, 2, 16]),
    ])
}
pub(super) fn monument_wing_one(t: &BlockStateTransforms) -> AssetResult<Vec<CodeOp>> {
    let dark_prismarine = default_state(t, "minecraft:dark_prismarine")?;
    let prismarine_bricks = default_state(t, "minecraft:prismarine_bricks")?;
    let sea_lantern = default_state(t, "minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box(
            [9, 3, 18],
            [13, 3, 20],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [9, 0, 18],
            [9, 2, 18],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [13, 0, 18],
            [13, 2, 18],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Set([9, 6, 20], prismarine_bricks),
        CodeOp::Set([9, 5, 20], sea_lantern),
        CodeOp::Set([9, 4, 20], prismarine_bricks),
        CodeOp::Set([13, 6, 20], prismarine_bricks),
        CodeOp::Set([13, 5, 20], sea_lantern),
        CodeOp::Set([13, 4, 20], prismarine_bricks),
        CodeOp::Box(
            [7, 3, 7],
            [15, 3, 14],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 10],
            [10, 6, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [10, 0, 12],
            [10, 6, 12],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Set([10, 0, 10], sea_lantern),
        CodeOp::Set([10, 0, 12], sea_lantern),
        CodeOp::Set([10, 4, 10], sea_lantern),
        CodeOp::Set([10, 4, 12], sea_lantern),
        CodeOp::Box(
            [12, 0, 10],
            [12, 6, 10],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [12, 0, 12],
            [12, 6, 12],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Set([12, 0, 10], sea_lantern),
        CodeOp::Set([12, 0, 12], sea_lantern),
        CodeOp::Set([12, 4, 10], sea_lantern),
        CodeOp::Set([12, 4, 12], sea_lantern),
        CodeOp::Box(
            [8, 0, 7],
            [8, 2, 7],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [8, 0, 14],
            [8, 2, 14],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 0, 7],
            [14, 2, 7],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [14, 0, 14],
            [14, 2, 14],
            prismarine_bricks,
            prismarine_bricks,
            false,
        ),
        CodeOp::Box(
            [8, 3, 8],
            [8, 3, 13],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Box(
            [14, 3, 8],
            [14, 3, 13],
            dark_prismarine,
            dark_prismarine,
            false,
        ),
        CodeOp::Elder([11, 5, 13]),
    ])
}

pub(super) fn monument_geometry(
    t: &BlockStateTransforms,
    kind: MonumentRoom,
) -> AssetResult<Vec<CodeOp>> {
    match kind {
        MonumentRoom::Core => monument_core(t),
        MonumentRoom::Penthouse => monument_penthouse(t),
        MonumentRoom::Wing { main_design: false } => monument_wing_zero(t),
        MonumentRoom::Wing { main_design: true } => monument_wing_one(t),
    }
}
impl Projection<'_> {
    /// MineShaftPiece.isInInvalidLocation: selected piece expanded one
    /// block, restricted to current clip, actual blocking biome at center
    /// and actual liquid predicate on all six shell faces.
    fn mineshaft_invalid(
        &self,
        bounds: P1Box,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<bool> {
        let lo = offset(P1Box::min(&bounds), [-1; 3])?;
        let hi = offset(bounds.max_inclusive(), [1; 3])?;
        let Some(area) = P1Box::from_inclusive(lo, hi)?.intersection(self.clip) else {
            return Ok(true);
        };
        let [x0, y0, z0] = P1Box::min(&area);
        let [x1, y1, z1] = area.max_inclusive();
        let mid = [
            ((i64::from(x0) + i64::from(x1)) / 2) as i32,
            ((i64::from(y0) + i64::from(y1)) / 2) as i32,
            ((i64::from(z0) + i64::from(z1)) / 2) as i32,
        ];
        let actual = terrain(mid)?
            .biome
            .ok_or_else(|| fail("native mineshaft shell biome unavailable"))?;
        require(
            self.assets.biomes.contains_key(&actual),
            "native mineshaft biome not registered",
        )?;
        let tag = self
            .assets
            .biome_tags
            .get("minecraft:mineshaft_blocking")
            .ok_or_else(|| fail("missing pinned mineshaft_blocking biome tag"))?;
        if tag.contains(&actual) {
            return Ok(true);
        }
        for x in x0..=x1 {
            for z in z0..=z1 {
                if terrain([x, y0, z])?.liquid || terrain([x, y1, z])?.liquid {
                    return Ok(true);
                }
            }
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                if terrain([x, y, z0])?.liquid || terrain([x, y, z1])?.liquid {
                    return Ok(true);
                }
            }
        }
        for z in z0..=z1 {
            for y in y0..=y1 {
                if terrain([x0, y, z])?.liquid || terrain([x1, y, z])?.liquid {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn mineshaft_stairs(
        &mut self,
        bounds: P1Box,
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        if self.mineshaft_invalid(bounds, terrain)? {
            return Ok(());
        }
        let t = &self.assets.transforms;
        let cave = default_state(t, "minecraft:cave_air")?;
        let mut ops = vec![([0, 5, 0], [2, 7, 1]), ([0, 0, 7], [2, 2, 8])];
        for i in 0..5 {
            ops.push(([0, 5 - i - i32::from(i < 4), 2 + i], [2, 7 - i, 2 + i]));
        }
        for (a, b) in ops {
            self.mineshaft_box(a, b, cave, cave, kind, terrain)?;
        }
        Ok(())
    }
    fn mineshaft_can_replace(
        &self,
        world_pos: [i32; 3],
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<bool> {
        if !self.clip.contains(world_pos) {
            return Ok(true);
        }
        let old = self.read(world_pos, terrain)?.state_id;
        let name = state_name(&self.assets.transforms, old)?;
        Ok(name != "minecraft:iron_chain" && !kind.support_blocks().contains(&name))
    }
    fn mineshaft_put(
        &mut self,
        local: [i32; 3],
        state_id: u32,
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        let p = self.absolute(local)?;
        if !self.clip.contains(p) || !self.mineshaft_can_replace(p, kind, terrain)? {
            return Ok(());
        }
        self.put_world(p, self.state(state_id)?)
    }
    fn mineshaft_box(
        &mut self,
        a: [i32; 3],
        b: [i32; 3],
        outer: u32,
        inner: u32,
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        let outer = self.state(outer)?;
        let inner = self.state(inner)?;
        for y in a[1]..=b[1] {
            for x in a[0]..=b[0] {
                for z in a[2]..=b[2] {
                    let p = self.absolute([x, y, z])?;
                    if !self.clip.contains(p) || !self.mineshaft_can_replace(p, kind, terrain)? {
                        continue;
                    }
                    let edge =
                        x == a[0] || x == b[0] || y == a[1] || y == b[1] || z == a[2] || z == b[2];
                    self.put_world(p, if edge { outer } else { inner })?;
                }
            }
        }
        Ok(())
    }
    fn mineshaft_maybe_box(
        &mut self,
        fill: MineshaftBoxFill,
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let MineshaftBoxFill {
            chance,
            a,
            b,
            outer,
            inner,
            inside_only,
        } = fill;
        let outer = self.state(outer)?;
        let inner = self.state(inner)?;
        for y in a[1]..=b[1] {
            for x in a[0]..=b[0] {
                for z in a[2]..=b[2] {
                    if next_float(random)? > chance {
                        continue;
                    }
                    if inside_only && !self.is_interior([x, y, z], terrain)? {
                        continue;
                    }
                    let p = self.absolute([x, y, z])?;
                    if !self.clip.contains(p) || !self.mineshaft_can_replace(p, kind, terrain)? {
                        continue;
                    }
                    let edge =
                        x == a[0] || x == b[0] || y == a[1] || y == b[1] || z == a[2] || z == b[2];
                    self.put_world(p, if edge { outer } else { inner })?;
                }
            }
        }
        Ok(())
    }
    fn mineshaft_get_block(
        &self,
        local: [i32; 3],
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<u32> {
        let p = self.absolute(local)?;
        if !self.clip.contains(p) {
            return default_state(&self.assets.transforms, "minecraft:air");
        }
        Ok(self.read(p, terrain)?.state_id)
    }
    fn mineshaft_set_planks(
        &mut self,
        local: [i32; 3],
        planks: u32,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        if !self.is_interior(local, terrain)? {
            return Ok(());
        }
        let p = self.absolute(local)?;
        if !self.clip.contains(p) {
            return Ok(());
        }
        let old = self.read(p, terrain)?.state_id;
        if !state_is_face_sturdy(old, SturdyFace263::Up, SturdySupport263::Full) {
            self.put_world(p, planks)?;
        }
        Ok(())
    }
    fn mineshaft_room(
        &mut self,
        bounds: P1Box,
        kind: MineshaftType,
        entrances: &[P1Box],
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        if self.mineshaft_invalid(bounds, terrain)? {
            return Ok(());
        }
        let cave = default_state(&self.assets.transforms, "minecraft:cave_air")?;
        let lo = P1Box::min(&bounds);
        let hi = bounds.max_inclusive();
        self.mineshaft_box(
            [lo[0], add(lo[1], 1)?, lo[2]],
            [hi[0], add(lo[1], 3)?.min(hi[1]), hi[2]],
            cave,
            cave,
            kind,
            terrain,
        )?;
        for e in entrances {
            let elo = P1Box::min(e);
            let ehi = e.max_inclusive();
            self.mineshaft_box(
                [elo[0], add(ehi[1], -2)?, elo[2]],
                [ehi[0], ehi[1], ehi[2]],
                cave,
                cave,
                kind,
                terrain,
            )?;
        }
        // StructurePiece.generateUpperHalfSphere exact f32 ellipse check.
        let y0 = add(lo[1], 4)?;
        if y0 <= hi[1] {
            let sx = (hi[0] - lo[0] + 1) as f32;
            let sy = (hi[1] - y0 + 1) as f32;
            let sz = (hi[2] - lo[2] + 1) as f32;
            let cx = lo[0] as f32 + sx / 2.0;
            let cz = lo[2] as f32 + sz / 2.0;
            for y in y0..=hi[1] {
                let dy = (y - y0) as f32 / sy;
                for x in lo[0]..=hi[0] {
                    let dx = (x as f32 - cx) / (sx * 0.5);
                    for z in lo[2]..=hi[2] {
                        let dz = (z as f32 - cz) / (sz * 0.5);
                        if dx * dx + dy * dy + dz * dz <= 1.05 {
                            self.mineshaft_put([x, y, z], cave, kind, terrain)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn mineshaft_has_sturdy_neighbours(
        &self,
        local: [i32; 3],
        required: usize,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<bool> {
        let base = self.absolute(local)?;
        let mut count = 0usize;
        let dirs = [
            ([0, -1, 0], SturdyFace263::Up),
            ([0, 1, 0], SturdyFace263::Down),
            ([0, 0, -1], SturdyFace263::South),
            ([0, 0, 1], SturdyFace263::North),
            ([-1, 0, 0], SturdyFace263::East),
            ([1, 0, 0], SturdyFace263::West),
        ];
        for (delta, opp_face) in dirs {
            let n = offset(base, delta)?;
            if self.clip.contains(n)
                && state_is_face_sturdy(
                    self.read(n, terrain)?.state_id,
                    opp_face,
                    SturdySupport263::Full,
                )
            {
                count += 1;
                if count >= required {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn mineshaft_fill_pillar_or_chain(
        &mut self,
        wood: u32,
        fence: u32,
        local: [i32; 3],
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        let pos = self.absolute(local)?;
        if !self.clip.contains(pos) {
            return Ok(());
        }
        let base_y = pos[1];
        let min_y = P1Box::min(&self.clip)[1];
        let max_y = self.clip.max_exclusive()[1] - 1;
        let chain = default_state(&self.assets.transforms, "minecraft:iron_chain")?;
        let mut dist = 1i32;
        let mut go_down = true;
        let mut go_up = true;
        while go_down || go_up {
            if go_down {
                let y = base_y - dist;
                let cur = self.read([pos[0], y, pos[2]], terrain)?;
                let name = state_name(&self.assets.transforms, cur.state_id)?;
                let replaceable =
                    is_replaceable_by_structures(name, cur.liquid) && name != "minecraft:lava";
                if !replaceable
                    && state_is_face_sturdy(cur.state_id, SturdyFace263::Up, SturdySupport263::Full)
                {
                    for fy in (y + 1)..base_y {
                        self.put_world([pos[0], fy, pos[2]], wood)?;
                    }
                    return Ok(());
                }
                go_down = dist <= 20 && replaceable && y > min_y + 1;
            }
            if go_up {
                let y = base_y + dist;
                let cur = self.read([pos[0], y, pos[2]], terrain)?;
                let name = state_name(&self.assets.transforms, cur.state_id)?;
                let replaceable = is_replaceable_by_structures(name, cur.liquid);
                if !replaceable
                    && state_is_face_sturdy(
                        cur.state_id,
                        SturdyFace263::Down,
                        SturdySupport263::Center,
                    )
                    && !is_falling_block(name)
                {
                    self.put_world([pos[0], base_y + 1, pos[2]], fence)?;
                    for fy in (base_y + 2)..y {
                        self.put_world([pos[0], fy, pos[2]], chain)?;
                    }
                    return Ok(());
                }
                go_up = dist <= 50 && replaceable && y < max_y;
            }
            dist += 1;
        }
        Ok(())
    }
    fn mineshaft_double_support(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        let [wood_name, planks_name, fence_name] = kind.support_blocks();
        let wood = default_state(&self.assets.transforms, wood_name)?;
        let fence = default_state(&self.assets.transforms, fence_name)?;
        for sx in [x, x + 2] {
            let cur = self.mineshaft_get_block([sx, y, z], terrain)?;
            if state_name(&self.assets.transforms, cur)? == planks_name {
                self.mineshaft_fill_pillar_or_chain(wood, fence, [sx, y, z], terrain)?;
            }
        }
        Ok(())
    }
    fn mineshaft_create_chest(
        &mut self,
        local: [i32; 3],
        kind: MineshaftType,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let p = self.absolute(local)?;
        if !self.clip.contains(p) {
            return Ok(());
        }
        let here = self.read(p, terrain)?.state_id;
        let below = self.read([p[0], add(p[1], -1)?, p[2]], terrain)?.state_id;
        if block_meta(here).is_air() && !block_meta(below).is_air() {
            let shape = if next_boolean(random)? {
                "north_south"
            } else {
                "east_west"
            };
            let rail = state(
                &self.assets.transforms,
                "minecraft:rail",
                &[("shape", shape)],
            )?;
            self.mineshaft_put(local, rail, kind, terrain)?;
            self.chest(p, "minecraft:chests/abandoned_mineshaft", None, false);
            require(
                entity_type::by_name("minecraft:chest_minecart").is_some(),
                "unregistered chest_minecart entity",
            )?;
            let i = self.out.entity_intents.len();
            self.out.entity_intents.push(LargeEntityIntent {
                pos: p,
                entity_id: "minecraft:chest_minecart",
                persistent: false,
                clear_marker_after_native_creation: false,
                count: NativeEntityCount::One,
                heal_to_max: false,
            });
            self.out.events.push(LargePlacementEvent::Entity(i));
        }
        Ok(())
    }
    fn mineshaft_corridor(
        &mut self,
        bounds: P1Box,
        kind: MineshaftType,
        spec: MineshaftCorridorSpec,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let MineshaftCorridorSpec {
            has_rails,
            spider_corridor,
            spawner_placed,
            sections,
        } = spec;
        if self.mineshaft_invalid(bounds, terrain)? {
            return Ok(());
        }
        let t = &self.assets.transforms;
        let [_wood_name, planks_name, fence_name] = kind.support_blocks();
        let cave = default_state(t, "minecraft:cave_air")?;
        let planks = default_state(t, planks_name)?;
        let cobweb = default_state(t, "minecraft:cobweb")?;
        let fence_west = state(t, fence_name, &[("west", "true")])?;
        let fence_east = state(t, fence_name, &[("east", "true")])?;
        let torch_south = state(t, "minecraft:wall_torch", &[("facing", "south")])?;
        let torch_north = state(t, "minecraft:wall_torch", &[("facing", "north")])?;
        let spawner_state = default_state(t, "minecraft:spawner")?;
        let max_z = i32::from(sections) * 5 - 1;
        self.mineshaft_box([0, 0, 0], [2, 1, max_z], cave, cave, kind, terrain)?;
        self.mineshaft_maybe_box(
            MineshaftBoxFill {
                chance: 0.8,
                a: [0, 2, 0],
                b: [2, 2, max_z],
                outer: cave,
                inner: cave,
                inside_only: false,
            },
            kind,
            terrain,
            random,
        )?;
        if spider_corridor {
            self.mineshaft_maybe_box(
                MineshaftBoxFill {
                    chance: 0.6,
                    a: [0, 0, 0],
                    b: [2, 1, max_z],
                    outer: cobweb,
                    inner: cave,
                    inside_only: true,
                },
                kind,
                terrain,
                random,
            )?;
        }
        let mut placed_spider = spawner_placed;
        for section in 0..i32::from(sections) {
            let z = 2 + section * 5;
            // placeSupport(0, 0, z, 2, 2, random)
            let mut supported = true;
            for sx in 0..=2 {
                if block_meta(self.mineshaft_get_block([sx, 3, z], terrain)?).is_air() {
                    supported = false;
                    break;
                }
            }
            if supported {
                self.mineshaft_box([0, 0, z], [0, 1, z], fence_west, cave, kind, terrain)?;
                self.mineshaft_box([2, 0, z], [2, 1, z], fence_east, cave, kind, terrain)?;
                if next_bounded(random, 4)? == 0 {
                    self.mineshaft_box([0, 2, z], [0, 2, z], planks, cave, kind, terrain)?;
                    self.mineshaft_box([2, 2, z], [2, 2, z], planks, cave, kind, terrain)?;
                } else {
                    self.mineshaft_box([0, 2, z], [2, 2, z], planks, cave, kind, terrain)?;
                    if next_float(random)? < 0.05 {
                        self.mineshaft_put([1, 2, z - 1], torch_south, kind, terrain)?;
                    }
                    if next_float(random)? < 0.05 {
                        self.mineshaft_put([1, 2, z + 1], torch_north, kind, terrain)?;
                    }
                }
            }
            for (pos, chance) in [
                ([0, 2, z - 1], 0.1f32),
                ([2, 2, z - 1], 0.1),
                ([0, 2, z + 1], 0.1),
                ([2, 2, z + 1], 0.1),
                ([0, 2, z - 2], 0.05),
                ([2, 2, z - 2], 0.05),
                ([0, 2, z + 2], 0.05),
                ([2, 2, z + 2], 0.05),
            ] {
                if self.is_interior(pos, terrain)?
                    && next_float(random)? < chance
                    && self.mineshaft_has_sturdy_neighbours(pos, 2, terrain)?
                {
                    self.mineshaft_put(pos, cobweb, kind, terrain)?;
                }
            }
            if next_bounded(random, 100)? == 0 {
                self.mineshaft_create_chest([2, 0, z - 1], kind, terrain, random)?;
            }
            if next_bounded(random, 100)? == 0 {
                self.mineshaft_create_chest([0, 0, z + 1], kind, terrain, random)?;
            }
            if spider_corridor && !placed_spider {
                let zs = z - 1 + next_bounded(random, 3)? as i32;
                let sp = self.absolute([1, 0, zs])?;
                if self.clip.contains(sp) && self.is_interior([1, 0, zs], terrain)? {
                    placed_spider = true;
                    self.put_world(sp, spawner_state)?;
                    self.spawner(sp, "minecraft:cave_spider")?;
                }
            }
        }
        for x in 0..=2 {
            for z in 0..=max_z {
                self.mineshaft_set_planks([x, -1, z], planks, terrain)?;
            }
        }
        self.mineshaft_double_support(0, -1, 2, kind, terrain)?;
        if sections > 1 {
            self.mineshaft_double_support(0, -1, max_z - 2, kind, terrain)?;
        }
        if has_rails {
            let rail = state(t, "minecraft:rail", &[("shape", "north_south")])?;
            for z in 0..=max_z {
                let below = self.mineshaft_get_block([1, -1, z], terrain)?;
                if !block_meta(below).is_air() && state_is_solid_render(below) {
                    let chance = if self.is_interior([1, 0, z], terrain)? {
                        0.7f32
                    } else {
                        0.9f32
                    };
                    if next_float(random)? < chance {
                        self.mineshaft_put([1, 0, z], rail, kind, terrain)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn mineshaft_crossing(
        &mut self,
        bounds: P1Box,
        kind: MineshaftType,
        two_floors: bool,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
    ) -> AssetResult<()> {
        if self.mineshaft_invalid(bounds, terrain)? {
            return Ok(());
        }
        let [_wood_name, planks_name, _fence_name] = kind.support_blocks();
        let cave = default_state(&self.assets.transforms, "minecraft:cave_air")?;
        let planks = default_state(&self.assets.transforms, planks_name)?;
        let lo = P1Box::min(&bounds);
        let hi = bounds.max_inclusive();
        if two_floors {
            self.mineshaft_box(
                [lo[0] + 1, lo[1], lo[2]],
                [hi[0] - 1, lo[1] + 2, hi[2]],
                cave,
                cave,
                kind,
                terrain,
            )?;
            self.mineshaft_box(
                [lo[0], lo[1], lo[2] + 1],
                [hi[0], lo[1] + 2, hi[2] - 1],
                cave,
                cave,
                kind,
                terrain,
            )?;
            self.mineshaft_box(
                [lo[0] + 1, hi[1] - 2, lo[2]],
                [hi[0] - 1, hi[1], hi[2]],
                cave,
                cave,
                kind,
                terrain,
            )?;
            self.mineshaft_box(
                [lo[0], hi[1] - 2, lo[2] + 1],
                [hi[0], hi[1], hi[2] - 1],
                cave,
                cave,
                kind,
                terrain,
            )?;
            self.mineshaft_box(
                [lo[0] + 1, lo[1] + 3, lo[2] + 1],
                [hi[0] - 1, lo[1] + 3, hi[2] - 1],
                cave,
                cave,
                kind,
                terrain,
            )?;
        } else {
            self.mineshaft_box(
                [lo[0] + 1, lo[1], lo[2]],
                [hi[0] - 1, hi[1], hi[2]],
                cave,
                cave,
                kind,
                terrain,
            )?;
            self.mineshaft_box(
                [lo[0], lo[1], lo[2] + 1],
                [hi[0], hi[1], hi[2] - 1],
                cave,
                cave,
                kind,
                terrain,
            )?;
        }
        for (px, pz) in [
            (lo[0] + 1, lo[2] + 1),
            (lo[0] + 1, hi[2] - 1),
            (hi[0] - 1, lo[2] + 1),
            (hi[0] - 1, hi[2] - 1),
        ] {
            if !block_meta(self.mineshaft_get_block([px, add(hi[1], 1)?, pz], terrain)?).is_air() {
                self.mineshaft_box(
                    [px, lo[1], pz],
                    [px, hi[1], pz],
                    planks,
                    cave,
                    kind,
                    terrain,
                )?;
            }
        }
        let floor_y = add(lo[1], -1)?;
        for x in lo[0]..=hi[0] {
            for z in lo[2]..=hi[2] {
                self.mineshaft_set_planks([x, floor_y, z], planks, terrain)?;
            }
        }
        Ok(())
    }
    fn monument_chunk_intersects(&self, x0: i32, z0: i32, x1: i32, z1: i32) -> AssetResult<bool> {
        let a = self.absolute([x0, 0, z0])?;
        let b = self.absolute([x1, 0, z1])?;
        let min_x = a[0].min(b[0]);
        let max_x = a[0].max(b[0]);
        let min_z = a[2].min(b[2]);
        let max_z = a[2].max(b[2]);
        let clo = P1Box::min(&self.clip);
        let chi = self.clip.max_inclusive();
        Ok(clo[0] <= max_x && chi[0] >= min_x && clo[2] <= max_z && chi[2] >= min_z)
    }
    fn monument_building(
        &mut self,
        bounds: P1Box,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let t = &self.assets.transforms;
        let gray = default_state(t, "minecraft:prismarine")?;
        let light = default_state(t, "minecraft:prismarine_bricks")?;
        let black = default_state(t, "minecraft:dark_prismarine")?;
        let lamp = default_state(t, "minecraft:sea_lantern")?;
        let sea = self
            .assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| fail("missing monument sea level settings"))?
            .sea_level;
        let top_y = sea.max(64) - P1Box::min(&bounds)[1];
        let mut ops = vec![CodeOp::WaterBox([0, 0, 0], [58, top_y, 58])];
        // generateWing(false, 0) & generateWing(true, 33)
        for (mirrored, xoff) in [(false, 0i32), (true, 33i32)] {
            if self.monument_chunk_intersects(xoff, 0, xoff + 23, 20)? {
                ops.push(CodeOp::Box(
                    [xoff, 0, 0],
                    [xoff + 24, 0, 20],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::WaterBox([xoff, 1, 0], [xoff + 24, 10, 20]));
                for i in 0..4 {
                    ops.push(CodeOp::Box(
                        [xoff + i, i + 1, i],
                        [xoff + i, i + 1, 20],
                        light,
                        light,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [xoff + i + 7, i + 5, i + 7],
                        [xoff + i + 7, i + 5, 20],
                        light,
                        light,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [xoff + 17 - i, i + 5, i + 7],
                        [xoff + 17 - i, i + 5, 20],
                        light,
                        light,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [xoff + 24 - i, i + 1, i],
                        [xoff + 24 - i, i + 1, 20],
                        light,
                        light,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [xoff + i + 1, i + 1, i],
                        [xoff + 23 - i, i + 1, i],
                        light,
                        light,
                        false,
                    ));
                    ops.push(CodeOp::Box(
                        [xoff + i + 8, i + 5, i + 7],
                        [xoff + 16 - i, i + 5, i + 7],
                        light,
                        light,
                        false,
                    ));
                }
                ops.push(CodeOp::Box(
                    [xoff + 4, 4, 4],
                    [xoff + 6, 4, 20],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [xoff + 7, 4, 4],
                    [xoff + 17, 4, 6],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [xoff + 18, 4, 4],
                    [xoff + 20, 4, 20],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [xoff + 11, 8, 11],
                    [xoff + 13, 8, 20],
                    gray,
                    gray,
                    false,
                ));
                for z in [12, 15, 18] {
                    ops.push(CodeOp::Set([xoff + 12, 9, z], light));
                }
                let x_a = xoff + if mirrored { 19 } else { 5 };
                let x_b = xoff + if mirrored { 5 } else { 19 };
                let mut z = 20;
                while z >= 5 {
                    ops.push(CodeOp::Set([x_a, 5, z], light));
                    z -= 3;
                }
                let mut z = 19;
                while z >= 7 {
                    ops.push(CodeOp::Set([x_b, 5, z], light));
                    z -= 3;
                }
                for i in 0..4 {
                    let dx = if mirrored {
                        xoff + 24 - (17 - i * 3)
                    } else {
                        xoff + 17 - i * 3
                    };
                    ops.push(CodeOp::Set([dx, 5, 5], light));
                }
                ops.push(CodeOp::Set([x_b, 5, 5], light));
                ops.push(CodeOp::Box(
                    [xoff + 11, 1, 12],
                    [xoff + 13, 7, 12],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [xoff + 12, 1, 11],
                    [xoff + 12, 7, 13],
                    gray,
                    gray,
                    false,
                ));
            }
        }
        // generateEntranceArchs
        if self.monument_chunk_intersects(22, 5, 35, 17)? {
            ops.push(CodeOp::WaterBox([25, 0, 0], [32, 8, 20]));
            for i in 0..4 {
                let z = 5 + i * 4;
                ops.push(CodeOp::Box([24, 2, z], [24, 4, z], light, light, false));
                ops.push(CodeOp::Box([22, 4, z], [23, 4, z], light, light, false));
                ops.push(CodeOp::Set([25, 5, z], light));
                ops.push(CodeOp::Set([26, 6, z], light));
                ops.push(CodeOp::Set([26, 5, z], lamp));
                ops.push(CodeOp::Box([33, 2, z], [33, 4, z], light, light, false));
                ops.push(CodeOp::Box([34, 4, z], [35, 4, z], light, light, false));
                ops.push(CodeOp::Set([32, 5, z], light));
                ops.push(CodeOp::Set([31, 6, z], light));
                ops.push(CodeOp::Set([31, 5, z], lamp));
                ops.push(CodeOp::Box([27, 6, z], [30, 6, z], gray, gray, false));
            }
        }
        // generateEntranceWall
        if self.monument_chunk_intersects(15, 20, 42, 21)? {
            ops.push(CodeOp::Box([15, 0, 21], [42, 0, 21], gray, gray, false));
            ops.push(CodeOp::WaterBox([26, 1, 21], [31, 3, 21]));
            for (a, b) in [
                ([21, 12, 21], [36, 12, 21]),
                ([17, 11, 21], [40, 11, 21]),
                ([16, 10, 21], [41, 10, 21]),
                ([15, 7, 21], [42, 9, 21]),
                ([16, 6, 21], [41, 6, 21]),
                ([17, 5, 21], [40, 5, 21]),
                ([21, 4, 21], [36, 4, 21]),
                ([22, 3, 21], [26, 3, 21]),
                ([31, 3, 21], [35, 3, 21]),
                ([23, 2, 21], [25, 2, 21]),
                ([32, 2, 21], [34, 2, 21]),
            ] {
                ops.push(CodeOp::Box(a, b, gray, gray, false));
            }
            ops.push(CodeOp::Box([28, 4, 20], [29, 4, 21], light, light, false));
            for p in [
                [27, 3, 21],
                [30, 3, 21],
                [26, 2, 21],
                [31, 2, 21],
                [25, 1, 21],
                [32, 1, 21],
            ] {
                ops.push(CodeOp::Set(p, light));
            }
            for i in 0..7 {
                ops.push(CodeOp::Set([28 - i, 6 + i, 21], black));
                ops.push(CodeOp::Set([29 + i, 6 + i, 21], black));
            }
            for i in 0..4 {
                ops.push(CodeOp::Set([28 - i, 9 + i, 21], black));
                ops.push(CodeOp::Set([29 + i, 9 + i, 21], black));
            }
            ops.push(CodeOp::Set([28, 12, 21], black));
            ops.push(CodeOp::Set([29, 12, 21], black));
            for i in 0..3 {
                ops.push(CodeOp::Set([22 - i * 2, 8, 21], black));
                ops.push(CodeOp::Set([22 - i * 2, 9, 21], black));
                ops.push(CodeOp::Set([35 + i * 2, 8, 21], black));
                ops.push(CodeOp::Set([35 + i * 2, 9, 21], black));
            }
            for (a, b) in [
                ([15, 13, 21], [42, 15, 21]),
                ([15, 1, 21], [15, 6, 21]),
                ([16, 1, 21], [16, 5, 21]),
                ([17, 1, 21], [20, 4, 21]),
                ([21, 1, 21], [21, 3, 21]),
                ([22, 1, 21], [22, 2, 21]),
                ([23, 1, 21], [24, 1, 21]),
                ([42, 1, 21], [42, 6, 21]),
                ([41, 1, 21], [41, 5, 21]),
                ([37, 1, 21], [40, 4, 21]),
                ([36, 1, 21], [36, 3, 21]),
                ([33, 1, 21], [34, 1, 21]),
                ([35, 1, 21], [35, 2, 21]),
            ] {
                ops.push(CodeOp::WaterBox(a, b));
            }
        }
        // generateRoofPiece
        if self.monument_chunk_intersects(21, 21, 36, 36)? {
            ops.push(CodeOp::Box([21, 0, 22], [36, 0, 36], gray, gray, false));
            ops.push(CodeOp::WaterBox([21, 1, 22], [36, 23, 36]));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [21 + i, 13 + i, 21 + i],
                    [36 - i, 13 + i, 21 + i],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [21 + i, 13 + i, 36 - i],
                    [36 - i, 13 + i, 36 - i],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [21 + i, 13 + i, 22 + i],
                    [21 + i, 13 + i, 35 - i],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [36 - i, 13 + i, 22 + i],
                    [36 - i, 13 + i, 35 - i],
                    light,
                    light,
                    false,
                ));
            }
            ops.push(CodeOp::Box([25, 16, 25], [32, 16, 32], gray, gray, false));
            for (x, z) in [(25, 25), (32, 25), (25, 32), (32, 32)] {
                ops.push(CodeOp::Box([x, 17, z], [x, 19, z], light, light, false));
            }
            for (a, b, c) in [
                ([26, 20, 26], [27, 21, 27], [27, 20, 27]),
                ([26, 20, 31], [27, 21, 30], [27, 20, 30]),
                ([31, 20, 31], [30, 21, 30], [30, 20, 30]),
                ([31, 20, 26], [30, 21, 27], [30, 20, 27]),
            ] {
                ops.push(CodeOp::Set(a, light));
                ops.push(CodeOp::Set(b, light));
                ops.push(CodeOp::Set(c, lamp));
            }
            ops.push(CodeOp::Box([28, 21, 27], [29, 21, 27], gray, gray, false));
            ops.push(CodeOp::Box([27, 21, 28], [27, 21, 29], gray, gray, false));
            ops.push(CodeOp::Box([28, 21, 30], [29, 21, 30], gray, gray, false));
            ops.push(CodeOp::Box([30, 21, 28], [30, 21, 29], gray, gray, false));
        }
        // generateLowerWall
        if self.monument_chunk_intersects(0, 21, 6, 58)? {
            ops.push(CodeOp::Box([0, 0, 21], [6, 0, 57], gray, gray, false));
            ops.push(CodeOp::WaterBox([0, 1, 21], [6, 7, 57]));
            ops.push(CodeOp::Box([4, 4, 21], [6, 4, 53], gray, gray, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [i, i + 1, 21],
                    [i, i + 1, 57 - i],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 23;
            while z < 53 {
                ops.push(CodeOp::Set([5, 5, z], light));
                z += 3;
            }
            ops.push(CodeOp::Set([5, 5, 52], light));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [i, i + 1, 21],
                    [i, i + 1, 57 - i],
                    light,
                    light,
                    false,
                ));
            }
            ops.push(CodeOp::Box([4, 1, 52], [6, 3, 52], gray, gray, false));
            ops.push(CodeOp::Box([5, 1, 51], [5, 3, 53], gray, gray, false));
        }
        if self.monument_chunk_intersects(51, 21, 58, 58)? {
            ops.push(CodeOp::Box([51, 0, 21], [57, 0, 57], gray, gray, false));
            ops.push(CodeOp::WaterBox([51, 1, 21], [57, 7, 57]));
            ops.push(CodeOp::Box([51, 4, 21], [53, 4, 53], gray, gray, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [57 - i, i + 1, 21],
                    [57 - i, i + 1, 57 - i],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 23;
            while z < 53 {
                ops.push(CodeOp::Set([52, 5, z], light));
                z += 3;
            }
            ops.push(CodeOp::Set([52, 5, 52], light));
            ops.push(CodeOp::Box([51, 1, 52], [53, 3, 52], gray, gray, false));
            ops.push(CodeOp::Box([52, 1, 51], [52, 3, 53], gray, gray, false));
        }
        if self.monument_chunk_intersects(0, 51, 57, 57)? {
            ops.push(CodeOp::Box([7, 0, 51], [50, 0, 57], gray, gray, false));
            ops.push(CodeOp::WaterBox([7, 1, 51], [50, 10, 57]));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [i + 1, i + 1, 57 - i],
                    [56 - i, i + 1, 57 - i],
                    light,
                    light,
                    false,
                ));
            }
        }
        // generateMiddleWall
        if self.monument_chunk_intersects(7, 21, 13, 50)? {
            ops.push(CodeOp::Box([7, 0, 21], [13, 0, 50], gray, gray, false));
            ops.push(CodeOp::WaterBox([7, 1, 21], [13, 10, 50]));
            ops.push(CodeOp::Box([11, 8, 21], [13, 8, 53], gray, gray, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [i + 7, i + 5, 21],
                    [i + 7, i + 5, 54],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 21;
            while z <= 45 {
                ops.push(CodeOp::Set([12, 9, z], light));
                z += 3;
            }
        }
        if self.monument_chunk_intersects(44, 21, 50, 54)? {
            ops.push(CodeOp::Box([44, 0, 21], [50, 0, 50], gray, gray, false));
            ops.push(CodeOp::WaterBox([44, 1, 21], [50, 10, 50]));
            ops.push(CodeOp::Box([44, 8, 21], [46, 8, 53], gray, gray, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [50 - i, i + 5, 21],
                    [50 - i, i + 5, 54],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 21;
            while z <= 45 {
                ops.push(CodeOp::Set([45, 9, z], light));
                z += 3;
            }
        }
        if self.monument_chunk_intersects(8, 44, 49, 54)? {
            ops.push(CodeOp::Box([14, 0, 44], [43, 0, 50], gray, gray, false));
            ops.push(CodeOp::WaterBox([14, 1, 44], [43, 10, 50]));
            let mut x = 12;
            while x <= 45 {
                ops.push(CodeOp::Set([x, 9, 45], light));
                ops.push(CodeOp::Set([x, 9, 52], light));
                if matches!(x, 12 | 18 | 24 | 33 | 39 | 45) {
                    for (y, z) in [
                        (9, 47),
                        (9, 50),
                        (10, 45),
                        (10, 46),
                        (10, 51),
                        (10, 52),
                        (11, 47),
                        (11, 50),
                        (12, 48),
                        (12, 49),
                    ] {
                        ops.push(CodeOp::Set([x, y, z], light));
                    }
                }
                x += 3;
            }
            for i in 0..3 {
                ops.push(CodeOp::Box(
                    [8 + i, 5 + i, 54],
                    [49 - i, 5 + i, 54],
                    gray,
                    gray,
                    false,
                ));
            }
            ops.push(CodeOp::Box([11, 8, 54], [46, 8, 54], light, light, false));
            ops.push(CodeOp::Box([14, 8, 44], [43, 8, 53], gray, gray, false));
        }
        // generateUpperWall
        if self.monument_chunk_intersects(14, 21, 20, 43)? {
            ops.push(CodeOp::Box([14, 0, 21], [20, 0, 43], gray, gray, false));
            ops.push(CodeOp::WaterBox([14, 1, 22], [20, 14, 43]));
            ops.push(CodeOp::Box([18, 12, 22], [20, 12, 39], gray, gray, false));
            ops.push(CodeOp::Box([18, 12, 21], [20, 12, 21], light, light, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [i + 14, i + 9, 21],
                    [i + 14, i + 9, 43 - i],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 23;
            while z <= 39 {
                ops.push(CodeOp::Set([19, 13, z], light));
                z += 3;
            }
        }
        if self.monument_chunk_intersects(37, 21, 43, 43)? {
            ops.push(CodeOp::Box([37, 0, 21], [43, 0, 43], gray, gray, false));
            ops.push(CodeOp::WaterBox([37, 1, 22], [43, 14, 43]));
            ops.push(CodeOp::Box([37, 12, 22], [39, 12, 39], gray, gray, false));
            ops.push(CodeOp::Box([37, 12, 21], [39, 12, 21], light, light, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [43 - i, i + 9, 21],
                    [43 - i, i + 9, 43 - i],
                    light,
                    light,
                    false,
                ));
            }
            let mut z = 23;
            while z <= 39 {
                ops.push(CodeOp::Set([38, 13, z], light));
                z += 3;
            }
        }
        if self.monument_chunk_intersects(15, 37, 42, 43)? {
            ops.push(CodeOp::Box([21, 0, 37], [36, 0, 43], gray, gray, false));
            ops.push(CodeOp::WaterBox([21, 1, 37], [36, 14, 43]));
            ops.push(CodeOp::Box([21, 12, 37], [36, 12, 39], gray, gray, false));
            for i in 0..4 {
                ops.push(CodeOp::Box(
                    [15 + i, i + 9, 43 - i],
                    [42 - i, i + 9, 43 - i],
                    light,
                    light,
                    false,
                ));
            }
            let mut x = 21;
            while x <= 36 {
                ops.push(CodeOp::Set([x, 13, 38], light));
                x += 3;
            }
        }
        // Perimeter 4x4 pillars with fillColumnDown
        for gx in 0..7 {
            let mut gz = 0;
            while gz < 7 {
                if gz == 0 && gx == 3 {
                    gz = 6;
                }
                let bx = gx * 9;
                let bz = gz * 9;
                for dx in 0..4 {
                    for dz in 0..4 {
                        ops.push(CodeOp::Set([bx + dx, 0, bz + dz], light));
                        ops.push(CodeOp::Support([bx + dx, -1, bz + dz], light));
                    }
                }
                gz += if gx == 0 || gx == 6 { 1 } else { 6 };
            }
        }
        // 5-ring outer water clearing moat
        for i in 0..5 {
            ops.push(CodeOp::WaterBox(
                [-1 - i, i * 2, -1 - i],
                [-1 - i, 23, 58 + i],
            ));
            ops.push(CodeOp::WaterBox(
                [58 + i, i * 2, -1 - i],
                [58 + i, 23, 58 + i],
            ));
            ops.push(CodeOp::WaterBox([-i, i * 2, -1 - i], [57 + i, 23, -1 - i]));
            ops.push(CodeOp::WaterBox([-i, i * 2, 58 + i], [57 + i, 23, 58 + i]));
        }
        self.run(ops, false, false, terrain, random)
    }
    fn monument_fitted(
        &mut self,
        spec: MonumentFittedSpec,
        terrain: &mut impl FnMut([i32; 3]) -> AssetResult<LargeTerrainBlock>,
        random: &mut impl FnMut(LargeRandomRequest) -> AssetResult<LargeRandomDraw>,
    ) -> AssetResult<()> {
        let t = &self.assets.transforms;
        let gray = default_state(t, "minecraft:prismarine")?;
        let light = default_state(t, "minecraft:prismarine_bricks")?;
        let black = default_state(t, "minecraft:dark_prismarine")?;
        let lamp = default_state(t, "minecraft:sea_lantern")?;
        let wet_sponge = default_state(t, "minecraft:wet_sponge")?;
        let mut ops = Vec::new();
        let default_floor = |ops: &mut Vec<CodeOp>, x0: i32, z0: i32, down_open: bool| {
            if down_open {
                ops.push(CodeOp::Box(
                    [x0, 0, z0],
                    [x0 + 2, 0, z0 + 7],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 5, 0, z0],
                    [x0 + 7, 0, z0 + 7],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 3, 0, z0],
                    [x0 + 4, 0, z0 + 2],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 3, 0, z0 + 5],
                    [x0 + 4, 0, z0 + 7],
                    gray,
                    gray,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 3, 0, z0 + 2],
                    [x0 + 4, 0, z0 + 2],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 3, 0, z0 + 5],
                    [x0 + 4, 0, z0 + 5],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 2, 0, z0 + 3],
                    [x0 + 2, 0, z0 + 4],
                    light,
                    light,
                    false,
                ));
                ops.push(CodeOp::Box(
                    [x0 + 5, 0, z0 + 3],
                    [x0 + 5, 0, z0 + 4],
                    light,
                    light,
                    false,
                ));
            } else {
                ops.push(CodeOp::Box(
                    [x0, 0, z0],
                    [x0 + 7, 0, z0 + 7],
                    gray,
                    gray,
                    false,
                ));
            }
        };
        match spec {
            MonumentFittedSpec::Entry(cell) => {
                for (a, b) in [
                    ([0, 3, 0], [2, 3, 7]),
                    ([5, 3, 0], [7, 3, 7]),
                    ([0, 2, 0], [1, 2, 7]),
                    ([6, 2, 0], [7, 2, 7]),
                    ([0, 1, 0], [0, 1, 7]),
                    ([7, 1, 0], [7, 1, 7]),
                    ([0, 1, 7], [7, 3, 7]),
                    ([1, 1, 0], [2, 3, 0]),
                    ([5, 1, 0], [6, 3, 0]),
                ] {
                    ops.push(CodeOp::Box(a, b, light, light, false));
                }
                if cell.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 7], [4, 2, 7]));
                }
                if cell.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 3], [1, 2, 4]));
                }
                if cell.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([6, 1, 3], [7, 2, 4]));
                }
            }
            MonumentFittedSpec::Simple { cell, main_design } => {
                if cell.index / 25 > 0 {
                    default_floor(&mut ops, 0, 0, cell.openings[MDOWN]);
                }
                if !cell.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 4, 1], [6, 4, 6], gray));
                }
                let center_pillar = main_design != 0
                    && next_boolean(random)?
                    && !cell.openings[MDOWN]
                    && !cell.openings[MUP]
                    && cell.count_openings() > 1;
                if main_design == 0 {
                    for (a, b, id) in [
                        ([0, 1, 0], [2, 1, 2], light),
                        ([0, 3, 0], [2, 3, 2], light),
                        ([0, 2, 0], [0, 2, 2], gray),
                        ([1, 2, 0], [2, 2, 0], gray),
                        ([5, 1, 0], [7, 1, 2], light),
                        ([5, 3, 0], [7, 3, 2], light),
                        ([7, 2, 0], [7, 2, 2], gray),
                        ([5, 2, 0], [6, 2, 0], gray),
                        ([0, 1, 5], [2, 1, 7], light),
                        ([0, 3, 5], [2, 3, 7], light),
                        ([0, 2, 5], [0, 2, 7], gray),
                        ([1, 2, 7], [2, 2, 7], gray),
                        ([5, 1, 5], [7, 1, 7], light),
                        ([5, 3, 5], [7, 3, 7], light),
                        ([7, 2, 5], [7, 2, 7], gray),
                        ([5, 2, 7], [6, 2, 7], gray),
                    ] {
                        ops.push(CodeOp::Box(a, b, id, id, false));
                    }
                    for p in [[1, 2, 1], [6, 2, 1], [1, 2, 6], [6, 2, 6]] {
                        ops.push(CodeOp::Set(p, lamp));
                    }
                    if cell.openings[MSOUTH] {
                        ops.push(CodeOp::Box([3, 3, 0], [4, 3, 0], light, light, false));
                    } else {
                        ops.push(CodeOp::Box([3, 3, 0], [4, 3, 1], light, light, false));
                        ops.push(CodeOp::Box([3, 2, 0], [4, 2, 0], gray, gray, false));
                        ops.push(CodeOp::Box([3, 1, 0], [4, 1, 1], light, light, false));
                    }
                    if cell.openings[MNORTH] {
                        ops.push(CodeOp::Box([3, 3, 7], [4, 3, 7], light, light, false));
                    } else {
                        ops.push(CodeOp::Box([3, 3, 6], [4, 3, 7], light, light, false));
                        ops.push(CodeOp::Box([3, 2, 7], [4, 2, 7], gray, gray, false));
                        ops.push(CodeOp::Box([3, 1, 6], [4, 1, 7], light, light, false));
                    }
                    if cell.openings[MWEST] {
                        ops.push(CodeOp::Box([0, 3, 3], [0, 3, 4], light, light, false));
                    } else {
                        ops.push(CodeOp::Box([0, 3, 3], [1, 3, 4], light, light, false));
                        ops.push(CodeOp::Box([0, 2, 3], [0, 2, 4], gray, gray, false));
                        ops.push(CodeOp::Box([0, 1, 3], [1, 1, 4], light, light, false));
                    }
                    if cell.openings[MEAST] {
                        ops.push(CodeOp::Box([7, 3, 3], [7, 3, 4], light, light, false));
                    } else {
                        ops.push(CodeOp::Box([6, 3, 3], [7, 3, 4], light, light, false));
                        ops.push(CodeOp::Box([7, 2, 3], [7, 2, 4], gray, gray, false));
                        ops.push(CodeOp::Box([6, 1, 3], [7, 1, 4], light, light, false));
                    }
                } else if main_design == 1 {
                    for (x, z) in [(2, 2), (2, 5), (5, 5), (5, 2)] {
                        ops.push(CodeOp::Box([x, 1, z], [x, 3, z], light, light, false));
                    }
                    for (x, z) in [(2, 2), (2, 5), (5, 5), (5, 2)] {
                        ops.push(CodeOp::Set([x, 2, z], lamp));
                    }
                    for (a, b) in [
                        ([0, 1, 0], [1, 3, 0]),
                        ([0, 1, 1], [0, 3, 1]),
                        ([0, 1, 7], [1, 3, 7]),
                        ([0, 1, 6], [0, 3, 6]),
                        ([6, 1, 7], [7, 3, 7]),
                        ([7, 1, 6], [7, 3, 6]),
                        ([6, 1, 0], [7, 3, 0]),
                        ([7, 1, 1], [7, 3, 1]),
                    ] {
                        ops.push(CodeOp::Box(a, b, light, light, false));
                    }
                    for p in [
                        [1, 2, 0],
                        [0, 2, 1],
                        [1, 2, 7],
                        [0, 2, 6],
                        [6, 2, 7],
                        [7, 2, 6],
                        [6, 2, 0],
                        [7, 2, 1],
                    ] {
                        ops.push(CodeOp::Set(p, gray));
                    }
                    if !cell.openings[MSOUTH] {
                        ops.push(CodeOp::Box([1, 3, 0], [6, 3, 0], light, light, false));
                        ops.push(CodeOp::Box([1, 2, 0], [6, 2, 0], gray, gray, false));
                        ops.push(CodeOp::Box([1, 1, 0], [6, 1, 0], light, light, false));
                    }
                    if !cell.openings[MNORTH] {
                        ops.push(CodeOp::Box([1, 3, 7], [6, 3, 7], light, light, false));
                        ops.push(CodeOp::Box([1, 2, 7], [6, 2, 7], gray, gray, false));
                        ops.push(CodeOp::Box([1, 1, 7], [6, 1, 7], light, light, false));
                    }
                    if !cell.openings[MWEST] {
                        ops.push(CodeOp::Box([0, 3, 1], [0, 3, 6], light, light, false));
                        ops.push(CodeOp::Box([0, 2, 1], [0, 2, 6], gray, gray, false));
                        ops.push(CodeOp::Box([0, 1, 1], [0, 1, 6], light, light, false));
                    }
                    if !cell.openings[MEAST] {
                        ops.push(CodeOp::Box([7, 3, 1], [7, 3, 6], light, light, false));
                        ops.push(CodeOp::Box([7, 2, 1], [7, 2, 6], gray, gray, false));
                        ops.push(CodeOp::Box([7, 1, 1], [7, 1, 6], light, light, false));
                    }
                } else if main_design == 2 {
                    for (y, id) in [(1, light), (2, black), (3, light)] {
                        ops.push(CodeOp::Box([0, y, 0], [0, y, 7], id, id, false));
                        ops.push(CodeOp::Box([7, y, 0], [7, y, 7], id, id, false));
                        ops.push(CodeOp::Box([1, y, 0], [6, y, 0], id, id, false));
                        ops.push(CodeOp::Box([1, y, 7], [6, y, 7], id, id, false));
                    }
                    for (a, b) in [
                        ([0, 1, 3], [0, 2, 4]),
                        ([7, 1, 3], [7, 2, 4]),
                        ([3, 1, 0], [4, 2, 0]),
                        ([3, 1, 7], [4, 2, 7]),
                    ] {
                        ops.push(CodeOp::Box(a, b, black, black, false));
                    }
                    if cell.openings[MSOUTH] {
                        ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                    }
                    if cell.openings[MNORTH] {
                        ops.push(CodeOp::WaterBox([3, 1, 7], [4, 2, 7]));
                    }
                    if cell.openings[MWEST] {
                        ops.push(CodeOp::WaterBox([0, 1, 3], [0, 2, 4]));
                    }
                    if cell.openings[MEAST] {
                        ops.push(CodeOp::WaterBox([7, 1, 3], [7, 2, 4]));
                    }
                }
                if center_pillar {
                    ops.push(CodeOp::Box([3, 1, 3], [4, 1, 4], light, light, false));
                    ops.push(CodeOp::Box([3, 2, 3], [4, 2, 4], gray, gray, false));
                    ops.push(CodeOp::Box([3, 3, 3], [4, 3, 4], light, light, false));
                }
            }
            MonumentFittedSpec::SimpleTop(cell) => {
                if cell.index / 25 > 0 {
                    default_floor(&mut ops, 0, 0, cell.openings[MDOWN]);
                }
                if !cell.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 4, 1], [6, 4, 6], gray));
                }
                for x in 1..=6 {
                    for z in 1..=6 {
                        if next_bounded(random, 3)? != 0 {
                            let y0 = 2 + if next_bounded(random, 4)? == 0 { 0 } else { 1 };
                            ops.push(CodeOp::Box(
                                [x, y0, z],
                                [x, 3, z],
                                wet_sponge,
                                wet_sponge,
                                false,
                            ));
                        }
                    }
                }
                for (y, id) in [(1, light), (2, black), (3, light)] {
                    ops.push(CodeOp::Box([0, y, 0], [0, y, 7], id, id, false));
                    ops.push(CodeOp::Box([7, y, 0], [7, y, 7], id, id, false));
                    ops.push(CodeOp::Box([1, y, 0], [6, y, 0], id, id, false));
                    ops.push(CodeOp::Box([1, y, 7], [6, y, 7], id, id, false));
                }
                for (a, b) in [
                    ([0, 1, 3], [0, 2, 4]),
                    ([7, 1, 3], [7, 2, 4]),
                    ([3, 1, 0], [4, 2, 0]),
                    ([3, 1, 7], [4, 2, 7]),
                ] {
                    ops.push(CodeOp::Box(a, b, black, black, false));
                }
                if cell.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                }
            }
            MonumentFittedSpec::DoubleX { base, east } => {
                if base.index / 25 > 0 {
                    default_floor(&mut ops, 8, 0, east.openings[MDOWN]);
                    default_floor(&mut ops, 0, 0, base.openings[MDOWN]);
                }
                if !base.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 4, 1], [7, 4, 6], gray));
                }
                if !east.has_up_connection {
                    ops.push(CodeOp::FillOnly([8, 4, 1], [14, 4, 6], gray));
                }
                for (y, id) in [(3, light), (2, gray), (1, light)] {
                    ops.push(CodeOp::Box([0, y, 0], [0, y, 7], id, id, false));
                    ops.push(CodeOp::Box([15, y, 0], [15, y, 7], id, id, false));
                    ops.push(CodeOp::Box([1, y, 0], [15, y, 0], id, id, false));
                    ops.push(CodeOp::Box([1, y, 7], [14, y, 7], id, id, false));
                }
                ops.push(CodeOp::Box([5, 1, 0], [10, 1, 4], light, light, false));
                ops.push(CodeOp::Box([6, 2, 0], [9, 2, 3], gray, gray, false));
                ops.push(CodeOp::Box([5, 3, 0], [10, 3, 4], light, light, false));
                ops.push(CodeOp::Set([6, 2, 3], lamp));
                ops.push(CodeOp::Set([9, 2, 3], lamp));
                if base.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                }
                if base.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 7], [4, 2, 7]));
                }
                if base.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 3], [0, 2, 4]));
                }
                if east.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([11, 1, 0], [12, 2, 0]));
                }
                if east.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([11, 1, 7], [12, 2, 7]));
                }
                if east.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([15, 1, 3], [15, 2, 4]));
                }
            }
            MonumentFittedSpec::DoubleY { base, up } => {
                if base.index / 25 > 0 {
                    default_floor(&mut ops, 0, 0, base.openings[MDOWN]);
                }
                if !up.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 8, 1], [6, 8, 6], gray));
                }
                for (a, b) in [
                    ([0, 4, 0], [0, 4, 7]),
                    ([7, 4, 0], [7, 4, 7]),
                    ([1, 4, 0], [6, 4, 0]),
                    ([1, 4, 7], [6, 4, 7]),
                    ([2, 4, 1], [2, 4, 2]),
                    ([1, 4, 2], [1, 4, 2]),
                    ([5, 4, 1], [5, 4, 2]),
                    ([6, 4, 2], [6, 4, 2]),
                    ([2, 4, 5], [2, 4, 6]),
                    ([1, 4, 5], [1, 4, 5]),
                    ([5, 4, 5], [5, 4, 6]),
                    ([6, 4, 5], [6, 4, 5]),
                ] {
                    ops.push(CodeOp::Box(a, b, light, light, false));
                }
                for (y0, c) in [(1, base), (5, up)] {
                    for (z, dir) in [(0, MSOUTH), (7, MNORTH)] {
                        if c.openings[dir] {
                            ops.push(CodeOp::Box([2, y0, z], [2, y0 + 2, z], light, light, false));
                            ops.push(CodeOp::Box([5, y0, z], [5, y0 + 2, z], light, light, false));
                            ops.push(CodeOp::Box(
                                [3, y0 + 2, z],
                                [4, y0 + 2, z],
                                light,
                                light,
                                false,
                            ));
                        } else {
                            ops.push(CodeOp::Box([0, y0, z], [7, y0 + 2, z], light, light, false));
                            ops.push(CodeOp::Box(
                                [0, y0 + 1, z],
                                [7, y0 + 1, z],
                                gray,
                                gray,
                                false,
                            ));
                        }
                    }
                    for (x, dir) in [(0, MWEST), (7, MEAST)] {
                        if c.openings[dir] {
                            ops.push(CodeOp::Box([x, y0, 2], [x, y0 + 2, 2], light, light, false));
                            ops.push(CodeOp::Box([x, y0, 5], [x, y0 + 2, 5], light, light, false));
                            ops.push(CodeOp::Box(
                                [x, y0 + 2, 3],
                                [x, y0 + 2, 4],
                                light,
                                light,
                                false,
                            ));
                        } else {
                            ops.push(CodeOp::Box([x, y0, 0], [x, y0 + 2, 7], light, light, false));
                            ops.push(CodeOp::Box(
                                [x, y0 + 1, 0],
                                [x, y0 + 1, 7],
                                gray,
                                gray,
                                false,
                            ));
                        }
                    }
                }
            }
            MonumentFittedSpec::DoubleZ { base, north } => {
                if base.index / 25 > 0 {
                    default_floor(&mut ops, 0, 8, north.openings[MDOWN]);
                    default_floor(&mut ops, 0, 0, base.openings[MDOWN]);
                }
                if !base.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 4, 1], [6, 4, 7], gray));
                }
                if !north.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 4, 8], [6, 4, 14], gray));
                }
                for (y, id) in [(3, light), (2, gray), (1, light)] {
                    ops.push(CodeOp::Box([0, y, 0], [0, y, 15], id, id, false));
                    ops.push(CodeOp::Box([7, y, 0], [7, y, 15], id, id, false));
                    ops.push(CodeOp::Box([1, y, 0], [7, y, 0], id, id, false));
                    ops.push(CodeOp::Box([1, y, 15], [6, y, 15], id, id, false));
                }
                for (a, b) in [
                    ([1, 1, 1], [1, 1, 2]),
                    ([6, 1, 1], [6, 1, 2]),
                    ([1, 3, 1], [1, 3, 2]),
                    ([6, 3, 1], [6, 3, 2]),
                    ([1, 1, 13], [1, 1, 14]),
                    ([6, 1, 13], [6, 1, 14]),
                    ([1, 3, 13], [1, 3, 14]),
                    ([6, 3, 13], [6, 3, 14]),
                    ([2, 1, 6], [2, 3, 6]),
                    ([5, 1, 6], [5, 3, 6]),
                    ([2, 1, 9], [2, 3, 9]),
                    ([5, 1, 9], [5, 3, 9]),
                    ([3, 2, 6], [4, 2, 6]),
                    ([3, 2, 9], [4, 2, 9]),
                    ([2, 2, 7], [2, 2, 8]),
                    ([5, 2, 7], [5, 2, 8]),
                ] {
                    ops.push(CodeOp::Box(a, b, light, light, false));
                }
                for p in [[2, 2, 5], [5, 2, 5], [2, 2, 10], [5, 2, 10]] {
                    ops.push(CodeOp::Set(p, lamp));
                }
                for p in [[2, 3, 5], [5, 3, 5], [2, 3, 10], [5, 3, 10]] {
                    ops.push(CodeOp::Set(p, light));
                }
                if base.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                }
                if base.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 1, 3], [7, 2, 4]));
                }
                if base.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 3], [0, 2, 4]));
                }
                if north.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 15], [4, 2, 15]));
                }
                if north.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 11], [0, 2, 12]));
                }
                if north.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 1, 11], [7, 2, 12]));
                }
            }
            MonumentFittedSpec::DoubleXY {
                base,
                east,
                up,
                east_up,
            } => {
                if base.index / 25 > 0 {
                    default_floor(&mut ops, 8, 0, east.openings[MDOWN]);
                    default_floor(&mut ops, 0, 0, base.openings[MDOWN]);
                }
                if !up.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 8, 1], [7, 8, 6], gray));
                }
                if !east_up.has_up_connection {
                    ops.push(CodeOp::FillOnly([8, 8, 1], [14, 8, 6], gray));
                }
                for y in 1..=7 {
                    let id = if y == 2 || y == 6 { gray } else { light };
                    ops.push(CodeOp::Box([0, y, 0], [0, y, 7], id, id, false));
                    ops.push(CodeOp::Box([15, y, 0], [15, y, 7], id, id, false));
                    ops.push(CodeOp::Box([1, y, 0], [15, y, 0], id, id, false));
                    ops.push(CodeOp::Box([1, y, 7], [14, y, 7], id, id, false));
                }
                for (a, b) in [
                    ([2, 1, 3], [2, 7, 4]),
                    ([3, 1, 2], [4, 7, 2]),
                    ([3, 1, 5], [4, 7, 5]),
                    ([13, 1, 3], [13, 7, 4]),
                    ([11, 1, 2], [12, 7, 2]),
                    ([11, 1, 5], [12, 7, 5]),
                    ([5, 1, 3], [5, 3, 4]),
                    ([10, 1, 3], [10, 3, 4]),
                    ([5, 7, 2], [10, 7, 5]),
                    ([5, 5, 2], [5, 7, 2]),
                    ([10, 5, 2], [10, 7, 2]),
                    ([5, 5, 5], [5, 7, 5]),
                    ([10, 5, 5], [10, 7, 5]),
                ] {
                    ops.push(CodeOp::Box(a, b, light, light, false));
                }
                for p in [[6, 6, 2], [9, 6, 2], [6, 6, 5], [9, 6, 5]] {
                    ops.push(CodeOp::Set(p, light));
                }
                ops.push(CodeOp::Box([5, 4, 3], [6, 4, 4], light, light, false));
                ops.push(CodeOp::Box([9, 4, 3], [10, 4, 4], light, light, false));
                for p in [[5, 4, 2], [5, 4, 5], [10, 4, 2], [10, 4, 5]] {
                    ops.push(CodeOp::Set(p, lamp));
                }
                if base.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                }
                if base.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 7], [4, 2, 7]));
                }
                if base.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 3], [0, 2, 4]));
                }
                if east.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([11, 1, 0], [12, 2, 0]));
                }
                if east.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([11, 1, 7], [12, 2, 7]));
                }
                if east.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([15, 1, 3], [15, 2, 4]));
                }
                if up.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 5, 0], [4, 6, 0]));
                }
                if up.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 5, 7], [4, 6, 7]));
                }
                if up.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 5, 3], [0, 6, 4]));
                }
                if east_up.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([11, 5, 0], [12, 6, 0]));
                }
                if east_up.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([11, 5, 7], [12, 6, 7]));
                }
                if east_up.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([15, 5, 3], [15, 6, 4]));
                }
            }
            MonumentFittedSpec::DoubleYZ {
                base,
                north,
                up,
                north_up,
            } => {
                if base.index / 25 > 0 {
                    default_floor(&mut ops, 0, 8, north.openings[MDOWN]);
                    default_floor(&mut ops, 0, 0, base.openings[MDOWN]);
                }
                if !up.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 8, 1], [6, 8, 7], gray));
                }
                if !north_up.has_up_connection {
                    ops.push(CodeOp::FillOnly([1, 8, 8], [6, 8, 14], gray));
                }
                for y in 1..=7 {
                    let id = if y == 2 || y == 6 { gray } else { light };
                    ops.push(CodeOp::Box([0, y, 0], [0, y, 15], id, id, false));
                    ops.push(CodeOp::Box([7, y, 0], [7, y, 15], id, id, false));
                    ops.push(CodeOp::Box([1, y, 0], [6, y, 0], id, id, false));
                    ops.push(CodeOp::Box([1, y, 15], [6, y, 15], id, id, false));
                }
                for y in 1..=7 {
                    let id = if y == 2 || y == 6 { lamp } else { black };
                    ops.push(CodeOp::Box([3, y, 7], [4, y, 8], id, id, false));
                }
                if base.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 0], [4, 2, 0]));
                }
                if base.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 1, 3], [7, 2, 4]));
                }
                if base.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 3], [0, 2, 4]));
                }
                if north.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 1, 15], [4, 2, 15]));
                }
                if north.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 1, 11], [0, 2, 12]));
                }
                if north.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 1, 11], [7, 2, 12]));
                }
                if up.openings[MSOUTH] {
                    ops.push(CodeOp::WaterBox([3, 5, 0], [4, 6, 0]));
                }
                if up.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 5, 3], [7, 6, 4]));
                    ops.push(CodeOp::Box([5, 4, 2], [6, 4, 5], light, light, false));
                    ops.push(CodeOp::Box([6, 1, 2], [6, 3, 2], light, light, false));
                    ops.push(CodeOp::Box([6, 1, 5], [6, 3, 5], light, light, false));
                }
                if up.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 5, 3], [0, 6, 4]));
                    ops.push(CodeOp::Box([1, 4, 2], [2, 4, 5], light, light, false));
                    ops.push(CodeOp::Box([1, 1, 2], [1, 3, 2], light, light, false));
                    ops.push(CodeOp::Box([1, 1, 5], [1, 3, 5], light, light, false));
                }
                if north_up.openings[MNORTH] {
                    ops.push(CodeOp::WaterBox([3, 5, 15], [4, 6, 15]));
                }
                if north_up.openings[MWEST] {
                    ops.push(CodeOp::WaterBox([0, 5, 11], [0, 6, 12]));
                    ops.push(CodeOp::Box([1, 4, 10], [2, 4, 13], light, light, false));
                    ops.push(CodeOp::Box([1, 1, 10], [1, 3, 10], light, light, false));
                    ops.push(CodeOp::Box([1, 1, 13], [1, 3, 13], light, light, false));
                }
                if north_up.openings[MEAST] {
                    ops.push(CodeOp::WaterBox([7, 5, 11], [7, 6, 12]));
                    ops.push(CodeOp::Box([5, 4, 10], [6, 4, 13], light, light, false));
                    ops.push(CodeOp::Box([6, 1, 10], [6, 3, 10], light, light, false));
                    ops.push(CodeOp::Box([6, 1, 13], [6, 3, 13], light, light, false));
                }
            }
        }
        self.run(ops, false, false, terrain, random)
    }
}
pub(super) fn state_is_face_sturdy(
    state_id: u32,
    face: SturdyFace263,
    support: SturdySupport263,
) -> bool {
    official_block_physics_26_3(state_id)
        .is_some_and(|p| (p.sturdy_mask_in_empty_context(support) & (1 << (face as u8))) != 0)
}
pub(super) fn state_is_solid_render(state_id: u32) -> bool {
    official_26_3::official_block_props_26_3(state_id as usize).is_some_and(|p| p.is_solid_render())
}
pub(super) fn is_replaceable_by_structures(name: &str, liquid: bool) -> bool {
    liquid
        || matches!(
            name,
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:glow_lichen"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
        )
}
pub(super) fn is_falling_block(name: &str) -> bool {
    matches!(
        name,
        "minecraft:sand"
            | "minecraft:red_sand"
            | "minecraft:gravel"
            | "minecraft:anvil"
            | "minecraft:chipped_anvil"
            | "minecraft:damaged_anvil"
            | "minecraft:dragon_egg"
            | "minecraft:white_concrete_powder"
            | "minecraft:orange_concrete_powder"
            | "minecraft:magenta_concrete_powder"
            | "minecraft:light_blue_concrete_powder"
            | "minecraft:yellow_concrete_powder"
            | "minecraft:lime_concrete_powder"
            | "minecraft:pink_concrete_powder"
            | "minecraft:gray_concrete_powder"
            | "minecraft:light_gray_concrete_powder"
            | "minecraft:cyan_concrete_powder"
            | "minecraft:purple_concrete_powder"
            | "minecraft:blue_concrete_powder"
            | "minecraft:brown_concrete_powder"
            | "minecraft:green_concrete_powder"
            | "minecraft:red_concrete_powder"
            | "minecraft:black_concrete_powder"
    )
}
