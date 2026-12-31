use super::*;
use crate::block_props::BlockRotation;
use crate::worldgen::WorldgenAssets;
use arrow_protocol::nbt::NbtCompound;
use std::collections::{BTreeMap, BTreeSet};

// JungleTempleStructure/SinglePieceStructure and JungleTemplePiece geometry.
// All bounds and operation order below are derived from the pinned 26.3
// postProcess calls, including the six loop ranges and four native loot
// placements. MossStoneSelector draws before clipping individual writes.
#[derive(Debug, Clone, Copy)]
pub struct JungleTempleStart {
    anchor: [i32; 2],
    direction: PieceDirection,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JungleLootFlag {
    Trap1,
    Trap2,
    MainChest,
    HiddenChest,
}
impl JungleLootFlag {
    fn index(self) -> usize {
        match self {
            Self::Trap1 => 0,
            Self::Trap2 => 1,
            Self::MainChest => 2,
            Self::HiddenChest => 3,
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub struct JungleTempleProgress {
    pub ground_y: Option<i32>,
    pub placed: [bool; 4],
}
impl JungleTempleProgress {
    pub const fn new() -> Self {
        Self {
            ground_y: None,
            placed: [false; 4],
        }
    }
}
impl Default for JungleTempleProgress {
    fn default() -> Self {
        Self::new()
    }
}
#[derive(Debug, Clone, Copy)]
pub struct JungleLootIntent {
    pub flag: JungleLootFlag,
    pub position: [i32; 3],
    pub loot_table: &'static str,
    /// Dispensers have a pre-rotated state; chest state needs native
    /// neighbor-dependent StructurePiece.reorient against earlier writes.
    pub dispenser_state: Option<u32>,
}
#[derive(Debug, Clone, Copy)]
pub struct JungleLootReceipt {
    pub flag: JungleLootFlag,
    pub position: [i32; 3],
    pub placed: bool,
}
#[derive(Debug)]
pub enum JungleTempleStep {
    Blocks(Vec<BlockPlacement>),
    NativeLoot(JungleLootIntent),
    Finished(JungleTempleProgress),
}
#[derive(Debug, Clone, Copy)]
pub(super) enum JungleOp {
    Moss([i32; 3], [i32; 3]),
    Set([i32; 3], [i32; 3], u32),
    Loot(JungleLootFlag, [i32; 3], Option<u32>),
}
#[derive(Debug)]
pub struct JungleTempleChunk {
    start: JungleTempleStart,
    clip: ChunkClip,
    progress: JungleTempleProgress,
    ops: Vec<JungleOp>,
    cursor: usize,
    pending: Option<JungleLootIntent>,
    finished: bool,
    poisoned: bool,
}
impl JungleTempleStart {
    /// Actual SinglePieceStructure.getLowestY tests unrotated width/depth
    /// corner first-occupied WORLD_SURFACE_WG heights against sea level.
    /// couldValidBiomeExistOnTopOfChunkCenter is supplied by real owner.
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
        sea_level: i32,
        column_can_be_valid: bool,
        mut first_occupied: impl FnMut(i32, i32) -> GenerationResult<i32>,
    ) -> GenerationResult<Option<Self>> {
        structure_definition(
            assets,
            "minecraft:jungle_pyramid",
            "minecraft:jungle_temple",
        )?;
        if !column_can_be_valid {
            return Ok(None);
        }
        let [x, z] = dimension_chunk_origin(cx, cz)?;
        let x2 = add(x, 12)?;
        let z2 = add(z, 15)?;
        let mut lowest = i32::MAX;
        for (a, b) in [(x, z), (x, z2), (x2, z), (x2, z2)] {
            lowest = lowest.min(first_occupied(a, b)?);
        }
        if lowest < sea_level {
            return Ok(None);
        }
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        Ok(Some(Self {
            anchor: [x, z],
            direction: PieceDirection::random(&mut rng)?,
        }))
    }
    /// ScatteredFeaturePiece.updateAverageGroundHeight uses the actual
    /// first processed clip intersecting the piece at Y64 and persists HPos.
    pub fn begin_chunk(
        &self,
        assets: &WorldgenAssets,
        clip: ChunkClip,
        mut progress: JungleTempleProgress,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
    ) -> GenerationResult<Option<JungleTempleChunk>> {
        let (width, depth) = self.direction.spans(12, 15);
        let [x, z] = self.anchor;
        let x2 = add(x, width - 1)?;
        let z2 = add(z, depth - 1)?;
        let ground = if let Some(h) = progress.ground_y {
            require(h >= 0, "invalid persisted jungle ground")?;
            h
        } else {
            let mut sum = 0i64;
            let mut count = 0i64;
            for z in z..=z2 {
                for x in x..=x2 {
                    if clip.contains([x, 64, z]) {
                        sum += i64::from(height(StructureHeightmap::MotionBlockingNoLeaves, x, z)?);
                        count += 1;
                    }
                }
            }
            if count == 0 {
                return Ok(None);
            }
            i32::try_from(sum / count).map_err(|_| DimensionStructureError::Overflow)?
        };
        require(
            ground >= clip.min_y && ground < clip.max_y_exclusive,
            "jungle ground outside dimension",
        )?;
        progress.ground_y = Some(ground);
        Ok(Some(JungleTempleChunk {
            start: *self,
            clip,
            progress,
            ops: jungle_geometry(assets)?,
            cursor: 0,
            pending: None,
            finished: false,
            poisoned: false,
        }))
    }
}
pub(super) fn jungle_geometry(assets: &WorldgenAssets) -> GenerationResult<Vec<JungleOp>> {
    let t = &assets.transforms;
    let air = default_state(t, "minecraft:air")?;
    let free = default_state(t, "minecraft:mossy_cobblestone")?;
    let brick = default_state(t, "minecraft:chiseled_stone_bricks")?;
    let stairs = |dir| state_with(t, "minecraft:cobblestone_stairs", &[("facing", dir)]);
    let north = stairs("north")?;
    let east = stairs("east")?;
    let south = stairs("south")?;
    let west = stairs("west")?;
    let hook = |dir| {
        state_with(
            t,
            "minecraft:tripwire_hook",
            &[("facing", dir), ("attached", "true")],
        )
    };
    let wire = |a, b| {
        state_with(
            t,
            "minecraft:tripwire",
            &[(a, "true"), (b, "true"), ("attached", "true")],
        )
    };
    let red =
        |a: &str, b: &str| state_with(t, "minecraft:redstone_wire", &[(a, "side"), (b, "side")]);
    let vine = |dir| state_with(t, "minecraft:vine", &[(dir, "true")]);
    let dispenser = |dir| state_with(t, "minecraft:dispenser", &[("facing", dir)]);
    let mut ops = Vec::new();
    macro_rules! m {
        ($a:expr,$b:expr) => {
            ops.push(JungleOp::Moss($a, $b))
        };
    }
    macro_rules! b {
        ($a:expr,$b:expr,$s:expr) => {
            ops.push(JungleOp::Set($a, $b, $s))
        };
    }
    macro_rules! p {
        ($p:expr,$s:expr) => {
            b!($p, $p, $s)
        };
    }
    macro_rules! a {
        ($a:expr,$b:expr) => {
            b!($a, $b, air)
        };
    }
    m!([0, -4, 0], [11, 0, 14]);
    for (lo, hi) in [
        ([2, 1, 2], [9, 2, 2]),
        ([2, 1, 12], [9, 2, 12]),
        ([2, 1, 3], [2, 2, 11]),
        ([9, 1, 3], [9, 2, 11]),
        ([1, 3, 1], [10, 6, 1]),
        ([1, 3, 13], [10, 6, 13]),
        ([1, 3, 2], [1, 6, 12]),
        ([10, 3, 2], [10, 6, 12]),
        ([2, 3, 2], [9, 3, 12]),
        ([2, 6, 2], [9, 6, 12]),
        ([3, 7, 3], [8, 7, 11]),
        ([4, 8, 4], [7, 8, 10]),
    ] {
        m!(lo, hi);
    }
    for (lo, hi) in [
        ([3, 1, 3], [8, 2, 11]),
        ([4, 3, 6], [7, 3, 9]),
        ([2, 4, 2], [9, 5, 12]),
        ([4, 6, 5], [7, 6, 9]),
        ([5, 7, 6], [6, 7, 8]),
        ([5, 1, 2], [6, 2, 2]),
        ([5, 2, 12], [6, 2, 12]),
        ([5, 5, 1], [6, 5, 1]),
        ([5, 5, 13], [6, 5, 13]),
    ] {
        a!(lo, hi);
    }
    for pos in [[1, 5, 5], [10, 5, 5], [1, 5, 9], [10, 5, 9]] {
        p!(pos, air);
    }
    for z in [0, 14] {
        for x in [2, 4, 7, 9] {
            m!([x, 4, z], [x, 5, z]);
        }
    }
    m!([5, 6, 0], [6, 6, 0]);
    for x in [0, 11] {
        for z in (2..=12).step_by(2) {
            m!([x, 4, z], [x, 5, z]);
        }
        m!([x, 6, 5], [x, 6, 5]);
        m!([x, 6, 9], [x, 6, 9]);
    }
    for (lo, hi) in [
        ([2, 7, 2], [2, 9, 2]),
        ([9, 7, 2], [9, 9, 2]),
        ([2, 7, 12], [2, 9, 12]),
        ([9, 7, 12], [9, 9, 12]),
        ([4, 9, 4], [4, 9, 4]),
        ([7, 9, 4], [7, 9, 4]),
        ([4, 9, 10], [4, 9, 10]),
        ([7, 9, 10], [7, 9, 10]),
        ([5, 9, 7], [6, 9, 7]),
    ] {
        m!(lo, hi);
    }
    for (pos, state) in [
        ([5, 9, 6], north),
        ([6, 9, 6], north),
        ([5, 9, 8], south),
        ([6, 9, 8], south),
        ([4, 0, 0], north),
        ([5, 0, 0], north),
        ([6, 0, 0], north),
        ([7, 0, 0], north),
        ([4, 1, 8], north),
        ([4, 2, 9], north),
        ([4, 3, 10], north),
        ([7, 1, 8], north),
        ([7, 2, 9], north),
        ([7, 3, 10], north),
    ] {
        p!(pos, state);
    }
    m!([4, 1, 9], [4, 1, 9]);
    m!([7, 1, 9], [7, 1, 9]);
    m!([4, 1, 10], [7, 2, 10]);
    m!([5, 4, 5], [6, 4, 5]);
    p!([4, 4, 5], east);
    p!([7, 4, 5], west);
    for i in 0..4 {
        p!([5, -i, 6 + i], south);
        p!([6, -i, 6 + i], south);
        a!([5, -i, 7 + i], [6, -i, 9 + i]);
    }
    a!([1, -3, 12], [10, -1, 13]);
    a!([1, -3, 1], [3, -1, 13]);
    a!([1, -3, 1], [9, -1, 5]);
    for z in (1..=13).step_by(2) {
        m!([1, -3, z], [1, -2, z]);
    }
    for z in (2..=12).step_by(2) {
        m!([1, -1, z], [3, -1, z]);
    }
    m!([2, -2, 1], [5, -2, 1]);
    m!([7, -2, 1], [9, -2, 1]);
    m!([6, -3, 1], [6, -3, 1]);
    m!([6, -1, 1], [6, -1, 1]);
    p!([1, -3, 8], hook("east")?);
    p!([4, -3, 8], hook("west")?);
    p!([2, -3, 8], wire("east", "west")?);
    p!([3, -3, 8], wire("east", "west")?);
    let ns = red("north", "south")?;
    let ew = red("east", "west")?;
    for z in [7, 6, 5, 4, 3, 2] {
        p!([5, -3, z], ns);
    }
    p!([5, -3, 1], red("north", "west")?);
    p!([4, -3, 1], ew);
    p!([3, -3, 1], free);
    ops.push(JungleOp::Loot(
        JungleLootFlag::Trap1,
        [3, -2, 1],
        Some(dispenser("north")?),
    ));
    p!([3, -2, 2], vine("south")?);
    p!([7, -3, 1], hook("north")?);
    p!([7, -3, 5], hook("south")?);
    let ns_trip = wire("north", "south")?;
    for z in [2, 3, 4] {
        p!([7, -3, z], ns_trip);
    }
    p!([8, -3, 6], ew);
    p!([9, -3, 6], red("west", "south")?);
    p!(
        [9, -3, 5],
        state_with(
            t,
            "minecraft:redstone_wire",
            &[("north", "side"), ("south", "up")]
        )?
    );
    p!([9, -3, 4], free);
    p!([9, -2, 4], ns);
    ops.push(JungleOp::Loot(
        JungleLootFlag::Trap2,
        [9, -2, 3],
        Some(dispenser("west")?),
    ));
    p!([8, -1, 3], vine("east")?);
    p!([8, -2, 3], vine("east")?);
    ops.push(JungleOp::Loot(JungleLootFlag::MainChest, [8, -3, 3], None));
    for p in [
        [9, -3, 2],
        [8, -3, 1],
        [4, -3, 5],
        [5, -2, 5],
        [5, -1, 5],
        [6, -3, 5],
        [7, -2, 5],
        [7, -1, 5],
        [8, -3, 5],
    ] {
        p!(p, free);
    }
    m!([9, -1, 1], [9, -1, 5]);
    a!([8, -3, 8], [10, -1, 10]);
    for x in [8, 9, 10] {
        p!([x, -2, 11], brick);
    }
    let lever = state_with(
        t,
        "minecraft:lever",
        &[("facing", "north"), ("face", "wall")],
    )?;
    for x in [8, 9, 10] {
        p!([x, -2, 12], lever);
    }
    m!([8, -3, 8], [8, -3, 10]);
    m!([10, -3, 8], [10, -3, 10]);
    p!([10, -2, 9], free);
    p!([8, -2, 9], ns);
    p!([8, -2, 10], ns);
    p!(
        [10, -1, 9],
        state_with(
            t,
            "minecraft:redstone_wire",
            &[
                ("north", "side"),
                ("south", "side"),
                ("east", "side"),
                ("west", "side")
            ]
        )?
    );
    p!(
        [9, -2, 8],
        state_with(t, "minecraft:sticky_piston", &[("facing", "up")])?
    );
    let piston = state_with(t, "minecraft:sticky_piston", &[("facing", "west")])?;
    p!([10, -2, 8], piston);
    p!([10, -1, 8], piston);
    p!(
        [10, -2, 10],
        state_with(t, "minecraft:repeater", &[("facing", "north")])?
    );
    ops.push(JungleOp::Loot(
        JungleLootFlag::HiddenChest,
        [9, -3, 10],
        None,
    ));
    Ok(ops)
}
impl JungleTempleChunk {
    /// The caller must apply each Blocks batch in order using native
    /// StructurePiece.placeBlock semantics (including fluid/postprocessing).
    /// When NativeLoot is emitted, call the native chest/dispenser owner
    /// before advancing: the live decoration random stream conditionally
    /// consumes nextLong only when a correct native BE was actually created.
    pub fn next_step(
        &mut self,
        assets: &WorldgenAssets,
        next_float: impl FnMut() -> GenerationResult<f32>,
    ) -> GenerationResult<JungleTempleStep> {
        require(
            !self.poisoned,
            "jungle placement aborted; native RNG/owner must reconcile",
        )?;
        let result = self.next_step_inner(assets, next_float);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn next_step_inner(
        &mut self,
        assets: &WorldgenAssets,
        mut next_float: impl FnMut() -> GenerationResult<f32>,
    ) -> GenerationResult<JungleTempleStep> {
        require(
            self.pending.is_none() && !self.finished,
            "jungle placement awaiting native receipt or already finished",
        )?;
        let origin = [
            self.start.anchor[0],
            self.progress
                .ground_y
                .ok_or_else(|| invalid("jungle ground absent"))?,
            self.start.anchor[1],
        ];
        let t = &assets.transforms;
        let cobble = default_state(t, "minecraft:cobblestone")?;
        let moss = default_state(t, "minecraft:mossy_cobblestone")?;
        let mut writes = Vec::new();
        while let Some(op) = self.ops.get(self.cursor).copied() {
            let (lo, hi, state) = match op {
                JungleOp::Moss(lo, hi) => (lo, hi, None),
                JungleOp::Set(lo, hi, state) => {
                    (lo, hi, Some(self.start.direction.state(t, state)?))
                }
                JungleOp::Loot(flag, local, dispenser) => {
                    let p = self.start.direction.world(origin, 12, 15, local)?;
                    if self.progress.placed[flag.index()] || !self.clip.contains(p) {
                        self.cursor += 1;
                        continue;
                    }
                    if !writes.is_empty() {
                        return Ok(JungleTempleStep::Blocks(writes));
                    }
                    let loot = JungleLootIntent {
                        flag,
                        position: p,
                        loot_table: if dispenser.is_some() {
                            "minecraft:chests/jungle_temple_dispenser"
                        } else {
                            "minecraft:chests/jungle_temple"
                        },
                        dispenser_state: dispenser
                            .map(|state| self.start.direction.state(t, state))
                            .transpose()?,
                    };
                    self.pending = Some(loot);
                    self.cursor += 1;
                    return Ok(JungleTempleStep::NativeLoot(loot));
                }
            };
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    for z in lo[2]..=hi[2] {
                        let state = if let Some(id) = state {
                            id
                        } else {
                            let f = next_float()?;
                            require(
                                f.is_finite() && (0.0..1.0).contains(&f),
                                "invalid native decoration RNG float",
                            )?;
                            if f < 0.4 { cobble } else { moss }
                        };
                        let p = self.start.direction.world(origin, 12, 15, [x, y, z])?;
                        if self.clip.contains(p) {
                            writes.push(BlockPlacement {
                                position: p,
                                state,
                                operation: BlockPlanOperation::Set,
                            });
                        }
                    }
                }
            }
            self.cursor += 1;
        }
        if !writes.is_empty() {
            return Ok(JungleTempleStep::Blocks(writes));
        }
        self.finished = true;
        Ok(JungleTempleStep::Finished(self.progress))
    }
    /// Only a corresponding native createChest/createDispenser result can
    /// change the Java piece's persisted placed flag. No receipt synthesized.
    pub fn complete_loot(&mut self, receipt: JungleLootReceipt) -> GenerationResult<()> {
        require(
            !self.poisoned,
            "jungle placement aborted; native owner must reconcile",
        )?;
        let pending = self
            .pending
            .ok_or_else(|| invalid("no pending jungle loot action"))?;
        require(
            receipt.flag == pending.flag && receipt.position == pending.position,
            "jungle loot receipt mismatch",
        )?;
        self.progress.placed[receipt.flag.index()] = receipt.placed;
        self.pending = None;
        Ok(())
    }
}

// Exact DesertPyramidPiece static geometry extraction. The bounded Java
// constant-coordinate loops were expanded from javap; the 441 original
// fillColumnDown calls remain one explicit 21x21 ordered support loop.
// The 56 main boxes/178 individual writes, 14 cellar stairs writes,
// 12 cellar boxes/19 writes and archaeology markers retain their ordering.
#[derive(Debug, Clone, Copy)]
pub(super) enum DesertMainOp {
    Box([i32; 3], [i32; 3], u32, u32),
    Set([i32; 3], u32),
    SupportGrid(u32),
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DesertCellarOp {
    Box([i32; 3], [i32; 3], u32, u32, bool),
    Set([i32; 3], u32),
    Candidate([i32; 3], [i32; 3]),
    Roof([i32; 3], [i32; 3]),
}

pub(super) fn desert_main_geometry(assets: &WorldgenAssets) -> GenerationResult<Vec<DesertMainOp>> {
    let t = &assets.transforms;
    let air = default_state(t, "minecraft:air")?;
    let blue_terracotta = default_state(t, "minecraft:blue_terracotta")?;
    let chiseled_sandstone = default_state(t, "minecraft:chiseled_sandstone")?;
    let cut_sandstone = default_state(t, "minecraft:cut_sandstone")?;
    let orange_terracotta = default_state(t, "minecraft:orange_terracotta")?;
    let sandstone = default_state(t, "minecraft:sandstone")?;
    let sandstone_slab = default_state(t, "minecraft:sandstone_slab")?;
    let sandstone_stairs_east = state_with(t, "minecraft:sandstone_stairs", &[("facing", "east")])?;
    let sandstone_stairs_north =
        state_with(t, "minecraft:sandstone_stairs", &[("facing", "north")])?;
    let sandstone_stairs_south =
        state_with(t, "minecraft:sandstone_stairs", &[("facing", "south")])?;
    let sandstone_stairs_west = state_with(t, "minecraft:sandstone_stairs", &[("facing", "west")])?;
    let stone_pressure_plate = default_state(t, "minecraft:stone_pressure_plate")?;
    let tnt = default_state(t, "minecraft:tnt")?;
    Ok(vec![
        DesertMainOp::Box([0, -4, 0], [20, 0, 20], sandstone, sandstone),
        DesertMainOp::Box([1, 1, 1], [19, 1, 19], sandstone, sandstone),
        DesertMainOp::Box([2, 1, 2], [18, 1, 18], air, air),
        DesertMainOp::Box([2, 2, 2], [18, 2, 18], sandstone, sandstone),
        DesertMainOp::Box([3, 2, 3], [17, 2, 17], air, air),
        DesertMainOp::Box([3, 3, 3], [17, 3, 17], sandstone, sandstone),
        DesertMainOp::Box([4, 3, 4], [16, 3, 16], air, air),
        DesertMainOp::Box([4, 4, 4], [16, 4, 16], sandstone, sandstone),
        DesertMainOp::Box([5, 4, 5], [15, 4, 15], air, air),
        DesertMainOp::Box([5, 5, 5], [15, 5, 15], sandstone, sandstone),
        DesertMainOp::Box([6, 5, 6], [14, 5, 14], air, air),
        DesertMainOp::Box([6, 6, 6], [14, 6, 14], sandstone, sandstone),
        DesertMainOp::Box([7, 6, 7], [13, 6, 13], air, air),
        DesertMainOp::Box([7, 7, 7], [13, 7, 13], sandstone, sandstone),
        DesertMainOp::Box([8, 7, 8], [12, 7, 12], air, air),
        DesertMainOp::Box([8, 8, 8], [12, 8, 12], sandstone, sandstone),
        DesertMainOp::Box([9, 8, 9], [11, 8, 11], air, air),
        DesertMainOp::Box([9, 9, 9], [11, 9, 11], sandstone, sandstone),
        DesertMainOp::Box([10, 9, 10], [10, 9, 10], air, air),
        DesertMainOp::SupportGrid(sandstone),
        DesertMainOp::Box([0, 0, 0], [4, 9, 4], sandstone, air),
        DesertMainOp::Box([1, 10, 1], [3, 10, 3], sandstone, sandstone),
        DesertMainOp::Set([2, 10, 0], sandstone_stairs_north),
        DesertMainOp::Set([2, 10, 4], sandstone_stairs_south),
        DesertMainOp::Set([0, 10, 2], sandstone_stairs_east),
        DesertMainOp::Set([4, 10, 2], sandstone_stairs_west),
        DesertMainOp::Box([16, 0, 0], [20, 9, 4], sandstone, air),
        DesertMainOp::Box([17, 10, 1], [19, 10, 3], sandstone, sandstone),
        DesertMainOp::Set([18, 10, 0], sandstone_stairs_north),
        DesertMainOp::Set([18, 10, 4], sandstone_stairs_south),
        DesertMainOp::Set([16, 10, 2], sandstone_stairs_east),
        DesertMainOp::Set([20, 10, 2], sandstone_stairs_west),
        DesertMainOp::Box([8, 0, 0], [12, 4, 4], sandstone, air),
        DesertMainOp::Box([9, 1, 0], [11, 3, 4], air, air),
        DesertMainOp::Set([9, 1, 1], cut_sandstone),
        DesertMainOp::Set([9, 2, 1], cut_sandstone),
        DesertMainOp::Set([9, 3, 1], cut_sandstone),
        DesertMainOp::Set([10, 3, 1], cut_sandstone),
        DesertMainOp::Set([11, 3, 1], cut_sandstone),
        DesertMainOp::Set([11, 2, 1], cut_sandstone),
        DesertMainOp::Set([11, 1, 1], cut_sandstone),
        DesertMainOp::Box([4, 1, 1], [8, 3, 3], sandstone, air),
        DesertMainOp::Box([4, 1, 2], [8, 2, 2], air, air),
        DesertMainOp::Box([12, 1, 1], [16, 3, 3], sandstone, air),
        DesertMainOp::Box([12, 1, 2], [16, 2, 2], air, air),
        DesertMainOp::Box([5, 4, 5], [15, 4, 15], sandstone, sandstone),
        DesertMainOp::Box([9, 4, 9], [11, 4, 11], air, air),
        DesertMainOp::Box([8, 1, 8], [8, 3, 8], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([12, 1, 8], [12, 3, 8], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([8, 1, 12], [8, 3, 12], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([12, 1, 12], [12, 3, 12], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([1, 1, 5], [4, 4, 11], sandstone, sandstone),
        DesertMainOp::Box([16, 1, 5], [19, 4, 11], sandstone, sandstone),
        DesertMainOp::Box([6, 7, 9], [6, 7, 11], sandstone, sandstone),
        DesertMainOp::Box([14, 7, 9], [14, 7, 11], sandstone, sandstone),
        DesertMainOp::Box([5, 5, 9], [5, 7, 11], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([15, 5, 9], [15, 7, 11], cut_sandstone, cut_sandstone),
        DesertMainOp::Set([5, 5, 10], air),
        DesertMainOp::Set([5, 6, 10], air),
        DesertMainOp::Set([6, 6, 10], air),
        DesertMainOp::Set([15, 5, 10], air),
        DesertMainOp::Set([15, 6, 10], air),
        DesertMainOp::Set([14, 6, 10], air),
        DesertMainOp::Box([2, 4, 4], [2, 6, 4], air, air),
        DesertMainOp::Box([18, 4, 4], [18, 6, 4], air, air),
        DesertMainOp::Set([2, 4, 5], sandstone_stairs_north),
        DesertMainOp::Set([2, 3, 4], sandstone_stairs_north),
        DesertMainOp::Set([18, 4, 5], sandstone_stairs_north),
        DesertMainOp::Set([18, 3, 4], sandstone_stairs_north),
        DesertMainOp::Box([1, 1, 3], [2, 2, 3], sandstone, sandstone),
        DesertMainOp::Box([18, 1, 3], [19, 2, 3], sandstone, sandstone),
        DesertMainOp::Set([1, 1, 2], sandstone),
        DesertMainOp::Set([19, 1, 2], sandstone),
        DesertMainOp::Set([1, 2, 2], sandstone_slab),
        DesertMainOp::Set([19, 2, 2], sandstone_slab),
        DesertMainOp::Set([2, 1, 2], sandstone_stairs_west),
        DesertMainOp::Set([18, 1, 2], sandstone_stairs_east),
        DesertMainOp::Box([4, 3, 5], [4, 3, 17], sandstone, sandstone),
        DesertMainOp::Box([16, 3, 5], [16, 3, 17], sandstone, sandstone),
        DesertMainOp::Box([3, 1, 5], [4, 2, 16], air, air),
        DesertMainOp::Box([15, 1, 5], [16, 2, 16], air, air),
        DesertMainOp::Set([4, 1, 5], cut_sandstone),
        DesertMainOp::Set([4, 2, 5], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 5], cut_sandstone),
        DesertMainOp::Set([16, 2, 5], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 7], cut_sandstone),
        DesertMainOp::Set([4, 2, 7], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 7], cut_sandstone),
        DesertMainOp::Set([16, 2, 7], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 9], cut_sandstone),
        DesertMainOp::Set([4, 2, 9], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 9], cut_sandstone),
        DesertMainOp::Set([16, 2, 9], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 11], cut_sandstone),
        DesertMainOp::Set([4, 2, 11], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 11], cut_sandstone),
        DesertMainOp::Set([16, 2, 11], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 13], cut_sandstone),
        DesertMainOp::Set([4, 2, 13], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 13], cut_sandstone),
        DesertMainOp::Set([16, 2, 13], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 15], cut_sandstone),
        DesertMainOp::Set([4, 2, 15], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 15], cut_sandstone),
        DesertMainOp::Set([16, 2, 15], chiseled_sandstone),
        DesertMainOp::Set([4, 1, 17], cut_sandstone),
        DesertMainOp::Set([4, 2, 17], chiseled_sandstone),
        DesertMainOp::Set([16, 1, 17], cut_sandstone),
        DesertMainOp::Set([16, 2, 17], chiseled_sandstone),
        DesertMainOp::Set([10, 0, 7], orange_terracotta),
        DesertMainOp::Set([10, 0, 8], orange_terracotta),
        DesertMainOp::Set([9, 0, 9], orange_terracotta),
        DesertMainOp::Set([11, 0, 9], orange_terracotta),
        DesertMainOp::Set([8, 0, 10], orange_terracotta),
        DesertMainOp::Set([12, 0, 10], orange_terracotta),
        DesertMainOp::Set([7, 0, 10], orange_terracotta),
        DesertMainOp::Set([13, 0, 10], orange_terracotta),
        DesertMainOp::Set([9, 0, 11], orange_terracotta),
        DesertMainOp::Set([11, 0, 11], orange_terracotta),
        DesertMainOp::Set([10, 0, 12], orange_terracotta),
        DesertMainOp::Set([10, 0, 13], orange_terracotta),
        DesertMainOp::Set([10, 0, 10], blue_terracotta),
        DesertMainOp::Set([0, 2, 1], cut_sandstone),
        DesertMainOp::Set([0, 2, 2], orange_terracotta),
        DesertMainOp::Set([0, 2, 3], cut_sandstone),
        DesertMainOp::Set([0, 3, 1], cut_sandstone),
        DesertMainOp::Set([0, 3, 2], orange_terracotta),
        DesertMainOp::Set([0, 3, 3], cut_sandstone),
        DesertMainOp::Set([0, 4, 1], orange_terracotta),
        DesertMainOp::Set([0, 4, 2], chiseled_sandstone),
        DesertMainOp::Set([0, 4, 3], orange_terracotta),
        DesertMainOp::Set([0, 5, 1], cut_sandstone),
        DesertMainOp::Set([0, 5, 2], orange_terracotta),
        DesertMainOp::Set([0, 5, 3], cut_sandstone),
        DesertMainOp::Set([0, 6, 1], orange_terracotta),
        DesertMainOp::Set([0, 6, 2], chiseled_sandstone),
        DesertMainOp::Set([0, 6, 3], orange_terracotta),
        DesertMainOp::Set([0, 7, 1], orange_terracotta),
        DesertMainOp::Set([0, 7, 2], orange_terracotta),
        DesertMainOp::Set([0, 7, 3], orange_terracotta),
        DesertMainOp::Set([0, 8, 1], cut_sandstone),
        DesertMainOp::Set([0, 8, 2], cut_sandstone),
        DesertMainOp::Set([0, 8, 3], cut_sandstone),
        DesertMainOp::Set([20, 2, 1], cut_sandstone),
        DesertMainOp::Set([20, 2, 2], orange_terracotta),
        DesertMainOp::Set([20, 2, 3], cut_sandstone),
        DesertMainOp::Set([20, 3, 1], cut_sandstone),
        DesertMainOp::Set([20, 3, 2], orange_terracotta),
        DesertMainOp::Set([20, 3, 3], cut_sandstone),
        DesertMainOp::Set([20, 4, 1], orange_terracotta),
        DesertMainOp::Set([20, 4, 2], chiseled_sandstone),
        DesertMainOp::Set([20, 4, 3], orange_terracotta),
        DesertMainOp::Set([20, 5, 1], cut_sandstone),
        DesertMainOp::Set([20, 5, 2], orange_terracotta),
        DesertMainOp::Set([20, 5, 3], cut_sandstone),
        DesertMainOp::Set([20, 6, 1], orange_terracotta),
        DesertMainOp::Set([20, 6, 2], chiseled_sandstone),
        DesertMainOp::Set([20, 6, 3], orange_terracotta),
        DesertMainOp::Set([20, 7, 1], orange_terracotta),
        DesertMainOp::Set([20, 7, 2], orange_terracotta),
        DesertMainOp::Set([20, 7, 3], orange_terracotta),
        DesertMainOp::Set([20, 8, 1], cut_sandstone),
        DesertMainOp::Set([20, 8, 2], cut_sandstone),
        DesertMainOp::Set([20, 8, 3], cut_sandstone),
        DesertMainOp::Set([1, 2, 0], cut_sandstone),
        DesertMainOp::Set([2, 2, 0], orange_terracotta),
        DesertMainOp::Set([3, 2, 0], cut_sandstone),
        DesertMainOp::Set([1, 3, 0], cut_sandstone),
        DesertMainOp::Set([2, 3, 0], orange_terracotta),
        DesertMainOp::Set([3, 3, 0], cut_sandstone),
        DesertMainOp::Set([1, 4, 0], orange_terracotta),
        DesertMainOp::Set([2, 4, 0], chiseled_sandstone),
        DesertMainOp::Set([3, 4, 0], orange_terracotta),
        DesertMainOp::Set([1, 5, 0], cut_sandstone),
        DesertMainOp::Set([2, 5, 0], orange_terracotta),
        DesertMainOp::Set([3, 5, 0], cut_sandstone),
        DesertMainOp::Set([1, 6, 0], orange_terracotta),
        DesertMainOp::Set([2, 6, 0], chiseled_sandstone),
        DesertMainOp::Set([3, 6, 0], orange_terracotta),
        DesertMainOp::Set([1, 7, 0], orange_terracotta),
        DesertMainOp::Set([2, 7, 0], orange_terracotta),
        DesertMainOp::Set([3, 7, 0], orange_terracotta),
        DesertMainOp::Set([1, 8, 0], cut_sandstone),
        DesertMainOp::Set([2, 8, 0], cut_sandstone),
        DesertMainOp::Set([3, 8, 0], cut_sandstone),
        DesertMainOp::Set([17, 2, 0], cut_sandstone),
        DesertMainOp::Set([18, 2, 0], orange_terracotta),
        DesertMainOp::Set([19, 2, 0], cut_sandstone),
        DesertMainOp::Set([17, 3, 0], cut_sandstone),
        DesertMainOp::Set([18, 3, 0], orange_terracotta),
        DesertMainOp::Set([19, 3, 0], cut_sandstone),
        DesertMainOp::Set([17, 4, 0], orange_terracotta),
        DesertMainOp::Set([18, 4, 0], chiseled_sandstone),
        DesertMainOp::Set([19, 4, 0], orange_terracotta),
        DesertMainOp::Set([17, 5, 0], cut_sandstone),
        DesertMainOp::Set([18, 5, 0], orange_terracotta),
        DesertMainOp::Set([19, 5, 0], cut_sandstone),
        DesertMainOp::Set([17, 6, 0], orange_terracotta),
        DesertMainOp::Set([18, 6, 0], chiseled_sandstone),
        DesertMainOp::Set([19, 6, 0], orange_terracotta),
        DesertMainOp::Set([17, 7, 0], orange_terracotta),
        DesertMainOp::Set([18, 7, 0], orange_terracotta),
        DesertMainOp::Set([19, 7, 0], orange_terracotta),
        DesertMainOp::Set([17, 8, 0], cut_sandstone),
        DesertMainOp::Set([18, 8, 0], cut_sandstone),
        DesertMainOp::Set([19, 8, 0], cut_sandstone),
        DesertMainOp::Box([8, 4, 0], [12, 6, 0], cut_sandstone, cut_sandstone),
        DesertMainOp::Set([8, 6, 0], air),
        DesertMainOp::Set([12, 6, 0], air),
        DesertMainOp::Set([9, 5, 0], orange_terracotta),
        DesertMainOp::Set([10, 5, 0], chiseled_sandstone),
        DesertMainOp::Set([11, 5, 0], orange_terracotta),
        DesertMainOp::Box([8, -14, 8], [12, -11, 12], cut_sandstone, cut_sandstone),
        DesertMainOp::Box(
            [8, -10, 8],
            [12, -10, 12],
            chiseled_sandstone,
            chiseled_sandstone,
        ),
        DesertMainOp::Box([8, -9, 8], [12, -9, 12], cut_sandstone, cut_sandstone),
        DesertMainOp::Box([8, -8, 8], [12, -1, 12], sandstone, sandstone),
        DesertMainOp::Box([9, -11, 9], [11, -1, 11], air, air),
        DesertMainOp::Set([10, -11, 10], stone_pressure_plate),
        DesertMainOp::Box([9, -13, 9], [11, -13, 11], tnt, air),
        DesertMainOp::Set([8, -11, 10], air),
        DesertMainOp::Set([8, -10, 10], air),
        DesertMainOp::Set([7, -10, 10], chiseled_sandstone),
        DesertMainOp::Set([7, -11, 10], cut_sandstone),
        DesertMainOp::Set([12, -11, 10], air),
        DesertMainOp::Set([12, -10, 10], air),
        DesertMainOp::Set([13, -10, 10], chiseled_sandstone),
        DesertMainOp::Set([13, -11, 10], cut_sandstone),
        DesertMainOp::Set([10, -11, 8], air),
        DesertMainOp::Set([10, -10, 8], air),
        DesertMainOp::Set([10, -10, 7], chiseled_sandstone),
        DesertMainOp::Set([10, -11, 7], cut_sandstone),
        DesertMainOp::Set([10, -11, 12], air),
        DesertMainOp::Set([10, -10, 12], air),
        DesertMainOp::Set([10, -10, 13], chiseled_sandstone),
        DesertMainOp::Set([10, -11, 13], cut_sandstone),
    ])
}

pub(super) fn desert_cellar_stairs(
    assets: &WorldgenAssets,
    stair_coin: bool,
) -> GenerationResult<Vec<DesertCellarOp>> {
    let t = &assets.transforms;
    let sand = default_state(t, "minecraft:sand")?;
    let sandstone = default_state(t, "minecraft:sandstone")?;
    let sandstone_stairs_counterclockwise_90 = t
        .rotate(
            default_state(t, "minecraft:sandstone_stairs")?,
            BlockRotation::Counterclockwise90,
        )
        .ok_or_else(|| invalid("pyramid stair rotation"))?;
    Ok(vec![
        DesertCellarOp::Set([13, -1, 17], sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([14, -2, 17], sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([15, -3, 17], sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([12, 0, 17], sand),
        DesertCellarOp::Set([13, 0, 17], sand),
        DesertCellarOp::Set([14, 0, 17], sand),
        DesertCellarOp::Set([15, 0, 17], sand),
        DesertCellarOp::Set([16, 0, 17], sand),
        DesertCellarOp::Set([14, -1, 17], sand),
        DesertCellarOp::Set([15, -1, 17], if stair_coin { sand } else { sandstone }),
        DesertCellarOp::Set([16, -1, 17], if stair_coin { sandstone } else { sand }),
        DesertCellarOp::Set([15, -2, 17], sand),
        DesertCellarOp::Set([16, -2, 17], sandstone),
        DesertCellarOp::Set([16, -3, 17], sand),
    ])
}

pub(super) fn desert_cellar_room(assets: &WorldgenAssets) -> GenerationResult<Vec<DesertCellarOp>> {
    let t = &assets.transforms;
    let blue_terracotta = default_state(t, "minecraft:blue_terracotta")?;
    let chiseled_sandstone = default_state(t, "minecraft:chiseled_sandstone")?;
    let cut_sandstone = default_state(t, "minecraft:cut_sandstone")?;
    let orange_terracotta = default_state(t, "minecraft:orange_terracotta")?;
    Ok(vec![
        DesertCellarOp::Box(
            [13, -3, 10],
            [13, -3, 15],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [19, -3, 10],
            [19, -3, 15],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -3, 10],
            [19, -3, 11],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -3, 16],
            [19, -3, 16],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -2, 10],
            [13, -2, 15],
            chiseled_sandstone,
            chiseled_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [19, -2, 10],
            [19, -2, 15],
            chiseled_sandstone,
            chiseled_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -2, 10],
            [19, -2, 11],
            chiseled_sandstone,
            chiseled_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -2, 16],
            [19, -2, 16],
            chiseled_sandstone,
            chiseled_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -1, 10],
            [13, -1, 15],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [19, -1, 10],
            [19, -1, 15],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -1, 10],
            [19, -1, 11],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Box(
            [13, -1, 16],
            [19, -1, 16],
            cut_sandstone,
            cut_sandstone,
            true,
        ),
        DesertCellarOp::Candidate([14, -3, 11], [18, -1, 15]),
        DesertCellarOp::Roof([14, 0, 11], [18, 0, 15]),
        DesertCellarOp::Set([16, -4, 13], blue_terracotta),
        DesertCellarOp::Set([17, -4, 12], orange_terracotta),
        DesertCellarOp::Set([17, -4, 14], orange_terracotta),
        DesertCellarOp::Set([15, -4, 12], orange_terracotta),
        DesertCellarOp::Set([15, -4, 14], orange_terracotta),
        DesertCellarOp::Set([18, -4, 13], orange_terracotta),
        DesertCellarOp::Set([14, -4, 13], orange_terracotta),
        DesertCellarOp::Set([16, -4, 15], orange_terracotta),
        DesertCellarOp::Set([16, -4, 11], orange_terracotta),
        DesertCellarOp::Set([19, -4, 13], orange_terracotta),
        DesertCellarOp::Candidate([19, -3, 13], [19, -3, 13]),
        DesertCellarOp::Candidate([19, -2, 13], [19, -2, 13]),
        DesertCellarOp::Set([20, -3, 13], cut_sandstone),
        DesertCellarOp::Set([20, -2, 13], chiseled_sandstone),
        DesertCellarOp::Set([13, -4, 13], orange_terracotta),
        DesertCellarOp::Candidate([13, -3, 13], [13, -3, 13]),
        DesertCellarOp::Candidate([13, -2, 13], [13, -2, 13]),
        DesertCellarOp::Set([12, -3, 13], cut_sandstone),
        DesertCellarOp::Set([12, -2, 13], chiseled_sandstone),
        DesertCellarOp::Set([16, -4, 16], orange_terracotta),
        DesertCellarOp::Candidate([16, -3, 16], [16, -3, 16]),
        DesertCellarOp::Candidate([16, -2, 16], [16, -2, 16]),
        DesertCellarOp::Set([16, -4, 10], orange_terracotta),
        DesertCellarOp::Candidate([16, -3, 10], [16, -3, 10]),
        DesertCellarOp::Candidate([16, -2, 10], [16, -2, 10]),
        DesertCellarOp::Set([16, -3, 9], cut_sandstone),
        DesertCellarOp::Set([16, -2, 9], chiseled_sandstone),
    ])
}

#[derive(Debug, Clone, Copy)]
pub struct DesertPyramidStart {
    anchor: [i32; 2],
    direction: PieceDirection,
}
#[derive(Debug, Clone, Copy, Default)]
pub struct DesertPyramidProgress {
    /// Native HPos and actual moved bounding-box origin differ by 0..2.
    pub height_position: Option<i32>,
    pub origin_y: Option<i32>,
    pub chests: [bool; 4],
}
#[derive(Debug, Clone)]
pub struct DesertChestIntent {
    pub direction_id: usize,
    pub loot: LootAssignment,
}
#[derive(Debug, Clone, Copy)]
pub struct DesertArchaeologyIntent {
    pub position: [i32; 3],
    pub loot_table: &'static str,
    pub loot_seed: i64,
}
#[derive(Debug)]
pub struct DesertPyramidMain {
    start: DesertPyramidStart,
    clip: ChunkClip,
    progress: DesertPyramidProgress,
    origin: [i32; 3],
    pub blocks: Vec<BlockPlacement>,
    pub chests: Vec<DesertChestIntent>,
    pending: BTreeSet<usize>,
}
#[derive(Debug)]
pub struct DesertPyramidCellar {
    pub blocks: Vec<BlockPlacement>,
    pub archaeology_blocks: Vec<BlockPlacement>,
    pub archaeology: Vec<DesertArchaeologyIntent>,
    pub progress: DesertPyramidProgress,
}
impl DesertPyramidStart {
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
        sea: i32,
        column_can_be_valid: bool,
        mut first_occupied: impl FnMut(i32, i32) -> GenerationResult<i32>,
    ) -> GenerationResult<Option<Self>> {
        structure_definition(
            assets,
            "minecraft:desert_pyramid",
            "minecraft:desert_pyramid",
        )?;
        if !column_can_be_valid {
            return Ok(None);
        }
        let [x, z] = dimension_chunk_origin(cx, cz)?;
        let x2 = add(x, 21)?;
        let z2 = add(z, 21)?;
        let mut low = i32::MAX;
        for (a, b) in [(x, z), (x, z2), (x2, z), (x2, z2)] {
            low = low.min(first_occupied(a, b)?);
        }
        if low < sea {
            return Ok(None);
        }
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        Ok(Some(Self {
            anchor: [x, z],
            direction: PieceDirection::random(&mut rng)?,
        }))
    }
    /// DesertPyramidPiece.postProcess consumes decoration nextInt(3)
    /// even when HPos is already persisted. The lowest ground search
    /// covers the full piece, not only the current chunk.
    pub fn begin_chunk(
        &self,
        assets: &WorldgenAssets,
        clip: ChunkClip,
        mut progress: DesertPyramidProgress,
        mut next_int: impl FnMut(u32) -> GenerationResult<u32>,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        mut support: impl FnMut([i32; 3]) -> GenerationResult<StructureSupportBlock>,
    ) -> GenerationResult<DesertPyramidMain> {
        let draw = next_int(3)?;
        require(draw < 3, "invalid native desert decoration draw")?;
        let [x, z] = self.anchor;
        let origin_y = match (progress.height_position, progress.origin_y) {
            (Some(h), Some(y)) if h >= 0 => {
                require(
                    (0..=2).contains(&(i64::from(h) - i64::from(y))),
                    "invalid persisted pyramid ground",
                )?;
                y
            }
            (None, None) | (Some(_), Some(_)) => {
                let mut lowest = clip.max_y_exclusive;
                for zz in z..=add(z, 20)? {
                    for xx in x..=add(x, 20)? {
                        let h = height(StructureHeightmap::MotionBlockingNoLeaves, xx, zz)?;
                        require(
                            h >= clip.min_y && h <= clip.max_y_exclusive,
                            "desert heightmap outside dimension",
                        )?;
                        lowest = lowest.min(h);
                    }
                }
                let y = add(lowest, -(draw as i32))?;
                progress.height_position = Some(lowest);
                progress.origin_y = Some(y);
                y
            }
            _ => return Err(invalid("partial persisted pyramid ground")),
        };
        let origin = [x, origin_y, z];
        let t = &assets.transforms;
        let mut blocks = Vec::new();
        let mut put = |local: [i32; 3], state: u32| -> GenerationResult<()> {
            let p = self.direction.world(origin, 21, 21, local)?;
            if clip.contains(p) {
                blocks.push(BlockPlacement {
                    position: p,
                    state: self.direction.state(t, state)?,
                    operation: BlockPlanOperation::Set,
                });
            }
            Ok(())
        };
        for op in desert_main_geometry(assets)? {
            match op {
                DesertMainOp::Set(p, state) => put(p, state)?,
                DesertMainOp::Box(a, b, outer, inner) => {
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let edge = x == a[0]
                                    || x == b[0]
                                    || y == a[1]
                                    || y == b[1]
                                    || z == a[2]
                                    || z == b[2];
                                put([x, y, z], if edge { outer } else { inner })?;
                            }
                        }
                    }
                }
                DesertMainOp::SupportGrid(state) => {
                    for x in 0..=20 {
                        for z in 0..=20 {
                            let mut local = [x, -5, z];
                            let mut p = self.direction.world(origin, 21, 21, local)?;
                            if !clip.contains(p) {
                                continue;
                            }
                            while p[1] > clip.min_y + 1 {
                                let prior = support(p)?;
                                let name = state_name(t, prior.state)?;
                                if !prior.liquid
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
                                put(local, state)?;
                                local[1] -= 1;
                                p[1] -= 1;
                            }
                        }
                    }
                }
            }
        }
        let mut chests = Vec::new();
        let mut pending = BTreeSet::new();
        // Direction.Plane.HORIZONTAL traversal NORTH,EAST,SOUTH,WEST;
        // native persistent Direction.get2DDataValue is 2,3,0,1.
        for (index, local) in [
            (2, [10, -11, 8]),
            (3, [12, -11, 10]),
            (0, [10, -11, 12]),
            (1, [8, -11, 10]),
        ] {
            let p = self.direction.world(origin, 21, 21, local)?;
            if !progress.chests[index] && clip.contains(p) {
                chests.push(DesertChestIntent {
                    direction_id: index,
                    loot: LootAssignment {
                        position: p,
                        loot_table: "minecraft:chests/desert_pyramid",
                    },
                });
                pending.insert(index);
            }
        }
        Ok(DesertPyramidMain {
            start: *self,
            clip,
            progress,
            origin,
            blocks,
            chests,
            pending,
        })
    }
}
impl DesertPyramidMain {
    /// Consume real native createChest results in their original order.
    /// The native owner handles reorientation/BE creation and conditionally
    /// consumes decoration RNG nextLong. Do not manufacture success.
    pub fn complete_chest(
        &mut self,
        direction_id: usize,
        position: [i32; 3],
        placed: bool,
    ) -> GenerationResult<()> {
        let next = self
            .chests
            .iter()
            .find(|row| self.pending.contains(&row.direction_id))
            .ok_or_else(|| invalid("no pending desert chest"))?;
        require(
            next.direction_id == direction_id && next.loot.position == position,
            "desert chest receipt mismatch",
        )?;
        self.progress.chests[direction_id] = placed;
        self.pending.remove(&direction_id);
        Ok(())
    }
    /// Invoke after the main blocks and all actual chest attempts. The
    /// cellar's stair boolean and roof floats come from WorldGenLevel's
    /// random source (not the structure decoration random source).
    pub fn finish_cellar(
        self,
        assets: &WorldgenAssets,
        world_seed: i64,
        stair_coin: bool,
        mut world_next_float: impl FnMut() -> GenerationResult<f32>,
        mut terrain: impl FnMut([i32; 3]) -> GenerationResult<u32>,
    ) -> GenerationResult<DesertPyramidCellar> {
        require(
            self.pending.is_empty(),
            "desert chest receipts still pending",
        )?;
        let t = &assets.transforms;
        let sand = default_state(t, "minecraft:sand")?;
        let sandstone = default_state(t, "minecraft:sandstone")?;
        let suspicious = default_state(t, "minecraft:suspicious_sand")?;
        let mut ops = desert_cellar_stairs(assets, stair_coin)?;
        ops.extend(desert_cellar_room(assets)?);
        let mut out = DesertPyramidCellar {
            blocks: Vec::new(),
            archaeology_blocks: Vec::new(),
            archaeology: Vec::new(),
            progress: self.progress,
        };
        let mut candidates = BTreeSet::<(i32, i32, i32)>::new();
        let mut roof_pick = None;
        let world = |p| self.start.direction.world(self.origin, 21, 21, p);
        let mut staged = BTreeMap::<[i32; 3], u32>::new();
        fn emit(
            out: &mut Vec<BlockPlacement>,
            staged: &mut BTreeMap<[i32; 3], u32>,
            p: [i32; 3],
            state: u32,
        ) {
            staged.insert(p, state);
            out.push(BlockPlacement {
                position: p,
                state,
                operation: BlockPlanOperation::Set,
            });
        }
        for op in ops {
            match op {
                DesertCellarOp::Set(p, state) => {
                    let p = world(p)?;
                    if self.clip.contains(p) {
                        emit(
                            &mut out.blocks,
                            &mut staged,
                            p,
                            self.start.direction.state(t, state)?,
                        );
                    }
                }
                DesertCellarOp::Box(a, b, outer, inner, skip_air) => {
                    let outer = self.start.direction.state(t, outer)?;
                    let inner = self.start.direction.state(t, inner)?;
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let p = world([x, y, z])?;
                                if !self.clip.contains(p) {
                                    continue;
                                }
                                if skip_air {
                                    let old = if let Some(&v) = staged.get(&p) {
                                        v
                                    } else {
                                        terrain(p)?
                                    };
                                    if matches!(
                                        state_name(t, old)?,
                                        "minecraft:air"
                                            | "minecraft:cave_air"
                                            | "minecraft:void_air"
                                    ) {
                                        continue;
                                    }
                                }
                                let edge = x == a[0]
                                    || x == b[0]
                                    || y == a[1]
                                    || y == b[1]
                                    || z == a[2]
                                    || z == b[2];
                                emit(
                                    &mut out.blocks,
                                    &mut staged,
                                    p,
                                    if edge { outer } else { inner },
                                );
                            }
                        }
                    }
                }
                DesertCellarOp::Candidate(a, b) => {
                    for y in a[1]..=b[1] {
                        for x in a[0]..=b[0] {
                            for z in a[2]..=b[2] {
                                let [x, y, z] = world([x, y, z])?;
                                candidates.insert((y, z, x));
                            }
                        }
                    }
                }
                DesertCellarOp::Roof(a, b) => {
                    for x in a[0]..=b[0] {
                        for z in a[2]..=b[2] {
                            let f = world_next_float()?;
                            require(
                                f.is_finite() && (0.0..1.0).contains(&f),
                                "invalid native cellar roof random float",
                            )?;
                            let p = world([x, a[1], z])?;
                            if self.clip.contains(p) {
                                emit(
                                    &mut out.blocks,
                                    &mut staged,
                                    p,
                                    if f < 0.33 { sandstone } else { sand },
                                );
                            }
                        }
                    }
                    let mut root = LegacyWorldgenRandom::from_seed(world_seed);
                    let mut rng = LegacyWorldgenRandom::from_seed(
                        root.next_long() ^ template_position_seed(world(a)?),
                    );
                    let x = rng.next_between(a[0], b[0])?;
                    let z = rng.next_between(a[2], b[2])?;
                    require(roof_pick.is_none(), "duplicate desert roof candidate")?;
                    roof_pick = Some(world([x, a[1], z])?);
                }
            }
        }
        // Structure.afterPlace: sort unique candidates by Vec3i.compareTo
        // (Y,Z,X), shuffle with world-seeded positional RNG at piece bbox
        // center, then choose 5..7 (nextInt(5,8), exclusive upper bound).
        let center = shifted(self.origin, [10, 7, 10])?;
        let mut root = LegacyWorldgenRandom::from_seed(world_seed);
        let mut rng =
            LegacyWorldgenRandom::from_seed(root.next_long() ^ template_position_seed(center));
        let mut positions: Vec<_> = candidates.into_iter().map(|(y, z, x)| [x, y, z]).collect();
        for n in (2..=positions.len()).rev() {
            let i = rng.next_int(n as u32)? as usize;
            positions.swap(n - 1, i);
        }
        let count = positions.len().min(5 + rng.next_int(3)? as usize);
        let mut brush = |p: [i32; 3]| {
            let [x, y, z] = p;
            let packed = ((i64::from(x) & 0x3ffffff) << 38)
                | ((i64::from(z) & 0x3ffffff) << 12)
                | (i64::from(y) & 0xfff);
            out.archaeology_blocks.push(BlockPlacement {
                position: p,
                state: suspicious,
                operation: BlockPlanOperation::Set,
            });
            out.archaeology.push(DesertArchaeologyIntent {
                position: p,
                loot_table: "minecraft:archaeology/desert_pyramid",
                loot_seed: packed,
            });
        };
        let roof = roof_pick.ok_or_else(|| invalid("missing actual desert roof candidate"))?;
        if self.clip.contains(roof) {
            brush(roof);
        }
        for &p in &positions[..count] {
            if self.clip.contains(p) {
                brush(p);
            }
        }
        // All remaining locations are ordinary sand in the same shuffled
        // order. Selection count is global, then clipping is applied.
        for &p in &positions[count..] {
            if self.clip.contains(p) {
                out.archaeology_blocks.push(BlockPlacement {
                    position: p,
                    state: sand,
                    operation: BlockPlanOperation::Set,
                });
            }
        }
        Ok(out)
    }
}

impl JungleLootIntent {
    /// After a genuine new native dispenser BE creation, use the same
    /// live decoration RNG nextLong; chest orientation remains the native
    /// StructurePiece.reorient action, not a fixed-direction substitute.
    pub fn stamp_created_container(
        &self,
        nbt: &mut NbtCompound,
        next_long: impl FnOnce() -> i64,
    ) -> GenerationResult<()> {
        if self.dispenser_state.is_none() {
            return LootAssignment {
                position: self.position,
                loot_table: self.loot_table,
            }
            .stamp_created_chest(nbt, next_long);
        }
        require(
            nbt.get_str("id") == Some("minecraft:dispenser")
                && nbt.get_int("x") == Some(self.position[0])
                && nbt.get_int("y") == Some(self.position[1])
                && nbt.get_int("z") == Some(self.position[2]),
            "new native dispenser identity",
        )?;
        use arrow_protocol::nbt::NbtTag;
        require(
            nbt.get("LootTable").is_none()
                && nbt.get("LootTableSeed").is_none()
                && nbt
                    .get("Items")
                    .is_none_or(|v| matches!(v,NbtTag::List(items)if items.is_empty())),
            "loot already set or dispenser nonempty",
        )?;
        let seed = next_long();
        nbt.insert("LootTable", NbtTag::String(self.loot_table.to_owned()));
        if seed != 0 {
            nbt.insert("LootTableSeed", NbtTag::Long(seed));
        }
        Ok(())
    }
}
impl DesertArchaeologyIntent {
    /// BrushableBlockEntity.setLootTable's exact positional seed, applied
    /// only to the actual newly created matching native block entity.
    pub fn stamp_created_brushable(&self, nbt: &mut NbtCompound) -> GenerationResult<()> {
        require(
            nbt.get_str("id") == Some("minecraft:brushable_block")
                && nbt.get_int("x") == Some(self.position[0])
                && nbt.get_int("y") == Some(self.position[1])
                && nbt.get_int("z") == Some(self.position[2]),
            "new native brushable block identity",
        )?;
        use arrow_protocol::nbt::NbtTag;
        require(
            nbt.get("LootTable").is_none() && nbt.get("LootTableSeed").is_none(),
            "brushable loot already set",
        )?;
        nbt.insert("LootTable", NbtTag::String(self.loot_table.to_owned()));
        if self.loot_seed != 0 {
            nbt.insert("LootTableSeed", NbtTag::Long(self.loot_seed));
        }
        Ok(())
    }
}
