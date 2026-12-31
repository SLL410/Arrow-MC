use super::*;
use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms};
use crate::worldgen::{
    CompiledDensityGraph, DensityCursor, DimensionMaterialPoint, DimensionMaterialProgram,
    NoiseSettings, WorldgenAssets,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy)]
pub struct SwampHutStart {
    anchor_x: i32,
    anchor_z: i32,
    direction: PieceDirection,
}
#[derive(Debug, Clone, Copy)]
pub struct StructureSupportBlock {
    pub state: u32,
    pub liquid: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct HutEntityIntent {
    pub entity: &'static str,
    pub position: [f64; 3],
    pub persistent: bool,
    /// Native piece must mark Witch/Cat attempted before creation; this
    /// is not a success receipt or a repeat spawn on a later chunk pass.
    pub once_flag: &'static str,
    /// Official cats_spawn_as_black contains minecraft:swamp_hut.
    pub black_cat_structure_tag: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct SwampHutProgress {
    pub previous_ground: Option<i32>,
    pub witch_attempted: bool,
    pub cat_attempted: bool,
}
#[derive(Debug)]
pub struct SwampHutPlan {
    pub ground_y: i32,
    pub block_writes: Vec<BlockPlacement>,
    pub shape_postprocess: BTreeSet<[i32; 3]>,
    pub entities: Vec<HutEntityIntent>,
}
impl SwampHutStart {
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
    ) -> GenerationResult<Self> {
        structure_definition(assets, "minecraft:swamp_hut", "minecraft:swamp_hut")?;
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        Ok(Self {
            anchor_x: chunk_min(cx)?,
            anchor_z: chunk_min(cz)?,
            direction: PieceDirection::random(&mut rng)?,
        })
    }
    /// Direct SwampHutPiece.postProcess block geometry from the official
    /// bytecode: 11 filled boxes, 10 fixture/opening blocks, 4 actual stair
    /// roof strips, 4 outer-corner stairs, plus four downward support posts.
    pub fn plan(
        &self,
        assets: &WorldgenAssets,
        clip: ChunkClip,
        progress: SwampHutProgress,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        mut support: impl FnMut([i32; 3]) -> GenerationResult<StructureSupportBlock>,
    ) -> GenerationResult<Option<SwampHutPlan>> {
        let SwampHutProgress {
            previous_ground,
            witch_attempted,
            cat_attempted,
        } = progress;
        let (span_x, span_z) = self.direction.spans(7, 9);
        let min_x = self.anchor_x;
        let min_z = self.anchor_z;
        let max_x = add(min_x, span_x - 1)?;
        let max_z = add(min_z, span_z - 1)?;
        let ground = if let Some(value) = previous_ground {
            require(value >= 0, "invalid persisted hut ground")?;
            value
        } else {
            let mut sum = 0i64;
            let mut count = 0i64;
            for z in min_z..=max_z {
                for x in min_x..=max_x {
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
            ground >= clip.min_y
                && ground < clip.max_y_exclusive
                && i64::from(clip.max_y_exclusive) - i64::from(clip.min_y) <= 4096,
            "hut ground bound",
        )?;
        let origin = [self.anchor_x, ground, self.anchor_z];
        let mut out = SwampHutPlan {
            ground_y: ground,
            block_writes: Vec::new(),
            shape_postprocess: BTreeSet::new(),
            entities: Vec::new(),
        };
        let plank = default_state(&assets.transforms, "minecraft:spruce_planks")?;
        let log = default_state(&assets.transforms, "minecraft:oak_log")?;
        let fence = default_state(&assets.transforms, "minecraft:oak_fence")?;
        let air = default_state(&assets.transforms, "minecraft:air")?;
        let pot = default_state(&assets.transforms, "minecraft:potted_red_mushroom")?;
        let table = default_state(&assets.transforms, "minecraft:crafting_table")?;
        let cauldron = default_state(&assets.transforms, "minecraft:cauldron")?;
        let stairs = |facing: &str, shape: &str| {
            state_with(
                &assets.transforms,
                "minecraft:spruce_stairs",
                &[("facing", facing), ("shape", shape)],
            )
        };
        let mut place = |point: [i32; 3], state: u32| -> GenerationResult<()> {
            let p = self.direction.world(origin, 7, 9, point)?;
            if clip.contains(p) {
                let state = self.direction.state(&assets.transforms, state)?;
                out.block_writes.push(BlockPlacement {
                    position: p,
                    state,
                    operation: BlockPlanOperation::Set,
                });
                if state_name(&assets.transforms, state)? == "minecraft:oak_fence" {
                    out.shape_postprocess.insert(p);
                }
            }
            Ok(())
        };
        let mut fill = |a: [i32; 3], b: [i32; 3], state: u32| -> GenerationResult<()> {
            for y in a[1]..=b[1] {
                for x in a[0]..=b[0] {
                    for z in a[2]..=b[2] {
                        place([x, y, z], state)?;
                    }
                }
            }
            Ok(())
        };
        for (a, b, state) in [
            ([1, 1, 1], [5, 1, 7], plank),
            ([1, 4, 2], [5, 4, 7], plank),
            ([2, 1, 0], [4, 1, 0], plank),
            ([2, 2, 2], [3, 3, 2], plank),
            ([1, 2, 3], [1, 3, 6], plank),
            ([5, 2, 3], [5, 3, 6], plank),
            ([2, 2, 7], [4, 3, 7], plank),
            ([1, 0, 2], [1, 3, 2], log),
            ([5, 0, 2], [5, 3, 2], log),
            ([1, 0, 7], [1, 3, 7], log),
            ([5, 0, 7], [5, 3, 7], log),
        ] {
            fill(a, b, state)?;
        }
        // Release the temporary closure before inserting the ordered fixtures.
        for (p, state) in [
            ([2, 3, 2], fence),
            ([3, 3, 7], fence),
            ([1, 3, 4], air),
            ([5, 3, 4], air),
            ([5, 3, 5], air),
            ([1, 3, 5], pot),
            ([3, 2, 6], table),
            ([4, 2, 6], cauldron),
            ([1, 2, 1], fence),
            ([5, 2, 1], fence),
        ] {
            place(p, state)?;
        }
        let north = stairs("north", "straight")?;
        let east = stairs("east", "straight")?;
        let west = stairs("west", "straight")?;
        let south = stairs("south", "straight")?;
        for (a, b, state) in [
            ([0, 4, 1], [6, 4, 1], north),
            ([0, 4, 2], [0, 4, 7], east),
            ([6, 4, 2], [6, 4, 7], west),
            ([0, 4, 8], [6, 4, 8], south),
        ] {
            for y in a[1]..=b[1] {
                for x in a[0]..=b[0] {
                    for z in a[2]..=b[2] {
                        place([x, y, z], state)?;
                    }
                }
            }
        }
        for (p, facing, shape) in [
            ([0, 4, 1], "north", "outer_right"),
            ([6, 4, 1], "north", "outer_left"),
            ([0, 4, 8], "south", "outer_left"),
            ([6, 4, 8], "south", "outer_right"),
        ] {
            place(p, stairs(facing, shape)?)?;
        }
        // Native fillColumnDown uses original log default state without
        // directional transformation, stops at minY + 1 or first solid.
        for z in [2, 7] {
            for x in [1, 5] {
                let mut p = self.direction.world(origin, 7, 9, [x, -1, z])?;
                if !clip.contains(p) {
                    continue;
                }
                loop {
                    let b = support(p)?;
                    let name = state_name(&assets.transforms, b.state)?;
                    let replaceable = b.liquid
                        || matches!(
                            name,
                            "minecraft:air"
                                | "minecraft:cave_air"
                                | "minecraft:void_air"
                                | "minecraft:glow_lichen"
                                | "minecraft:seagrass"
                                | "minecraft:tall_seagrass"
                        );
                    if !replaceable || p[1] <= clip.min_y + 1 {
                        break;
                    }
                    out.block_writes.push(BlockPlacement {
                        position: p,
                        state: log,
                        operation: BlockPlanOperation::Set,
                    });
                    p[1] -= 1;
                }
            }
        }
        let anchor = self.direction.world(origin, 7, 9, [2, 2, 5])?;
        if clip.contains(anchor) {
            let position = [
                f64::from(anchor[0]) + 0.5,
                f64::from(anchor[1]),
                f64::from(anchor[2]) + 0.5,
            ];
            if !witch_attempted {
                out.entities.push(HutEntityIntent {
                    entity: "minecraft:witch",
                    position,
                    persistent: true,
                    once_flag: "Witch",
                    black_cat_structure_tag: false,
                });
            }
            if !cat_attempted {
                out.entities.push(HutEntityIntent {
                    entity: "minecraft:cat",
                    position,
                    persistent: true,
                    once_flag: "Cat",
                    black_cat_structure_tag: true,
                });
            }
        }
        Ok(Some(out))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PieceBounds {
    min: [i32; 3],
    max: [i32; 3],
}
impl PieceBounds {
    fn from_corners(a: [i32; 3], b: [i32; 3]) -> Self {
        Self {
            min: std::array::from_fn(|i| a[i].min(b[i])),
            max: std::array::from_fn(|i| a[i].max(b[i])),
        }
    }
    fn intersects(self, other: Self) -> bool {
        (0..3).all(|i| self.min[i] <= other.max[i] && other.min[i] <= self.max[i])
    }
}
#[derive(Debug, Clone)]
pub struct EndCityPiecePlan {
    pub piece: TemplatePiecePlan,
    pub generation_depth: i32,
    bounds: PieceBounds,
}
#[derive(Debug)]
pub struct EndCityStart {
    pub pieces: Vec<EndCityPiecePlan>,
    pub tower_attached: bool,
    pub rejected_branches: usize,
}
#[derive(Clone, Copy)]
pub(super) enum CitySection {
    House,
    Tower,
    Bridge,
    FatTower,
}
pub(super) struct EndCityBuilder<'a> {
    assets: &'a WorldgenAssets,
    rng: LegacyWorldgenRandom,
    ship_created: bool,
    rejected_branches: usize,
}
pub(super) fn rotate_by(a: BlockRotation, b: BlockRotation) -> BlockRotation {
    [
        BlockRotation::None,
        BlockRotation::Clockwise90,
        BlockRotation::Clockwise180,
        BlockRotation::Counterclockwise90,
    ][(a as usize + b as usize) % 4]
}
impl EndCityBuilder<'_> {
    const TOWER_BRIDGES: [(BlockRotation, [i32; 3]); 4] = [
        (BlockRotation::None, [1, -1, 0]),
        (BlockRotation::Clockwise90, [6, -1, 1]),
        (BlockRotation::Counterclockwise90, [0, -1, 5]),
        (BlockRotation::Clockwise180, [5, -1, 6]),
    ];
    const FAT_BRIDGES: [(BlockRotation, [i32; 3]); 4] = [
        (BlockRotation::None, [4, -1, 0]),
        (BlockRotation::Clockwise90, [12, -1, 4]),
        (BlockRotation::Counterclockwise90, [0, -1, 8]),
        (BlockRotation::Clockwise180, [8, -1, 12]),
    ];
    fn coin(&mut self) -> bool {
        self.rng.next_bits(1) != 0
    }
    fn root_piece(
        &self,
        out: &mut Vec<EndCityPiecePlan>,
        origin: [i32; 3],
        name: &str,
        rotation: BlockRotation,
        overwrite: bool,
    ) -> GenerationResult<EndCityPiecePlan> {
        require(out.len() < 262_144, "End city piece admission limit")?;
        let transform = TemplateTransform {
            origin,
            pivot: [0, 0, 0],
            mirror: BlockMirror::None,
            rotation,
        };
        let id = format!("minecraft:end_city/{name}");
        let t = self.assets.templates.get(&id)?;
        require(
            t.palettes.len() == 1 && t.size.iter().all(|&v| v > 0 && v <= 64),
            "End city template size",
        )?;
        let end = transform.block([t.size[0] - 1, t.size[1] - 1, t.size[2] - 1])?;
        let piece = EndCityPiecePlan {
            piece: make_template_piece(
                self.assets,
                &id,
                transform,
                if overwrite {
                    TemplateIgnoreMode::StructureBlock
                } else {
                    TemplateIgnoreMode::StructureAndAir
                },
                TemplateLiquidMode::ApplyNativeWaterlogging,
            )?,
            generation_depth: 0,
            bounds: PieceBounds::from_corners(origin, end),
        };
        out.push(piece.clone());
        Ok(piece)
    }
    fn add(
        &self,
        out: &mut Vec<EndCityPiecePlan>,
        parent: &EndCityPiecePlan,
        offset: [i32; 3],
        name: &str,
        rotation: BlockRotation,
        overwrite: bool,
    ) -> GenerationResult<EndCityPiecePlan> {
        // calculateConnectedPosition(parent settings, offset, child settings,
        // ZERO): child pivot and mirror are zero/none, so parent rotation of
        // offset defines child origin.
        self.root_piece(
            out,
            parent.piece.transform.block(offset)?,
            name,
            rotation,
            overwrite,
        )
    }
    fn recursive(
        &mut self,
        out: &mut Vec<EndCityPiecePlan>,
        section: CitySection,
        depth: i32,
        parent: &EndCityPiecePlan,
        offset: Option<[i32; 3]>,
    ) -> GenerationResult<bool> {
        if depth > 8 {
            self.rejected_branches += 1;
            return Ok(false);
        }
        let mut children = Vec::new();
        let generated = self.section(&mut children, section, depth, parent, offset)?;
        if !generated {
            self.rejected_branches += 1;
            return Ok(false);
        }
        let generation_depth = self.rng.next_bits(32) as i32;
        // Native uses FIRST intersecting old piece in ordered list, with
        // parent generation-depth matching. Do not replace this with a
        // merged-AABB or an arbitrary overlap-epsilon rule.
        for child in &mut children {
            child.generation_depth = generation_depth;
            if let Some(old) = out.iter().find(|old| old.bounds.intersects(child.bounds))
                && old.generation_depth != parent.generation_depth
            {
                self.rejected_branches += 1;
                return Ok(false);
            }
        }
        require(
            out.len()
                .checked_add(children.len())
                .is_some_and(|n| n <= 262_144),
            "End city branch size",
        )?;
        out.extend(children);
        Ok(true)
    }
    fn bridge_children(
        &mut self,
        out: &mut Vec<EndCityPiecePlan>,
        parent: &EndCityPiecePlan,
        depth: i32,
        offsets: &[(BlockRotation, [i32; 3]); 4],
    ) -> GenerationResult<()> {
        let rot = parent.piece.transform.rotation;
        for &(turn, p) in offsets {
            if self.coin() {
                let child = self.add(out, parent, p, "bridge_end", rotate_by(rot, turn), true)?;
                // A rejected optional bridge leaves its initial bridge_end
                // piece; recursive() records the actual rejected branch.
                if !self.recursive(out, CitySection::Bridge, depth + 1, &child, None)? {
                    continue;
                }
            }
        }
        Ok(())
    }
    fn section(
        &mut self,
        out: &mut Vec<EndCityPiecePlan>,
        section: CitySection,
        depth: i32,
        parent: &EndCityPiecePlan,
        offset: Option<[i32; 3]>,
    ) -> GenerationResult<bool> {
        let rot = parent.piece.transform.rotation;
        match section {
            CitySection::House => {
                let p = offset.ok_or_else(|| invalid("missing house tower connection offset"))?;
                let mut current = self.add(out, parent, p, "base_floor", rot, true)?;
                let floors = self.rng.next_int(3)?;
                if floors == 0 {
                    self.add(out, &current, [-1, 4, -1], "base_roof", rot, true)?;
                    return Ok(true);
                }
                current = self.add(out, &current, [-1, 0, -1], "second_floor_2", rot, false)?;
                if floors == 1 {
                    current = self.add(out, &current, [-1, 8, -1], "second_roof", rot, false)?;
                } else {
                    current = self.add(out, &current, [-1, 4, -1], "third_floor_2", rot, false)?;
                    current = self.add(out, &current, [-1, 8, -1], "third_roof", rot, true)?;
                }
                if !self.recursive(out, CitySection::Tower, depth + 1, &current, None)? {
                    return Ok(true);
                }
                Ok(true)
            }
            CitySection::Tower => {
                let p = [
                    3 + self.rng.next_int(2)? as i32,
                    -3,
                    3 + self.rng.next_int(2)? as i32,
                ];
                let mut top = self.add(out, parent, p, "tower_base", rot, true)?;
                top = self.add(out, &top, [0, 7, 0], "tower_piece", rot, true)?;
                let mut bridge_head = if self.rng.next_int(3)? == 0 {
                    Some(top.clone())
                } else {
                    None
                };
                let floors = 1 + self.rng.next_int(3)?;
                for i in 0..floors {
                    top = self.add(out, &top, [0, 4, 0], "tower_piece", rot, true)?;
                    if i < floors - 1 && self.coin() {
                        bridge_head = Some(top.clone());
                    }
                }
                if let Some(head) = bridge_head {
                    self.bridge_children(out, &head, depth, &Self::TOWER_BRIDGES)?;
                    self.add(out, &top, [-1, 4, -1], "tower_top", rot, true)?;
                } else if depth == 7 {
                    self.add(out, &top, [-1, 4, -1], "tower_top", rot, true)?;
                } else {
                    return self.recursive(out, CitySection::FatTower, depth + 1, &top, None);
                }
                Ok(true)
            }
            CitySection::Bridge => {
                let length = 1 + self.rng.next_int(4)?;
                let mut top = self.add(out, parent, [0, 0, -4], "bridge_piece", rot, true)?;
                top.generation_depth = -1;
                if let Some(last) = out.last_mut() {
                    last.generation_depth = -1;
                }
                let mut rise = 0;
                for _ in 0..length {
                    if self.coin() {
                        top = self.add(out, &top, [0, rise, -4], "bridge_piece", rot, true)?;
                        rise = 0;
                    } else {
                        if self.coin() {
                            top = self.add(
                                out,
                                &top,
                                [0, rise, -4],
                                "bridge_steep_stairs",
                                rot,
                                true,
                            )?;
                        } else {
                            top = self.add(
                                out,
                                &top,
                                [0, rise, -8],
                                "bridge_gentle_stairs",
                                rot,
                                true,
                            )?;
                        }
                        rise = 4;
                    }
                }
                // shipCreated is the generator's one global bit and is
                // retained even if a later collision rejects this branch.
                if !self.ship_created && self.rng.next_int((10 - depth) as u32)? == 0 {
                    let offset = [
                        -8 + self.rng.next_int(8)? as i32,
                        rise,
                        -70 + self.rng.next_int(10)? as i32,
                    ];
                    self.add(out, &top, offset, "ship", rot, true)?;
                    self.ship_created = true;
                } else if !self.recursive(
                    out,
                    CitySection::House,
                    depth + 1,
                    &top,
                    Some([-3, rise + 1, -11]),
                )? {
                    return Ok(false);
                }
                self.add(
                    out,
                    &top,
                    [4, rise, 0],
                    "bridge_end",
                    rotate_by(rot, BlockRotation::Clockwise180),
                    true,
                )?;
                if let Some(last) = out.last_mut() {
                    last.generation_depth = -1;
                }
                Ok(true)
            }
            CitySection::FatTower => {
                let mut top = self.add(out, parent, [-3, 4, -3], "fat_tower_base", rot, true)?;
                top = self.add(out, &top, [0, 4, 0], "fat_tower_middle", rot, true)?;
                for _ in 0..2 {
                    if self.rng.next_int(3)? == 0 {
                        break;
                    }
                    top = self.add(out, &top, [0, 8, 0], "fat_tower_middle", rot, true)?;
                    self.bridge_children(out, &top, depth, &Self::FAT_BRIDGES)?;
                }
                self.add(out, &top, [-2, 8, -2], "fat_tower_top", rot, true)?;
                Ok(true)
            }
        }
    }
}
impl EndCityStart {
    /// Exact selected-start generation from EndCityStructure. Caller owns
    /// real structure-set/biome-tag eligibility and first OCCUPIED
    /// WORLD_SURFACE_WG terrain queries, not motion blocking estimates.
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
        column_can_be_valid: bool,
        mut first_occupied: impl FnMut(i32, i32) -> GenerationResult<i32>,
        mut valid_biome: impl FnMut([i32; 3]) -> GenerationResult<bool>,
    ) -> GenerationResult<Option<Self>> {
        structure_definition(assets, "minecraft:end_city", "minecraft:end_city")?;
        if !column_can_be_valid {
            return Ok(None);
        }
        let mut builder = EndCityBuilder {
            assets,
            rng: LegacyWorldgenRandom::for_structure(seed, cx, cz),
            ship_created: false,
            rejected_branches: 0,
        };
        let rot = builder.rng.next_rotation()?;
        let (x, z) = (add(chunk_min(cx)?, 7)?, add(chunk_min(cz)?, 7)?);
        let (dx, dz) = match rot {
            BlockRotation::None => (5, 5),
            BlockRotation::Clockwise90 => (-5, 5),
            BlockRotation::Clockwise180 => (-5, -5),
            BlockRotation::Counterclockwise90 => (5, -5),
        };
        let x2 = add(x, dx)?;
        let z2 = add(z, dz)?;
        let mut y = i32::MAX;
        for (a, b) in [(x, z), (x, z2), (x2, z), (x2, z2)] {
            y = y.min(first_occupied(a, b)?);
        }
        if y < 60 || !valid_biome([x, y, z])? {
            return Ok(None);
        }
        let mut pieces = Vec::new();
        let base = builder.root_piece(&mut pieces, [x, y, z], "base_floor", rot, true)?;
        let floor2 = builder.add(
            &mut pieces,
            &base,
            [-1, 0, -1],
            "second_floor_1",
            rot,
            false,
        )?;
        let floor3 = builder.add(
            &mut pieces,
            &floor2,
            [-1, 4, -1],
            "third_floor_1",
            rot,
            false,
        )?;
        let roof = builder.add(&mut pieces, &floor3, [-1, 8, -1], "third_roof", rot, true)?;
        let tower_attached = builder.recursive(&mut pieces, CitySection::Tower, 1, &roof, None)?;
        Ok(Some(Self {
            pieces,
            tower_attached,
            rejected_branches: builder.rejected_branches,
        }))
    }
}
#[derive(Debug, Clone, Copy)]
pub enum EndCityEntityIntent {
    Shulker {
        position: [f64; 3],
    },
    ElytraFrame {
        block_position: [i32; 3],
        facing: &'static str,
    },
}
#[derive(Debug)]
pub struct EndCityChunkProjection {
    pub blocks: Vec<ProjectedTemplateBlock>,
    pub loot: Vec<LootAssignment>,
    pub entities: Vec<EndCityEntityIntent>,
}
/// Actual EndCityPiece ignore processor and DATA marker handlers. Entity
/// spawnability and successful creation remain native; do not add an
/// entity when that owner validation/receipt is absent.
pub fn plan_end_city_piece_chunk(
    assets: &WorldgenAssets,
    plan: &EndCityPiecePlan,
    clip: ChunkClip,
    mut spawnable: impl FnMut([i32; 3]) -> GenerationResult<bool>,
) -> GenerationResult<EndCityChunkProjection> {
    require(
        plan.piece.template.starts_with("minecraft:end_city/"),
        "non-End-city template",
    )?;
    let raw = project_template_chunk(
        assets,
        &plan.piece.template,
        plan.piece.palette,
        plan.piece.transform,
        clip,
    )?;
    require(
        raw.entities.is_empty(),
        "pinned End city template contains raw entities",
    )?;
    let mut out = EndCityChunkProjection {
        blocks: Vec::new(),
        loot: Vec::new(),
        entities: Vec::new(),
    };
    for b in raw.blocks {
        let name = state_name(&assets.transforms, b.state)?;
        if name != "minecraft:structure_block" {
            if name == "minecraft:air" && plan.piece.ignore == TemplateIgnoreMode::StructureAndAir {
                continue;
            }
            out.blocks.push(b);
            continue;
        }
        let nbt = b
            .nbt
            .as_ref()
            .ok_or_else(|| invalid("End city DATA marker NBT"))?;
        if nbt.get_str("mode") != Some("DATA") {
            continue;
        }
        let m = nbt
            .get_str("metadata")
            .ok_or_else(|| invalid("End city marker metadata"))?;
        if m.starts_with("Chest") {
            let p = shifted(b.position, [0, -1, 0])?;
            if clip.contains(p) {
                out.loot.push(LootAssignment {
                    position: p,
                    loot_table: "minecraft:chests/end_city_treasure",
                });
            }
        } else if m.starts_with("Sentry") {
            if spawnable(b.position)? {
                let [x, y, z] = b.position;
                out.entities.push(EndCityEntityIntent::Shulker {
                    position: [f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5],
                });
            }
        } else if m.starts_with("Elytra") {
            if spawnable(b.position)? {
                let facing = match plan.piece.transform.rotation {
                    BlockRotation::None => "south",
                    BlockRotation::Clockwise90 => "west",
                    BlockRotation::Clockwise180 => "north",
                    BlockRotation::Counterclockwise90 => "east",
                };
                out.entities.push(EndCityEntityIntent::ElytraFrame {
                    block_position: b.position,
                    facing,
                });
            }
        } else {
            return Err(invalid("unknown End city DATA marker"));
        }
    }
    Ok(out)
}

// Selection/grounding of the seven actual RuinedPortalStructure definitions.
// This is the native generation stub and piece settings, NOT the postprocess
// output: age, protected-block, lava, blackstone and terrain spread must still
// run against their real world owner; raw template blocks are not their result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalVerticalPlacement {
    Underground,
    OnLandSurface,
    PartlyBuried,
    InMountain,
    OnOceanFloor,
    InNether,
}
impl PortalVerticalPlacement {
    pub fn heightmap(self) -> StructureHeightmap {
        if self == Self::OnOceanFloor {
            StructureHeightmap::OceanFloorWg
        } else {
            StructureHeightmap::WorldSurfaceWg
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub struct RuinedPortalProperties {
    pub cold: bool,
    pub mossiness: f32,
    pub air_pocket: bool,
    pub overgrown: bool,
    pub vines: bool,
    pub replace_with_blackstone: bool,
}
#[derive(Debug, Clone, Copy)]
pub(super) struct PortalSetup {
    placement: PortalVerticalPlacement,
    air_probability: f32,
    can_be_cold: bool,
    mossiness: f32,
    overgrown: bool,
    vines: bool,
    replace_with_blackstone: bool,
    weight: f32,
}
impl PortalSetup {
    fn parse(v: &Value) -> GenerationResult<Self> {
        let placement = match v.get("placement").and_then(Value::as_str) {
            Some("underground") => PortalVerticalPlacement::Underground,
            Some("on_land_surface") => PortalVerticalPlacement::OnLandSurface,
            Some("partly_buried") => PortalVerticalPlacement::PartlyBuried,
            Some("in_mountain") => PortalVerticalPlacement::InMountain,
            Some("on_ocean_floor") => PortalVerticalPlacement::OnOceanFloor,
            Some("in_nether") => PortalVerticalPlacement::InNether,
            _ => return Err(invalid("unknown ruined portal vertical placement")),
        };
        let number = |k| {
            v.get(k)
                .and_then(Value::as_f64)
                .map(|n| n as f32)
                .filter(|n| n.is_finite())
                .ok_or_else(|| invalid("ruined portal setup number"))
        };
        let flag = |k| {
            v.get(k)
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid("ruined portal setup boolean"))
        };
        let air_probability = number("air_pocket_probability")?;
        let mossiness = number("mossiness")?;
        let weight = number("weight")?;
        require(
            (0.0..=1.0).contains(&air_probability)
                && (0.0..=1.0).contains(&mossiness)
                && weight > 0.0,
            "ruined portal setup bounds",
        )?;
        Ok(Self {
            placement,
            air_probability,
            can_be_cold: flag("can_be_cold")?,
            mossiness,
            overgrown: flag("overgrown")?,
            vines: flag("vines")?,
            replace_with_blackstone: flag("replace_with_blackstone")?,
            weight,
        })
    }
}
#[derive(Debug, Clone, Copy)]
pub struct RuinedPortalSelection {
    pub seed: i64,
    pub chunk: [i32; 2],
    pub min_y: i32,
    pub max_y_exclusive: i32,
}
#[derive(Debug, Clone)]
pub struct RuinedPortalStart {
    pub piece: TemplatePiecePlan,
    pub placement: PortalVerticalPlacement,
    pub properties: RuinedPortalProperties,
}
impl RuinedPortalStart {
    /// Exact findGenerationPoint, with real owner getBaseHeight/getBaseColumn
    /// height-map opacity and selected structure biome validation. ColdEnoughToSnow
    /// takes the block position and sea level, and resolves the noise biome by quart.
    /// No permissive default opacity or biome is supplied.
    pub fn selected_start(
        assets: &WorldgenAssets,
        id: &str,
        selection: RuinedPortalSelection,
        base_height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        base_opaque: impl FnMut(StructureHeightmap, [i32; 3]) -> GenerationResult<bool>,
        valid_biome: impl FnMut([i32; 3]) -> GenerationResult<bool>,
        mut cold_enough_to_snow: impl FnMut([i32; 3]) -> GenerationResult<bool>,
    ) -> GenerationResult<Option<Self>> {
        let Some((name, transform, setup, air)) =
            select_portal_geometry(assets, id, selection, base_height, base_opaque, valid_biome)?
        else {
            return Ok(None);
        };
        let cold = setup.can_be_cold && cold_enough_to_snow(transform.origin)?;
        let properties = RuinedPortalProperties {
            cold,
            mossiness: setup.mossiness,
            air_pocket: air,
            overgrown: setup.overgrown,
            vines: setup.vines,
            replace_with_blackstone: setup.replace_with_blackstone,
        };
        let piece = make_template_piece(
            assets,
            &name,
            transform,
            if air {
                TemplateIgnoreMode::StructureBlock
            } else {
                TemplateIgnoreMode::StructureAndAir
            },
            TemplateLiquidMode::ApplyNativeWaterlogging,
        )?;
        Ok(Some(Self {
            piece,
            placement: setup.placement,
            properties,
        }))
    }
    /// The same selected portal geometry and generation-point gate as
    /// selected_start, before cold-specific piece postprocess properties.
    /// Locate does not need to fabricate a cold property or place anything.
    pub fn selected_generation_point(
        assets: &WorldgenAssets,
        id: &str,
        selection: RuinedPortalSelection,
        base_height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        base_opaque: impl FnMut(StructureHeightmap, [i32; 3]) -> GenerationResult<bool>,
        valid_biome: impl FnMut([i32; 3]) -> GenerationResult<bool>,
    ) -> GenerationResult<Option<[i32; 3]>> {
        Ok(
            select_portal_geometry(assets, id, selection, base_height, base_opaque, valid_biome)?
                .map(|(_, transform, _, _)| transform.origin),
        )
    }
}
pub(super) fn select_portal_geometry(
    assets: &WorldgenAssets,
    id: &str,
    selection: RuinedPortalSelection,
    mut base_height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
    mut base_opaque: impl FnMut(StructureHeightmap, [i32; 3]) -> GenerationResult<bool>,
    mut valid_biome: impl FnMut([i32; 3]) -> GenerationResult<bool>,
) -> GenerationResult<Option<(String, TemplateTransform, PortalSetup, bool)>> {
    let RuinedPortalSelection {
        seed,
        chunk: [cx, cz],
        min_y,
        max_y_exclusive,
    } = selection;
    let definition = structure_definition(assets, id, "minecraft:ruined_portal")?;
    require(
        matches!(
            id,
            "minecraft:ruined_portal"
                | "minecraft:ruined_portal_desert"
                | "minecraft:ruined_portal_jungle"
                | "minecraft:ruined_portal_mountain"
                | "minecraft:ruined_portal_nether"
                | "minecraft:ruined_portal_ocean"
                | "minecraft:ruined_portal_swamp"
        ),
        "unknown pinned ruined portal structure",
    )?;
    let physical_span = i64::from(max_y_exclusive) - i64::from(min_y);
    require(
        (16..=4096).contains(&physical_span)
            && (-4096..=4096).contains(&min_y)
            && (-4096..=4096).contains(&max_y_exclusive),
        "invalid portal noise column limits",
    )?;
    let raw = definition
        .parameters
        .get("setups")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("missing ruined portal setups"))?;
    require(
        !raw.is_empty() && raw.len() <= 64,
        "ruined portal setup count",
    )?;
    let setups = raw
        .iter()
        .map(PortalSetup::parse)
        .collect::<GenerationResult<Vec<_>>>()?;
    let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
    let setup = if setups.len() == 1 {
        setups[0]
    } else {
        let total = setups.iter().fold(0.0f32, |sum, row| sum + row.weight);
        require(
            total.is_finite() && total > 0.0,
            "ruined portal weight total",
        )?;
        let mut n = rng.next_float();
        let mut chosen = None;
        for row in setups {
            n -= row.weight / total;
            if n < 0.0 {
                chosen = Some(row);
                break;
            }
        }
        chosen.ok_or_else(|| invalid("ruined portal setup draw exhausted"))?
    };
    let air = match setup.air_probability {
        0.0 => false,
        1.0 => true,
        p => rng.next_float() < p,
    };
    let name = if rng.next_float() < 0.05 {
        format!(
            "minecraft:ruined_portal/giant_portal_{}",
            rng.next_int(3)? + 1
        )
    } else {
        format!("minecraft:ruined_portal/portal_{}", rng.next_int(10)? + 1)
    };
    let template = assets.templates.get(&name)?;
    require(
        template.size.iter().all(|&n| n > 0 && n <= 64),
        "ruined portal template size",
    )?;
    let rotation = rng.next_rotation()?;
    let mirror = if rng.next_float() < 0.5 {
        BlockMirror::None
    } else {
        BlockMirror::FrontBack
    };
    let mut transform = TemplateTransform {
        origin: [chunk_min(cx)?, 0, chunk_min(cz)?],
        pivot: [template.size[0] / 2, 0, template.size[2] / 2],
        mirror,
        rotation,
    };
    let bounds = PieceBounds::from_corners(
        transform.block([0, 0, 0])?,
        transform.block([
            template.size[0] - 1,
            template.size[1] - 1,
            template.size[2] - 1,
        ])?,
    );
    let center_x = add(bounds.min[0], (bounds.max[0] - bounds.min[0] + 1) / 2)?;
    let center_z = add(bounds.min[2], (bounds.max[2] - bounds.min[2] + 1) / 2)?;
    let map = setup.placement.heightmap();
    let height = base_height(map, center_x, center_z)?;
    require(
        height >= min_y && height <= max_y_exclusive,
        "base height outside dimension",
    )?;
    let surface = add(height, -1)?;
    let floor = add(min_y, 15)?;
    let buried = add(surface, -template.size[1])?;
    let interval = |rng: &mut LegacyWorldgenRandom, lo, hi| {
        if lo < hi {
            rng.next_between(lo, hi)
        } else {
            Ok(hi)
        }
    };
    let mut y = match setup.placement {
        PortalVerticalPlacement::InNether => {
            if air {
                rng.next_between(32, 100)?
            } else if rng.next_float() < 0.5 {
                rng.next_between(27, 29)?
            } else {
                rng.next_between(29, 100)?
            }
        }
        PortalVerticalPlacement::InMountain => interval(&mut rng, 70, buried)?,
        PortalVerticalPlacement::Underground => interval(&mut rng, floor, buried)?,
        PortalVerticalPlacement::PartlyBuried => add(buried, rng.next_between(2, 8)?)?,
        _ => surface,
    };
    // The Java algorithm asks four base NoiseColumns, then descends until
    // three corners satisfy the placement's heightmap opacity predicate.
    // Up to floor (exclusive); its exact below-floor result is retained.
    while y > floor {
        let mut opaque = 0;
        for (x, z) in [
            (bounds.min[0], bounds.min[2]),
            (bounds.max[0], bounds.min[2]),
            (bounds.min[0], bounds.max[2]),
            (bounds.max[0], bounds.max[2]),
        ] {
            if base_opaque(map, [x, y, z])? {
                opaque += 1;
                if opaque == 3 {
                    break;
                }
            }
        }
        if opaque == 3 {
            break;
        }
        y = add(y, -1)?;
    }
    transform.origin[1] = y;
    if !valid_biome(transform.origin)? {
        return Ok(None);
    }
    Ok(Some((name, transform, setup, air)))
}

/// Exact pinned portal template processor output and native post-place
/// jigsaw replacement writes. These are pre-placement data, not a terrain
/// spreading result or successful native chest/block-entity placement.
#[derive(Debug)]
pub struct RuinedPortalTemplateProjection {
    pub template_blocks: Vec<ProjectedTemplateBlock>,
    pub after_successful_template_place: Vec<BlockPlacement>,
}
pub(super) fn copy_state_properties(
    t: &BlockStateTransforms,
    state: u32,
    name: &str,
    only: Option<&[&str]>,
) -> GenerationResult<u32> {
    let source = t
        .describe(state)
        .ok_or_else(|| DimensionStructureError::BlockState(state.to_string()))?;
    let mut target = t
        .describe(default_state(t, name)?)
        .ok_or_else(|| DimensionStructureError::BlockState(name.to_owned()))?
        .clone();
    for (k, v) in &source.properties {
        if only.is_some_and(|keys| !keys.contains(&k.as_str())) {
            continue;
        }
        if let Some(value) = target.properties.get_mut(k) {
            *value = v.clone();
        }
    }
    t.resolve_exact(&target)
        .ok_or_else(|| DimensionStructureError::BlockState(name.to_owned()))
}
pub(crate) fn portal_age(
    assets: &WorldgenAssets,
    state: u32,
    position: [i32; 3],
    mossiness: f32,
) -> GenerationResult<u32> {
    let t = &assets.transforms;
    let name = state_name(t, state)?;
    let tagged = |tag: &str| {
        assets
            .block_tags
            .get(tag)
            .map(|set| set.contains(name))
            .ok_or_else(|| DimensionStructureError::MissingAsset(tag.to_owned()))
    };
    let mut rng = LegacyWorldgenRandom::from_seed(template_position_seed(position));
    // BlockAgeProcessor uses its own fresh positional source. For full
    // stone it constructs BOTH random stair candidates before moss draw.
    let random_stair = |rng: &mut LegacyWorldgenRandom, name| {
        let facing = ["north", "east", "south", "west"][rng.next_int(4)? as usize];
        let half = ["top", "bottom"][rng.next_int(2)? as usize];
        state_with(t, name, &[("facing", facing), ("half", half)])
    };
    let choose =
        |rng: &mut LegacyWorldgenRandom, dry: [u32; 2], wet: [u32; 2]| -> GenerationResult<u32> {
            let row = if rng.next_float() < mossiness {
                wet
            } else {
                dry
            };
            Ok(row[rng.next_int(2)? as usize])
        };
    if matches!(
        name,
        "minecraft:stone_bricks" | "minecraft:stone" | "minecraft:chiseled_stone_bricks"
    ) {
        if rng.next_float() >= 0.5 {
            return Ok(state);
        }
        let dry = [
            default_state(t, "minecraft:cracked_stone_bricks")?,
            random_stair(&mut rng, "minecraft:stone_brick_stairs")?,
        ];
        let wet = [
            default_state(t, "minecraft:mossy_stone_bricks")?,
            random_stair(&mut rng, "minecraft:mossy_stone_brick_stairs")?,
        ];
        return choose(&mut rng, dry, wet);
    }
    // The integrated asset loader now provides the actual resolved tag registry.
    if tagged("minecraft:stairs")? {
        if rng.next_float() >= 0.5 {
            return Ok(state);
        }
        return choose(
            &mut rng,
            [
                default_state(t, "minecraft:stone_slab")?,
                default_state(t, "minecraft:stone_brick_slab")?,
            ],
            [
                copy_state_properties(t, state, "minecraft:mossy_stone_brick_stairs", None)?,
                default_state(t, "minecraft:mossy_stone_brick_slab")?,
            ],
        );
    }
    if tagged("minecraft:slabs")? {
        if rng.next_float() < mossiness {
            return copy_state_properties(t, state, "minecraft:mossy_stone_brick_slab", None);
        }
    } else if tagged("minecraft:walls")? {
        if rng.next_float() < mossiness {
            return copy_state_properties(t, state, "minecraft:mossy_stone_brick_wall", None);
        }
    } else if name == "minecraft:obsidian" && rng.next_float() < 0.15 {
        return default_state(t, "minecraft:crying_obsidian");
    }
    Ok(state)
}
pub(crate) fn portal_blackstone(t: &BlockStateTransforms, state: u32) -> GenerationResult<u32> {
    let to = match state_name(t, state)? {
        "minecraft:cobblestone" | "minecraft:mossy_cobblestone" => "minecraft:blackstone",
        "minecraft:stone" => "minecraft:polished_blackstone",
        "minecraft:stone_bricks" | "minecraft:mossy_stone_bricks" => {
            "minecraft:polished_blackstone_bricks"
        }
        "minecraft:cobblestone_stairs" | "minecraft:mossy_cobblestone_stairs" => {
            "minecraft:blackstone_stairs"
        }
        "minecraft:stone_stairs" => "minecraft:polished_blackstone_stairs",
        "minecraft:stone_brick_stairs" | "minecraft:mossy_stone_brick_stairs" => {
            "minecraft:polished_blackstone_brick_stairs"
        }
        "minecraft:cobblestone_slab" | "minecraft:mossy_cobblestone_slab" => {
            "minecraft:blackstone_slab"
        }
        "minecraft:smooth_stone_slab" | "minecraft:stone_slab" => {
            "minecraft:polished_blackstone_slab"
        }
        "minecraft:stone_brick_slab" | "minecraft:mossy_stone_brick_slab" => {
            "minecraft:polished_blackstone_brick_slab"
        }
        "minecraft:stone_brick_wall" | "minecraft:mossy_stone_brick_wall" => {
            "minecraft:polished_blackstone_brick_wall"
        }
        "minecraft:cobblestone_wall" | "minecraft:mossy_cobblestone_wall" => {
            "minecraft:blackstone_wall"
        }
        "minecraft:chiseled_stone_bricks" => "minecraft:chiseled_polished_blackstone",
        "minecraft:cracked_stone_bricks" => "minecraft:cracked_polished_blackstone_bricks",
        "minecraft:iron_bars" => "minecraft:iron_chain",
        _ => return Ok(state),
    };
    // Native BlackstoneReplaceProcessor copies ONLY facing, half, slab
    // type; don't preserve shape/waterlogging/wall props implicitly.
    copy_state_properties(t, state, to, Some(&["facing", "half", "type"]))
}
/// Actual LavaSubmergedBlockProcessor: only literal lava and non-full
/// OUTLINE shape, not collision/opaque flags. The real shape owner must
/// answer when required; never query it for non-lava preimages.
pub(crate) fn lava_submerged_state(
    assets: &WorldgenAssets,
    old: u32,
    state: u32,
    mut full_shape: impl FnMut() -> GenerationResult<bool>,
) -> GenerationResult<u32> {
    let t = &assets.transforms;
    if state_name(t, old)? == "minecraft:lava" && !full_shape()? {
        default_state(t, "minecraft:lava")
    } else {
        Ok(state)
    }
}
/// RuinedPortalPiece.makeSettings processor chain; each invocation must
/// read actual pre-placement owner states and exact full-shape predicate.
/// Rotation of state is after all processors, not before positional aging.
/// Native terrain spreading/drips and vegetation still require ordered
/// WorldGenLevel writes and its live decoration random stream.
pub fn plan_ruined_portal_template_chunk(
    assets: &WorldgenAssets,
    plan: &RuinedPortalStart,
    clip: ChunkClip,
    mut terrain: impl FnMut([i32; 3]) -> GenerationResult<u32>,
    mut full_shape: impl FnMut([i32; 3], u32) -> GenerationResult<bool>,
) -> GenerationResult<RuinedPortalTemplateProjection> {
    let piece = &plan.piece;
    let t = &assets.transforms;
    require(
        piece.template.starts_with("minecraft:ruined_portal/"),
        "non-portal template",
    )?;
    require(
        plan.properties.mossiness.is_finite() && (0.0..=1.0).contains(&plan.properties.mossiness),
        "portal mossiness",
    )?;
    let template = assets.templates.get(&piece.template)?;
    require(
        template.entities.is_empty()
            && template.size.iter().all(|&n| n > 0 && n <= 64)
            && template.blocks.len() <= 262_144,
        "pinned ruined portal template shape",
    )?;
    let palette = template
        .palettes
        .get(piece.palette)
        .ok_or_else(|| invalid("portal palette index"))?;
    for &id in palette {
        let name = state_name(t, id)?;
        require(
            matches!(
                name,
                "minecraft:air"
                    | "minecraft:chest"
                    | "minecraft:chiseled_stone_bricks"
                    | "minecraft:cracked_stone_bricks"
                    | "minecraft:gold_block"
                    | "minecraft:iron_bars"
                    | "minecraft:lava"
                    | "minecraft:netherrack"
                    | "minecraft:obsidian"
                    | "minecraft:stone"
                    | "minecraft:stone_brick_slab"
                    | "minecraft:stone_brick_stairs"
                    | "minecraft:stone_brick_wall"
                    | "minecraft:stone_bricks"
                    | "minecraft:mossy_stone_bricks"
                    | "minecraft:stone_slab"
                    | "minecraft:smooth_stone_slab"
                    | "minecraft:jigsaw"
                    | "minecraft:magma_block"
                    | "minecraft:structure_block"
            ),
            "unexpected pinned portal palette block",
        )?;
    }
    let mut result = RuinedPortalTemplateProjection {
        template_blocks: Vec::new(),
        after_successful_template_place: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    for b in &template.blocks {
        let pos = piece.transform.block(b.position)?;
        if !clip.contains(pos) {
            continue;
        }
        require(seen.insert(pos), "duplicate portal template position")?;
        let mut state = *palette
            .get(b.palette_index)
            .ok_or_else(|| invalid("portal block palette index"))?;
        let name = state_name(t, state)?;
        if name == "minecraft:structure_block" {
            continue;
        }
        // TemplateStructurePiece.postProcess re-scans original JIGSAW
        // blocks after successful template placement; the pinned five
        // markers' final_state values are literally air or netherrack.
        if name == "minecraft:jigsaw" {
            let value = b
                .block_entity
                .as_ref()
                .and_then(|v| v.get_str("final_state"))
                .ok_or_else(|| invalid("portal jigsaw final_state"))?;
            require(
                matches!(value, "minecraft:air" | "minecraft:netherrack"),
                "unknown pinned portal jigsaw state",
            )?;
            result.after_successful_template_place.push(BlockPlacement {
                position: pos,
                state: default_state(t, value)?,
                operation: BlockPlanOperation::Set,
            });
        }
        if name == "minecraft:air" && !plan.properties.air_pocket {
            continue;
        }
        let mut rules = LegacyWorldgenRandom::from_seed(template_position_seed(pos));
        let replacement = match name {
            "minecraft:gold_block" if rules.next_float() < 0.3 => Some("minecraft:air"),
            "minecraft:lava" if plan.placement == PortalVerticalPlacement::OnOceanFloor => {
                Some("minecraft:magma_block")
            }
            "minecraft:lava" if plan.properties.cold => Some("minecraft:netherrack"),
            "minecraft:lava" if rules.next_float() < 0.2 => Some("minecraft:magma_block"),
            "minecraft:netherrack" if !plan.properties.cold && rules.next_float() < 0.07 => {
                Some("minecraft:magma_block")
            }
            _ => None,
        };
        if let Some(name) = replacement {
            state = default_state(t, name)?;
        }
        state = portal_age(assets, state, pos, plan.properties.mossiness)?;
        let old = terrain(pos)?;
        let old_name = state_name(t, old)?;
        let protected = assets
            .block_tags
            .get("minecraft:features_cannot_replace")
            .ok_or_else(|| {
                DimensionStructureError::MissingAsset(
                    "minecraft:features_cannot_replace".to_owned(),
                )
            })?;
        if protected.contains(old_name) {
            continue;
        }
        state = lava_submerged_state(assets, old, state, || full_shape(pos, state))?;
        if plan.properties.replace_with_blackstone {
            state = portal_blackstone(t, state)?;
        }
        let mirrored = t
            .mirror(state, piece.transform.mirror)
            .ok_or_else(|| DimensionStructureError::BlockState(state.to_string()))?;
        let state = t
            .rotate(mirrored, piece.transform.rotation)
            .ok_or_else(|| DimensionStructureError::BlockState(mirrored.to_string()))?;
        result.template_blocks.push(ProjectedTemplateBlock {
            position: pos,
            state,
            nbt: b.block_entity.clone(),
        });
    }
    Ok(result)
}

// Dimension-specific terrain orchestration. These calls evaluate the
// integrated WG-3A-3 shared density and material objects. No Overworld
// adapter or duplicated density/noise implementation.
#[derive(Debug)]
pub(super) struct DimensionTerrain<'a> {
    assets: &'a WorldgenAssets,
    settings: &'a NoiseSettings,
    kind: DimensionKind,
    graph: CompiledDensityGraph,
    material: DimensionMaterialProgram,
    zoom_seed: i64,
    air: u32,
}
/// BiomeManager uses SHA256.hashLong(...).asLong(), the first eight bytes
/// in little endian, and getFiddledDistance over its eight quart corners.
/// The existing worldgen.rs helpers are private; this local implementation
/// is confined to the official BiomeManager operation.
pub(super) fn dimension_biome_seed(seed: i64) -> i64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes(std::array::from_fn(|i| digest[i]))
}
pub(super) fn dimension_biome_corner(seed: i64, pos: [i32; 3]) -> [i32; 3] {
    fn lcg(s: i64, n: i64) -> i64 {
        s.wrapping_mul(
            s.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407),
        )
        .wrapping_add(n)
    }
    fn fiddle(s: i64) -> f64 {
        ((s >> 24).rem_euclid(1024) as f64 / 1024.0 - 0.5) * 0.9
    }
    let p = pos.map(|n| n.wrapping_sub(2));
    let base = p.map(|n| n >> 2);
    let f = p.map(|n| f64::from(n & 3) / 4.0);
    let mut result = base;
    let mut best = f64::INFINITY;
    for i in 0..8 {
        let bits = [(i >> 2) & 1, (i >> 1) & 1, i & 1];
        let q = std::array::from_fn(|k| base[k] + bits[k]);
        let mut jitter = seed;
        for _ in 0..2 {
            for c in q {
                jitter = lcg(jitter, i64::from(c));
            }
        }
        let x = f[0] - f64::from(bits[0]) + fiddle(jitter);
        jitter = lcg(jitter, seed);
        let y = f[1] - f64::from(bits[1]) + fiddle(jitter);
        jitter = lcg(jitter, seed);
        let z = f[2] - f64::from(bits[2]) + fiddle(jitter);
        let distance = z * z + y * y + x * x;
        if distance < best {
            best = distance;
            result = q;
        }
    }
    result
}
pub(super) fn dimension_chunk_origin(cx: i32, cz: i32) -> GenerationResult<[i32; 2]> {
    let x = chunk_min(cx)?;
    let z = chunk_min(cz)?;
    require(
        (-30_000_000..=29_999_984).contains(&x) && (-30_000_000..=29_999_984).contains(&z),
        "dimension chunk outside vanilla horizontal bound",
    )?;
    Ok([x, z])
}
impl<'a> DimensionTerrain<'a> {
    fn new(assets: &'a WorldgenAssets, seed: i64, kind: DimensionKind) -> GenerationResult<Self> {
        let (id, settings) = match kind {
            DimensionKind::Nether => ("minecraft:nether", nether_settings(assets)?),
            DimensionKind::End => ("minecraft:end", end_settings(assets)?),
        };
        let graph = CompiledDensityGraph::compile_dimension(assets, id, seed)?;
        require(
            !graph.has_aquifers() && settings.aquifers.is_none(),
            "unexpected dimension aquifer graph",
        )?;
        let material = DimensionMaterialProgram::for_dimension(assets, id, seed)?;
        for name in kind.biome_ids() {
            require(assets.biomes.contains_key(*name), "missing dimension biome")?;
        }
        let air = default_state(&assets.transforms, "minecraft:air")?;
        Ok(Self {
            assets,
            settings,
            kind,
            graph,
            material,
            zoom_seed: dimension_biome_seed(seed),
            air,
        })
    }
    fn quart_biome(
        &self,
        d: &mut DensityCursor<'_>,
        nether: &mut NetherBiomeSampler,
        quart: [i32; 3],
    ) -> GenerationResult<&'static str> {
        let [qx, qy, qz] = quart;
        let [x, y, z] = [
            qx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
            qy.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
            qz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
        ];
        match self.kind {
            DimensionKind::Nether => nether.find(
                d.router("temperature", x, y, z)?,
                d.router("vegetation", x, y, z)?,
            ),
            DimensionKind::End => {
                let cx = qx.div_euclid(4);
                let cz = qz.div_euclid(4);
                if i64::from(cx) * i64::from(cx) + i64::from(cz) * i64::from(cz) <= 4096 {
                    return Ok("minecraft:the_end");
                }
                // TheEndBiomeSource samples the same compiled EndIsland
                // erosion router at the chunk center, not a radial guess.
                let erosion = d.router(
                    "erosion",
                    add(chunk_min(cx)?, 8)?,
                    y,
                    add(chunk_min(cz)?, 8)?,
                )?;
                require(erosion.is_finite(), "nonfinite End climate erosion")?;
                Ok(if erosion > 0.25 {
                    "minecraft:end_highlands"
                } else if erosion >= -0.0625 {
                    "minecraft:end_midlands"
                } else if erosion < -0.21875 {
                    "minecraft:small_end_islands"
                } else {
                    "minecraft:end_barrens"
                })
            }
        }
    }
    fn fill_biomes(
        &self,
        d: &mut DensityCursor<'_>,
        cx: i32,
        cz: i32,
    ) -> GenerationResult<Vec<Vec<&'static str>>> {
        // ChunkAccess/LevelChunkSection.fillBiomesFromNoise: section
        // bottom up, X then quart Y then Z. Entire physical height.
        let qx = cx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?;
        let qz = cz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?;
        let mut result = Vec::with_capacity(16);
        let mut nether = NetherBiomeSampler::default();
        for sy in 0..16 {
            let mut data = vec![None; 64];
            for x in 0..4usize {
                for y in 0..4usize {
                    for z in 0..4usize {
                        let biome = self.quart_biome(
                            d,
                            &mut nether,
                            [add(qx, x as i32)?, sy * 4 + y as i32, add(qz, z as i32)?],
                        )?;
                        data[crate::types::section_biome_index(x, y, z)] = Some(biome);
                    }
                }
            }
            result.push(
                data.into_iter()
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| invalid("incomplete quart biome data"))?,
            );
        }
        Ok(result)
    }
    fn surface_biome(
        &self,
        d: &mut DensityCursor<'_>,
        cache: &mut BTreeMap<[i32; 2], Vec<Vec<&'static str>>>,
        pos: [i32; 3],
    ) -> GenerationResult<&'static str> {
        let [x, y, z] = dimension_biome_corner(self.zoom_seed, pos);
        let y = y.clamp(0, 63);
        let c = [x.div_euclid(4), z.div_euclid(4)];
        if let std::collections::btree_map::Entry::Vacant(e) = cache.entry(c) {
            e.insert(self.fill_biomes(d, c[0], c[1])?);
        }
        let section = (y / 4) as usize;
        let index = crate::types::section_biome_index(
            x.rem_euclid(4) as usize,
            (y % 4) as usize,
            z.rem_euclid(4) as usize,
        );
        cache
            .get(&c)
            .and_then(|sections| sections.get(section))
            .and_then(|s| s.get(index))
            .copied()
            .ok_or_else(|| invalid("missing exact material biome"))
    }
    fn base_state(
        &self,
        d: &mut DensityCursor<'_>,
        x: i32,
        y: i32,
        z: i32,
    ) -> GenerationResult<u32> {
        if !(self.settings.min_y..self.settings.min_y + self.settings.height).contains(&y) {
            return Ok(self.air);
        }
        let density = d.router("final_density", x, y, z)?;
        require(density.is_finite(), "nonfinite final dimension density")?;
        // Aquifer.createDisabled: positive density -> default stone, else
        // global fluid picker. In the dimension 0..128 generation range,
        // the lava-below--54 special branch is unreachable.
        Ok(if density > 0.0 {
            self.settings.default_block
        } else if y < self.settings.sea_level {
            self.settings.default_fluid
        } else {
            self.air
        })
    }
    fn generate_terrain(
        &self,
        cx: i32,
        cz: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
    ) -> GenerationResult<DimensionChunk> {
        let [bx, bz] = dimension_chunk_origin(cx, cz)?;
        let mut d = self.graph.cursor_with_beardifier(beardifier);
        let mut biomes = BTreeMap::<[i32; 2], Vec<Vec<&'static str>>>::new();
        biomes.insert([cx, cz], self.fill_biomes(&mut d, cx, cz)?);
        // Pinned dimension_type physical range is 0..256, noise settings
        // range is 0..128. Explicit air above the noise extent is physical
        // generation semantics; the 64 quart Y levels still have biomes.
        let mut sections = vec![vec![self.air; 4096]; 16];
        let index = |x: usize, y: usize, z: usize| {
            (y / 16, crate::types::section_block_index(x, y % 16, z))
        };
        let mut top = [[0i32; 16]; 16];
        for (x, row) in top.iter_mut().enumerate() {
            for (z, cell) in row.iter_mut().enumerate() {
                for y in 0..self.settings.height as usize {
                    let state = self.base_state(&mut d, bx + x as i32, y as i32, bz + z as i32)?;
                    let (section, i) = index(x, y, z);
                    sections[section][i] = state;
                    if state != self.air {
                        *cell = y as i32 + 1;
                    }
                }
            }
        }
        for x in 0..16usize {
            for z in 0..16usize {
                let gx = bx + x as i32;
                let gz = bz + z as i32;
                let surface_depth = self.material.surface_depth(gx, gz)?;
                let secondary = self.material.surface_secondary(gx, gz)?;
                let min_surface = self
                    .material
                    .min_surface_level(&mut d, gx, gz, surface_depth)?;
                let dx = top[(x + 1).min(15)][z] - top[x.saturating_sub(1)][z];
                let dz = top[x][(z + 1).min(15)] - top[x][z.saturating_sub(1)];
                let mut above = 0;
                let mut water = i32::MIN;
                let mut bottom = i32::MAX;
                // Native MaterialSystem scans downward from first free height.
                // Solid-depth below stops at actual air/fluid, including the
                // minY-1 boundary. Writes above do not change untouched below.
                for y in (0..=top[x][z]).rev() {
                    let (section, i) = index(x, y as usize, z);
                    let state = sections[section][i];
                    if state == self.air {
                        above = 0;
                        water = i32::MIN;
                        continue;
                    }
                    if crate::block_props::block_meta(state).has_fluid() {
                        if water == i32::MIN {
                            water = y + 1;
                        }
                        continue;
                    }
                    if bottom >= y {
                        bottom = 0;
                        for q in (0..y).rev() {
                            let (s, i) = index(x, q as usize, z);
                            let state = sections[s][i];
                            if state == self.air
                                || crate::block_props::block_meta(state).has_fluid()
                            {
                                bottom = q + 1;
                                break;
                            }
                        }
                    }
                    above += 1;
                    let biome = self.surface_biome(&mut d, &mut biomes, [gx, y, gz])?;
                    let point = DimensionMaterialPoint {
                        pos: [gx, y, gz],
                        above,
                        below: y - bottom + 1,
                        water_height: water,
                        surface_depth,
                        secondary,
                        min_surface,
                        gradient_x: dx,
                        gradient_z: dz,
                        biome,
                    };
                    if let Some(state) =
                        self.material
                            .sample_column_point(self.assets, &mut d, &point)?
                    {
                        sections[section][i] = state;
                    }
                }
            }
        }
        let biomes = biomes
            .remove(&[cx, cz])
            .ok_or_else(|| invalid("missing generated dimension biome section"))?
            .into_iter()
            .map(|row| row.into_iter().map(str::to_owned).collect())
            .collect();
        DimensionChunk::from_postimage(self.assets, self.kind, cx, cz, sections, biomes)
    }
}
#[derive(Debug)]
pub struct NetherGenerator<'a> {
    terrain: DimensionTerrain<'a>,
}
impl<'a> NetherGenerator<'a> {
    pub fn new(assets: &'a WorldgenAssets, seed: i64) -> GenerationResult<Self> {
        Ok(Self {
            terrain: DimensionTerrain::new(assets, seed, DimensionKind::Nether)?,
        })
    }
    pub fn compiled_density_graph(&self) -> &CompiledDensityGraph {
        &self.terrain.graph
    }
    pub fn sample_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
    ) -> GenerationResult<&'static str> {
        self.terrain.quart_biome(
            &mut self.terrain.graph.cursor(),
            &mut NetherBiomeSampler::default(),
            [quart_x, quart_y, quart_z],
        )
    }
    pub fn base_column(&self, x: i32, z: i32) -> GenerationResult<Vec<u32>> {
        let mut d = self.terrain.graph.cursor();
        (0..256)
            .map(|y| self.terrain.base_state(&mut d, x, y, z))
            .collect()
    }
    pub fn generate_chunk(&self, cx: i32, cz: i32) -> GenerationResult<DimensionChunk> {
        self.terrain.generate_terrain(cx, cz, None)
    }
    /// Actual structure beardifier stage when an authoritative start set
    /// supplies density contributions. Carvers and feature steps are separate.
    pub fn generate_chunk_with_structures(
        &self,
        cx: i32,
        cz: i32,
        beardifier: &crate::worldgen_p1::BeardifierDensity,
    ) -> GenerationResult<DimensionChunk> {
        self.terrain.generate_terrain(cx, cz, Some(beardifier))
    }
}
#[derive(Debug)]
pub struct EndGenerator<'a> {
    terrain: DimensionTerrain<'a>,
    seed: i64,
}
impl<'a> EndGenerator<'a> {
    pub fn new(assets: &'a WorldgenAssets, seed: i64) -> GenerationResult<Self> {
        Ok(Self {
            terrain: DimensionTerrain::new(assets, seed, DimensionKind::End)?,
            seed,
        })
    }
    pub fn compiled_density_graph(&self) -> &CompiledDensityGraph {
        &self.terrain.graph
    }
    pub fn sample_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
    ) -> GenerationResult<&'static str> {
        self.terrain.quart_biome(
            &mut self.terrain.graph.cursor(),
            &mut NetherBiomeSampler::default(),
            [quart_x, quart_y, quart_z],
        )
    }
    pub fn base_column(&self, x: i32, z: i32) -> GenerationResult<Vec<u32>> {
        let mut d = self.terrain.graph.cursor();
        (0..256)
            .map(|y| self.terrain.base_state(&mut d, x, y, z))
            .collect()
    }
    pub fn generate_terrain_chunk(
        &self,
        cx: i32,
        cz: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
    ) -> GenerationResult<DimensionChunk> {
        self.terrain.generate_terrain(cx, cz, beardifier)
    }
    /// Terrain + the official End spike placed feature's deterministic static
    /// clipped postimage. Crystal entities and their conditional pedestal/fire
    /// writes remain native, with intents on the returned chunk.
    pub fn generate_chunk(&self, cx: i32, cz: i32) -> GenerationResult<DimensionChunk> {
        self.generate_chunk_with_features(cx, cz, None)
    }
    pub fn generate_chunk_with_features(
        &self,
        cx: i32,
        cz: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
    ) -> GenerationResult<DimensionChunk> {
        let assets = self.terrain.assets;
        let mut chunk = self.terrain.generate_terrain(cx, cz, beardifier)?;
        let placed = assets
            .registries
            .get("placed_feature")
            .and_then(|rows| rows.get("minecraft:end_spike"))
            .ok_or_else(|| {
                DimensionStructureError::MissingAsset(
                    "minecraft:end_spike placed feature".to_owned(),
                )
            })?;
        require(
            placed.get("feature").and_then(Value::as_str) == Some("minecraft:end_spike")
                && placed
                    .get("placement")
                    .and_then(Value::as_array)
                    .is_some_and(|v| {
                        v.len() == 1
                            && v[0].get("type").and_then(Value::as_str) == Some("minecraft:biome")
                    }),
            "End spike placed feature differs from pinned data",
        )?;
        // Every seeded spike center and its neighbouring footprint lie
        // well inside the official THE_END central biome. Clipping yields
        // the same local static footprint without cross-chunk writes.
        let plan = plan_spike_chunk(assets, self.seed, ChunkClip::new(cx, cz, 0, 256)?)?;
        if !plan.blocks.is_empty() {
            require(
                self.sample_biome(
                    cx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
                    0,
                    cz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
                )? == "minecraft:the_end",
                "End spike biome eligibility",
            )?;
            chunk.apply_static_block_plan(assets, &plan.blocks)?;
        }
        chunk.end_crystals = plan.crystals;
        Ok(chunk)
    }
    /// The exit portal isn't part of the_End biome's placed-feature list.
    /// EnderDragonFight.spawnExitPortal owns active/inactive state, saved
    /// position, actual heightmap, and drop effects; project only after that
    /// owner selects the real location and portal state.
    pub fn project_fight_podium(
        &self,
        cx: i32,
        cz: i32,
        podium: EndFightPodium,
    ) -> GenerationResult<Vec<BlockPlacement>> {
        plan_end_podium_at(
            self.terrain.assets,
            podium.position,
            podium.active,
            ChunkClip::new(cx, cz, 0, 256)?,
        )
    }
}
#[derive(Debug, Clone, Copy)]
pub struct EndFightPodium {
    pub position: [i32; 3],
    pub active: bool,
}
impl EndFightPodium {
    /// Dragon fight's actual height selection when no saved exitPortalLocation
    /// exists: first free MOTION_BLOCKING_NO_LEAVES height minus one, descend
    /// existing bedrock while y>63 and clamp to physical minY+1.
    pub fn select(
        assets: &WorldgenAssets,
        saved: Option<[i32; 3]>,
        origin_x: i32,
        origin_z: i32,
        active: bool,
        mut motion_height: impl FnMut(i32, i32) -> GenerationResult<i32>,
        mut terrain: impl FnMut([i32; 3]) -> GenerationResult<u32>,
    ) -> GenerationResult<Self> {
        end_settings(assets)?;
        let position = if let Some(p) = saved {
            p
        } else {
            let height = motion_height(origin_x, origin_z)?;
            require(
                (0..=256).contains(&height),
                "End dragon-fight heightmap outside dimension",
            )?;
            let bedrock = default_state(&assets.transforms, "minecraft:bedrock")?;
            let mut y = height - 1;
            while y > 63 && terrain([origin_x, y, origin_z])? == bedrock {
                y -= 1;
            }
            [origin_x, y.max(1), origin_z]
        };
        require(
            (1..253).contains(&position[1]),
            "saved End exit podium outside physical placement range",
        )?;
        Ok(Self { position, active })
    }
}
