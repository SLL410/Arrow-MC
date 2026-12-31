use super::*;
use crate::worldgen::{AssetResult, WorldgenAssets};
use std::collections::{BTreeMap, BTreeSet};

/// Actual 26.3 TerrainAdjustment enum serializations. "beard_thick" is
/// not a registered 26.3 identifier: the current form is beard_box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainAdaptation {
    None,
    Bury,
    BeardThin,
    BeardBox,
    Encapsulate,
}
impl TerrainAdaptation {
    pub fn from_id(s: &str) -> AssetResult<Self> {
        match s {
            "none" => Ok(Self::None),
            "bury" => Ok(Self::Bury),
            "beard_thin" => Ok(Self::BeardThin),
            "beard_box" => Ok(Self::BeardBox),
            "encapsulate" => Ok(Self::Encapsulate),
            other => Err(fail(format!("unknown terrain adaptation {other}"))),
        }
    }
    pub fn for_structure(assets: &WorldgenAssets, structure: &str) -> AssetResult<Self> {
        let s = assets
            .structures
            .get(structure)
            .ok_or_else(|| fail(format!("unknown structure {structure}")))?;
        match s.parameters.get("terrain_adaptation") {
            None => Ok(Self::None),
            Some(serde_json::Value::String(s)) => Self::from_id(s),
            Some(other) => Err(fail(format!(
                "invalid structure terrain adaptation {other}"
            ))),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardPiece {
    pub bounds: P1Box,
    pub ground_level_delta: i32,
    pub adaptation: TerrainAdaptation,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeardJunction {
    pub source_x: i32,
    pub source_ground_y: i32,
    pub source_z: i32,
}
/// Exact structure-density delta in the pre-noise context. The owner must
/// supply actual starts/references (rigid pieces and their junctions) in
/// traversal order, before chunk density evaluation. WG-2 currently has no
/// public integration point to inject this result into its beardifier node.
#[derive(Debug, Clone)]
pub struct BeardifierDensity {
    pieces: Vec<BeardPiece>,
    junctions: Vec<BeardJunction>,
}
pub(super) fn bury(x: f32, y: f32, z: f32) -> f32 {
    let len = x * x + y * y + z * z;
    if len >= 36.0 {
        0.0
    } else {
        1.0 - len.sqrt() / 6.0
    }
}
pub(super) fn fast_inverse_sqrt(x: f64) -> f64 {
    let half = 0.5 * x;
    let bits = 6910469410427058090i64.wrapping_sub((x.to_bits() as i64) >> 1);
    let t = f64::from_bits(bits as u64);
    t * (1.5 - half * t * t)
}
static BEARD_KERNEL: std::sync::LazyLock<Box<[f32; 24 * 24 * 24]>> =
    std::sync::LazyLock::new(|| {
        let mut table = Box::new([0.0f32; 24 * 24 * 24]);
        for xi in 0..24usize {
            let kx = (xi as i64 - 12) as f64;
            for yi in 0..24usize {
                let ky = (yi as i64 - 12) as f64 + 0.5;
                for zi in 0..24usize {
                    let kz = (zi as i64 - 12) as f64;
                    table[(xi * 24 + yi) * 24 + zi] =
                        std::f64::consts::E.powf(-(kx * kx + ky * ky + kz * kz) / 16.0) as f32;
                }
            }
        }
        table
    });

#[inline(always)]
pub(super) fn beard(x: i64, y: i64, z: i64, vertical: i64) -> f32 {
    if !(-12..12).contains(&x) || !(-12..12).contains(&y) || !(-12..12).contains(&z) {
        return 0.0;
    }
    let v = vertical as f32 + 0.5;
    let xf = x as f32;
    let zf = z as f32;
    let len = xf * xf + v * v + zf * zf;
    let factor = -v * (fast_inverse_sqrt(f64::from(len / 2.0)) as f32) / 2.0;
    let idx = (((x + 12) as usize) * 24 + ((y + 12) as usize)) * 24 + ((z + 12) as usize);
    factor * BEARD_KERNEL[idx]
}
impl BeardifierDensity {
    pub fn from_actual_pieces(pieces: Vec<BeardPiece>, junctions: Vec<BeardJunction>) -> Self {
        Self { pieces, junctions }
    }
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        let [x, y, z] = [i64::from(x), i64::from(y), i64::from(z)];
        let mut result = 0.0f32;
        for p in &self.pieces {
            if matches!(p.adaptation, TerrainAdaptation::None) {
                continue;
            }
            let min = p.bounds.min.map(i64::from);
            let max = p.bounds.max_inclusive().map(i64::from);
            let away_x = 0.max(min[0] - x).max(x - max[0]);
            if away_x >= 12 {
                continue;
            }
            let away_z = 0.max(min[2] - z).max(z - max[2]);
            if away_z >= 12 {
                continue;
            }
            let ground = min[1] + i64::from(p.ground_level_delta);
            let vertical = y - ground;
            result += match p.adaptation {
                TerrainAdaptation::None => 0.0,
                TerrainAdaptation::Bury => {
                    bury(away_x as f32, vertical as f32 / 2.0, away_z as f32)
                }
                TerrainAdaptation::BeardThin => beard(away_x, vertical, away_z, vertical) * 0.8,
                TerrainAdaptation::BeardBox => {
                    beard(away_x, 0.max(ground - y).max(y - max[1]), away_z, vertical) * 0.8
                }
                TerrainAdaptation::Encapsulate => {
                    bury(
                        away_x as f32 / 2.0,
                        0.max(min[1] - y).max(y - max[1]) as f32 / 2.0,
                        away_z as f32 / 2.0,
                    ) * 0.8
                }
            };
        }
        for j in &self.junctions {
            let dy = y - i64::from(j.source_ground_y);
            result += beard(x - i64::from(j.source_x), dy, z - i64::from(j.source_z), dy) * 0.4;
        }
        result
    }
}
/// Column-major mask layout from official 26.3 CarvingMask, not the
/// pre-26.3 y-major mask. It is an intermediate carve geometry, not an
/// applied carver or an aquifer/replaceability receipt.
#[derive(Debug, Clone)]
pub struct P1CarvingMask {
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    max_y: i32,
    height: usize,
    bits: Vec<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarvingSegment {
    pub x: u8,
    pub z: u8,
    pub min_y: i32,
    pub max_y: i32,
}
#[derive(Debug, Clone, Copy)]
pub enum EllipsoidShape<'a> {
    Cave {
        floor: f64,
    },
    Canyon {
        generation_min_y: i32,
        width_factors: &'a [f32],
    },
}
impl P1CarvingMask {
    pub fn new(cx: i32, cz: i32, min_y: i32, max_y: i32) -> AssetResult<Self> {
        let height = usize::try_from(i64::from(max_y) - i64::from(min_y) + 1)
            .map_err(|_| fail("invalid carving Y range"))?;
        require(
            height > 0 && height <= 4064 && min_y >= -2032 && max_y <= 2031,
            "carving height outside official 26.3 dimension codec",
        )?;
        narrow(i64::from(cx) * 16 + 15)?;
        narrow(i64::from(cz) * 16 + 15)?;
        let size = height
            .checked_mul(256)
            .ok_or_else(|| fail("carving mask size overflow"))?;
        Ok(Self {
            chunk_x: cx,
            chunk_z: cz,
            min_y,
            max_y,
            height,
            bits: vec![0; size.div_ceil(64)],
        })
    }
    fn index(&self, x: usize, y: i32, z: usize) -> AssetResult<usize> {
        require(
            x < 16 && z < 16 && y >= self.min_y && y <= self.max_y,
            "carving mask position outside target",
        )?;
        Ok((z + x * 16) * self.height + (y - self.min_y) as usize)
    }
    pub fn mark(&mut self, x: usize, y: i32, z: usize) -> AssetResult<()> {
        let i = self.index(x, y, z)?;
        self.bits[i / 64] |= 1u64 << (i % 64);
        Ok(())
    }
    pub fn contains(&self, x: usize, y: i32, z: usize) -> AssetResult<bool> {
        let i = self.index(x, y, z)?;
        Ok(self.bits[i / 64] & (1u64 << (i % 64)) != 0)
    }
    pub fn count(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }
    /// Exact per-column maximal set runs. CarvingMask.applyCarvingMask
    /// traverses each run top-down for grass/mycelium restoration.
    pub fn segments(&self) -> Vec<CarvingSegment> {
        let mut out = Vec::new();
        for x in 0..16usize {
            for z in 0..16usize {
                let mut y = self.min_y;
                let has = |y: i32| {
                    let i = (z + x * 16) * self.height + (y - self.min_y) as usize;
                    self.bits[i / 64] & (1u64 << (i % 64)) != 0
                };
                while y <= self.max_y {
                    if !has(y) {
                        y += 1;
                        continue;
                    }
                    let start = y;
                    while y < self.max_y && has(y + 1) {
                        y += 1;
                    }
                    out.push(CarvingSegment {
                        x: x as u8,
                        z: z as u8,
                        min_y: start,
                        max_y: y,
                    });
                    if y == self.max_y {
                        break;
                    }
                    y += 1;
                }
            }
        }
        out
    }
    /// Official WorldCarver.carveEllipsoid clipping and skip predicates.
    /// The input center/radii must come from the actual carver tunnel/room
    /// generation, not a substitute fixed-height or synthetic cave model.
    pub fn carve_ellipsoid(
        &mut self,
        center: [f64; 3],
        horizontal: f64,
        vertical: f64,
        shape: EllipsoidShape<'_>,
    ) -> AssetResult<()> {
        require(
            center.iter().all(|n| n.is_finite())
                && horizontal.is_finite()
                && vertical.is_finite()
                && horizontal > 0.0
                && vertical > 0.0,
            "invalid carver ellipsoid",
        )?;
        if let EllipsoidShape::Cave { floor } = shape {
            require(floor.is_finite(), "nonfinite cave floor")?;
        }
        let bx = f64::from(self.chunk_x) * 16.0;
        let bz = f64::from(self.chunk_z) * 16.0;
        let [cx, cy, cz] = center;
        let reach = 16.0 + horizontal * 2.0;
        if (cx - (bx + 8.0)).abs() > reach || (cz - (bz + 8.0)).abs() > reach {
            return Ok(());
        }
        let min_x = ((cx - horizontal).floor() - bx - 1.0).max(0.0) as i32;
        let max_x = ((cx + horizontal).floor() - bx).min(15.0) as i32;
        let min_z = ((cz - horizontal).floor() - bz - 1.0).max(0.0) as i32;
        let max_z = ((cz + horizontal).floor() - bz).min(15.0) as i32;
        let min_y = ((cy - vertical).floor() - 1.0).max(f64::from(self.min_y)) as i32;
        let max_y = ((cy + vertical).floor() + 1.0).min(f64::from(self.max_y)) as i32;
        // The reference loop uses y > lower, not >=.
        for x in min_x..=max_x {
            let dx = (bx + f64::from(x) + 0.5 - cx) / horizontal;
            for z in min_z..=max_z {
                let dz = (bz + f64::from(z) + 0.5 - cz) / horizontal;
                if dx * dx + dz * dz >= 1.0 {
                    continue;
                }
                for y in (min_y.saturating_add(1)..=max_y).rev() {
                    let dy = (f64::from(y) - 0.5 - cy) / vertical;
                    let skip = match shape {
                        EllipsoidShape::Cave { floor } => {
                            dy <= floor || dx * dx + dy * dy + dz * dz >= 1.0
                        }
                        EllipsoidShape::Canyon {
                            generation_min_y,
                            width_factors,
                        } => {
                            let row =
                                usize::try_from(i64::from(y) - i64::from(generation_min_y) - 1)
                                    .map_err(|_| fail("canyon width index negative"))?;
                            let w = f64::from(*width_factors.get(row).ok_or_else(|| {
                                fail("canyon width profile shorter than generation range")
                            })?);
                            (dx * dx + dz * dz) * w + dy * dy / 6.0 >= 1.0
                        }
                    };
                    if !skip {
                        self.mark(x as usize, y, z as usize)?;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn legacy_next_bits(state: &mut u64, bits: u32) -> u32 {
    *state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1u64 << 48) - 1);
    (*state >> (48 - bits)) as u32
}
#[derive(Debug, Clone)]
pub(super) struct LegacyStructureRandom {
    pub(super) state: u64,
}
impl LegacyStructureRandom {
    pub(super) fn seeded(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1),
        }
    }
    fn bits(&mut self, bits: u32) -> u32 {
        legacy_next_bits(&mut self.state, bits)
    }
    pub(super) fn int(&mut self, bound: i32) -> AssetResult<i32> {
        require(bound > 0, "nonpositive Java random bound")?;
        if bound & (bound - 1) == 0 {
            return Ok(((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32);
        }
        loop {
            let r = self.bits(31) as i32;
            let value = r % bound;
            if r.wrapping_sub(value).wrapping_add(bound - 1) >= 0 {
                return Ok(value);
            }
        }
    }
    pub(super) fn long(&mut self) -> i64 {
        (i64::from(self.bits(32) as i32) << 32).wrapping_add(i64::from(self.bits(32) as i32))
    }
    pub(super) fn float(&mut self) -> f32 {
        self.bits(24) as f32 / (1u32 << 24) as f32
    }
    pub(super) fn double(&mut self) -> f64 {
        let hi = u64::from(self.bits(26));
        let lo = u64::from(self.bits(27));
        ((hi << 27) | lo) as f64 / (1u64 << 53) as f64
    }
    fn salted(seed: i64, x: i32, z: i32, salt: i32) -> Self {
        Self::seeded(
            i64::from(x)
                .wrapping_mul(341873128712)
                .wrapping_add(i64::from(z).wrapping_mul(132897987541))
                .wrapping_add(seed)
                .wrapping_add(i64::from(salt)),
        )
    }
    pub(super) fn feature(seed: i64, x: i32, z: i32) -> Self {
        let mut r = Self::seeded(seed);
        let a = r.long();
        let b = r.long();
        Self::seeded(i64::from(x).wrapping_mul(a) ^ i64::from(z).wrapping_mul(b) ^ seed)
    }
}
pub(super) fn random_spread_parameters(
    placement: &crate::worldgen::StructurePlacement,
) -> AssetResult<(i32, i32, i32, &BTreeMap<String, serde_json::Value>)> {
    match placement {
        crate::worldgen::StructurePlacement::RandomSpread {
            spacing,
            separation,
            salt,
            extras,
        } => {
            require(
                *spacing > *separation && *spacing <= 4096 && *separation >= 0 && *salt >= 0,
                "invalid random spread codec parameters",
            )?;
            Ok((*spacing, *separation, *salt, extras))
        }
        crate::worldgen::StructurePlacement::ConcentricRings { .. } => Err(fail(
            "concentric rings need native preferred-biome search and ring state",
        )),
    }
}
pub(super) fn optional_str<'a>(
    extras: &'a BTreeMap<String, serde_json::Value>,
    key: &str,
    default: &'a str,
) -> AssetResult<&'a str> {
    match extras.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().ok_or_else(|| fail(format!("invalid {key}"))),
    }
}
/// RandomSpreadStructurePlacement.getPotentialStructureChunk. This is a
/// spacing-grid candidate, not an accepted structure start. The pinned set
/// asset controls spacing, separation, salt and spread type; no fixture
/// coordinates or hardcoded structure names enter the calculation.
pub fn random_spread_candidate(
    placement: &crate::worldgen::StructurePlacement,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<[i32; 2]> {
    let (spacing, separation, salt, extras) = random_spread_parameters(placement)?;
    let (rx, rz) = (cx.div_euclid(spacing), cz.div_euclid(spacing));
    let mut r = LegacyStructureRandom::salted(seed, rx, rz, salt);
    let width = spacing - separation;
    let kind = optional_str(extras, "spread_type", "linear")?;
    let mut offset = || -> AssetResult<i32> {
        match kind {
            "linear" => r.int(width),
            "triangular" => Ok((r.int(width)? + r.int(width)?) / 2),
            other => Err(fail(format!("unknown random spread {other}"))),
        }
    };
    Ok([
        rx.wrapping_mul(spacing).wrapping_add(offset()?),
        rz.wrapping_mul(spacing).wrapping_add(offset()?),
    ])
}
pub(super) fn passes_frequency(
    seed: i64,
    cx: i32,
    cz: i32,
    salt: i32,
    extras: &BTreeMap<String, serde_json::Value>,
) -> AssetResult<bool> {
    let frequency = match extras.get("frequency") {
        None => 1.0,
        Some(v) => v
            .as_f64()
            .ok_or_else(|| fail("invalid placement frequency"))? as f32,
    };
    require(
        (0.0..=1.0).contains(&frequency),
        "placement frequency outside codec",
    )?;
    let method = optional_str(extras, "frequency_reduction_method", "default")?;
    if frequency >= 1.0 {
        return Ok(true);
    }
    match method {
        // The bytecode supplies (salt, chunkX, chunkZ) to setLargeFeatureWithSalt
        // in this reducer, unlike the legacy reducer's explicit coordinates.
        "default" => Ok(LegacyStructureRandom::salted(seed, salt, cx, cz).float() < frequency),
        "legacy_type_1" => {
            let x = cx >> 4;
            let z = cz >> 4;
            let mut r = LegacyStructureRandom::seeded(i64::from(x ^ z.wrapping_shl(4)) ^ seed);
            r.bits(32);
            Ok(r.int((1.0 / frequency) as i32)? == 0)
        }
        "legacy_type_2" => {
            Ok(LegacyStructureRandom::salted(seed, cx, cz, 10387320).float() < frequency)
        }
        "legacy_type_3" => {
            Ok(LegacyStructureRandom::feature(seed, cx, cz).double() < f64::from(frequency))
        }
        other => Err(fail(format!("unknown frequency reducer {other}"))),
    }
}
/// Concrete isStructureChunk stage for official random-spread sets, including
/// frequency reduction and exclusion-zone checks of other sets. This
/// deliberately stops before weighted structure choice, generation-point
/// validation, biome tags, piece generation and publication. Concentric
/// rings require the separate native biome search, so they return an error
/// rather than a fabricated unadjusted stronghold location.
pub fn is_random_spread_structure_chunk(
    assets: &WorldgenAssets,
    set: &str,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<bool> {
    fn recurse(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        require(
            visiting.insert(set.to_owned()),
            "cyclic structure placement exclusion",
        )?;
        let result = check(assets, set, seed, cx, cz, visiting);
        visiting.remove(set);
        result
    }
    fn check(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        let placement = &assets
            .structure_sets
            .get(set)
            .ok_or_else(|| fail(format!("missing structure set {set}")))?
            .placement;
        let (_, _, salt, extras) = random_spread_parameters(placement)?;
        if random_spread_candidate(placement, seed, cx, cz)? != [cx, cz]
            || !passes_frequency(seed, cx, cz, salt, extras)?
        {
            return Ok(false);
        }
        if let Some(v) = extras.get("exclusion_zone") {
            let zone = v
                .as_object()
                .ok_or_else(|| fail("invalid exclusion zone"))?;
            let other = zone
                .get("other_set")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| fail("missing exclusion other_set"))?;
            let n = zone
                .get("chunk_count")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| fail("missing exclusion chunk_count"))?;
            require((1..=16).contains(&n), "exclusion radius outside codec")?;
            let (x, z) = (i64::from(cx), i64::from(cz));
            let (lo_x, hi_x, lo_z, hi_z) = (x - n, x + n, z - n, z + n);
            let other_placement = &assets
                .structure_sets
                .get(other)
                .ok_or_else(|| fail(format!("missing structure set {other}")))?
                .placement;
            let spacing = i64::from(random_spread_parameters(other_placement)?.0);
            // ChunkGeneratorStructureState.hasStructureChunkInRange tests an
            // inclusive square. A RandomSpread placement has exactly one
            // potential chunk in each grid cell, so all other chunks in
            // that cell cannot satisfy isPlacementChunk. Visit only these
            // exact candidates, including cells intersecting negative edges.
            // Preserve the original checked traversal at integer overflow.
            if [lo_x, hi_x, lo_z, hi_z]
                .iter()
                .all(|&v| i32::try_from(v).is_ok())
            {
                for rx in lo_x.div_euclid(spacing)..=hi_x.div_euclid(spacing) {
                    for rz in lo_z.div_euclid(spacing)..=hi_z.div_euclid(spacing) {
                        let [px, pz] = random_spread_candidate(
                            other_placement,
                            seed,
                            narrow((rx * spacing).max(lo_x))?,
                            narrow((rz * spacing).max(lo_z))?,
                        )?;
                        if (lo_x..=hi_x).contains(&i64::from(px))
                            && (lo_z..=hi_z).contains(&i64::from(pz))
                            && i64::from(px).div_euclid(spacing) == rx
                            && i64::from(pz).div_euclid(spacing) == rz
                            && recurse(assets, other, seed, px, pz, visiting)?
                        {
                            return Ok(false);
                        }
                    }
                }
            } else {
                for nx in lo_x..=hi_x {
                    for nz in lo_z..=hi_z {
                        if recurse(assets, other, seed, narrow(nx)?, narrow(nz)?, visiting)? {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    }
    recurse(assets, set, seed, cx, cz, &mut BTreeSet::new())
}

pub(super) type JsonValue = serde_json::Value;
pub(super) fn field<'a>(
    m: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> AssetResult<&'a JsonValue> {
    m.get(key)
        .ok_or_else(|| fail(format!("missing carver parameter {key}")))
}
pub(super) fn json_field<'a>(v: &'a JsonValue, key: &str) -> AssetResult<&'a JsonValue> {
    v.get(key)
        .ok_or_else(|| fail(format!("missing carver/provider field {key}")))
}
pub(super) fn int_json(v: &JsonValue) -> AssetResult<i32> {
    narrow(v.as_i64().ok_or_else(|| fail("expected carver integer"))?)
}
pub(super) fn float_json(v: &JsonValue) -> AssetResult<f32> {
    let n = v.as_f64().ok_or_else(|| fail("expected carver float"))? as f32;
    require(n.is_finite(), "nonfinite carver parameter")?;
    Ok(n)
}
pub(super) fn provider_type(v: &JsonValue) -> AssetResult<&str> {
    json_field(v, "type")?
        .as_str()
        .ok_or_else(|| fail("invalid provider type"))
}
#[derive(Debug, Clone, Copy)]
pub(super) enum CarverFloat {
    Constant(f32),
    Uniform { min: f32, max: f32 },
    Trapezoid { min: f32, max: f32, plateau: f32 },
}
impl CarverFloat {
    pub(super) fn parse(v: &JsonValue) -> AssetResult<Self> {
        if v.is_number() {
            return Ok(Self::Constant(float_json(v)?));
        }
        match provider_type(v)? {
            "minecraft:uniform" => {
                let min = float_json(json_field(v, "min_inclusive")?)?;
                let max = float_json(json_field(v, "max_exclusive")?)?;
                require(min <= max, "inverted uniform float provider")?;
                Ok(Self::Uniform { min, max })
            }
            "minecraft:trapezoid" => {
                let min = float_json(json_field(v, "min")?)?;
                let max = float_json(json_field(v, "max")?)?;
                let plateau = float_json(json_field(v, "plateau")?)?;
                require(
                    max >= min && plateau >= 0.0 && plateau <= max - min,
                    "invalid trapezoid provider",
                )?;
                Ok(Self::Trapezoid { min, max, plateau })
            }
            other => Err(fail(format!(
                "unsupported official carver float provider {other}"
            ))),
        }
    }
    pub(super) fn sample(self, r: &mut LegacyStructureRandom) -> f32 {
        match self {
            Self::Constant(v) => v,
            Self::Uniform { min, max } => r.float() * (max - min) + min,
            Self::Trapezoid { min, max, plateau } => {
                let span = max - min;
                let a = (span - plateau) / 2.0;
                let b = span - a;
                min + r.float() * b + r.float() * a
            }
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) enum CarverCount {
    Constant(i32),
    VeryBiasedToBottom { min: i32, max: i32 },
}
impl CarverCount {
    pub(super) fn parse(v: &JsonValue) -> AssetResult<Self> {
        if v.is_number() {
            let n = int_json(v)?;
            require(n >= 0, "negative carver count")?;
            return Ok(Self::Constant(n));
        }
        match provider_type(v)? {
            "minecraft:very_biased_to_bottom" => {
                let min = int_json(json_field(v, "min_inclusive")?)?;
                let max = int_json(json_field(v, "max_inclusive")?)?;
                require(
                    min >= 0 && max >= min && max - min < i32::MAX,
                    "invalid cave count interval",
                )?;
                Ok(Self::VeryBiasedToBottom { min, max })
            }
            other => Err(fail(format!("unsupported carver count provider {other}"))),
        }
    }
    pub(super) fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
        match self {
            Self::Constant(n) => Ok(n),
            Self::VeryBiasedToBottom { min, max } => {
                let i = r.int(max - min + 1)?;
                let j = r.int(i + 1)?;
                Ok(min + r.int(j + 1)?)
            }
        }
    }
}
pub(super) fn height_anchor(v: &JsonValue, min_y: i32, height: i32) -> AssetResult<i32> {
    let m = v.as_object().ok_or_else(|| fail("invalid height anchor"))?;
    require(m.len() == 1, "height anchor must contain one key")?;
    if let Some(v) = m.get("absolute") {
        return int_json(v);
    }
    if let Some(v) = m.get("above_bottom") {
        return narrow(i64::from(min_y) + i64::from(int_json(v)?));
    }
    if let Some(v) = m.get("below_top") {
        return narrow(i64::from(min_y) + i64::from(height) - 1 - i64::from(int_json(v)?));
    }
    Err(fail("unknown height anchor"))
}
#[derive(Debug, Clone, Copy)]
pub(super) struct CarverHeight {
    min: i32,
    max: i32,
}
impl CarverHeight {
    pub(super) fn parse(v: &JsonValue, min_y: i32, height: i32) -> AssetResult<Self> {
        require(
            provider_type(v)? == "minecraft:uniform",
            "unsupported carver height provider",
        )?;
        let min = height_anchor(json_field(v, "min_inclusive")?, min_y, height)?;
        let max = height_anchor(json_field(v, "max_inclusive")?, min_y, height)?;
        require(
            max >= min && i64::from(max) - i64::from(min) < i64::from(i32::MAX),
            "invalid carver height range",
        )?;
        Ok(Self { min, max })
    }
    pub(super) fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
        Ok(self.min + r.int(self.max - self.min + 1)?)
    }
}
#[derive(Debug, Clone)]
pub(super) struct CaveConfig {
    height: CarverHeight,
    count: CarverCount,
    thickness: CarverFloat,
    weird: bool,
    room_vertical: CarverFloat,
    horizontal: CarverFloat,
    vertical: CarverFloat,
    start_vertical: CarverFloat,
    floor: CarverFloat,
}
impl CaveConfig {
    pub(super) fn parse(
        c: &crate::worldgen::CarverDefinition,
        min_y: i32,
        height: i32,
    ) -> AssetResult<Self> {
        let p = &c.parameters;
        let float = |key| CarverFloat::parse(field(p, key)?);
        Ok(Self {
            height: CarverHeight::parse(field(p, "y")?, min_y, height)?,
            count: CarverCount::parse(field(p, "count")?)?,
            thickness: float("thickness")?,
            weird: p
                .get("weird_thickness_bias")
                .map(|v| v.as_bool().ok_or_else(|| fail("invalid thickness bias")))
                .transpose()?
                .unwrap_or(false),
            room_vertical: float("room_vertical_radius_multiplier")?,
            horizontal: float("horizontal_radius_multiplier")?,
            vertical: float("vertical_radius_multiplier")?,
            start_vertical: p
                .get("start_vertical_radius_multiplier")
                .map(CarverFloat::parse)
                .transpose()?
                .unwrap_or(CarverFloat::Constant(1.0)),
            floor: float("floor_level")?,
        })
    }
    fn thickness(&self, r: &mut LegacyStructureRandom) -> AssetResult<f32> {
        let mut t = self.thickness.sample(r);
        if self.weird && r.int(10)? == 0 {
            t *= r.float() * r.float() * 3.0 + 1.0;
        }
        Ok(t)
    }
    fn carve(
        &self,
        mask: &mut P1CarvingMask,
        r: &mut LegacyStructureRandom,
        source: [i32; 2],
    ) -> AssetResult<()> {
        let range = (CARVER_RANGE * 2 - 1) * 16;
        let count = self.count.sample(r)?;
        for _ in 0..count {
            let center = [
                f64::from(narrow(i64::from(source[0]) * 16 + i64::from(r.int(16)?))?),
                f64::from(self.height.sample(r)?),
                f64::from(narrow(i64::from(source[1]) * 16 + i64::from(r.int(16)?))?),
            ];
            let horizontal = f64::from(self.horizontal.sample(r));
            let vertical = f64::from(self.vertical.sample(r));
            let start_vertical = f64::from(self.start_vertical.sample(r));
            let floor = f64::from(self.floor.sample(r));
            let mut tunnels = 1;
            if r.int(4)? == 0 {
                let scale = f64::from(self.room_vertical.sample(r));
                let thickness = 1.0 + r.float() * 6.0;
                let radius =
                    1.5 + f64::from(mc_sin(f64::from(std::f32::consts::FRAC_PI_2)) * thickness);
                mask.carve_ellipsoid(
                    [center[0] + 1.0, center[1], center[2]],
                    radius,
                    radius * scale,
                    EllipsoidShape::Cave { floor },
                )?;
                tunnels += r.int(4)?;
            }
            for _ in 0..tunnels {
                let yaw = r.float() * std::f32::consts::TAU;
                let pitch = (r.float() - 0.5) / 4.0;
                let thickness = self.thickness(r)?;
                let steps = range - r.int(range / 4)?;
                CaveTunnel {
                    center,
                    horizontal,
                    vertical,
                    thickness,
                    yaw,
                    pitch,
                    step: 0,
                    end: steps,
                    vertical_scale: start_vertical,
                    floor,
                }
                .carve(mask, r.long())?;
            }
        }
        Ok(())
    }
}
pub(super) const CARVER_RANGE: i32 = 4;
/// Mth uses double-coordinate 65536-element trig lookup: quantize to the
/// actual table index before evaluating its float sample.
pub(super) fn mc_trig(radians: f64, cosine: bool) -> f32 {
    let phase = if cosine { 16384.0 } else { 0.0 };
    let index = ((radians * 10430.378350470453 + phase) as i64) & 65535;
    (index as f64 / 10430.378350470453).sin() as f32
}
pub(super) fn mc_cos(v: f64) -> f32 {
    mc_trig(v, true)
}
pub(super) fn mc_sin(v: f64) -> f32 {
    mc_trig(v, false)
}
pub(super) fn can_reach(
    mask: &P1CarvingMask,
    center: [f64; 3],
    step: i32,
    end: i32,
    thickness: f32,
) -> bool {
    let x = center[0] - f64::from(mask.chunk_x * 16 + 8);
    let z = center[2] - f64::from(mask.chunk_z * 16 + 8);
    let remaining = f64::from(end - step);
    let reach = f64::from(thickness + 2.0 + 16.0);
    x * x + z * z - remaining * remaining <= reach * reach
}
#[derive(Debug, Clone, Copy)]
pub(super) struct CaveTunnel {
    center: [f64; 3],
    horizontal: f64,
    vertical: f64,
    thickness: f32,
    yaw: f32,
    pitch: f32,
    step: i32,
    end: i32,
    vertical_scale: f64,
    floor: f64,
}
impl CaveTunnel {
    fn carve(mut self, mask: &mut P1CarvingMask, seed: i64) -> AssetResult<()> {
        let mut r = LegacyStructureRandom::seeded(seed);
        let branch = r.int(self.end / 2)? + self.end / 4;
        let gentle = r.int(6)? == 0;
        let (mut yaw_delta, mut pitch_delta) = (0.0f32, 0.0f32);
        for step in self.step..self.end {
            let radius = 1.5
                + f64::from(
                    mc_sin(f64::from(
                        std::f32::consts::PI * step as f32 / self.end as f32,
                    )) * self.thickness,
                );
            let vertical = radius * self.vertical_scale;
            let cos_pitch = mc_cos(f64::from(self.pitch));
            self.center[0] += f64::from(mc_cos(f64::from(self.yaw)) * cos_pitch);
            self.center[1] += f64::from(mc_sin(f64::from(self.pitch)));
            self.center[2] += f64::from(mc_sin(f64::from(self.yaw)) * cos_pitch);
            self.pitch *= if gentle { 0.92 } else { 0.7 };
            self.pitch += pitch_delta * 0.1;
            self.yaw += yaw_delta * 0.1;
            pitch_delta *= 0.9;
            yaw_delta *= 0.75;
            pitch_delta += (r.float() - r.float()) * r.float() * 2.0;
            yaw_delta += (r.float() - r.float()) * r.float() * 4.0;
            if step == branch && self.thickness > 1.0 {
                let left_seed = r.long();
                let left_thickness = r.float() * 0.5 + 0.5;
                Self {
                    thickness: left_thickness,
                    yaw: self.yaw - std::f32::consts::FRAC_PI_2,
                    pitch: self.pitch / 3.0,
                    step,
                    vertical_scale: 1.0,
                    ..self
                }
                .carve(mask, left_seed)?;
                let right_seed = r.long();
                let right_thickness = r.float() * 0.5 + 0.5;
                Self {
                    thickness: right_thickness,
                    yaw: self.yaw + std::f32::consts::FRAC_PI_2,
                    pitch: self.pitch / 3.0,
                    step,
                    vertical_scale: 1.0,
                    ..self
                }
                .carve(mask, right_seed)?;
                return Ok(());
            }
            if r.int(4)? == 0 {
                continue;
            }
            if !can_reach(mask, self.center, step, self.end, self.thickness) {
                return Ok(());
            }
            mask.carve_ellipsoid(
                self.center,
                radius * self.horizontal,
                vertical * self.vertical,
                EllipsoidShape::Cave { floor: self.floor },
            )?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub(super) struct CanyonConfig {
    height: CarverHeight,
    rotation: CarverFloat,
    y_scale: CarverFloat,
    thickness: CarverFloat,
    distance: CarverFloat,
    horizontal: CarverFloat,
    width_smoothness: i32,
    vertical_default: f32,
    vertical_center: f32,
}
impl CanyonConfig {
    pub(super) fn parse(
        c: &crate::worldgen::CarverDefinition,
        min_y: i32,
        height: i32,
    ) -> AssetResult<Self> {
        let p = &c.parameters;
        let shape = field(p, "shape")?;
        let float = |key| CarverFloat::parse(json_field(shape, key)?);
        let smooth = int_json(json_field(shape, "width_smoothness")?)?;
        require(smooth > 0, "invalid canyon width smoothness")?;
        Ok(Self {
            height: CarverHeight::parse(field(p, "y")?, min_y, height)?,
            rotation: CarverFloat::parse(field(p, "vertical_rotation")?)?,
            y_scale: float("y_scale")?,
            thickness: float("thickness")?,
            distance: float("distance_factor")?,
            horizontal: float("horizontal_radius_factor")?,
            width_smoothness: smooth,
            vertical_default: float_json(json_field(shape, "vertical_radius_default_factor")?)?,
            vertical_center: float_json(json_field(shape, "vertical_radius_center_factor")?)?,
        })
    }
    fn carve(
        &self,
        mask: &mut P1CarvingMask,
        r: &mut LegacyStructureRandom,
        source: [i32; 2],
        min_y: i32,
        height: i32,
    ) -> AssetResult<()> {
        let mut center = [
            f64::from(narrow(i64::from(source[0]) * 16 + i64::from(r.int(16)?))?),
            f64::from(self.height.sample(r)?),
            f64::from(narrow(i64::from(source[1]) * 16 + i64::from(r.int(16)?))?),
        ];
        let mut yaw = r.float() * std::f32::consts::TAU;
        let mut pitch = self.rotation.sample(r);
        let scale = f64::from(self.y_scale.sample(r));
        let thickness = self.thickness.sample(r);
        let end = (((CARVER_RANGE * 2 - 1) * 16) as f32 * self.distance.sample(r)) as i32;
        let mut r = LegacyStructureRandom::seeded(r.long());
        let mut factors = Vec::with_capacity(height as usize);
        let mut width = 1.0f32;
        for y in 0..height {
            if y == 0 || r.int(self.width_smoothness)? == 0 {
                width = 1.0 + r.float() * r.float();
            }
            factors.push(width * width);
        }
        let (mut yaw_delta, mut pitch_delta) = (0.0f32, 0.0f32);
        for step in 0..end {
            let base = 1.5
                + f64::from(
                    mc_sin(f64::from(step as f32 * std::f32::consts::PI / end as f32)) * thickness,
                );
            let horizontal = base * f64::from(self.horizontal.sample(&mut r));
            let ratio = 1.0 - (0.5 - step as f32 / end as f32).abs() * 2.0;
            let vfactor = self.vertical_default + self.vertical_center * ratio;
            let vertical = f64::from(vfactor) * (base * scale) * f64::from(r.float() * 0.25 + 0.75);
            let cos_pitch = mc_cos(f64::from(pitch));
            center[0] += f64::from(mc_cos(f64::from(yaw)) * cos_pitch);
            center[1] += f64::from(mc_sin(f64::from(pitch)));
            center[2] += f64::from(mc_sin(f64::from(yaw)) * cos_pitch);
            pitch *= 0.7;
            pitch += pitch_delta * 0.05;
            yaw += yaw_delta * 0.05;
            pitch_delta *= 0.8;
            yaw_delta *= 0.5;
            pitch_delta += (r.float() - r.float()) * r.float() * 2.0;
            yaw_delta += (r.float() - r.float()) * r.float() * 4.0;
            if r.int(4)? == 0 {
                continue;
            }
            if !can_reach(mask, center, step, end, thickness) {
                return Ok(());
            }
            mask.carve_ellipsoid(
                center,
                horizontal,
                vertical,
                EllipsoidShape::Canyon {
                    generation_min_y: min_y,
                    width_factors: &factors,
                },
            )?;
        }
        Ok(())
    }
}
/// Actual carver shape geometries are common to Overworld and Nether.
/// The source seed follows generateCarvers: world seed plus ordered
/// biome carver ordinal, followed by setLargeFeatureSeed(source chunk).
#[derive(Debug, Clone, Copy)]
pub struct CarverSourceInput {
    pub world_seed: i64,
    pub ordinal: usize,
    pub source: [i32; 2],
    pub generation_min_y: i32,
    pub generation_height: i32,
}

pub fn carve_configured_source(
    assets: &WorldgenAssets,
    name: &str,
    input: CarverSourceInput,
    mask: &mut P1CarvingMask,
) -> AssetResult<bool> {
    let CarverSourceInput {
        world_seed,
        ordinal,
        source,
        generation_min_y,
        generation_height,
    } = input;
    require(
        generation_height > 0 && generation_height <= 4064,
        "invalid worldgen carver height",
    )?;
    let definition = assets
        .carvers
        .get(name)
        .ok_or_else(|| fail(format!("unknown configured carver {name}")))?;
    let mut r = LegacyStructureRandom::feature(
        world_seed.wrapping_add(ordinal as i64),
        source[0],
        source[1],
    );
    if r.float() > definition.probability as f32 {
        return Ok(false);
    }
    match definition.kind.as_str() {
        "minecraft:cave" => CaveConfig::parse(definition, generation_min_y, generation_height)?
            .carve(mask, &mut r, source)?,
        "minecraft:canyon" => CanyonConfig::parse(definition, generation_min_y, generation_height)?
            .carve(mask, &mut r, source, generation_min_y, generation_height)?,
        other => return Err(fail(format!("unsupported configured carver {other}"))),
    }
    Ok(true)
}
/// Fresh Overworld generation visits the 17x17 source chunks, using each
/// source chunk's actual biome-selected carver list in registry order.
pub(crate) fn generate_overworld_carving_mask(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    cx: i32,
    cz: i32,
) -> AssetResult<P1CarvingMask> {
    let assets = generator.assets();
    let settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .ok_or_else(|| fail("missing Overworld settings"))?;
    // Fresh non-retrogen mask: minGenY+1, maxGenY-7.
    let min = settings.min_y + 1;
    let max = settings.min_y + settings.height - 1 - 7;
    let mut mask = P1CarvingMask::new(cx, cz, min, max)?;
    for dx in -8..=8 {
        for dz in -8..=8 {
            let source = [
                cx.checked_add(dx)
                    .ok_or_else(|| fail("source chunk X overflow"))?,
                cz.checked_add(dz)
                    .ok_or_else(|| fail("source chunk Z overflow"))?,
            ];
            let biome = generator.sample_biome(
                narrow(i64::from(source[0]) * 4)?,
                0,
                narrow(i64::from(source[1]) * 4)?,
            )?;
            let config = &assets
                .biomes
                .get(biome)
                .ok_or_else(|| fail("missing actual source biome"))?
                .carvers;
            match config {
                crate::worldgen::HolderSet::Ids(names) => {
                    for (ordinal, name) in names.iter().enumerate() {
                        carve_configured_source(
                            assets,
                            name,
                            CarverSourceInput {
                                world_seed: generator.seed(),
                                ordinal,
                                source,
                                generation_min_y: settings.min_y,
                                generation_height: settings.height,
                            },
                            &mut mask,
                        )?;
                    }
                }
                crate::worldgen::HolderSet::Tag(tag) => {
                    return Err(fail(format!("unresolved carver holder tag {tag}")));
                }
            }
        }
    }
    Ok(mask)
}

pub(super) fn resolved_biome_ids(
    assets: &WorldgenAssets,
    set: &crate::worldgen::HolderSet,
) -> AssetResult<BTreeSet<String>> {
    match set {
        crate::worldgen::HolderSet::Ids(ids) => {
            for id in ids {
                require(
                    assets.biomes.contains_key(id),
                    "unknown biome in holder set",
                )?;
            }
            Ok(ids.iter().cloned().collect())
        }
        crate::worldgen::HolderSet::Tag(tag) => assets
            .biome_tags
            .get(tag.strip_prefix('#').unwrap_or(tag))
            .cloned()
            .ok_or_else(|| fail(format!("unresolved biome tag {tag}"))),
    }
}
