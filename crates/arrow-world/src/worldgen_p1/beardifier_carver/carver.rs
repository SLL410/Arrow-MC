//! Hot-path cave and canyon carver geometry and mask generation.

use super::super::*;
use super::mask::P1CarvingMask;
use super::rng_spread::LegacyStructureRandom;
use crate::worldgen::{AssetResult, WorldgenAssets};
use std::collections::BTreeMap;

pub(in crate::worldgen_p1) type JsonValue = serde_json::Value;
pub(in crate::worldgen_p1) fn field<'a>(
    m: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> AssetResult<&'a JsonValue> {
    m.get(key)
        .ok_or_else(|| fail(format!("missing carver parameter {key}")))
}
pub(in crate::worldgen_p1) fn json_field<'a>(
    v: &'a JsonValue,
    key: &str,
) -> AssetResult<&'a JsonValue> {
    v.get(key)
        .ok_or_else(|| fail(format!("missing carver/provider field {key}")))
}
pub(in crate::worldgen_p1) fn int_json(v: &JsonValue) -> AssetResult<i32> {
    narrow(v.as_i64().ok_or_else(|| fail("expected carver integer"))?)
}
pub(in crate::worldgen_p1) fn float_json(v: &JsonValue) -> AssetResult<f32> {
    let n = v.as_f64().ok_or_else(|| fail("expected carver float"))? as f32;
    require(n.is_finite(), "nonfinite carver parameter")?;
    Ok(n)
}
pub(in crate::worldgen_p1) fn provider_type(v: &JsonValue) -> AssetResult<&str> {
    json_field(v, "type")?
        .as_str()
        .ok_or_else(|| fail("invalid provider type"))
}
#[derive(Debug, Clone, Copy)]
pub(in crate::worldgen_p1) enum CarverFloat {
    Constant(f32),
    Uniform { min: f32, max: f32 },
    Trapezoid { min: f32, max: f32, plateau: f32 },
}
impl CarverFloat {
    pub(in crate::worldgen_p1) fn parse(v: &JsonValue) -> AssetResult<Self> {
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
    pub(in crate::worldgen_p1) fn sample(self, r: &mut LegacyStructureRandom) -> f32 {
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
pub(in crate::worldgen_p1) enum CarverCount {
    Constant(i32),
    VeryBiasedToBottom { min: i32, max: i32 },
}
impl CarverCount {
    pub(in crate::worldgen_p1) fn parse(v: &JsonValue) -> AssetResult<Self> {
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
    pub(in crate::worldgen_p1) fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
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
pub(in crate::worldgen_p1) fn height_anchor(
    v: &JsonValue,
    min_y: i32,
    height: i32,
) -> AssetResult<i32> {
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
pub(in crate::worldgen_p1) struct CarverHeight {
    min: i32,
    max: i32,
}
impl CarverHeight {
    pub(in crate::worldgen_p1) fn parse(
        v: &JsonValue,
        min_y: i32,
        height: i32,
    ) -> AssetResult<Self> {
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
    pub(in crate::worldgen_p1) fn sample(self, r: &mut LegacyStructureRandom) -> AssetResult<i32> {
        Ok(self.min + r.int(self.max - self.min + 1)?)
    }
}
#[derive(Debug, Clone)]
pub(in crate::worldgen_p1) struct CaveConfig {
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
    pub(in crate::worldgen_p1) fn parse(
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
pub(in crate::worldgen_p1) const CARVER_RANGE: i32 = 4;
/// Mth uses double-coordinate 65536-element trig lookup: quantize to the
/// actual table index before evaluating its float sample.
pub(in crate::worldgen_p1) fn mc_trig(radians: f64, cosine: bool) -> f32 {
    let phase = if cosine { 16384.0 } else { 0.0 };
    let index = ((radians * 10430.378350470453 + phase) as i64) & 65535;
    (index as f64 / 10430.378350470453).sin() as f32
}
pub(in crate::worldgen_p1) fn mc_cos(v: f64) -> f32 {
    mc_trig(v, true)
}
pub(in crate::worldgen_p1) fn mc_sin(v: f64) -> f32 {
    mc_trig(v, false)
}
pub(in crate::worldgen_p1) fn can_reach(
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
pub(in crate::worldgen_p1) struct CaveTunnel {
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
pub(in crate::worldgen_p1) struct CanyonConfig {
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
    pub(in crate::worldgen_p1) fn parse(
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
/// Pre-parsed carver configuration to avoid repeated JSON parsing per chunk/source.
#[derive(Debug, Clone)]
enum CompiledCarverKind {
    Cave(CaveConfig),
    Canyon(CanyonConfig),
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledCarver {
    pub(crate) probability: f32,
    kind: CompiledCarverKind,
}

impl CompiledCarver {
    pub(crate) fn parse_by_name(
        assets: &WorldgenAssets,
        name: &str,
        generation_min_y: i32,
        generation_height: i32,
    ) -> AssetResult<Self> {
        let definition = assets
            .carvers
            .get(name)
            .ok_or_else(|| fail(format!("unknown configured carver {name}")))?;
        let kind = match definition.kind.as_str() {
            "minecraft:cave" => CompiledCarverKind::Cave(CaveConfig::parse(
                definition,
                generation_min_y,
                generation_height,
            )?),
            "minecraft:canyon" => CompiledCarverKind::Canyon(CanyonConfig::parse(
                definition,
                generation_min_y,
                generation_height,
            )?),
            other => return Err(fail(format!("unsupported configured carver {other}"))),
        };
        Ok(Self {
            probability: definition.probability as f32,
            kind,
        })
    }
    #[inline]
    pub(crate) fn carve_source(
        &self,
        world_seed: i64,
        ordinal: usize,
        source: [i32; 2],
        generation_min_y: i32,
        generation_height: i32,
        mask: &mut P1CarvingMask,
    ) -> AssetResult<bool> {
        let mut r = LegacyStructureRandom::feature(
            world_seed.wrapping_add(ordinal as i64),
            source[0],
            source[1],
        );
        if r.float() > self.probability {
            return Ok(false);
        }
        match &self.kind {
            CompiledCarverKind::Cave(cfg) => cfg.carve(mask, &mut r, source)?,
            CompiledCarverKind::Canyon(cfg) => {
                cfg.carve(mask, &mut r, source, generation_min_y, generation_height)?
            }
        }
        Ok(true)
    }
}

/// Fast path when every Overworld biome shares the exact same ordered carver list:
/// skips 289 redundant biome samples and uses pre-parsed carver configs.
pub(crate) fn overworld_mask_uniform(
    seed: i64,
    min_y: i32,
    height: i32,
    carvers: &[CompiledCarver],
    cx: i32,
    cz: i32,
) -> AssetResult<P1CarvingMask> {
    let min = min_y + 1;
    let max = min_y + height - 1 - 7;
    let mut mask = P1CarvingMask::new(cx, cz, min, max)?;
    for dx in -8..=8 {
        let sx = cx
            .checked_add(dx)
            .ok_or_else(|| fail("source chunk X overflow"))?;
        for dz in -8..=8 {
            let sz = cz
                .checked_add(dz)
                .ok_or_else(|| fail("source chunk Z overflow"))?;
            let source = [sx, sz];
            for (ordinal, carver) in carvers.iter().enumerate() {
                carver.carve_source(seed, ordinal, source, min_y, height, &mut mask)?;
            }
        }
    }
    Ok(mask)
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
