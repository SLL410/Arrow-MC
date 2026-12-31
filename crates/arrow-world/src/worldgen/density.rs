use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type DensityNodeId = usize;
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityUnary {
    Abs,
    Cube,
    HalfNegative,
    Log,
    Negate,
    QuarterNegative,
    Reciprocal,
    Sign,
    Sqrt,
    Square,
    Squeeze,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityBinary {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Pow,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityRound {
    Ceil,
    Floor,
    Round,
    Truncate,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityShift {
    All,
    A,
    B,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityTiling {
    Clamp,
    Repeat,
    MirroredRepeat,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DensityDistance {
    Euclidean,
    Squared,
    Manhattan,
    Chebyshev,
}
#[derive(Debug, Clone)]
pub(super) struct DensityKnot {
    location: f32,
    derivative: f32,
    value: DensityNodeId,
}
#[derive(Debug)]
pub(super) enum CompiledDensityOp {
    Constant(f32),
    Beardifier,
    Unary(DensityUnary, DensityNodeId),
    Binary(DensityBinary, DensityNodeId, DensityNodeId),
    Round(DensityRound, DensityNodeId, DensityNodeId),
    Cache(DensityNodeId),
    Interpolate {
        input: DensityNodeId,
        cell: [i32; 3],
    },
    Clamp {
        input: DensityNodeId,
        min: f32,
        max: f32,
    },
    Range {
        input: DensityNodeId,
        min: f32,
        max: f32,
        inside: DensityNodeId,
        outside: DensityNodeId,
    },
    Intervals {
        input: DensityNodeId,
        thresholds: Vec<f32>,
        choices: Vec<DensityNodeId>,
    },
    Lerp {
        alpha: DensityNodeId,
        first: DensityNodeId,
        second: DensityNodeId,
    },
    Spline {
        coordinate: DensityNodeId,
        knots: Vec<DensityKnot>,
    },
    Gradient {
        axis: usize,
        from: i32,
        to: i32,
        start: f32,
        slope: f32,
        tiling: DensityTiling,
    },
    Slice {
        input: DensityNodeId,
        axis: usize,
        coordinate: i32,
    },
    FindTop {
        density: DensityNodeId,
        upper: DensityNodeId,
        lower: i32,
        cell: i32,
    },
    Noise {
        noise: usize,
        xz: f64,
        y: f64,
        shift: [Option<DensityNodeId>; 3],
    },
    Shift {
        noise: usize,
        mode: DensityShift,
    },
    Blended(usize),
    EndIslands,
    Distance {
        point: [i32; 3],
        metric: DensityDistance,
    },
}
#[derive(Debug)]
pub(super) struct CompiledDensityNode {
    axes: u8,
    op: CompiledDensityOp,
}
#[derive(Debug)]
pub(super) struct EndIslandNoise {
    permutation: [u8; 256],
}
impl EndIslandNoise {
    pub(super) fn legacy_state(seed: i64) -> u64 {
        (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1)
    }
    pub(super) fn legacy_next(s: &mut u64, bits: u32) -> u32 {
        *s = s.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1u64 << 48) - 1);
        (*s >> (48 - bits)) as u32
    }
    fn new(seed: i64) -> Self {
        let mut state = Self::legacy_state(seed);
        for _ in 0..17292 {
            Self::legacy_next(&mut state, 32);
        }
        Self::from_legacy_state(&mut state)
    }
    pub(super) fn from_legacy_state(state: &mut u64) -> Self {
        fn next(s: &mut u64, bits: u32) -> u32 {
            EndIslandNoise::legacy_next(s, bits)
        }
        fn bound(s: &mut u64, n: u32) -> u32 {
            if n.is_power_of_two() {
                return ((u64::from(n) * u64::from(next(s, 31))) >> 31) as u32;
            }
            loop {
                let a = next(s, 31);
                let b = a % n;
                if (a.wrapping_sub(b).wrapping_add(n - 1) as i32) >= 0 {
                    return b;
                }
            }
        }
        // SimplexNoise(..., true) still consumes three nextDouble calls,
        // although their offsets are multiplied by zero.
        for _ in 0..3 {
            next(state, 26);
            next(state, 27);
        }
        let mut permutation = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + bound(state, (256 - i) as u32) as usize;
            permutation.swap(i, j);
        }
        Self { permutation }
    }
    pub(super) fn simplex(&self, x: f64, y: f64) -> f32 {
        let f = (3.0f64.sqrt() - 1.0) * 0.5;
        let g = (3.0 - 3.0f64.sqrt()) / 6.0;
        let skew = (x + y) * f;
        let i = (x + skew).floor() as i32;
        let j = (y + skew).floor() as i32;
        let unskew = f64::from(i.wrapping_add(j)) * g;
        let a = x - (f64::from(i) - unskew);
        let b = y - (f64::from(j) - unskew);
        let (di, dj) = if a > b { (1, 0) } else { (0, 1) };
        let perm = |n: i32| i32::from(self.permutation[(n & 255) as usize]);
        let corner = |dx: i32, dy: i32, px: f64, py: f64| {
            const G: [[f64; 2]; 12] = [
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
            let grad = G[(perm(i + dx + perm(j + dy)) % 12) as usize];
            let t = 0.5 - px * px - py * py;
            if t < 0.0 {
                0.0
            } else {
                let q = t * t;
                q * q * (grad[0] * px + grad[1] * py)
            }
        };
        (70.0
            * (corner(0, 0, a, b)
                + corner(di, dj, a - f64::from(di) + g, b - f64::from(dj) + g)
                + corner(1, 1, a - 1.0 + 2.0 * g, b - 1.0 + 2.0 * g))) as f32
    }
    fn sample(&self, x: i32, z: i32) -> f32 {
        let x = x / 8;
        let z = z / 8;
        let (cx, cz) = (x / 2, z / 2);
        let (rx, rz) = (x % 2, z % 2);
        let mut height = -100.0f32;
        for dx in -12..=12 {
            for dz in -12..=12 {
                let ax = i64::from(cx + dx);
                let az = i64::from(cz + dz);
                if ax * ax + az * az > 4096 && self.simplex(ax as f64, az as f64) < -0.9 {
                    let scale =
                        ((ax as f32).abs() * 3439.0 + (az as f32).abs() * 147.0) % 13.0 + 9.0;
                    let px = (rx - dx * 2) as f32;
                    let pz = (rz - dz * 2) as f32;
                    height = height
                        .max((100.0 - (px * px + pz * pz).sqrt() * scale).clamp(-100.0, 80.0));
                }
            }
        }
        (height - 8.0) / 128.0
    }
}
/// Compiled fresh-terrain density graph. Legacy blending remains empty-region
/// alpha=1/offset=0; the beardifier node samples a concrete optional per-chunk
/// structure-density context. A cursor without starts retains the P0 behavior.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RouterNodeIds {
    pub(super) chunk_surface_level: DensityNodeId,
    pub(super) continents: DensityNodeId,
    pub(super) depth: DensityNodeId,
    pub(super) erosion: DensityNodeId,
    pub(super) final_density: DensityNodeId,
    pub(super) ridges: DensityNodeId,
    pub(super) temperature: DensityNodeId,
    pub(super) vegetation: DensityNodeId,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AquiferNodeIds {
    pub(super) barrier: DensityNodeId,
    pub(super) exclusion: DensityNodeId,
    pub(super) fluid_level_floodedness: DensityNodeId,
    pub(super) fluid_level_spread: DensityNodeId,
    pub(super) lava: DensityNodeId,
    pub(super) surface_level: DensityNodeId,
}

#[derive(Debug)]
pub struct CompiledDensityGraph {
    nodes: Vec<CompiledDensityNode>,
    names: BTreeMap<String, DensityNodeId>,
    router: BTreeMap<String, DensityNodeId>,
    aquifers: BTreeMap<String, DensityNodeId>,
    router_ids: RouterNodeIds,
    aquifer_ids: Option<AquiferNodeIds>,
    noises: Vec<NamedWorldgenNoise>,
    blended: Vec<BlendedTerrainNoise>,
    end: EndIslandNoise,
}
pub(super) struct DensityCompiler<'a> {
    assets: &'a WorldgenAssets,
    random: DimensionRandomFactory,
    seed: i64,
    legacy: bool,
    graph: CompiledDensityGraph,
    visiting: BTreeSet<String>,
    noise_names: BTreeMap<String, usize>,
}
pub(super) fn density_float(value: f64) -> AssetResult<f32> {
    let f = value as f32;
    checked(f.is_finite(), "density parameter exceeds finite f32")?;
    Ok(f)
}
impl<'a> DensityCompiler<'a> {
    fn add(&mut self, op: CompiledDensityOp, axes: u8) -> DensityNodeId {
        let id = self.graph.nodes.len();
        self.graph.nodes.push(CompiledDensityNode { axes, op });
        id
    }
    fn axes(&self, id: DensityNodeId) -> u8 {
        self.graph.nodes[id].axes
    }
    fn constant(&mut self, value: f32) -> DensityNodeId {
        self.add(CompiledDensityOp::Constant(value), 0)
    }
    fn noise(&mut self, name: &str) -> AssetResult<usize> {
        if let Some(&id) = self.noise_names.get(name) {
            return Ok(id);
        }
        // RandomState.CompileContext uses the two dedicated legacy Nether
        // climate FBMs regardless of the ordinary named noise factory.
        let special = match name {
            "minecraft:nether/temperature" => Some(self.seed),
            "minecraft:nether/vegetation" => Some(self.seed.wrapping_add(1)),
            _ => None,
        };
        let noise =
            NamedWorldgenNoise::from_dimension_assets(self.assets, self.random, name, special)?;
        let id = self.graph.noises.len();
        self.graph.noises.push(noise);
        self.noise_names.insert(name.to_owned(), id);
        Ok(id)
    }
    fn named(&mut self, name: &str) -> AssetResult<DensityNodeId> {
        if let Some(&id) = self.graph.names.get(name) {
            return Ok(id);
        }
        checked(
            self.visiting.insert(name.to_owned()),
            "cyclic density reference",
        )?;
        let expr = self
            .assets
            .densities
            .get(name)
            .ok_or_else(|| invalid(format!("missing density {name}")))?;
        let id = self.compile(expr)?;
        self.visiting.remove(name);
        self.graph.names.insert(name.to_owned(), id);
        Ok(id)
    }
    fn spline(&mut self, s: &DensitySpline) -> AssetResult<DensityNodeId> {
        let coordinate = self.compile(&s.coordinate)?;
        let mut axes = self.axes(coordinate);
        let mut knots = Vec::with_capacity(s.points.len());
        for p in &s.points {
            let location = density_float(p.location)?;
            let derivative = density_float(p.derivative)?;
            checked(
                knots
                    .last()
                    .is_none_or(|k: &DensityKnot| k.location < location),
                "spline locations collide in f32",
            )?;
            let value = match &p.value {
                SplineValue::Constant(v) => self.constant(density_float(*v)?),
                SplineValue::Spline(v) => self.spline(v)?,
            };
            axes |= self.axes(value);
            knots.push(DensityKnot {
                location,
                derivative,
                value,
            });
        }
        checked(!knots.is_empty(), "empty spline")?;
        Ok(self.add(CompiledDensityOp::Spline { coordinate, knots }, axes))
    }
    fn compile(&mut self, expr: &DensityExpr) -> AssetResult<DensityNodeId> {
        let (kind, args) = match expr {
            DensityExpr::Constant(v) => return Ok(self.constant(density_float(*v)?)),
            DensityExpr::Reference(name) => return self.named(name),
            DensityExpr::Node { kind, args } => (kind.as_str(), args),
        };
        let k = kind
            .strip_prefix("minecraft:")
            .ok_or_else(|| invalid("density namespace"))?;
        let number = |n: &str| -> AssetResult<f64> {
            if let Some(DensityValue::Number(v)) = args.get(n) {
                Ok(*v)
            } else {
                Err(invalid(format!("missing number {n} in {kind}")))
            }
        };
        let integer = |n: &str| -> AssetResult<i32> {
            if let Some(DensityValue::Integer(v)) = args.get(n) {
                Ok(*v)
            } else {
                Err(invalid(format!("missing integer {n} in {kind}")))
            }
        };
        let expression = |n: &str| -> AssetResult<&DensityExpr> {
            if let Some(DensityValue::Expression(v)) = args.get(n) {
                Ok(v)
            } else {
                Err(invalid(format!("missing expression {n} in {kind}")))
            }
        };
        let resource = |n: &str| -> AssetResult<&str> {
            if let Some(DensityValue::Resource(v)) = args.get(n) {
                Ok(v)
            } else {
                Err(invalid(format!("missing resource {n} in {kind}")))
            }
        };
        let axis = || -> AssetResult<usize> {
            if let Some(DensityValue::Axis(a)) = args.get("axis") {
                match a.as_str() {
                    "x" => Ok(0),
                    "y" => Ok(1),
                    "z" => Ok(2),
                    other => Err(invalid(format!("unknown axis {other}"))),
                }
            } else {
                Err(invalid("missing axis"))
            }
        };
        let f = |n: &str| density_float(number(n)?);
        let mut axes = 0u8;
        let op = match k {
            "constant" => CompiledDensityOp::Constant(f("value")?),
            "beardifier" => {
                axes = 7;
                CompiledDensityOp::Beardifier
            }
            "blend_offset" => CompiledDensityOp::Constant(0.0),
            "blend_alpha" => CompiledDensityOp::Constant(1.0),
            "blend_density" => return self.compile(expression("input")?),
            "end_outer_islands" => {
                axes = 5;
                CompiledDensityOp::EndIslands
            }
            "abs" | "cube" | "half_negative" | "log" | "negate" | "quarter_negative"
            | "reciprocal" | "sign" | "sqrt" | "square" | "squeeze" => {
                let op = match k {
                    "abs" => DensityUnary::Abs,
                    "cube" => DensityUnary::Cube,
                    "half_negative" => DensityUnary::HalfNegative,
                    "log" => DensityUnary::Log,
                    "negate" => DensityUnary::Negate,
                    "quarter_negative" => DensityUnary::QuarterNegative,
                    "reciprocal" => DensityUnary::Reciprocal,
                    "sign" => DensityUnary::Sign,
                    "sqrt" => DensityUnary::Sqrt,
                    "square" => DensityUnary::Square,
                    "squeeze" => DensityUnary::Squeeze,
                    other => return Err(invalid(format!("unknown unary {other}"))),
                };
                let input = self.compile(expression("input")?)?;
                axes = self.axes(input);
                CompiledDensityOp::Unary(op, input)
            }
            "add" | "sub" | "mul" | "div" | "min" | "max" | "pow" => {
                let (op, left, right) = match k {
                    "add" => (DensityBinary::Add, "left", "right"),
                    "sub" => (DensityBinary::Sub, "left", "right"),
                    "mul" => (DensityBinary::Mul, "left", "right"),
                    "div" => (DensityBinary::Div, "left", "right"),
                    "min" => (DensityBinary::Min, "left", "right"),
                    "max" => (DensityBinary::Max, "left", "right"),
                    "pow" => (DensityBinary::Pow, "base", "exponent"),
                    other => return Err(invalid(format!("unknown binary {other}"))),
                };
                let a = self.compile(expression(left)?)?;
                let b = self.compile(expression(right)?)?;
                axes = self.axes(a) | self.axes(b);
                CompiledDensityOp::Binary(op, a, b)
            }
            "ceil" | "floor" | "round" | "truncate" => {
                let mode = match k {
                    "ceil" => DensityRound::Ceil,
                    "floor" => DensityRound::Floor,
                    "round" => DensityRound::Round,
                    "truncate" => DensityRound::Truncate,
                    other => return Err(invalid(format!("unknown round mode {other}"))),
                };
                let input = self.compile(expression("input")?)?;
                let multiple = if args.contains_key("multiple") {
                    self.compile(expression("multiple")?)?
                } else {
                    self.constant(1.0)
                };
                axes = self.axes(input) | self.axes(multiple);
                CompiledDensityOp::Round(mode, input, multiple)
            }
            "cache" => {
                let input = self.compile(expression("input")?)?;
                axes = self.axes(input);
                CompiledDensityOp::Cache(input)
            }
            "clamp" => {
                let input = self.compile(expression("input")?)?;
                axes = self.axes(input);
                let min = f("min")?;
                let max = f("max")?;
                checked(min <= max, "inverted density clamp")?;
                CompiledDensityOp::Clamp { input, min, max }
            }
            "range_choice" => {
                let input = self.compile(expression("input")?)?;
                let inside = self.compile(expression("when_in_range")?)?;
                let outside = self.compile(expression("when_out_of_range")?)?;
                axes = self.axes(input) | self.axes(inside) | self.axes(outside);
                CompiledDensityOp::Range {
                    input,
                    min: f("min_inclusive")?,
                    max: f("max_exclusive")?,
                    inside,
                    outside,
                }
            }
            "interval_select" => {
                let input = self.compile(expression("input")?)?;
                axes = self.axes(input);
                let Some(DensityValue::Numbers(raw)) = args.get("thresholds") else {
                    return Err(invalid("missing density thresholds"));
                };
                let thresholds = raw
                    .iter()
                    .map(|v| density_float(*v))
                    .collect::<AssetResult<Vec<_>>>()?;
                let Some(DensityValue::Expressions(raw_choices)) = args.get("functions") else {
                    return Err(invalid("missing density choices"));
                };
                let choices = raw_choices
                    .iter()
                    .map(|s| self.compile(s))
                    .collect::<AssetResult<Vec<_>>>()?;
                checked(
                    thresholds.windows(2).all(|w| w[0] < w[1])
                        && choices.len() == thresholds.len() + 1,
                    "invalid density intervals",
                )?;
                for &choice in &choices {
                    axes |= self.axes(choice);
                }
                CompiledDensityOp::Intervals {
                    input,
                    thresholds,
                    choices,
                }
            }
            "lerp" => {
                let alpha = self.compile(expression("alpha")?)?;
                let first = self.compile(expression("first")?)?;
                let second = self.compile(expression("second")?)?;
                axes = self.axes(alpha) | self.axes(first) | self.axes(second);
                CompiledDensityOp::Lerp {
                    alpha,
                    first,
                    second,
                }
            }
            "spline" => {
                let Some(DensityValue::Spline(s)) = args.get("spline") else {
                    return Err(invalid("missing density spline"));
                };
                return self.spline(s);
            }
            "gradient" => {
                let axis = axis()?;
                axes = 1 << axis;
                let from = integer("from_coordinate")?;
                let to = integer("to_coordinate")?;
                let span = to
                    .checked_sub(from)
                    .ok_or_else(|| invalid("gradient coordinate overflow"))?;
                checked(span != 0, "zero gradient span")?;
                let tiling = match args.get("tiling") {
                    None => DensityTiling::Clamp,
                    Some(DensityValue::Tiling(v)) => match v.as_str() {
                        "clamp_to_edge" => DensityTiling::Clamp,
                        "repeat" => DensityTiling::Repeat,
                        "mirrored_repeat" => DensityTiling::MirroredRepeat,
                        other => return Err(invalid(format!("unknown tiling {other}"))),
                    },
                    Some(other) => return Err(invalid(format!("invalid tiling {other:?}"))),
                };
                let start = f("from_value")?;
                let slope = (f("to_value")? - start) / (span as f32);
                CompiledDensityOp::Gradient {
                    axis,
                    from,
                    to,
                    start,
                    slope,
                    tiling,
                }
            }
            "slice" => {
                let input = self.compile(expression("input")?)?;
                let axis = axis()?;
                axes = self.axes(input) & !(1 << axis);
                CompiledDensityOp::Slice {
                    input,
                    axis,
                    coordinate: integer("coordinate")?,
                }
            }
            "interpolated" => {
                let input = self.compile(expression("input")?)?;
                axes = self.axes(input);
                let xz = integer("cell_size_xz")?;
                let y = integer("cell_size_y")?;
                checked(xz > 0 && y > 0, "nonpositive interpolation cell")?;
                CompiledDensityOp::Interpolate {
                    input,
                    cell: [xz, y, xz],
                }
            }
            "find_top_surface" => {
                let density = self.compile(expression("density")?)?;
                let upper = self.compile(expression("upper_bound")?)?;
                axes = (self.axes(density) & 5) | self.axes(upper);
                let lower = integer("lower_bound")?;
                let cell = integer("cell_height")?;
                checked(cell > 0, "nonpositive top surface step")?;
                CompiledDensityOp::FindTop {
                    density,
                    upper,
                    lower,
                    cell,
                }
            }
            "noise" => {
                let noise = self.noise(resource("noise")?)?;
                let xz = number("xz_scale")?;
                let y = number("y_scale")?;
                if xz != 0.0 {
                    axes |= 5;
                }
                if y != 0.0 {
                    axes |= 2;
                }
                let mut shift = [None; 3];
                for (i, key) in ["shift_x", "shift_y", "shift_z"].iter().enumerate() {
                    if args.contains_key(*key) {
                        let n = self.compile(expression(key)?)?;
                        axes |= self.axes(n);
                        shift[i] = Some(n);
                    }
                }
                CompiledDensityOp::Noise {
                    noise,
                    xz,
                    y,
                    shift,
                }
            }
            "shift" | "shift_a" | "shift_b" => {
                let noise = self.noise(resource("noise")?)?;
                let mode = match k {
                    "shift" => {
                        axes = 7;
                        DensityShift::All
                    }
                    "shift_a" => {
                        axes = 5;
                        DensityShift::A
                    }
                    "shift_b" => {
                        axes = 5;
                        DensityShift::B
                    }
                    other => return Err(invalid(format!("unknown shift {other}"))),
                };
                CompiledDensityOp::Shift { noise, mode }
            }
            "old_blended_noise" => {
                axes = 7;
                let rng = if self.legacy {
                    DimensionRandom::legacy(self.seed)
                } else {
                    self.random.random_for_hash("minecraft:terrain")
                };
                let n = BlendedTerrainNoise::from_random(
                    rng,
                    number("xz_scale")?,
                    number("y_scale")?,
                    number("xz_factor")?,
                    number("y_factor")?,
                    number("smear_scale_multiplier")?,
                )?;
                let id = self.graph.blended.len();
                self.graph.blended.push(n);
                CompiledDensityOp::Blended(id)
            }
            "distance_to_point" => {
                axes = 7;
                let Some(DensityValue::Numbers(v)) = args.get("point") else {
                    return Err(invalid("missing distance point"));
                };
                checked(
                    v.len() == 3
                        && v.iter().all(|n| {
                            n.fract() == 0.0
                                && *n >= f64::from(i32::MIN)
                                && *n <= f64::from(i32::MAX)
                        }),
                    "distance point must be i32 vector",
                )?;
                let point = [v[0] as i32, v[1] as i32, v[2] as i32];
                let Some(DensityValue::Metric(m)) = args.get("metric") else {
                    return Err(invalid("missing distance metric"));
                };
                let metric = match m.as_str() {
                    "euclidean" => DensityDistance::Euclidean,
                    "euclidean_squared" => DensityDistance::Squared,
                    "manhattan" => DensityDistance::Manhattan,
                    "chebyshev" => DensityDistance::Chebyshev,
                    other => return Err(invalid(format!("unknown distance metric {other}"))),
                };
                CompiledDensityOp::Distance { point, metric }
            }
            other => return Err(invalid(format!("unknown density operator {other}"))),
        };
        Ok(self.add(op, axes))
    }
}

impl CompiledDensityGraph {
    pub fn compile_overworld(assets: &WorldgenAssets, seed: i64) -> AssetResult<Self> {
        let settings = assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| invalid("missing overworld settings"))?;
        checked(
            !settings.legacy_random_source,
            "overworld unexpected legacy random mode",
        )?;
        checked(
            settings.aquifers.is_some(),
            "overworld aquifer configuration absent",
        )?;
        Self::compile_dimension(assets, "minecraft:overworld", seed)
    }
    /// Compile the dimension's actual noise settings with their selected
    /// legacy/Xoroshiro RandomState. A missing aquifer map is valid for
    /// Nether and End and is never filled with Overworld defaults.
    pub fn compile_dimension(
        assets: &WorldgenAssets,
        noise_settings_id: &str,
        seed: i64,
    ) -> AssetResult<Self> {
        let settings = assets
            .noise_settings
            .get(noise_settings_id)
            .ok_or_else(|| invalid(format!("missing noise settings {noise_settings_id}")))?;
        let legacy = settings.legacy_random_source;
        let mut c = DensityCompiler {
            assets,
            random: DimensionRandomFactory::from_world_seed(seed, legacy),
            seed,
            legacy,
            graph: Self {
                nodes: Vec::new(),
                names: BTreeMap::new(),
                router: BTreeMap::new(),
                aquifers: BTreeMap::new(),
                router_ids: RouterNodeIds::default(),
                aquifer_ids: None,
                noises: Vec::new(),
                blended: Vec::new(),
                end: EndIslandNoise::new(seed),
            },
            visiting: BTreeSet::new(),
            noise_names: BTreeMap::new(),
        };
        for name in assets.densities.keys() {
            c.named(name)?;
        }
        for (name, expr) in &settings.router {
            let id = c.compile(expr)?;
            c.graph.router.insert(name.clone(), id);
        }
        if let Some(aquifers) = &settings.aquifers {
            for (name, expr) in aquifers {
                let id = c.compile(expr)?;
                c.graph.aquifers.insert(name.clone(), id);
            }
            checked(
                c.graph
                    .aquifers
                    .keys()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    == BTreeSet::from([
                        "barrier",
                        "exclusion",
                        "fluid_level_floodedness",
                        "fluid_level_spread",
                        "lava",
                        "surface_level",
                    ]),
                "official aquifer graph mismatch",
            )?;
        }
        checked(
            c.graph
                .router
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == BTreeSet::from([
                    "chunk_surface_level",
                    "continents",
                    "depth",
                    "erosion",
                    "final_density",
                    "ridges",
                    "temperature",
                    "vegetation",
                ]),
            "official dimension router mismatch",
        )?;
        c.graph.router_ids = RouterNodeIds {
            chunk_surface_level: c.graph.router["chunk_surface_level"],
            continents: c.graph.router["continents"],
            depth: c.graph.router["depth"],
            erosion: c.graph.router["erosion"],
            final_density: c.graph.router["final_density"],
            ridges: c.graph.router["ridges"],
            temperature: c.graph.router["temperature"],
            vegetation: c.graph.router["vegetation"],
        };
        if !c.graph.aquifers.is_empty() {
            c.graph.aquifer_ids = Some(AquiferNodeIds {
                barrier: c.graph.aquifers["barrier"],
                exclusion: c.graph.aquifers["exclusion"],
                fluid_level_floodedness: c.graph.aquifers["fluid_level_floodedness"],
                fluid_level_spread: c.graph.aquifers["fluid_level_spread"],
                lava: c.graph.aquifers["lava"],
                surface_level: c.graph.aquifers["surface_level"],
            });
        }
        Ok(c.graph)
    }
    pub fn has_aquifers(&self) -> bool {
        !self.aquifers.is_empty()
    }
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    pub fn cursor(&self) -> DensityCursor<'_> {
        self.cursor_with_beardifier(None)
    }
    pub fn cursor_with_beardifier<'b>(
        &'b self,
        beardifier: Option<&'b crate::worldgen_p1::BeardifierDensity>,
    ) -> DensityCursor<'b> {
        DensityCursor {
            graph: self,
            beardifier,
            last_cache: vec![LastNodeEntry::default(); self.nodes.len()],
            last_cell: vec![LastCellEntry::default(); self.nodes.len()],
            cache: NodeCoordCache::with_capacity(4096),
            corners: NodeCoordCache::with_capacity(4096),
        }
    }
}
/// Chunk-local evaluator state, not shared between concurrent generation.
/// The explicit cache nodes are reused across points in the same traversal,
/// with irrelevant dimensions collapsed. Interpolation reuses its exact
/// corner lattice; it never replaces the official inner density graph.
#[derive(Clone, Copy, Default)]
struct LastCellEntry {
    base: [i32; 3],
    corners: [f32; 8],
    valid: bool,
}

#[inline(always)]
fn fast_rem_euclid(v: i32, cell: i32) -> i32 {
    if cell > 0 && (cell & (cell - 1)) == 0 {
        v & (cell - 1)
    } else {
        v.rem_euclid(cell)
    }
}

#[inline(always)]
fn squeeze_f32(v: f32) -> f32 {
    let q = density_clamp(v, -1.0, 1.0);
    q / 2.0 - q * q * q / 24.0
}

pub struct DensityCursor<'a> {
    graph: &'a CompiledDensityGraph,
    beardifier: Option<&'a crate::worldgen_p1::BeardifierDensity>,
    last_cache: Vec<LastNodeEntry>,
    last_cell: Vec<LastCellEntry>,
    cache: NodeCoordCache,
    corners: NodeCoordCache,
}
pub(super) fn density_min(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        a
    } else if b.is_nan() {
        b
    } else if a == b && a == 0.0 {
        f32::from_bits(a.to_bits() | b.to_bits())
    } else {
        a.min(b)
    }
}
pub(super) fn density_max(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        a
    } else if b.is_nan() {
        b
    } else if a == b && a == 0.0 {
        f32::from_bits(a.to_bits() & b.to_bits())
    } else {
        a.max(b)
    }
}
pub(super) fn density_clamp(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo { lo } else { density_min(x, hi) }
}
pub(super) fn density_round(v: f32, mode: DensityRound) -> f32 {
    match mode {
        DensityRound::Ceil => v.ceil(),
        DensityRound::Floor => v.floor(),
        DensityRound::Round => ((f64::from(v) + 0.5).floor() as i32) as f32,
        DensityRound::Truncate => v.trunc(),
    }
}
pub(super) fn density_floor_mod(a: i32, b: i32) -> i32 {
    let r = a.wrapping_rem(b);
    if r != 0 && (r < 0) != (b < 0) {
        r.wrapping_add(b)
    } else {
        r
    }
}
impl DensityCursor<'_> {
    pub fn clear_traversal(&mut self) {
        for e in &mut self.last_cache {
            e.valid = false;
        }
        for e in &mut self.last_cell {
            e.valid = false;
        }
        self.cache.clear();
        self.corners.clear();
    }
    #[inline(always)]
    pub(super) fn final_density(&mut self, x: i32, y: i32, z: i32) -> f32 {
        self.eval(self.graph.router_ids.final_density, [x, y, z])
    }
    #[inline]
    fn cell_corners_4x8x4(&mut self, input: DensityNodeId, bx: i32, by: i32, bz: i32) -> [f32; 8] {
        [
            self.vertex(input, [bx, by, bz]),
            self.vertex(input, [bx.wrapping_add(4), by, bz]),
            self.vertex(input, [bx, by.wrapping_add(8), bz]),
            self.vertex(input, [bx.wrapping_add(4), by.wrapping_add(8), bz]),
            self.vertex(input, [bx, by, bz.wrapping_add(4)]),
            self.vertex(input, [bx.wrapping_add(4), by, bz.wrapping_add(4)]),
            self.vertex(input, [bx, by.wrapping_add(8), bz.wrapping_add(4)]),
            self.vertex(
                input,
                [bx.wrapping_add(4), by.wrapping_add(8), bz.wrapping_add(4)],
            ),
        ]
    }
    /// Evaluates a full 4x8x4 cell of `final_density` at `(bx..bx+4, by..by+8, bz..bz+4)`.
    /// Output layout: `out[(lx << 5) | (lz << 3) | ly]`.
    pub(super) fn fill_final_density_cell_4x8x4(
        &mut self,
        bx: i32,
        by: i32,
        bz: i32,
        out: &mut [f32; 128],
    ) {
        enum FastTop {
            Interp(DensityNodeId),
            SqueezeInterp(DensityNodeId),
            SqueezeAddBeardifier(DensityNodeId),
            Generic,
        }
        let root_id = self.graph.router_ids.final_density;
        let fast = match &self.graph.nodes[root_id].op {
            CompiledDensityOp::Interpolate {
                input,
                cell: [4, 8, 4],
            } => FastTop::Interp(*input),
            CompiledDensityOp::Unary(DensityUnary::Squeeze, inner) => {
                match &self.graph.nodes[*inner].op {
                    CompiledDensityOp::Interpolate {
                        input,
                        cell: [4, 8, 4],
                    } => FastTop::SqueezeInterp(*input),
                    CompiledDensityOp::Binary(DensityBinary::Add, a, b) => {
                        match (&self.graph.nodes[*a].op, &self.graph.nodes[*b].op) {
                            (
                                CompiledDensityOp::Interpolate {
                                    input,
                                    cell: [4, 8, 4],
                                },
                                CompiledDensityOp::Beardifier,
                            ) => FastTop::SqueezeAddBeardifier(*input),
                            (
                                CompiledDensityOp::Beardifier,
                                CompiledDensityOp::Interpolate {
                                    input,
                                    cell: [4, 8, 4],
                                },
                            ) => FastTop::SqueezeAddBeardifier(*input),
                            _ => FastTop::Generic,
                        }
                    }
                    _ => FastTop::Generic,
                }
            }
            _ => FastTop::Generic,
        };
        const TX: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        const TY: [f32; 8] = [0.0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875];
        const TZ: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        match fast {
            FastTop::Interp(input) => {
                let c = self.cell_corners_4x8x4(input, bx, by, bz);
                for lx in 0..4usize {
                    let tx = TX[lx];
                    let r00 = lerp_f32(tx, c[0], c[1]);
                    let r01 = lerp_f32(tx, c[2], c[3]);
                    let r10 = lerp_f32(tx, c[4], c[5]);
                    let r11 = lerp_f32(tx, c[6], c[7]);
                    for ly in 0..8usize {
                        let ty = TY[ly];
                        let p0 = lerp_f32(ty, r00, r01);
                        let p1 = lerp_f32(ty, r10, r11);
                        for lz in 0..4usize {
                            let v = if lx == 0 && ly == 0 && lz == 0 {
                                c[0]
                            } else {
                                lerp_f32(TZ[lz], p0, p1)
                            };
                            out[(lx << 5) | (lz << 3) | ly] = v;
                        }
                    }
                }
            }
            FastTop::SqueezeInterp(input) => {
                let c = self.cell_corners_4x8x4(input, bx, by, bz);
                for lx in 0..4usize {
                    let tx = TX[lx];
                    let r00 = lerp_f32(tx, c[0], c[1]);
                    let r01 = lerp_f32(tx, c[2], c[3]);
                    let r10 = lerp_f32(tx, c[4], c[5]);
                    let r11 = lerp_f32(tx, c[6], c[7]);
                    for ly in 0..8usize {
                        let ty = TY[ly];
                        let p0 = lerp_f32(ty, r00, r01);
                        let p1 = lerp_f32(ty, r10, r11);
                        for lz in 0..4usize {
                            let v = if lx == 0 && ly == 0 && lz == 0 {
                                c[0]
                            } else {
                                lerp_f32(TZ[lz], p0, p1)
                            };
                            out[(lx << 5) | (lz << 3) | ly] = squeeze_f32(v);
                        }
                    }
                }
            }
            FastTop::SqueezeAddBeardifier(interp_input) => {
                let c = self.cell_corners_4x8x4(interp_input, bx, by, bz);
                let beard = self.beardifier;
                for lx in 0..4usize {
                    let tx = TX[lx];
                    let r00 = lerp_f32(tx, c[0], c[1]);
                    let r01 = lerp_f32(tx, c[2], c[3]);
                    let r10 = lerp_f32(tx, c[4], c[5]);
                    let r11 = lerp_f32(tx, c[6], c[7]);
                    let gx = bx + lx as i32;
                    for ly in 0..8usize {
                        let ty = TY[ly];
                        let p0 = lerp_f32(ty, r00, r01);
                        let p1 = lerp_f32(ty, r10, r11);
                        let gy = by + ly as i32;
                        for lz in 0..4usize {
                            let v = if lx == 0 && ly == 0 && lz == 0 {
                                c[0]
                            } else {
                                lerp_f32(TZ[lz], p0, p1)
                            };
                            let bval = beard.map_or(0.0, |b| b.sample(gx, gy, bz + lz as i32));
                            out[(lx << 5) | (lz << 3) | ly] = squeeze_f32(v + bval);
                        }
                    }
                }
            }
            FastTop::Generic => {
                for lx in 0..4usize {
                    let gx = bx + lx as i32;
                    for lz in 0..4usize {
                        let gz = bz + lz as i32;
                        for ly in 0..8usize {
                            out[(lx << 5) | (lz << 3) | ly] =
                                self.final_density(gx, by + ly as i32, gz);
                        }
                    }
                }
            }
        }
    }
    #[inline(always)]
    pub(super) fn chunk_surface_level(&mut self, x: i32, z: i32) -> f32 {
        self.eval(self.graph.router_ids.chunk_surface_level, [x, 0, z])
    }
    #[inline(always)]
    pub(super) fn climate_sample(&mut self, x: i32, y: i32, z: i32) -> [f32; 6] {
        let r = self.graph.router_ids;
        let p = [x, y, z];
        [
            self.eval(r.temperature, p),
            self.eval(r.vegetation, p),
            self.eval(r.continents, p),
            self.eval(r.erosion, p),
            self.eval(r.depth, p),
            self.eval(r.ridges, p),
        ]
    }
    #[inline(always)]
    fn aq_ids(&self) -> AssetResult<AquiferNodeIds> {
        self.graph
            .aquifer_ids
            .ok_or_else(|| invalid("unknown aquifer function"))
    }
    #[inline(always)]
    pub(super) fn aquifer_barrier(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.barrier;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(super) fn aquifer_exclusion(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.exclusion;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(super) fn aquifer_floodedness(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.fluid_level_floodedness;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(super) fn aquifer_spread(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.fluid_level_spread;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(super) fn aquifer_lava(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.lava;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(super) fn aquifer_surface_level(&mut self, x: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.surface_level;
        Ok(self.eval(id, [x, 0, z]))
    }
    pub fn named(&mut self, name: &str, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = *self
            .graph
            .names
            .get(name)
            .ok_or_else(|| invalid(format!("unknown compiled density {name}")))?;
        Ok(self.eval(id, [x, y, z]))
    }
    pub fn router(&mut self, name: &str, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = *self
            .graph
            .router
            .get(name)
            .ok_or_else(|| invalid(format!("unknown router function {name}")))?;
        Ok(self.eval(id, [x, y, z]))
    }
    pub fn aquifer(&mut self, name: &str, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = *self
            .graph
            .aquifers
            .get(name)
            .ok_or_else(|| invalid(format!("unknown aquifer function {name}")))?;
        Ok(self.eval(id, [x, y, z]))
    }
    fn axis_key(&self, id: DensityNodeId, mut p: [i32; 3]) -> [i32; 3] {
        let mask = self.graph.nodes[id].axes;
        for (i, v) in p.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                *v = 0;
            }
        }
        p
    }
    #[inline(always)]
    fn vertex(&mut self, id: DensityNodeId, p: [i32; 3]) -> f32 {
        let pos = self.axis_key(id, p);
        if let Some(v) = self.corners.get(id, pos) {
            return v;
        }
        let result = self.eval(id, p);
        self.corners.insert(id, pos, result);
        result
    }
    fn eval(&mut self, id: DensityNodeId, p: [i32; 3]) -> f32 {
        let op = &self.graph.nodes[id].op;
        match op {
            CompiledDensityOp::Constant(v) => *v,
            CompiledDensityOp::Beardifier => {
                self.beardifier.map_or(0.0, |b| b.sample(p[0], p[1], p[2]))
            }
            CompiledDensityOp::Unary(op, a) => {
                let v = self.eval(*a, p);
                match op {
                    DensityUnary::Abs => v.abs(),
                    DensityUnary::Cube => v * v * v,
                    DensityUnary::HalfNegative => {
                        if v < 0.0 {
                            v * 0.5
                        } else {
                            v
                        }
                    }
                    DensityUnary::Log => f64::from(v).ln() as f32,
                    DensityUnary::Negate => -v,
                    DensityUnary::QuarterNegative => {
                        if v < 0.0 {
                            v * 0.25
                        } else {
                            v
                        }
                    }
                    DensityUnary::Reciprocal => 1.0 / v,
                    DensityUnary::Sign => {
                        if v.is_nan() || v == 0.0 {
                            v
                        } else {
                            v.signum()
                        }
                    }
                    DensityUnary::Sqrt => v.sqrt(),
                    DensityUnary::Square => v * v,
                    DensityUnary::Squeeze => {
                        let q = density_clamp(v, -1.0, 1.0);
                        q / 2.0 - q * q * q / 24.0
                    }
                }
            }
            CompiledDensityOp::Binary(op, a, b) => {
                let a = self.eval(*a, p);
                let b = self.eval(*b, p);
                match op {
                    DensityBinary::Add => a + b,
                    DensityBinary::Sub => a - b,
                    DensityBinary::Mul => a * b,
                    DensityBinary::Div => a / b,
                    DensityBinary::Min => density_min(a, b),
                    DensityBinary::Max => density_max(a, b),
                    DensityBinary::Pow => f64::from(a).powf(f64::from(b)) as f32,
                }
            }
            CompiledDensityOp::Round(mode, a, b) => {
                let v = self.eval(*a, p);
                let m = self.eval(*b, p);
                if m == 0.0 {
                    v
                } else {
                    density_round(v / m, *mode) * m
                }
            }
            CompiledDensityOp::Cache(input) => {
                let pos = self.axis_key(id, p);
                let last = self.last_cache[id];
                if last.valid && last.pos == pos {
                    return last.val;
                }
                if let Some(v) = self.cache.get(id, pos) {
                    self.last_cache[id] = LastNodeEntry {
                        pos,
                        val: v,
                        valid: true,
                    };
                    return v;
                }
                let v = self.eval(*input, p);
                self.cache.insert(id, pos, v);
                self.last_cache[id] = LastNodeEntry {
                    pos,
                    val: v,
                    valid: true,
                };
                v
            }
            CompiledDensityOp::Clamp { input, min, max } => {
                density_clamp(self.eval(*input, p), *min, *max)
            }
            CompiledDensityOp::Range {
                input,
                min,
                max,
                inside,
                outside,
            } => {
                let q = self.eval(*input, p);
                let chosen = if q >= *min && q < *max {
                    *inside
                } else {
                    *outside
                };
                self.eval(chosen, p)
            }
            CompiledDensityOp::Intervals {
                input,
                thresholds,
                choices,
            } => {
                let q = self.eval(*input, p);
                let i = thresholds
                    .iter()
                    .position(|&t| q < t)
                    .unwrap_or(thresholds.len());
                self.eval(choices[i], p)
            }
            CompiledDensityOp::Lerp {
                alpha,
                first,
                second,
            } => {
                let t = self.eval(*alpha, p);
                if t == 0.0 {
                    return self.eval(*first, p);
                }
                if t == 1.0 {
                    return self.eval(*second, p);
                }
                lerp_f32(t, self.eval(*first, p), self.eval(*second, p))
            }
            CompiledDensityOp::Spline { coordinate, knots } => {
                let x = self.eval(*coordinate, p);
                let i = knots.partition_point(|k| k.location <= x);
                if i == 0 || i == knots.len() {
                    let k = &knots[if i == 0 { 0 } else { i - 1 }];
                    let v = self.eval(k.value, p);
                    if k.derivative == 0.0 {
                        v
                    } else {
                        v + k.derivative * (x - k.location)
                    }
                } else {
                    let a = &knots[i - 1];
                    let b = &knots[i];
                    let width = b.location - a.location;
                    let t = (x - a.location) / width;
                    let va = self.eval(a.value, p);
                    let vb = self.eval(b.value, p);
                    let correction_a = a.derivative * width - (vb - va);
                    let correction_b = -b.derivative * width + (vb - va);
                    lerp_f32(t, va, vb) + t * (1.0 - t) * lerp_f32(t, correction_a, correction_b)
                }
            }
            CompiledDensityOp::Gradient {
                axis,
                from,
                to,
                start,
                slope,
                tiling,
            } => {
                let raw = p[*axis];
                let range = to.wrapping_sub(*from);
                let offset = match tiling {
                    DensityTiling::Clamp => raw
                        .clamp((*from).min(*to), (*from).max(*to))
                        .wrapping_sub(*from),
                    DensityTiling::Repeat => density_floor_mod(raw.wrapping_sub(*from), range),
                    DensityTiling::MirroredRepeat => {
                        let x = raw.wrapping_sub(*from);
                        let r = density_floor_mod(x, range);
                        let cycle = x.wrapping_sub(r).wrapping_div(range);
                        if cycle & 1 == 0 {
                            r
                        } else {
                            range.wrapping_sub(r)
                        }
                    }
                };
                *start + offset as f32 * *slope
            }
            CompiledDensityOp::Slice {
                input,
                axis,
                coordinate,
            } => {
                let mut q = p;
                q[*axis] = *coordinate;
                self.eval(*input, q)
            }
            CompiledDensityOp::FindTop {
                density,
                upper,
                lower,
                cell,
            } => {
                let upper = self.eval(*upper, p);
                let mut y = ((upper / (*cell as f32)).floor() as i32).wrapping_mul(*cell);
                if y <= *lower {
                    return *lower as f32;
                }
                while y >= *lower {
                    if self.eval(*density, [p[0], y, p[2]]) > 0.0 {
                        return y as f32;
                    }
                    if let Some(next) = y.checked_sub(*cell) {
                        y = next;
                    } else {
                        break;
                    }
                }
                *lower as f32
            }
            CompiledDensityOp::Interpolate { input, cell } => {
                let rx = fast_rem_euclid(p[0], cell[0]);
                let ry = fast_rem_euclid(p[1], cell[1]);
                let rz = fast_rem_euclid(p[2], cell[2]);
                let base = [
                    p[0].wrapping_sub(rx),
                    p[1].wrapping_sub(ry),
                    p[2].wrapping_sub(rz),
                ];
                let last = self.last_cell[id];
                let c = if last.valid && last.base == base {
                    last.corners
                } else if rx == 0 && ry == 0 && rz == 0 {
                    return self.vertex(*input, p);
                } else {
                    let cx = cell[0];
                    let cy = cell[1];
                    let cz = cell[2];
                    let bx = base[0];
                    let by = base[1];
                    let bz = base[2];
                    let corners = [
                        self.vertex(*input, [bx, by, bz]),
                        self.vertex(*input, [bx.wrapping_add(cx), by, bz]),
                        self.vertex(*input, [bx, by.wrapping_add(cy), bz]),
                        self.vertex(*input, [bx.wrapping_add(cx), by.wrapping_add(cy), bz]),
                        self.vertex(*input, [bx, by, bz.wrapping_add(cz)]),
                        self.vertex(*input, [bx.wrapping_add(cx), by, bz.wrapping_add(cz)]),
                        self.vertex(*input, [bx, by.wrapping_add(cy), bz.wrapping_add(cz)]),
                        self.vertex(
                            *input,
                            [
                                bx.wrapping_add(cx),
                                by.wrapping_add(cy),
                                bz.wrapping_add(cz),
                            ],
                        ),
                    ];
                    self.last_cell[id] = LastCellEntry {
                        base,
                        corners,
                        valid: true,
                    };
                    corners
                };
                if rx == 0 && ry == 0 && rz == 0 {
                    return c[0];
                }
                let tx = rx as f32 / cell[0] as f32;
                let ty = ry as f32 / cell[1] as f32;
                let tz = rz as f32 / cell[2] as f32;
                let r00 = lerp_f32(tx, c[0], c[1]);
                let r01 = lerp_f32(tx, c[2], c[3]);
                let p0 = lerp_f32(ty, r00, r01);
                let r10 = lerp_f32(tx, c[4], c[5]);
                let r11 = lerp_f32(tx, c[6], c[7]);
                let p1 = lerp_f32(ty, r10, r11);
                lerp_f32(tz, p0, p1)
            }
            CompiledDensityOp::Noise {
                noise,
                xz,
                y,
                shift,
            } => {
                let mut q = [
                    f64::from(p[0]) * *xz,
                    f64::from(p[1]) * *y,
                    f64::from(p[2]) * *xz,
                ];
                for i in 0..3 {
                    if let Some(s) = shift[i] {
                        q[i] += f64::from(self.eval(s, p));
                    }
                }
                self.graph.noises[*noise].sample(q[0], q[1], q[2])
            }
            CompiledDensityOp::Shift { noise, mode } => {
                let x = f64::from(p[0]) * 0.25;
                let y = f64::from(p[1]) * 0.25;
                let z = f64::from(p[2]) * 0.25;
                let q = match mode {
                    DensityShift::All => [x, y, z],
                    DensityShift::A => [x, 0.0, z],
                    DensityShift::B => [z, x, 0.0],
                };
                self.graph.noises[*noise].sample(q[0], q[1], q[2]) * 4.0
            }
            CompiledDensityOp::Blended(n) => self.graph.blended[*n].sample(p[0], p[1], p[2]),
            CompiledDensityOp::EndIslands => self.graph.end.sample(p[0], p[2]),
            CompiledDensityOp::Distance { point, metric } => {
                let [x, y, z] = std::array::from_fn(|i| point[i].wrapping_sub(p[i]) as f32);
                match metric {
                    DensityDistance::Euclidean => (x * x + y * y + z * z).sqrt(),
                    DensityDistance::Squared => x * x + y * y + z * z,
                    DensityDistance::Manhattan => x.abs() + y.abs() + z.abs(),
                    DensityDistance::Chebyshev => x.abs().max(y.abs()).max(z.abs()),
                }
            }
        }
    }
}
