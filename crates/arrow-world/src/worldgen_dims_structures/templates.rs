use super::*;
use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms};
use crate::worldgen::WorldgenAssets;
use arrow_protocol::nbt::NbtCompound;
use serde_json::Value;
use std::collections::BTreeSet;

/// Physical Nether/End column geometry from the pinned dimension_type
/// records, distinct from the 128-high density router. This is the checked
/// block/biome postimage container, not an invented terrain producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionKind {
    Nether,
    End,
}
impl DimensionKind {
    pub const fn min_y(self) -> i32 {
        0
    }
    pub const fn height(self) -> i32 {
        256
    }
    pub const fn noise_height(self) -> i32 {
        128
    }
    pub const fn biome_ids(self) -> &'static [&'static str] {
        match self {
            Self::Nether => &NetherBiomeSampler::NAMES,
            Self::End => &[
                "minecraft:the_end",
                "minecraft:end_highlands",
                "minecraft:end_midlands",
                "minecraft:end_barrens",
                "minecraft:small_end_islands",
            ],
        }
    }
}
#[derive(Debug, Clone)]
pub struct DimensionSection {
    blocks: Vec<u32>,
}
#[derive(Debug, Clone)]
pub struct DimensionBiomeSection {
    quart_biomes: Vec<String>,
}
#[derive(Debug, Clone)]
pub struct DimensionChunk {
    kind: DimensionKind,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    height: i32,
    sections: Vec<DimensionSection>,
    biomes: Vec<DimensionBiomeSection>,
    pub(super) end_crystals: Vec<EndCrystalPlacement>,
}
impl DimensionChunk {
    /// Require complete caller-produced physical data. No omitted section
    /// means fake air, no default biome is silently assigned.
    pub fn from_postimage(
        assets: &WorldgenAssets,
        kind: DimensionKind,
        cx: i32,
        cz: i32,
        sections: Vec<Vec<u32>>,
        biomes: Vec<Vec<String>>,
    ) -> GenerationResult<Self> {
        match kind {
            DimensionKind::Nether => {
                nether_settings(assets)?;
            }
            DimensionKind::End => {
                end_settings(assets)?;
            }
        }
        ChunkClip::new(cx, cz, kind.min_y(), kind.min_y() + kind.height())?;
        let count = (kind.height() / 16) as usize;
        require(
            sections.len() == count && biomes.len() == count,
            "incomplete physical dimension postimage",
        )?;
        for section in &sections {
            require(section.len() == 4096, "physical block section volume")?;
            require(
                section
                    .iter()
                    .all(|&v| assets.transforms.describe(v).is_some()),
                "unknown postimage block state",
            )?;
        }
        for section in &biomes {
            require(section.len() == 64, "physical biome section volume")?;
            require(
                section.iter().all(|v| {
                    kind.biome_ids().contains(&v.as_str()) && assets.biomes.contains_key(v)
                }),
                "biome outside physical dimension registry",
            )?;
        }
        Ok(Self {
            kind,
            chunk_x: cx,
            chunk_z: cz,
            min_y: kind.min_y(),
            height: kind.height(),
            sections: sections
                .into_iter()
                .map(|blocks| DimensionSection { blocks })
                .collect(),
            biomes: biomes
                .into_iter()
                .map(|quart_biomes| DimensionBiomeSection { quart_biomes })
                .collect(),
            end_crystals: Vec::new(),
        })
    }
    pub fn kind(&self) -> DimensionKind {
        self.kind
    }
    pub fn chunk(&self) -> (i32, i32) {
        (self.chunk_x, self.chunk_z)
    }
    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn height(&self) -> i32 {
        self.height
    }
    /// One intent per selected spike center in this chunk. The owner must
    /// create the native entity before consuming the rotation draw or
    /// applying the footprint's final bedrock/fire blocks.
    pub fn end_crystal_intents(&self) -> &[EndCrystalPlacement] {
        &self.end_crystals
    }
    pub fn block_section(&self, index: usize) -> Option<&[u32]> {
        self.sections.get(index).map(|v| v.blocks.as_slice())
    }
    pub fn biome_section(&self, index: usize) -> Option<&[String]> {
        self.biomes.get(index).map(|v| v.quart_biomes.as_slice())
    }
    fn block_slot(&self, p: [i32; 3]) -> GenerationResult<(usize, usize)> {
        let clip = ChunkClip::new(
            self.chunk_x,
            self.chunk_z,
            self.min_y,
            self.min_y + self.height,
        )?;
        require(clip.contains(p), "block outside physical dimension chunk")?;
        let local_y = (p[1] - self.min_y) as usize;
        let index = crate::types::section_block_index(
            p[0].rem_euclid(16) as usize,
            local_y % 16,
            p[2].rem_euclid(16) as usize,
        );
        Ok((local_y / 16, index))
    }
    pub fn block(&self, p: [i32; 3]) -> GenerationResult<u32> {
        let (section, index) = self.block_slot(p)?;
        Ok(self.sections[section].blocks[index])
    }
    /// Apply only static Set operations to an owned block/biome postimage.
    /// All entries are validated first. This is not an entity/BE/world
    /// mutation; operations requiring native drop effects cannot be applied.
    pub fn apply_static_block_plan(
        &mut self,
        assets: &WorldgenAssets,
        writes: &[BlockPlacement],
    ) -> GenerationResult<()> {
        require(writes.len() <= 262_144, "chunk feature operation limit")?;
        let mut slots = Vec::with_capacity(writes.len());
        for write in writes {
            require(
                write.operation == BlockPlanOperation::Set,
                "drop-effect operation requires native owner",
            )?;
            require(
                assets.transforms.describe(write.state).is_some(),
                "unknown planned block state",
            )?;
            let (section, index) = self.block_slot(write.position)?;
            slots.push((section, index, write.state));
        }
        for (section, index, state) in slots {
            self.sections[section].blocks[index] = state;
        }
        Ok(())
    }
}

impl LegacyWorldgenRandom {
    /// Structure.GenerationContext.makeRandom uses LegacyRandomSource(0)
    /// followed by setLargeFeatureSeed(seed, CHUNK x, CHUNK z).
    pub fn for_structure(seed: i64, cx: i32, cz: i32) -> Self {
        let mut rng = Self::from_seed(seed);
        let a = rng.next_long();
        let b = rng.next_long();
        Self::from_seed(i64::from(cx).wrapping_mul(a) ^ i64::from(cz).wrapping_mul(b) ^ seed)
    }
    pub fn next_double(&mut self) -> f64 {
        let high = u64::from(self.next_bits(26));
        let low = u64::from(self.next_bits(27));
        ((high << 27) | low) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn next_rotation(&mut self) -> GenerationResult<BlockRotation> {
        Ok([
            BlockRotation::None,
            BlockRotation::Clockwise90,
            BlockRotation::Clockwise180,
            BlockRotation::Counterclockwise90,
        ][self.next_int(4)? as usize])
    }
    pub fn next_between(&mut self, min: i32, max: i32) -> GenerationResult<i32> {
        require(min <= max, "invalid inclusive random range")?;
        let width = (i64::from(max) - i64::from(min) + 1)
            .try_into()
            .map_err(|_| DimensionStructureError::Overflow)?;
        add(min, self.next_int(width)? as i32)
    }
}
/// Mth.getSeed(BlockPos), used by StructurePlaceSettings.getRandom when
/// no explicit RNG is stored in the settings.
pub(super) fn template_position_seed(p: [i32; 3]) -> i64 {
    let l = i64::from(p[0].wrapping_mul(3_129_871))
        ^ i64::from(p[2]).wrapping_mul(116_129_781)
        ^ i64::from(p[1]);
    l.wrapping_mul(l)
        .wrapping_mul(42_317_861)
        .wrapping_add(l.wrapping_mul(11))
        >> 16
}
pub(super) fn palette_at(
    assets: &WorldgenAssets,
    id: &str,
    origin: [i32; 3],
) -> GenerationResult<usize> {
    let t = assets.templates.get(id)?;
    let bound = u32::try_from(t.palettes.len()).map_err(|_| DimensionStructureError::Overflow)?;
    Ok(LegacyWorldgenRandom::from_seed(template_position_seed(origin)).next_int(bound)? as usize)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureHeightmap {
    WorldSurfaceWg,
    OceanFloorWg,
    MotionBlockingNoLeaves,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateLiquidMode {
    IgnoreWaterlogging,
    ApplyNativeWaterlogging,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateIgnoreMode {
    StructureBlock,
    StructureAndAir,
}
#[derive(Debug, Clone)]
pub struct TemplatePiecePlan {
    pub template: String,
    pub transform: TemplateTransform,
    pub palette: usize,
    pub ignore: TemplateIgnoreMode,
    pub liquid: TemplateLiquidMode,
}
pub(super) fn make_template_piece(
    assets: &WorldgenAssets,
    id: &str,
    transform: TemplateTransform,
    ignore: TemplateIgnoreMode,
    liquid: TemplateLiquidMode,
) -> GenerationResult<TemplatePiecePlan> {
    Ok(TemplatePiecePlan {
        template: id.to_owned(),
        transform,
        palette: palette_at(assets, id, transform.origin)?,
        ignore,
        liquid,
    })
}
#[derive(Debug, Clone)]
pub struct LootAssignment {
    pub position: [i32; 3],
    pub loot_table: &'static str,
}
/// A real DATA marker requests a loot seed only when the owner observes
/// a new/eligible native randomizable container. Raw template/chest state
/// is retained. No RNG draw or receipt is fabricated during projection.
impl LootAssignment {
    pub fn stamp_created_chest(
        &self,
        nbt: &mut NbtCompound,
        next_long: impl FnOnce() -> i64,
    ) -> GenerationResult<()> {
        require(
            nbt.get_str("id") == Some("minecraft:chest")
                && nbt.get_int("x") == Some(self.position[0])
                && nbt.get_int("y") == Some(self.position[1])
                && nbt.get_int("z") == Some(self.position[2]),
            "new native chest identity",
        )?;
        use arrow_protocol::nbt::NbtTag;
        require(
            nbt.get("LootTable").is_none()
                && nbt.get("LootTableSeed").is_none()
                && nbt
                    .get("Items")
                    .is_none_or(|v| matches!(v,NbtTag::List(items)if items.is_empty())),
            "loot already assigned or chest not empty",
        )?;
        let seed = next_long();
        nbt.insert("LootTable", NbtTag::String(self.loot_table.to_owned()));
        if seed != 0 {
            nbt.insert("LootTableSeed", NbtTag::Long(seed));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
pub struct ConditionalSnowCap {
    pub position: [i32; 3],
    pub below: [i32; 3],
    pub snow_state: u32,
}
#[derive(Debug)]
pub struct ProcessedTemplatePiece {
    pub piece: TemplatePiecePlan,
    pub blocks: Vec<ProjectedTemplateBlock>,
    pub entities: Vec<ProjectedTemplateEntity>,
    pub marker_writes: Vec<BlockPlacement>,
    pub loot: Vec<LootAssignment>,
    pub snow_cap: Option<ConditionalSnowCap>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DataMarkerFamily {
    Igloo,
    Shipwreck,
}
/// Actual BlockIgnoreProcessor for igloo/shipwreck and DATA marker actions.
/// Native waterlogging, entity creation/finalization, BE insertion and
/// successful placement remain separate owner operations.
pub(super) fn project_known_template(
    assets: &WorldgenAssets,
    piece: TemplatePiecePlan,
    family: DataMarkerFamily,
    clip: ChunkClip,
) -> GenerationResult<ProcessedTemplatePiece> {
    let raw = project_template_chunk(
        assets,
        &piece.template,
        piece.palette,
        piece.transform,
        clip,
    )?;
    let mut out = ProcessedTemplatePiece {
        piece,
        blocks: Vec::new(),
        entities: raw.entities,
        marker_writes: Vec::new(),
        loot: Vec::new(),
        snow_cap: None,
    };
    for b in raw.blocks {
        let name = state_name(&assets.transforms, b.state)?;
        if name == "minecraft:structure_block" {
            let nbt = b
                .nbt
                .as_ref()
                .ok_or_else(|| invalid("missing official DATA marker NBT"))?;
            if nbt.get_str("mode") != Some("DATA") {
                continue;
            }
            let marker = nbt
                .get_str("metadata")
                .ok_or_else(|| invalid("missing official DATA marker metadata"))?;
            let loot = match family {
                DataMarkerFamily::Igloo => {
                    require(marker == "chest", "unexpected igloo DATA marker")?;
                    let air = default_state(&assets.transforms, "minecraft:air")?;
                    out.marker_writes.push(BlockPlacement {
                        position: b.position,
                        state: air,
                        operation: BlockPlanOperation::Set,
                    });
                    "minecraft:chests/igloo_chest"
                }
                DataMarkerFamily::Shipwreck => {
                    if marker == "map_chest" {
                        "minecraft:chests/shipwreck_map"
                    } else if marker == "treasure_chest" {
                        "minecraft:chests/shipwreck_treasure"
                    } else if marker == "supply_chest" {
                        "minecraft:chests/shipwreck_supply"
                    } else {
                        return Err(invalid("unexpected shipwreck DATA marker"));
                    }
                }
            };
            let position = shifted(b.position, [0, -1, 0])?;
            require(
                clip.contains(position),
                "DATA marker chest crosses owner clip",
            )?;
            out.loot.push(LootAssignment {
                position,
                loot_table: loot,
            });
            continue;
        }
        if out.piece.ignore == TemplateIgnoreMode::StructureAndAir && name == "minecraft:air" {
            continue;
        }
        out.blocks.push(b);
    }
    if family == DataMarkerFamily::Igloo && out.piece.template == "minecraft:igloo/top" {
        let p = out.piece.transform.block([3, 0, 5])?;
        if clip.contains(p) {
            out.snow_cap = Some(ConditionalSnowCap {
                position: p,
                below: shifted(p, [0, -1, 0])?,
                snow_state: default_state(&assets.transforms, "minecraft:snow_block")?,
            });
        }
    }
    Ok(out)
}

pub(super) fn structure_definition<'a>(
    assets: &'a WorldgenAssets,
    id: &str,
    kind: &str,
) -> GenerationResult<&'a crate::worldgen::StructureDefinition> {
    let definition = assets
        .structures
        .get(id)
        .ok_or_else(|| DimensionStructureError::MissingAsset(id.to_owned()))?;
    require(
        definition.kind == kind,
        "structure definition type mismatch",
    )?;
    Ok(definition)
}
/// Vanilla IglooStructure + IglooPieces layout. A selected chunk starts at
/// y=90, random rotation, 50% basement, 4..=11 units of three blocks,
/// bottom then middle segments then top. All transforms use actual NBT
/// templates and per-template native ground-height sample anchors.
#[derive(Debug, Clone)]
pub struct IglooStart {
    anchor: [i32; 3],
    rotation: BlockRotation,
    basement_units: Option<i32>,
}
impl IglooStart {
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
    ) -> GenerationResult<Self> {
        structure_definition(assets, "minecraft:igloo", "minecraft:igloo")?;
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        let rotation = rng.next_rotation()?;
        let basement_units = if rng.next_double() < 0.5 {
            Some(4 + rng.next_int(8)? as i32)
        } else {
            None
        };
        Ok(Self {
            anchor: [chunk_min(cx)?, 90, chunk_min(cz)?],
            rotation,
            basement_units,
        })
    }
    pub fn basement_units(&self) -> Option<i32> {
        self.basement_units
    }
    /// IglooPiece.postProcess temporarily moves each piece by surface-91.
    /// Sample the actual WORLD_SURFACE_WG at its transformed common-point
    /// position, not a guessed constant terrain height.
    pub fn adjust_pieces(
        &self,
        assets: &WorldgenAssets,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
    ) -> GenerationResult<Vec<TemplatePiecePlan>> {
        let mut out = Vec::new();
        let mut piece =
            |id: &str, pivot: [i32; 3], offset: [i32; 3], down: i32| -> GenerationResult<()> {
                let origin = shifted(self.anchor, [offset[0], offset[1] - down, offset[2]])?;
                let mut transform = TemplateTransform {
                    origin,
                    pivot,
                    mirror: BlockMirror::None,
                    rotation: self.rotation,
                };
                let p = transform.block([3 - offset[0], 0, -offset[2]])?;
                let surface = height(StructureHeightmap::WorldSurfaceWg, p[0], p[2])?;
                transform.origin[1] = add(transform.origin[1], add(surface, -91)?)?;
                out.push(make_template_piece(
                    assets,
                    id,
                    transform,
                    TemplateIgnoreMode::StructureBlock,
                    TemplateLiquidMode::IgnoreWaterlogging,
                )?);
                Ok(())
            };
        if let Some(n) = self.basement_units {
            piece("minecraft:igloo/bottom", [3, 6, 7], [0, -3, -2], n * 3)?;
            for i in 0..n - 1 {
                piece("minecraft:igloo/middle", [1, 3, 1], [2, -3, 4], i * 3)?;
            }
        }
        piece("minecraft:igloo/top", [3, 5, 5], [0, 0, 0], 0)?;
        Ok(out)
    }
}
pub fn plan_igloo_piece_chunk(
    assets: &WorldgenAssets,
    piece: TemplatePiecePlan,
    clip: ChunkClip,
) -> GenerationResult<ProcessedTemplatePiece> {
    require(
        matches!(
            piece.template.as_str(),
            "minecraft:igloo/top" | "minecraft:igloo/middle" | "minecraft:igloo/bottom"
        ) && piece.ignore == TemplateIgnoreMode::StructureBlock
            && piece.liquid == TemplateLiquidMode::IgnoreWaterlogging,
        "igloo piece placement settings",
    )?;
    project_known_template(assets, piece, DataMarkerFamily::Igloo, clip)
}

/// ShipwreckPieces uses exact ordered 11-entry beached and 20-entry ocean
/// candidate arrays. These are not sorted file names: order affects seeds.
pub(super) const SHIPWRECK_BEACHED: [&str; 11] = [
    "with_mast",
    "sideways_full",
    "sideways_fronthalf",
    "sideways_backhalf",
    "rightsideup_full",
    "rightsideup_fronthalf",
    "rightsideup_backhalf",
    "with_mast_degraded",
    "rightsideup_full_degraded",
    "rightsideup_fronthalf_degraded",
    "rightsideup_backhalf_degraded",
];
pub(super) const SHIPWRECK_OCEAN: [&str; 20] = [
    "with_mast",
    "upsidedown_full",
    "upsidedown_fronthalf",
    "upsidedown_backhalf",
    "sideways_full",
    "sideways_fronthalf",
    "sideways_backhalf",
    "rightsideup_full",
    "rightsideup_fronthalf",
    "rightsideup_backhalf",
    "with_mast_degraded",
    "upsidedown_full_degraded",
    "upsidedown_fronthalf_degraded",
    "upsidedown_backhalf_degraded",
    "sideways_full_degraded",
    "sideways_fronthalf_degraded",
    "sideways_backhalf_degraded",
    "rightsideup_full_degraded",
    "rightsideup_fronthalf_degraded",
    "rightsideup_backhalf_degraded",
];
#[derive(Debug, Clone)]
pub struct ShipwreckStart {
    template: String,
    transform: TemplateTransform,
    beached: bool,
}
impl ShipwreckStart {
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
        beached: bool,
    ) -> GenerationResult<Self> {
        let id = if beached {
            "minecraft:shipwreck_beached"
        } else {
            "minecraft:shipwreck"
        };
        let definition = structure_definition(assets, id, "minecraft:shipwreck")?;
        require(
            definition
                .parameters
                .get("is_beached")
                .and_then(Value::as_bool)
                == Some(beached),
            "shipwreck variant mismatch",
        )?;
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        let rotation = rng.next_rotation()?;
        let choices: &[&str] = if beached {
            &SHIPWRECK_BEACHED
        } else {
            &SHIPWRECK_OCEAN
        };
        let template = format!(
            "minecraft:shipwreck/{}",
            choices[rng.next_int(choices.len() as u32)? as usize]
        );
        let t = assets.templates.get(&template)?;
        require(
            t.palettes.len() == 8
                && t.size.iter().all(|&v| v > 0)
                && t.size[0] <= 32
                && t.size[1] <= 32,
            "non-pinned or large shipwreck requires native generation-height path",
        )?;
        Ok(Self {
            template,
            transform: TemplateTransform {
                origin: [chunk_min(cx)?, 90, chunk_min(cz)?],
                pivot: [4, 0, 15],
                mirror: BlockMirror::None,
                rotation,
            },
            beached,
        })
    }
    pub fn template(&self) -> &str {
        &self.template
    }
    /// All 20 pinned shipwreck templates fit the world-gen region by the
    /// native X/Y check. Its postProcess scans the unrotated raw size X/Z
    /// footprint from templatePosition, computes min/mean, adjusts height
    /// ONCE. For beached ships the caller draws nextInt(3) from the actual
    /// structure-decoration RNG, not the structure-start RNG.
    pub fn adjust_piece(
        &self,
        assets: &WorldgenAssets,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        beached_next_int_3: impl FnOnce() -> GenerationResult<u32>,
    ) -> GenerationResult<TemplatePiecePlan> {
        let t = assets.templates.get(&self.template)?;
        require(
            t.size.iter().all(|&v| v > 0) && t.size[0] <= 32 && t.size[1] <= 32 && t.size[2] <= 64,
            "shipwreck footprint",
        )?;
        let size = i64::from(t.size[0]) * i64::from(t.size[2]);
        let mut sum = 0i64;
        let mut min = i32::MAX;
        let map = if self.beached {
            StructureHeightmap::WorldSurfaceWg
        } else {
            StructureHeightmap::OceanFloorWg
        };
        for z in 0..t.size[2] {
            for x in 0..t.size[0] {
                let v = height(
                    map,
                    add(self.transform.origin[0], x)?,
                    add(self.transform.origin[2], z)?,
                )?;
                sum = sum
                    .checked_add(i64::from(v))
                    .ok_or(DimensionStructureError::Overflow)?;
                min = min.min(v);
            }
        }
        let base = if self.beached {
            let stagger = beached_next_int_3()?;
            require(stagger < 3, "shipwreck postProcess RNG nextInt(3)")?;
            add(add(min, -t.size[1] / 2)?, -(stagger as i32))?
        } else {
            i32::try_from(sum / size).map_err(|_| DimensionStructureError::Overflow)?
        };
        let mut transform = self.transform;
        transform.origin[1] = base;
        make_template_piece(
            assets,
            &self.template,
            transform,
            TemplateIgnoreMode::StructureAndAir,
            TemplateLiquidMode::ApplyNativeWaterlogging,
        )
    }
}
pub fn plan_shipwreck_piece_chunk(
    assets: &WorldgenAssets,
    piece: TemplatePiecePlan,
    clip: ChunkClip,
) -> GenerationResult<ProcessedTemplatePiece> {
    require(
        piece.template.starts_with("minecraft:shipwreck/")
            && piece.ignore == TemplateIgnoreMode::StructureAndAir
            && piece.liquid == TemplateLiquidMode::ApplyNativeWaterlogging,
        "shipwreck piece placement settings",
    )?;
    project_known_template(assets, piece, DataMarkerFamily::Shipwreck, clip)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OceanRuinTemperature {
    Cold,
    Warm,
}
#[derive(Debug, Clone)]
pub struct OceanRuinPieceStart {
    template: String,
    transform: TemplateTransform,
    temperature: OceanRuinTemperature,
    large: bool,
    integrity: f32,
}
#[derive(Debug, Clone)]
pub struct OceanRuinStart {
    pub pieces: Vec<OceanRuinPieceStart>,
}
pub(super) fn ruin_add(
    assets: &WorldgenAssets,
    out: &mut Vec<OceanRuinPieceStart>,
    temperature: OceanRuinTemperature,
    transform: TemplateTransform,
    large: bool,
    integrity: f32,
    rng: &mut LegacyWorldgenRandom,
) -> GenerationResult<()> {
    let mut add_piece = |name: String, integrity: f32| -> GenerationResult<()> {
        let template = format!("minecraft:underwater_ruin/{name}");
        let t = assets.templates.get(&template)?;
        require(
            t.palettes.len() == 1 && t.size.iter().all(|&v| v > 0 && v <= 32),
            "official ocean ruin template shape",
        )?;
        out.push(OceanRuinPieceStart {
            template,
            transform,
            temperature,
            large,
            integrity,
        });
        Ok(())
    };
    match temperature {
        OceanRuinTemperature::Warm => {
            let name = if large {
                format!("big_warm_{}", 4 + rng.next_int(4)?)
            } else {
                format!("warm_{}", 1 + rng.next_int(8)?)
            };
            add_piece(name, integrity)?;
        }
        OceanRuinTemperature::Cold => {
            let n = if large {
                [1, 2, 3, 8][rng.next_int(4)? as usize]
            } else {
                1 + rng.next_int(8)?
            };
            let prefix = if large { "big_" } else { "" };
            add_piece(format!("{prefix}brick_{n}"), integrity)?;
            add_piece(format!("{prefix}cracked_{n}"), 0.7)?;
            add_piece(format!("{prefix}mossy_{n}"), 0.5)?;
        }
    }
    Ok(())
}
pub(super) fn rectangle(a: [i32; 3], b: [i32; 3]) -> ([i32; 2], [i32; 2]) {
    (
        [a[0].min(b[0]), a[2].min(b[2])],
        [a[0].max(b[0]), a[2].max(b[2])],
    )
}
pub(super) fn intersects(a: ([i32; 2], [i32; 2]), b: ([i32; 2], [i32; 2])) -> bool {
    (0..2).all(|i| a.0[i] <= b.1[i] && b.0[i] <= a.1[i])
}
impl OceanRuinStart {
    /// OceanRuinStructure and OceanRuinPieces: actual registry probabilities,
    /// warm/cold layered templates, exact eight candidate offsets and
    /// four-to-eight cluster draws with main bounding-box exclusion.
    pub fn selected_start(
        assets: &WorldgenAssets,
        seed: i64,
        cx: i32,
        cz: i32,
        temperature: OceanRuinTemperature,
    ) -> GenerationResult<Self> {
        let (id, temp) = match temperature {
            OceanRuinTemperature::Cold => ("minecraft:ocean_ruin_cold", "cold"),
            OceanRuinTemperature::Warm => ("minecraft:ocean_ruin_warm", "warm"),
        };
        let d = structure_definition(assets, id, "minecraft:ocean_ruin")?;
        require(
            d.parameters.get("biome_temp").and_then(Value::as_str) == Some(temp),
            "ocean ruin temperature mismatch",
        )?;
        let probability = |key: &str| -> GenerationResult<f32> {
            let v = d
                .parameters
                .get(key)
                .and_then(Value::as_f64)
                .ok_or_else(|| invalid("ocean ruin probability"))? as f32;
            require(
                v.is_finite() && (0.0..=1.0).contains(&v),
                "ocean ruin probability range",
            )?;
            Ok(v)
        };
        let large_probability = probability("large_probability")?;
        let cluster_probability = probability("cluster_probability")?;
        let mut rng = LegacyWorldgenRandom::for_structure(seed, cx, cz);
        let origin = [chunk_min(cx)?, 90, chunk_min(cz)?];
        let rotation = rng.next_rotation()?;
        let transform = TemplateTransform {
            origin,
            pivot: [0, 0, 0],
            mirror: BlockMirror::None,
            rotation,
        };
        let large = rng.next_float() <= large_probability;
        let mut pieces = Vec::new();
        ruin_add(
            assets,
            &mut pieces,
            temperature,
            transform,
            large,
            if large { 0.9 } else { 0.8 },
            &mut rng,
        )?;
        if large && rng.next_float() <= cluster_probability {
            let end = transform.block([15, 0, 15])?;
            let main = rectangle(origin, end);
            let base = [main.0[0], 90, main.0[1]];
            let mut candidates = Vec::with_capacity(8);
            for (bx, xlo, xhi, bz, zlo, zhi) in [
                (-16, 1, 8, 16, 1, 7),
                (-16, 1, 8, 0, 1, 7),
                (-16, 1, 8, -16, 4, 8),
                (0, 1, 7, 16, 1, 7),
                (0, 1, 7, -16, 4, 6),
                (16, 1, 7, 16, 3, 8),
                (16, 1, 7, 0, 1, 7),
                (16, 1, 7, -16, 4, 8),
            ] {
                let x = bx + rng.next_between(xlo, xhi)?;
                let z = bz + rng.next_between(zlo, zhi)?;
                candidates.push(shifted(base, [x, 0, z])?);
            }
            let attempts = rng.next_between(4, 8)?;
            for _ in 0..attempts {
                if candidates.is_empty() {
                    break;
                }
                let idx = rng.next_int(candidates.len() as u32)? as usize;
                let origin = candidates.remove(idx);
                let t = TemplateTransform {
                    origin,
                    pivot: [0, 0, 0],
                    mirror: BlockMirror::None,
                    rotation: rng.next_rotation()?,
                };
                let bounds = rectangle(origin, t.block([5, 0, 6])?);
                if !intersects(bounds, main) {
                    ruin_add(assets, &mut pieces, temperature, t, false, 0.8, &mut rng)?;
                }
            }
        }
        Ok(Self { pieces })
    }
}
/// Native predicates required by OceanRuinPiece.getHeight. Actual ICE and
/// water tags are provided by the generated world owner; no name heuristic.
#[derive(Debug, Clone, Copy)]
pub struct OceanRuinTerrain {
    pub air: bool,
    pub fluid_water: bool,
    pub ice_tag: bool,
}
#[derive(Debug, Clone)]
pub struct OceanRuinAdjusted {
    pub piece: TemplatePiecePlan,
    pub temperature: OceanRuinTemperature,
    pub large: bool,
    pub integrity: f32,
}
impl OceanRuinPieceStart {
    pub fn template(&self) -> &str {
        &self.template
    }
    /// Exact postProcess origin floor and all-footprint downward scan,
    /// including native minY+1 bound and the X-span threshold.
    pub fn adjust(
        &self,
        assets: &WorldgenAssets,
        min_y: i32,
        mut height: impl FnMut(StructureHeightmap, i32, i32) -> GenerationResult<i32>,
        mut read: impl FnMut([i32; 3]) -> GenerationResult<OceanRuinTerrain>,
    ) -> GenerationResult<OceanRuinAdjusted> {
        let t = assets.templates.get(&self.template)?;
        let mut transform = self.transform;
        let initial = height(
            StructureHeightmap::OceanFloorWg,
            transform.origin[0],
            transform.origin[2],
        )?;
        require(
            initial > min_y && i64::from(initial) - i64::from(min_y) <= 4096,
            "ocean ruin floor bounds",
        )?;
        transform.origin[1] = initial;
        let end = transform.block([add(t.size[0], -1)?, 0, add(t.size[2], -1)?])?;
        let bounds = rectangle(transform.origin, end);
        let reference = initial - 1;
        let bottom = add(min_y, 1)?;
        let mut min = 512;
        let mut deep = 0;
        for z in bounds.0[1]..=bounds.1[1] {
            for x in bounds.0[0]..=bounds.1[0] {
                let mut y = reference;
                loop {
                    let block = read([x, y, z])?;
                    if !(block.air || block.fluid_water || block.ice_tag) || y <= bottom {
                        break;
                    }
                    y -= 1;
                }
                min = min.min(y);
                if y < reference - 2 {
                    deep += 1;
                }
            }
        }
        let span = (i64::from(transform.origin[0]) - i64::from(end[0])).abs();
        if reference - min > 2 && i64::from(deep) > span - 2 {
            transform.origin[1] = add(min, 1)?;
        }
        let piece = make_template_piece(
            assets,
            &self.template,
            transform,
            TemplateIgnoreMode::StructureAndAir,
            TemplateLiquidMode::ApplyNativeWaterlogging,
        )?;
        Ok(OceanRuinAdjusted {
            piece,
            temperature: self.temperature,
            large: self.large,
            integrity: self.integrity,
        })
    }
}

#[derive(Debug, Clone)]
pub struct OceanRuinChestIntent {
    pub loot: LootAssignment,
}
impl OceanRuinChestIntent {
    /// Native marker chest state samples actual FluidTags.WATER at the
    /// destination; orientation remains vanilla default (no reorient).
    pub fn state(&self, assets: &WorldgenAssets, fluid_water: bool) -> GenerationResult<u32> {
        state_with(
            &assets.transforms,
            "minecraft:chest",
            &[("waterlogged", if fluid_water { "true" } else { "false" })],
        )
    }
}
#[derive(Debug, Clone)]
pub struct DrownedSpawnIntent {
    pub block_position: [i32; 3],
    pub persistent: bool,
    pub marker_replacement_after_native_spawn: u32,
}
#[derive(Debug)]
pub struct OceanRuinChunkPlan {
    pub blocks: Vec<ProjectedTemplateBlock>,
    pub chests: Vec<OceanRuinChestIntent>,
    pub drowned: Vec<DrownedSpawnIntent>,
    pub whole_piece_suspicious_count: usize,
}
/// StructureTemplate.loadPalette sorts full, other, BE groups by y,x,z.
/// The exact pinned 48 ocean ruin palettes use only the following full
/// blocks, stairs, air and DATA markers. Other assets must not reuse this
/// restricted sort classification as if their shapes were known.
pub(super) fn ocean_order_group(name: &str, has_nbt: bool) -> GenerationResult<u8> {
    if has_nbt {
        return Ok(2);
    }
    if matches!(
        name,
        "minecraft:air" | "minecraft:stone_brick_stairs" | "minecraft:sandstone_stairs"
    ) {
        return Ok(1);
    }
    require(
        matches!(
            name,
            "minecraft:gravel"
                | "minecraft:magma_block"
                | "minecraft:sand"
                | "minecraft:chiseled_stone_bricks"
                | "minecraft:polished_granite"
                | "minecraft:sea_lantern"
                | "minecraft:stone_bricks"
                | "minecraft:purple_glazed_terracotta"
                | "minecraft:cracked_stone_bricks"
                | "minecraft:mossy_stone_bricks"
                | "minecraft:cut_sandstone"
                | "minecraft:mossy_cobblestone"
                | "minecraft:dark_oak_planks"
                | "minecraft:prismarine"
                | "minecraft:spruce_planks"
                | "minecraft:chiseled_sandstone"
                | "minecraft:bricks"
                | "minecraft:sandstone"
                | "minecraft:cobblestone"
                | "minecraft:obsidian"
                | "minecraft:light_blue_terracotta"
                | "minecraft:polished_diorite"
        ),
        "unknown ocean ruin palette geometry",
    )?;
    Ok(0)
}
/// Actual ocean ruin processor order: BlockRot -> ignore structure and air
/// -> globally capped archaeology RuleProcessor (5 matches). Evaluate ALL
/// surviving blocks of the piece before clipping, so a neighbouring chunk
/// cannot independently mint five more suspicious blocks. DATA markers
/// are read separately from original template, exactly as postProcess.
pub fn plan_ocean_ruin_piece_chunk(
    assets: &WorldgenAssets,
    world_seed: i64,
    adjusted: &OceanRuinAdjusted,
    clip: ChunkClip,
    sea_level: i32,
) -> GenerationResult<OceanRuinChunkPlan> {
    let piece = &adjusted.piece;
    require(
        piece.template.starts_with("minecraft:underwater_ruin/")
            && piece.palette == 0
            && piece.ignore == TemplateIgnoreMode::StructureAndAir
            && piece.liquid == TemplateLiquidMode::ApplyNativeWaterlogging
            && [0.5, 0.7, 0.8, 0.9].contains(&adjusted.integrity),
        "ocean ruin processor settings",
    )?;
    let template = assets.templates.get(&piece.template)?;
    require(
        template.palettes.len() == 1
            && template.entities.is_empty()
            && template.blocks.len() <= 32768,
        "ocean ruin template bound",
    )?;
    let palette = &template.palettes[0];
    let mut order = Vec::with_capacity(template.blocks.len());
    let mut unique = BTreeSet::new();
    for block in &template.blocks {
        let state = *palette
            .get(block.palette_index)
            .ok_or_else(|| invalid("ocean ruin palette index"))?;
        let name = state_name(&assets.transforms, state)?;
        let group = ocean_order_group(name, block.block_entity.is_some())?;
        let [x, y, z] = block.position;
        require(
            unique.insert(block.position),
            "duplicate ocean ruin template position",
        )?;
        order.push(((group, y, x, z), block, state));
    }
    order.sort_by_key(|row| row.0);
    let mut full = Vec::<ProjectedTemplateBlock>::new();
    let mut markers = Vec::<([i32; 3], String)>::new();
    for (_, block, source) in order {
        let pos = piece.transform.block(block.position)?;
        let name = state_name(&assets.transforms, source)?;
        if name == "minecraft:structure_block" {
            let nbt = block
                .block_entity
                .as_ref()
                .ok_or_else(|| invalid("ocean ruin marker NBT"))?;
            if nbt.get_str("mode") == Some("DATA") && clip.contains(pos) {
                markers.push((
                    pos,
                    nbt.get_str("metadata")
                        .ok_or_else(|| invalid("ocean ruin DATA marker metadata"))?
                        .to_owned(),
                ));
            }
            continue;
        }
        let mut rot = LegacyWorldgenRandom::from_seed(template_position_seed(pos));
        if rot.next_float() > adjusted.integrity || name == "minecraft:air" {
            continue;
        }
        let mirrored = assets
            .transforms
            .mirror(source, piece.transform.mirror)
            .ok_or_else(|| DimensionStructureError::BlockState(source.to_string()))?;
        let state = assets
            .transforms
            .rotate(mirrored, piece.transform.rotation)
            .ok_or_else(|| DimensionStructureError::BlockState(mirrored.to_string()))?;
        full.push(ProjectedTemplateBlock {
            position: pos,
            state,
            nbt: block.block_entity.clone(),
        });
    }
    // CappedProcessor uses world-seeded SingleThreadedRandomSource,
    // forkPositional().at(template origin), then shuffles all indices.
    let mut root = LegacyWorldgenRandom::from_seed(world_seed);
    let mut shuffle = LegacyWorldgenRandom::from_seed(
        root.next_long() ^ template_position_seed(piece.transform.origin),
    );
    let mut indices: Vec<usize> = (0..full.len()).collect();
    for n in (2..=indices.len()).rev() {
        let i = shuffle.next_int(n as u32)? as usize;
        indices.swap(n - 1, i);
    }
    let (source, target, loot) = match adjusted.temperature {
        OceanRuinTemperature::Warm => (
            "minecraft:sand",
            "minecraft:suspicious_sand",
            "minecraft:archaeology/ocean_ruin_warm",
        ),
        OceanRuinTemperature::Cold => (
            "minecraft:gravel",
            "minecraft:suspicious_gravel",
            "minecraft:archaeology/ocean_ruin_cold",
        ),
    };
    let target = default_state(&assets.transforms, target)?;
    let mut changed = 0;
    for index in indices {
        let b = &mut full[index];
        if state_name(&assets.transforms, b.state)? != source {
            continue;
        }
        // BlockMatch/AlwaysTrue/PosAlwaysTrue consume no random values.
        // RuleProcessor re-seeds from current block position; AppendLoot
        // copies prior tag and appends LootTable + even zero LootTableSeed.
        use arrow_protocol::nbt::NbtTag;
        let mut nbt = b.nbt.take().unwrap_or_default();
        let seed = LegacyWorldgenRandom::from_seed(template_position_seed(b.position)).next_long();
        nbt.insert("LootTable", NbtTag::String(loot.to_owned()));
        nbt.insert("LootTableSeed", NbtTag::Long(seed));
        b.state = target;
        b.nbt = Some(nbt);
        changed += 1;
        if changed == 5 {
            break;
        }
    }
    let mut result = OceanRuinChunkPlan {
        blocks: full
            .into_iter()
            .filter(|b| clip.contains(b.position))
            .collect(),
        chests: Vec::new(),
        drowned: Vec::new(),
        whole_piece_suspicious_count: changed,
    };
    for (position, marker) in markers {
        if marker == "chest" {
            let loot_table = if adjusted.large {
                "minecraft:chests/underwater_ruin_big"
            } else {
                "minecraft:chests/underwater_ruin_small"
            };
            result.chests.push(OceanRuinChestIntent {
                loot: LootAssignment {
                    position,
                    loot_table,
                },
            });
        } else if marker == "drowned" {
            let marker_replacement_after_native_spawn = default_state(
                &assets.transforms,
                if position[1] > sea_level {
                    "minecraft:air"
                } else {
                    "minecraft:water"
                },
            )?;
            result.drowned.push(DrownedSpawnIntent {
                block_position: position,
                persistent: true,
                marker_replacement_after_native_spawn,
            });
        } else {
            return Err(invalid("unknown ocean ruin DATA marker"));
        }
    }
    Ok(result)
}

/// ScatteredFeaturePiece / StructurePiece horizontal orientation uses a
/// different coordinate mapping from StructureTemplate rotation. Preserve
/// exact mirror/rotation state transforms, not a generic yaw approximation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PieceDirection {
    North,
    East,
    South,
    West,
}
impl PieceDirection {
    pub(super) fn random(rng: &mut LegacyWorldgenRandom) -> GenerationResult<Self> {
        Ok([Self::North, Self::East, Self::South, Self::West][rng.next_int(4)? as usize])
    }
    fn state_ops(self) -> (BlockMirror, BlockRotation) {
        match self {
            Self::North => (BlockMirror::None, BlockRotation::None),
            Self::South => (BlockMirror::LeftRight, BlockRotation::None),
            Self::East => (BlockMirror::None, BlockRotation::Clockwise90),
            Self::West => (BlockMirror::LeftRight, BlockRotation::Clockwise90),
        }
    }
    pub(super) fn spans(self, width: i32, depth: i32) -> (i32, i32) {
        match self {
            Self::North | Self::South => (width, depth),
            Self::East | Self::West => (depth, width),
        }
    }
    pub(super) fn world(
        self,
        origin: [i32; 3],
        width: i32,
        depth: i32,
        p: [i32; 3],
    ) -> GenerationResult<[i32; 3]> {
        let (span_x, span_z) = self.spans(width, depth);
        let (x, z) = match self {
            Self::North => (p[0], span_z - 1 - p[2]),
            Self::South => (p[0], p[2]),
            Self::East => (p[2], p[0]),
            Self::West => (span_x - 1 - p[2], p[0]),
        };
        shifted(origin, [x, p[1], z])
    }
    pub(super) fn state(
        self,
        transforms: &BlockStateTransforms,
        state: u32,
    ) -> GenerationResult<u32> {
        let (mirror, rotation) = self.state_ops();
        let v = transforms
            .mirror(state, mirror)
            .ok_or_else(|| DimensionStructureError::BlockState(state.to_string()))?;
        transforms
            .rotate(v, rotation)
            .ok_or_else(|| DimensionStructureError::BlockState(v.to_string()))
    }
}
