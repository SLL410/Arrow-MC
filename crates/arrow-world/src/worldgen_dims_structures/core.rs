use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms};
use crate::worldgen::{NoiseSettings, WorldgenAssets, quantize_climate_coordinate};
use arrow_protocol::generated::{blocks, registries::entity_type};
use arrow_protocol::nbt::NbtCompound;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, thiserror::Error)]
pub enum DimensionStructureError {
    #[error("missing official registry asset: {0}")]
    MissingAsset(String),
    #[error("invalid worldgen data or argument: {0}")]
    Invalid(&'static str),
    #[error("missing exact block state: {0}")]
    BlockState(String),
    #[error("worldgen coordinates or arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Asset(#[from] crate::worldgen::AssetError),
}
pub type GenerationResult<T> = Result<T, DimensionStructureError>;
pub(super) fn invalid(s: &'static str) -> DimensionStructureError {
    DimensionStructureError::Invalid(s)
}
pub(super) fn require(ok: bool, message: &'static str) -> GenerationResult<()> {
    if ok { Ok(()) } else { Err(invalid(message)) }
}
pub(super) fn add(a: i32, b: i32) -> GenerationResult<i32> {
    a.checked_add(b).ok_or(DimensionStructureError::Overflow)
}
pub(super) fn chunk_min(c: i32) -> GenerationResult<i32> {
    c.checked_mul(16).ok_or(DimensionStructureError::Overflow)
}
pub(super) fn default_state(
    transforms: &BlockStateTransforms,
    name: &str,
) -> GenerationResult<u32> {
    let id = blocks::default_state_id(name)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| DimensionStructureError::BlockState(name.to_owned()))?;
    require(
        transforms.describe(id).is_some_and(|v| v.name == name),
        "registry default mismatch",
    )?;
    Ok(id)
}
pub(super) fn state_with(
    transforms: &BlockStateTransforms,
    name: &str,
    changes: &[(&str, &str)],
) -> GenerationResult<u32> {
    let id = default_state(transforms, name)?;
    let mut key = transforms
        .describe(id)
        .ok_or_else(|| DimensionStructureError::BlockState(name.to_owned()))?
        .clone();
    for &(k, v) in changes {
        let property = key
            .properties
            .get_mut(k)
            .ok_or_else(|| DimensionStructureError::BlockState(format!("{name}:{k}")))?;
        *property = v.to_owned();
    }
    transforms
        .resolve_exact(&key)
        .ok_or_else(|| DimensionStructureError::BlockState(format!("{name}:{:?}", key.properties)))
}
/// Actual parsed dimension settings; no synthetic height proxy.
pub fn nether_settings(assets: &WorldgenAssets) -> GenerationResult<&NoiseSettings> {
    dimension_settings(
        assets,
        "minecraft:nether",
        32,
        "minecraft:netherrack",
        "minecraft:lava",
        false,
    )
}
pub fn end_settings(assets: &WorldgenAssets) -> GenerationResult<&NoiseSettings> {
    dimension_settings(
        assets,
        "minecraft:end",
        0,
        "minecraft:end_stone",
        "minecraft:air",
        true,
    )
}
pub(super) fn dimension_settings<'a>(
    assets: &'a WorldgenAssets,
    id: &str,
    sea: i32,
    stone: &str,
    fluid: &str,
    no_mobs: bool,
) -> GenerationResult<&'a NoiseSettings> {
    let settings = assets
        .noise_settings
        .get(id)
        .ok_or_else(|| DimensionStructureError::MissingAsset(id.to_owned()))?;
    require(
        settings.min_y == 0
            && settings.height == 128
            && settings.sea_level == sea
            && settings.legacy_random_source
            && settings.disable_mob_generation == no_mobs
            && settings.default_block == default_state(&assets.transforms, stone)?
            && settings.default_fluid == default_state(&assets.transforms, fluid)?,
        "dimension settings differ from pinned 26.3",
    )?;
    for key in [
        "chunk_surface_level",
        "continents",
        "depth",
        "erosion",
        "final_density",
        "ridges",
        "temperature",
        "vegetation",
    ] {
        require(
            settings.router.contains_key(key),
            "missing dimension density router entry",
        )?;
    }
    Ok(settings)
}

/// LegacyRandomSource/BitRandomSource stream, not the crate's xoroshiro.
#[derive(Debug, Clone)]
pub struct LegacyWorldgenRandom {
    state: u64,
}
impl LegacyWorldgenRandom {
    const MULTIPLIER: u64 = 0x5deece66d;
    const MASK: u64 = (1u64 << 48) - 1;
    pub fn from_seed(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ Self::MULTIPLIER) & Self::MASK,
        }
    }
    fn advance(&mut self) {
        self.state = self.state.wrapping_mul(Self::MULTIPLIER).wrapping_add(11) & Self::MASK;
    }
    pub(super) fn next_bits(&mut self, bits: u32) -> u32 {
        self.advance();
        (self.state >> (48 - bits)) as u32
    }
    pub fn next_long(&mut self) -> i64 {
        let high = self.next_bits(32) as i32 as i64;
        let low = self.next_bits(32) as i32 as i64;
        (high << 32).wrapping_add(low)
    }
    pub fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_int(&mut self, bound: u32) -> GenerationResult<u32> {
        require(bound > 0 && bound <= i32::MAX as u32, "legacy RNG bound")?;
        if bound.is_power_of_two() {
            return Ok(((u64::from(bound) * u64::from(self.next_bits(31))) >> 31) as u32);
        }
        loop {
            let bits = self.next_bits(31);
            let value = bits % bound;
            if (bits - value).wrapping_add(bound - 1) <= i32::MAX as u32 {
                return Ok(value);
            }
        }
    }
    /// setDecorationSeed uses minimum BLOCK coordinates, signed long wrapping.
    pub fn for_decoration(seed: i64, cx: i32, cz: i32) -> GenerationResult<Self> {
        let mut rng = Self::from_seed(seed);
        let a = rng.next_long() | 1;
        let b = rng.next_long() | 1;
        let decorated = i64::from(chunk_min(cx)?)
            .wrapping_mul(a)
            .wrapping_add(i64::from(chunk_min(cz)?).wrapping_mul(b))
            ^ seed;
        Ok(Self::from_seed(decorated))
    }
}
/// MultiNoiseBiomeSourceParameterList$Preset$1: five actual temperature /
/// vegetation / offset points. Previous leaf wins equal distances, as RTree.
#[derive(Debug, Default)]
pub struct NetherBiomeSampler {
    last: Option<usize>,
}
impl NetherBiomeSampler {
    pub(super) const NAMES: [&'static str; 5] = [
        "minecraft:nether_wastes",
        "minecraft:soul_sand_valley",
        "minecraft:crimson_forest",
        "minecraft:warped_forest",
        "minecraft:basalt_deltas",
    ];
    const POINTS: [[f32; 3]; 5] = [
        [0.0, 0.0, 0.0],
        [0.0, -0.5, 0.0],
        [0.4, 0.0, 0.0],
        [0.0, 0.5, 0.375],
        [-0.5, 0.0, 0.175],
    ];
    pub fn find(&mut self, temperature: f32, vegetation: f32) -> GenerationResult<&'static str> {
        require(
            temperature.is_finite() && vegetation.is_finite(),
            "nonfinite Nether density climate",
        )?;
        let t = i128::from(quantize_climate_coordinate(temperature));
        let h = i128::from(quantize_climate_coordinate(vegetation));
        let distance = |i: usize| -> GenerationResult<i128> {
            let [a, b, o] = Self::POINTS[i].map(quantize_climate_coordinate);
            let t = t - i128::from(a);
            let h = h - i128::from(b);
            let o = i128::from(o);
            t.checked_mul(t)
                .and_then(|v| h.checked_mul(h).and_then(|w| v.checked_add(w)))
                .and_then(|v| v.checked_add(o * o))
                .ok_or(DimensionStructureError::Overflow)
        };
        let mut index = self.last.unwrap_or(0);
        let mut best = distance(index)?;
        // Five leaves: stable ascending absolute parameter centers.
        for i in [0, 2, 1, 4, 3] {
            let next = distance(i)?;
            if next < best {
                index = i;
                best = next;
            }
        }
        self.last = Some(index);
        Ok(Self::NAMES[index])
    }
}

/// EndIslandFunction.compileSampler: legacy world seed, 17292 nextInt
/// draws, SimplexNoise(random,true). Zero offsets still consume the
/// three nextDouble draws in GradientNoise's constructor.
#[derive(Debug, Clone)]
pub struct EndIslandSampler {
    permutation: [u8; 256],
}
impl EndIslandSampler {
    pub fn new(seed: i64) -> GenerationResult<Self> {
        let mut rng = LegacyWorldgenRandom::from_seed(seed);
        for _ in 0..(17_292 + 6) {
            rng.advance();
        }
        let mut permutation = std::array::from_fn(|i| i as u8);
        for i in 0..256usize {
            let offset = rng.next_int((256 - i) as u32)? as usize;
            permutation.swap(i, i + offset);
        }
        Ok(Self { permutation })
    }
    fn perm(&self, i: i32) -> i32 {
        i32::from(self.permutation[(i & 255) as usize])
    }
    fn simplex(&self, x: f64, z: f64) -> f32 {
        const GRADIENT: [[f64; 2]; 12] = [
            [1., 1.],
            [-1., 1.],
            [1., -1.],
            [-1., -1.],
            [1., 0.],
            [-1., 0.],
            [1., 0.],
            [-1., 0.],
            [0., 1.],
            [0., -1.],
            [0., 1.],
            [0., -1.],
        ];
        let root = 3.0f64.sqrt();
        let f2 = 0.5 * (root - 1.0);
        let g2 = (3.0 - root) / 6.0;
        let skew = (x + z) * f2;
        let i = (x + skew).floor() as i32;
        let j = (z + skew).floor() as i32;
        let unskew = f64::from(i.wrapping_add(j)) * g2;
        let x0 = x - (f64::from(i) - unskew);
        let z0 = z - (f64::from(j) - unskew);
        let (a, b) = if x0 > z0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - f64::from(a) + g2;
        let z1 = z0 - f64::from(b) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let z2 = z0 - 1.0 + 2.0 * g2;
        let ii = i & 255;
        let jj = j & 255;
        let g0 = (self.perm(ii + self.perm(jj)) % 12) as usize;
        let g1 = (self.perm(ii + a + self.perm(jj + b)) % 12) as usize;
        let g2i = (self.perm(ii + 1 + self.perm(jj + 1)) % 12) as usize;
        let corner = |g: usize, x: f64, z: f64| {
            let t = 0.5 - x * x - z * z;
            if t < 0.0 {
                0.0
            } else {
                let t = t * t;
                t * t * (GRADIENT[g][0] * x + GRADIENT[g][1] * z)
            }
        };
        (70.0 * (corner(g0, x0, z0) + corner(g1, x1, z1) + corner(g2i, x2, z2))) as f32
    }
    /// Actual 26.3 outer-island erosion, not old radial central height.
    pub fn erosion(&self, block_x: i32, block_z: i32) -> f32 {
        let x = block_x / 8;
        let z = block_z / 8;
        let center_x = x / 2;
        let center_z = z / 2;
        let dx = x % 2;
        let dz = z % 2;
        let mut height = -100.0f32;
        for i in -12..=12 {
            for j in -12..=12 {
                let sx = i64::from(center_x + i);
                let sz = i64::from(center_z + j);
                if sx * sx + sz * sz <= 4096 || self.simplex(sx as f64, sz as f64) >= -0.9 {
                    continue;
                }
                let f = ((sx as f32).abs() * 3439.0 + (sz as f32).abs() * 147.0) % 13.0 + 9.0;
                let a = (dx - 2 * i) as f32;
                let b = (dz - 2 * j) as f32;
                height = height.max((100.0 - (a * a + b * b).sqrt() * f).clamp(-100.0, 80.0));
            }
        }
        (height - 8.0) / 128.0
    }
    /// TheEndBiomeSource uses quart positions, central radius in chunk
    /// coordinates, then actual erosion at the center of the outer chunk.
    pub fn biome(&self, quart_x: i32, quart_z: i32) -> GenerationResult<&'static str> {
        let x = quart_x.div_euclid(4);
        let z = quart_z.div_euclid(4);
        if i64::from(x) * i64::from(x) + i64::from(z) * i64::from(z) <= 4096 {
            return Ok("minecraft:the_end");
        }
        let e = self.erosion(add(chunk_min(x)?, 8)?, add(chunk_min(z)?, 8)?);
        Ok(if e > 0.25 {
            "minecraft:end_highlands"
        } else if e >= -0.0625 {
            "minecraft:end_midlands"
        } else if e < -0.21875 {
            "minecraft:small_end_islands"
        } else {
            "minecraft:end_barrens"
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkClip {
    x: i32,
    z: i32,
    pub(super) min_y: i32,
    pub(super) max_y_exclusive: i32,
}
impl ChunkClip {
    pub fn new(x: i32, z: i32, min_y: i32, max_y_exclusive: i32) -> GenerationResult<Self> {
        chunk_min(x)?;
        chunk_min(z)?;
        require(
            min_y < max_y_exclusive && i64::from(max_y_exclusive) - i64::from(min_y) <= 4096,
            "chunk vertical bounds",
        )?;
        Ok(Self {
            x,
            z,
            min_y,
            max_y_exclusive,
        })
    }
    pub fn chunk(self) -> (i32, i32) {
        (self.x, self.z)
    }
    pub fn vertical_range(self) -> (i32, i32) {
        (self.min_y, self.max_y_exclusive)
    }
    pub(super) fn contains(self, p: [i32; 3]) -> bool {
        p[0].div_euclid(16) == self.x
            && p[2].div_euclid(16) == self.z
            && p[1] >= self.min_y
            && p[1] < self.max_y_exclusive
    }
}
#[derive(Debug, Clone, Copy)]
pub struct TemplateTransform {
    pub origin: [i32; 3],
    pub pivot: [i32; 3],
    pub mirror: BlockMirror,
    pub rotation: BlockRotation,
}
impl TemplateTransform {
    pub fn block(self, p: [i32; 3]) -> GenerationResult<[i32; 3]> {
        let (mut x, mut z) = (i64::from(p[0]), i64::from(p[2]));
        let (px, pz) = (i64::from(self.pivot[0]), i64::from(self.pivot[2]));
        match self.mirror {
            BlockMirror::None => {}
            BlockMirror::LeftRight => z = -z,
            BlockMirror::FrontBack => x = -x,
        }
        (x, z) = match self.rotation {
            BlockRotation::None => (x, z),
            BlockRotation::Counterclockwise90 => (px - pz + z, px + pz - x),
            BlockRotation::Clockwise90 => (px + pz - z, pz - px + x),
            BlockRotation::Clockwise180 => (2 * px - x, 2 * pz - z),
        };
        let to_int = |n: i64| i32::try_from(n).map_err(|_| DimensionStructureError::Overflow);
        Ok([
            to_int(x + i64::from(self.origin[0]))?,
            add(p[1], self.origin[1])?,
            to_int(z + i64::from(self.origin[2]))?,
        ])
    }
    pub fn entity(self, p: [f64; 3]) -> GenerationResult<[f64; 3]> {
        require(
            p.iter().all(|v| v.is_finite()),
            "nonfinite template entity coordinate",
        )?;
        let (mut x, mut z) = (p[0], p[2]);
        let (px, pz) = (f64::from(self.pivot[0]), f64::from(self.pivot[2]));
        match self.mirror {
            BlockMirror::None => {}
            BlockMirror::LeftRight => z = 1. - z,
            BlockMirror::FrontBack => x = 1. - x,
        }
        (x, z) = match self.rotation {
            BlockRotation::None => (x, z),
            BlockRotation::Counterclockwise90 => (px - pz + z, px + pz + 1. - x),
            BlockRotation::Clockwise90 => (px + pz + 1. - z, pz - px + x),
            BlockRotation::Clockwise180 => (2. * px + 1. - x, 2. * pz + 1. - z),
        };
        let out = [
            x + f64::from(self.origin[0]),
            p[1] + f64::from(self.origin[1]),
            z + f64::from(self.origin[2]),
        ];
        require(
            out.iter()
                .all(|v| v.is_finite() && *v >= i32::MIN as f64 && *v <= i32::MAX as f64),
            "template entity position overflow",
        )?;
        Ok(out)
    }
}
/// Transformed raw template data. Processors, DATA markers, subclass
/// entity orientation, loot RNG, block-entity insertion and waterlogging
/// remain distinct owner stages. NBT retained with exact transformed anchor.
#[derive(Debug, Clone)]
pub struct ProjectedTemplateBlock {
    pub position: [i32; 3],
    pub state: u32,
    pub nbt: Option<NbtCompound>,
}
#[derive(Debug, Clone)]
pub struct ProjectedTemplateEntity {
    pub position: [f64; 3],
    pub block_position: [i32; 3],
    pub nbt: NbtCompound,
    pub transform: TemplateTransform,
}
#[derive(Debug)]
pub struct TemplateChunkProjection {
    pub template: String,
    pub palette: usize,
    pub blocks: Vec<ProjectedTemplateBlock>,
    pub entities: Vec<ProjectedTemplateEntity>,
}
pub fn project_template_chunk(
    assets: &WorldgenAssets,
    template_id: &str,
    palette_index: usize,
    transform: TemplateTransform,
    clip: ChunkClip,
) -> GenerationResult<TemplateChunkProjection> {
    let template = assets.templates.get(template_id)?;
    let palette = template
        .palettes
        .get(palette_index)
        .ok_or_else(|| invalid("template palette index"))?;
    require(
        template.blocks.len() <= 1_170_664 && template.entities.len() <= 288,
        "pinned structure inventory bound",
    )?;
    let mut states = BTreeMap::new();
    let mut positions = BTreeSet::new();
    let mut output = TemplateChunkProjection {
        template: template_id.to_owned(),
        palette: palette_index,
        blocks: Vec::new(),
        entities: Vec::new(),
    };
    for block in &template.blocks {
        let p = transform.block(block.position)?;
        if !clip.contains(p) {
            continue;
        }
        require(positions.insert(p), "duplicate transformed template block")?;
        let source = *palette
            .get(block.palette_index)
            .ok_or_else(|| invalid("template block palette index"))?;
        let state = if let Some(&value) = states.get(&source) {
            value
        } else {
            let mirrored = assets
                .transforms
                .mirror(source, transform.mirror)
                .ok_or_else(|| DimensionStructureError::BlockState(source.to_string()))?;
            let rotated = assets
                .transforms
                .rotate(mirrored, transform.rotation)
                .ok_or_else(|| DimensionStructureError::BlockState(mirrored.to_string()))?;
            states.insert(source, rotated);
            rotated
        };
        output.blocks.push(ProjectedTemplateBlock {
            position: p,
            state,
            nbt: block.block_entity.clone(),
        });
    }
    for entity in &template.entities {
        // Vanilla clips by transformed integer anchor, not floor of Vec3.
        let p = transform.block(entity.block_position)?;
        if clip.contains(p) {
            output.entities.push(ProjectedTemplateEntity {
                position: transform.entity(entity.position)?,
                block_position: p,
                nbt: entity.nbt.clone(),
                transform,
            });
        }
    }
    Ok(output)
}

/// Seeded EndSpikeFeature SpikeCacheLoader geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndSpikeSpec {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}
pub fn end_spikes(seed: i64) -> GenerationResult<Vec<EndSpikeSpec>> {
    let mut world_rng = LegacyWorldgenRandom::from_seed(seed);
    let mut rng = LegacyWorldgenRandom::from_seed(world_rng.next_long() & 65535);
    let mut ids: [i32; 10] = std::array::from_fn(|i| i as i32);
    for n in (2..=ids.len()).rev() {
        let j = rng.next_int(n as u32)? as usize;
        ids.swap(n - 1, j);
    }
    Ok(ids
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            let angle = 2.0 * (-std::f64::consts::PI + 0.3141592653589793 * i as f64);
            EndSpikeSpec {
                center_x: (42.0 * angle.cos()).floor() as i32,
                center_z: (42.0 * angle.sin()).floor() as i32,
                radius: 2 + value / 3,
                height: 76 + 3 * value,
                guarded: value == 1 || value == 2,
            }
        })
        .collect())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockPlanOperation {
    Set,
    DropPreviousIfDifferentThenSet,
}
#[derive(Debug, Clone, Copy)]
pub struct BlockPlacement {
    pub position: [i32; 3],
    pub state: u32,
    pub operation: BlockPlanOperation,
}
#[derive(Debug, Clone, Copy)]
pub struct EndCrystalPlacement {
    pub position: [f64; 3],
    pub pedestal: [i32; 3],
}
#[derive(Debug)]
pub struct SpikeChunkPlan {
    pub blocks: Vec<BlockPlacement>,
    pub crystals: Vec<EndCrystalPlacement>,
}
// Pinned data/minecraft/dimension_type/the_end.json has physical height
// 256. Noise settings height 128 is only terrain density extent.
pub const END_DIMENSION_MIN_Y: i32 = 0;
pub const END_DIMENSION_HEIGHT: i32 = 256;
pub(super) fn feature<'a>(assets: &'a WorldgenAssets, id: &str) -> GenerationResult<&'a Value> {
    assets
        .registries
        .get("feature")
        .and_then(|v| v.get(id))
        .ok_or_else(|| DimensionStructureError::MissingAsset(id.to_owned()))
}
/// Static obsidian/air/bars projection. Pedestal and fire are conditional
/// on actual native crystal creation; the intent does not claim an entity.
pub fn plan_spike_chunk(
    assets: &WorldgenAssets,
    seed: i64,
    clip: ChunkClip,
) -> GenerationResult<SpikeChunkPlan> {
    end_settings(assets)?;
    let config = feature(assets, "minecraft:end_spike")?;
    require(
        config.get("type").and_then(Value::as_str) == Some("minecraft:end_spike")
            && config
                .get("spikes")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty),
        "official End spike configuration",
    )?;
    require(
        clip.min_y == END_DIMENSION_MIN_Y
            && clip.max_y_exclusive == END_DIMENSION_MIN_Y + END_DIMENSION_HEIGHT,
        "End spike physical dimension height",
    )?;
    let mut out = SpikeChunkPlan {
        blocks: Vec::new(),
        crystals: Vec::new(),
    };
    let obsidian = default_state(&assets.transforms, "minecraft:obsidian")?;
    let air = default_state(&assets.transforms, "minecraft:air")?;
    let mut bars = BTreeMap::<[bool; 4], u32>::new();
    for s in end_spikes(seed)? {
        for z in s.center_z - s.radius..=s.center_z + s.radius {
            for y in END_DIMENSION_MIN_Y..=s.height + 10 {
                for x in s.center_x - s.radius..=s.center_x + s.radius {
                    let p = [x, y, z];
                    if !clip.contains(p) {
                        continue;
                    }
                    let inside = (x - s.center_x).pow(2) + (z - s.center_z).pow(2)
                        <= s.radius * s.radius + 1;
                    if inside && y < s.height {
                        out.blocks.push(BlockPlacement {
                            position: p,
                            state: obsidian,
                            operation: BlockPlanOperation::Set,
                        });
                    } else if y > 65 {
                        out.blocks.push(BlockPlacement {
                            position: p,
                            state: air,
                            operation: BlockPlanOperation::Set,
                        });
                    }
                }
            }
        }
        if s.guarded {
            for x in -2i32..=2 {
                for z in -2i32..=2 {
                    for y in 0..=3 {
                        let p = [s.center_x + x, s.height + y, s.center_z + z];
                        if !clip.contains(p) {
                            continue;
                        }
                        let a = x.abs() == 2;
                        let b = z.abs() == 2;
                        let roof = y == 3;
                        if !a && !b && !roof {
                            continue;
                        }
                        let north_south = a || roof;
                        let west_east = b || roof;
                        let sides = [
                            north_south && z != -2,
                            north_south && z != 2,
                            west_east && x != -2,
                            west_east && x != 2,
                        ];
                        let state = if let Some(&state) = bars.get(&sides) {
                            state
                        } else {
                            let bool_str = |v: bool| if v { "true" } else { "false" };
                            let state = state_with(
                                &assets.transforms,
                                "minecraft:iron_bars",
                                &[
                                    ("north", bool_str(sides[0])),
                                    ("south", bool_str(sides[1])),
                                    ("west", bool_str(sides[2])),
                                    ("east", bool_str(sides[3])),
                                ],
                            )?;
                            bars.insert(sides, state);
                            state
                        };
                        out.blocks.push(BlockPlacement {
                            position: p,
                            state,
                            operation: BlockPlanOperation::Set,
                        });
                    }
                }
            }
        }
        let pedestal = [s.center_x, s.height, s.center_z];
        if clip.contains(pedestal) {
            out.crystals.push(EndCrystalPlacement {
                position: [
                    f64::from(s.center_x) + 0.5,
                    f64::from(s.height + 1),
                    f64::from(s.center_z) + 0.5,
                ],
                pedestal,
            });
        }
    }
    Ok(out)
}

/// EndPodiumFeature exact radius and ordered block operations; active
/// fountain preserves conditional drop-previous semantics as an operation.
pub fn plan_end_podium(
    assets: &WorldgenAssets,
    base_y: i32,
    active: bool,
    clip: ChunkClip,
) -> GenerationResult<Vec<BlockPlacement>> {
    plan_end_podium_at(assets, [0, base_y, 0], active, clip)
}
pub fn plan_end_podium_at(
    assets: &WorldgenAssets,
    center: [i32; 3],
    active: bool,
    clip: ChunkClip,
) -> GenerationResult<Vec<BlockPlacement>> {
    end_settings(assets)?;
    let [cx, base_y, cz] = center;
    add(cx, -4)?;
    add(cx, 4)?;
    add(cz, -4)?;
    add(cz, 4)?;
    let config = feature(
        assets,
        if active {
            "minecraft:end_podium_active"
        } else {
            "minecraft:end_podium_inactive"
        },
    )?;
    require(
        config.get("type").and_then(Value::as_str) == Some("minecraft:end_podium")
            && config
                .get("active")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                == active,
        "official End podium configuration",
    )?;
    require(
        clip.min_y == END_DIMENSION_MIN_Y
            && clip.max_y_exclusive == END_DIMENSION_MIN_Y + END_DIMENSION_HEIGHT
            && base_y > clip.min_y
            && base_y < clip.max_y_exclusive - 3,
        "End podium physical dimension bounds",
    )?;
    let bedrock = default_state(&assets.transforms, "minecraft:bedrock")?;
    let stone = default_state(&assets.transforms, "minecraft:end_stone")?;
    let air = default_state(&assets.transforms, "minecraft:air")?;
    let portal = default_state(&assets.transforms, "minecraft:end_portal")?;
    let mode = if active {
        BlockPlanOperation::DropPreviousIfDifferentThenSet
    } else {
        BlockPlanOperation::Set
    };
    let mut out = Vec::new();
    let mut push = |position, state, operation| {
        if clip.contains(position) {
            out.push(BlockPlacement {
                position,
                state,
                operation,
            });
        }
    };
    for z in -4i32..=4 {
        for y in -1i32..=32 {
            for x in -4i32..=4 {
                let distance = x * x + y * y + z * z;
                if distance >= 13 {
                    continue;
                }
                let inner = distance <= 6;
                let p = [add(cx, x)?, add(base_y, y)?, add(cz, z)?];
                if y < 0 {
                    if inner {
                        push(p, bedrock, BlockPlanOperation::Set);
                    } else {
                        push(p, stone, mode);
                    }
                } else if y > 0 {
                    push(p, air, mode);
                } else if !inner {
                    push(p, bedrock, BlockPlanOperation::Set);
                } else if active {
                    push(p, portal, mode);
                } else {
                    push(p, air, BlockPlanOperation::Set);
                }
            }
        }
    }
    for y in 0..4 {
        push([cx, add(base_y, y)?, cz], bedrock, BlockPlanOperation::Set);
    }
    for (x, z, direction) in [
        (0, -1, "north"),
        (1, 0, "east"),
        (0, 1, "south"),
        (-1, 0, "west"),
    ] {
        let torch = state_with(
            &assets.transforms,
            "minecraft:wall_torch",
            &[("facing", direction)],
        )?;
        push(
            [add(cx, x)?, add(base_y, 2)?, add(cz, z)?],
            torch,
            BlockPlanOperation::Set,
        );
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub(super) struct SpawnTarget {
    parameters: BTreeMap<String, (i64, i64)>,
}
pub(super) fn quantized(v: &Value) -> GenerationResult<i64> {
    let number = v
        .as_f64()
        .ok_or_else(|| invalid("spawn target parameter not numeric"))? as f32;
    require(
        number.is_finite() && number.abs() <= 20.0,
        "invalid spawn target parameter",
    )?;
    Ok(quantize_climate_coordinate(number))
}
pub(super) fn spawn_targets(settings: &NoiseSettings) -> GenerationResult<Vec<SpawnTarget>> {
    require(
        !settings.spawn_target.is_empty() && settings.spawn_target.len() <= 64,
        "no or excessive spawn target points",
    )?;
    settings
        .spawn_target
        .iter()
        .map(|target| {
            let object = target
                .as_object()
                .ok_or_else(|| invalid("spawn target point object"))?;
            require(
                !object.is_empty() && object.len() <= 64,
                "spawn target density count",
            )?;
            let mut parameters = BTreeMap::new();
            for (name, value) in object {
                require(
                    name.starts_with("minecraft:") && name.len() <= 256,
                    "spawn density reference",
                )?;
                let (lo, hi) = if let Some(list) = value.as_array() {
                    require(list.len() == 2, "spawn parameter range arity")?;
                    (quantized(&list[0])?, quantized(&list[1])?)
                } else {
                    let n = quantized(value)?;
                    (n, n)
                };
                require(lo <= hi, "spawn target parameter range inverted")?;
                parameters.insert(name.clone(), (lo, hi));
            }
            Ok(SpawnTarget { parameters })
        })
        .collect()
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoiseSpawnSuggestion {
    pub x: i32,
    pub z: i32,
    pub fitness: i64,
}
#[derive(Debug, Clone, Copy)]
pub struct SpawnColumn {
    pub min_y: i32,
    pub max_y_exclusive: i32,
    pub motion_blocking: i32,
    pub world_surface: i32,
    pub ocean_floor: i32,
    pub ceiling_generator_spawn_height: Option<i32>,
}
#[derive(Debug, Clone, Copy)]
pub struct SpawnBlockGeometry {
    pub fluid_empty: bool,
    pub full_upward_collision_face: bool,
}
/// 26.3 uses NoiseSpawnFinder + SpawnTargetPoint, then
/// MinecraftServer.setInitialSpawn's 11x11 search with PlayerSpawnFinder.
/// Native density and collision samples are explicit; no fabricated
/// safe height when there is no acceptable generated surface.
pub struct WorldSpawnFinder;
impl WorldSpawnFinder {
    pub fn noise_suggestion(
        settings: &NoiseSettings,
        mut sample: impl FnMut(&str, i32, i32, i32) -> GenerationResult<f32>,
    ) -> GenerationResult<NoiseSpawnSuggestion> {
        let targets = spawn_targets(settings)?;
        let evaluate = |sample: &mut dyn FnMut(&str, i32, i32, i32) -> GenerationResult<f32>,
                        x: i32,
                        z: i32|
         -> GenerationResult<NoiseSpawnSuggestion> {
            let (sx, sz) = (x.div_euclid(4) * 4, z.div_euclid(4) * 4);
            let mut best = i64::MAX;
            for target in &targets {
                let mut sum = 0i64;
                for (name, &(lo, hi)) in &target.parameters {
                    let f = sample(name, sx, 0, sz)?;
                    require(f.is_finite(), "nonfinite spawn density sample")?;
                    let q = quantize_climate_coordinate(f);
                    let hi_dist = q.checked_sub(hi).ok_or(DimensionStructureError::Overflow)?;
                    let lo_dist = lo.checked_sub(q).ok_or(DimensionStructureError::Overflow)?;
                    let d = hi_dist.max(lo_dist).max(0);
                    sum = sum
                        .checked_add(d.checked_mul(d).ok_or(DimensionStructureError::Overflow)?)
                        .ok_or(DimensionStructureError::Overflow)?;
                }
                best = best.min(sum);
            }
            let radius = i64::from(x).pow(2) + i64::from(z).pow(2);
            let fitness = best
                .checked_mul(2048 * 2048)
                .and_then(|v| v.checked_add(radius))
                .ok_or(DimensionStructureError::Overflow)?;
            Ok(NoiseSpawnSuggestion { x, z, fitness })
        };
        let mut best = evaluate(&mut sample, 0, 0)?;
        for (limit, step) in [(2048.0f32, 512.0f32), (512.0, 32.0)] {
            let (origin_x, origin_z) = (best.x, best.z);
            let mut angle = 0.0f32;
            let mut radius = step;
            while radius <= limit {
                let x = add(
                    origin_x,
                    (f64::from(angle).sin() * f64::from(radius)) as i32,
                )?;
                let z = add(
                    origin_z,
                    (f64::from(angle).cos() * f64::from(radius)) as i32,
                )?;
                let result = evaluate(&mut sample, x, z)?;
                if result.fitness < best.fitness {
                    best = result;
                }
                angle += step / radius;
                if f64::from(angle) > std::f64::consts::TAU {
                    angle = 0.0;
                    radius += step;
                }
            }
        }
        Ok(best)
    }
    pub fn find_spawn(
        suggestion: NoiseSpawnSuggestion,
        mut column: impl FnMut(i32, i32) -> GenerationResult<SpawnColumn>,
        mut block: impl FnMut(i32, i32, i32) -> GenerationResult<SpawnBlockGeometry>,
    ) -> GenerationResult<Option<[i32; 3]>> {
        let (origin_x, origin_z) = (suggestion.x.div_euclid(16), suggestion.z.div_euclid(16));
        let (mut dx, mut dz, mut sx, mut sz) = (0i32, 0i32, 0i32, -1i32);
        for _ in 0..121 {
            if (-5..=5).contains(&dx) && (-5..=5).contains(&dz) {
                let x = chunk_min(add(origin_x, dx)?)?;
                let z = chunk_min(add(origin_z, dz)?)?;
                for bx in x..=add(x, 15)? {
                    for bz in z..=add(z, 15)? {
                        let s = column(bx, bz)?;
                        require(
                            s.min_y < s.max_y_exclusive
                                && i64::from(s.max_y_exclusive) - i64::from(s.min_y) <= 4096,
                            "spawn column bounds",
                        )?;
                        let start = s
                            .ceiling_generator_spawn_height
                            .unwrap_or(s.motion_blocking);
                        if start < s.min_y {
                            continue;
                        }
                        if s.world_surface <= start && s.world_surface > s.ocean_floor {
                            continue;
                        }
                        require(start < s.max_y_exclusive, "spawn height outside column")?;
                        for y in (s.min_y..=add(start, 1)?).rev() {
                            let g = block(bx, y, bz)?;
                            if !g.fluid_empty {
                                break;
                            }
                            if g.full_upward_collision_face {
                                return Ok(Some([bx, add(y, 1)?, bz]));
                            }
                        }
                    }
                }
            }
            if dx == dz || (dx < 0 && dx == -dz) || (dx > 0 && dx == 1 - dz) {
                let last = sx;
                sx = -sz;
                sz = last;
            }
            dx += sx;
            dz += sz;
        }
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct CreatureSpawnEntry {
    pub entity: String,
    pub weight: u32,
    pub min_count: u32,
    pub max_count: u32,
    pub uniform: bool,
}
#[derive(Debug, Clone)]
pub struct CreatureSpawnTable {
    pub probability: f32,
    pub entries: Vec<CreatureSpawnEntry>,
}
#[derive(Debug, Clone)]
pub struct FirstCreatureGroup {
    pub entity: String,
    pub count: u32,
    pub origin_x: i32,
    pub origin_z: i32,
    /// Actual RNG state before native placement attempts. Subsequent group
    /// selection depends on owner placement outcomes and consumed draws.
    pub continuation: LegacyWorldgenRandom,
}
pub struct InitialMobSpawner;
impl InitialMobSpawner {
    pub fn creature_table(
        assets: &WorldgenAssets,
        biome: &str,
    ) -> GenerationResult<CreatureSpawnTable> {
        let definition = assets
            .biomes
            .get(biome)
            .ok_or_else(|| DimensionStructureError::MissingAsset(biome.to_owned()))?;
        let attributes = definition
            .attributes
            .as_object()
            .ok_or_else(|| invalid("biome attributes object"))?;
        let natural = attributes
            .get("minecraft:gameplay/natural_mob_spawns")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("missing natural mob spawn attribute"))?;
        require(
            natural.get("modifier").and_then(Value::as_str) == Some("overlay"),
            "unexpected natural spawn modifier",
        )?;
        let category = natural
            .get("argument")
            .and_then(|v| v.get("spawns_by_category"))
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("invalid natural spawn category map"))?;
        let probability = if let Some(value) =
            attributes.get("minecraft:gameplay/creature_world_gen_spawn_probability")
        {
            value
                .as_f64()
                .ok_or_else(|| invalid("unexpected creature spawn probability modifier"))?
                as f32
        } else {
            0.1
        };
        require(
            probability.is_finite() && (0.0..1.0).contains(&probability),
            "invalid creature spawn probability",
        )?;
        let mut entries = Vec::new();
        if let Some(creature) = category.get("creature") {
            let rows = creature
                .as_array()
                .ok_or_else(|| invalid("creature spawn list"))?;
            require(rows.len() <= 1024, "creature spawn list cap")?;
            let positive = |v: &Value| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&n| n > 0 && n <= i32::MAX as u32)
                    .ok_or_else(|| invalid("creature weight/count must be positive Java int"))
            };
            for row in rows {
                let entity = row
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("creature type"))?;
                require(
                    entity.starts_with("minecraft:") && entity_type::by_name(entity).is_some(),
                    "creature entity registry ID",
                )?;
                let weight = positive(
                    row.get("weight")
                        .ok_or_else(|| invalid("creature weight missing"))?,
                )?;
                let count = row
                    .get("count")
                    .ok_or_else(|| invalid("creature group count missing"))?;
                let (lo, hi, uniform) = if let Some(object) = count.as_object() {
                    require(
                        object.get("type").and_then(Value::as_str) == Some("minecraft:uniform"),
                        "creature group provider not uniform",
                    )?;
                    (
                        positive(
                            object
                                .get("min_inclusive")
                                .ok_or_else(|| invalid("creature min count"))?,
                        )?,
                        positive(
                            object
                                .get("max_inclusive")
                                .ok_or_else(|| invalid("creature max count"))?,
                        )?,
                        true,
                    )
                } else {
                    let n = positive(count)?;
                    (n, n, false)
                };
                require(lo <= hi && hi <= 1024, "creature group bounds")?;
                entries.push(CreatureSpawnEntry {
                    entity: entity.to_owned(),
                    weight,
                    min_count: lo,
                    max_count: hi,
                    uniform,
                });
            }
        }
        Ok(CreatureSpawnTable {
            probability,
            entries,
        })
    }
    /// Actual first-group draw, not a fabricated entity list. Dynamic
    /// environment overlays and collision/placement/entity finalization are
    /// required for actual spawned mobs and the subsequent RNG sequence.
    pub fn first_group(
        assets: &WorldgenAssets,
        settings: &NoiseSettings,
        seed: i64,
        cx: i32,
        cz: i32,
        biome: &str,
        spawn_mobs: bool,
    ) -> GenerationResult<Option<FirstCreatureGroup>> {
        if settings.disable_mob_generation || !spawn_mobs {
            return Ok(None);
        }
        let table = Self::creature_table(assets, biome)?;
        if table.entries.is_empty() {
            return Ok(None);
        }
        let mut rng = LegacyWorldgenRandom::for_decoration(seed, cx, cz)?;
        if rng.next_float() >= table.probability {
            return Ok(None);
        }
        let total = table.entries.iter().try_fold(0u32, |a, e| {
            a.checked_add(e.weight)
                .ok_or(DimensionStructureError::Overflow)
        })?;
        let mut choice = rng.next_int(total)?;
        for e in table.entries {
            if choice >= e.weight {
                choice -= e.weight;
                continue;
            }
            let count = if e.uniform {
                e.min_count + rng.next_int(e.max_count - e.min_count + 1)?
            } else {
                e.min_count
            };
            let origin_x = add(chunk_min(cx)?, rng.next_int(16)? as i32)?;
            let origin_z = add(chunk_min(cz)?, rng.next_int(16)? as i32)?;
            return Ok(Some(FirstCreatureGroup {
                entity: e.entity,
                count,
                origin_x,
                origin_z,
                continuation: rng,
            }));
        }
        Err(invalid("weighted creature table exhausted"))
    }
}

/// Read a real terrain block plus its engine's isSolidRender property.
/// A numeric default-state approximation is insufficient for reorientation.
#[derive(Debug, Clone, Copy)]
pub struct StructureTerrainBlock {
    pub state: u32,
    pub solid_render: bool,
}
#[derive(Debug)]
pub struct BuriedTreasureChest {
    pub position: [i32; 3],
    pub state: u32,
}
impl BuriedTreasureChest {
    pub const LOOT_TABLE: &'static str = "minecraft:chests/buried_treasure";
    /// Invoke only after the native createChest operation created its new
    /// ChestBlockEntity, using the live structure decoration RNG's nextLong.
    /// Existing/incorrect block entities must never consume the loot draw.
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
            "new native chest block entity identity",
        )?;
        require(
            nbt.get("LootTable").is_none() && nbt.get("LootTableSeed").is_none(),
            "chest loot already assigned",
        )?;
        use arrow_protocol::nbt::NbtTag;
        require(
            nbt.get("Items")
                .is_none_or(|v| matches!(v,NbtTag::List(items) if items.is_empty())),
            "refusing loot assignment to nonempty chest",
        )?;
        let seed = next_long();
        nbt.insert("LootTable", NbtTag::String(Self::LOOT_TABLE.to_owned()));
        // RandomizableContainer.trySaveLootTable only emits nonzero seeds.
        if seed != 0 {
            nbt.insert("LootTableSeed", NbtTag::Long(seed));
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct BuriedTreasurePlan {
    pub fills: Vec<BlockPlacement>,
    pub chest: Option<BuriedTreasureChest>,
}
pub(super) fn state_name(transforms: &BlockStateTransforms, id: u32) -> GenerationResult<&str> {
    transforms
        .describe(id)
        .map(|v| v.name.as_str())
        .ok_or_else(|| DimensionStructureError::BlockState(id.to_string()))
}
pub(super) fn bare_air_or_liquid(name: &str) -> bool {
    matches!(
        name,
        "minecraft:air"
            | "minecraft:void_air"
            | "minecraft:cave_air"
            | "minecraft:water"
            | "minecraft:lava"
    )
}
pub(super) fn shifted(p: [i32; 3], delta: [i32; 3]) -> GenerationResult<[i32; 3]> {
    Ok([
        add(p[0], delta[0])?,
        add(p[1], delta[1])?,
        add(p[2], delta[2])?,
    ])
}
/// BuriedTreasureStructure.generatePieces anchor (9,90,9), followed by
/// BuriedTreasurePiece.postProcess's real OCEAN_FLOOR_WG downward scan,
/// exact five support types, Direction.values fill order and chest facing.
/// This plans an already selected structure start; the structure-set
/// frequency/biome gate and authoritative block writes are not inferred.
pub fn plan_buried_treasure(
    assets: &WorldgenAssets,
    clip: ChunkClip,
    ocean_floor_wg: i32,
    mut read: impl FnMut([i32; 3]) -> GenerationResult<StructureTerrainBlock>,
) -> GenerationResult<Option<BuriedTreasurePlan>> {
    require(
        clip.min_y < clip.max_y_exclusive
            && i64::from(clip.max_y_exclusive) - i64::from(clip.min_y) <= 4096
            && ocean_floor_wg >= clip.min_y
            && ocean_floor_wg < clip.max_y_exclusive,
        "buried treasure heightmap bounds",
    )?;
    let x = add(chunk_min(clip.x)?, 9)?;
    let z = add(chunk_min(clip.z)?, 9)?;
    for y in (add(clip.min_y, 1)?..=ocean_floor_wg).rev() {
        let p = [x, y, z];
        let current = read(p)?;
        let below = read([x, y - 1, z])?;
        let support = state_name(&assets.transforms, below.state)?;
        if !matches!(
            support,
            "minecraft:sandstone"
                | "minecraft:stone"
                | "minecraft:andesite"
                | "minecraft:granite"
                | "minecraft:diorite"
        ) {
            continue;
        }
        let original_name = state_name(&assets.transforms, current.state)?;
        let replacement = if bare_air_or_liquid(original_name) {
            StructureTerrainBlock {
                state: default_state(&assets.transforms, "minecraft:sand")?,
                solid_render: true,
            }
        } else {
            current
        };
        let mut staged = BTreeMap::<[i32; 3], StructureTerrainBlock>::new();
        let mut fills = Vec::new();
        for (i, d) in [
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, -1],
            [0, 0, 1],
            [-1, 0, 0],
            [1, 0, 0],
        ]
        .into_iter()
        .enumerate()
        {
            let neighbor = shifted(p, d)?;
            let present = if let Some(&v) = staged.get(&neighbor) {
                v
            } else {
                read(neighbor)?
            };
            if !bare_air_or_liquid(state_name(&assets.transforms, present.state)?) {
                continue;
            }
            let under = shifted(neighbor, [0, -1, 0])?;
            let under = if let Some(&v) = staged.get(&under) {
                v
            } else {
                read(under)?
            };
            let fill = if bare_air_or_liquid(state_name(&assets.transforms, under.state)?) && i != 1
            {
                below
            } else {
                replacement
            };
            require(
                clip.contains(neighbor),
                "buried treasure fill outside target chunk/height",
            )?;
            staged.insert(neighbor, fill);
            fills.push(BlockPlacement {
                position: neighbor,
                state: fill.state,
                operation: BlockPlanOperation::Set,
            });
        }
        if original_name == "minecraft:chest" {
            return Ok(Some(BuriedTreasurePlan { fills, chest: None }));
        }
        const DIRECTIONS: [([i32; 3], &str); 4] = [
            ([0, 0, -1], "north"),
            ([1, 0, 0], "east"),
            ([0, 0, 1], "south"),
            ([-1, 0, 0], "west"),
        ];
        let default = default_state(&assets.transforms, "minecraft:chest")?;
        let default_facing = assets
            .transforms
            .describe(default)
            .and_then(|v| v.properties.get("facing"))
            .ok_or_else(|| invalid("chest default facing"))?;
        let mut facing = DIRECTIONS
            .iter()
            .position(|(_, name)| *name == default_facing.as_str())
            .ok_or_else(|| invalid("chest facing registry"))?;
        let sample_neighbor =
            |index: usize,
             read: &mut dyn FnMut([i32; 3]) -> GenerationResult<StructureTerrainBlock>|
             -> GenerationResult<StructureTerrainBlock> {
                let q = shifted(p, DIRECTIONS[index].0)?;
                if let Some(&v) = staged.get(&q) {
                    Ok(v)
                } else {
                    read(q)
                }
            };
        let mut only_solid = None;
        let mut chest_adjacent = false;
        for index in 0..4 {
            let v = sample_neighbor(index, &mut read)?;
            if state_name(&assets.transforms, v.state)? == "minecraft:chest" {
                chest_adjacent = true;
                break;
            }
            if v.solid_render {
                if only_solid.is_some() {
                    only_solid = None;
                    break;
                }
                only_solid = Some(index);
            }
        }
        if !chest_adjacent {
            if let Some(index) = only_solid {
                facing = (index + 2) % 4;
            } else {
                if sample_neighbor(facing, &mut read)?.solid_render {
                    facing = (facing + 2) % 4;
                }
                if sample_neighbor(facing, &mut read)?.solid_render {
                    facing = (facing + 1) % 4;
                }
                if sample_neighbor(facing, &mut read)?.solid_render {
                    facing = (facing + 2) % 4;
                }
            }
        }
        let state = state_with(
            &assets.transforms,
            "minecraft:chest",
            &[("facing", DIRECTIONS[facing].1)],
        )?;
        return Ok(Some(BuriedTreasurePlan {
            fills,
            chest: Some(BuriedTreasureChest { position: p, state }),
        }));
    }
    Ok(None)
}
