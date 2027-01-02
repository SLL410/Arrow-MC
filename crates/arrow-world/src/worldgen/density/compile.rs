use super::eval::{Col49Entry, LastCellEntry};
use super::*;

pub(in crate::worldgen) struct DensityCompiler<'a> {
    assets: &'a WorldgenAssets,
    random: DimensionRandomFactory,
    seed: i64,
    legacy: bool,
    graph: CompiledDensityGraph,
    visiting: BTreeSet<String>,
    noise_names: BTreeMap<String, usize>,
}
pub(in crate::worldgen) fn density_float(value: f64) -> AssetResult<f32> {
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
                final_fast_top: FinalDensityFastTop::Generic,
                noises: Vec::new(),
                blended: Vec::new(),
                end: EndIslandNoise::new(seed),
                noise_col49_slot: Vec::new(),
                noise_col49_count: 0,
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
        let root_id = c.graph.router_ids.final_density;
        c.graph.final_fast_top = Self::detect_final_fast_top(&c.graph.nodes, root_id);
        let mut slots = vec![u16::MAX; c.graph.nodes.len()];
        let mut count = 0usize;
        for (idx, node) in c.graph.nodes.iter().enumerate() {
            if let CompiledDensityOp::Noise { y, shift, .. } = node.op
                && y != 0.0
                && shift.iter().all(|s| s.is_none())
                && count < (u16::MAX as usize)
            {
                slots[idx] = count as u16;
                count += 1;
            }
        }
        c.graph.noise_col49_slot = slots;
        c.graph.noise_col49_count = count;
        Ok(c.graph)
    }
    fn detect_final_fast_top(
        nodes: &[CompiledDensityNode],
        root_id: DensityNodeId,
    ) -> FinalDensityFastTop {
        let interp484 = |id: DensityNodeId| -> Option<DensityNodeId> {
            match nodes[id].op {
                CompiledDensityOp::Interpolate {
                    input,
                    cell: [4, 8, 4],
                } => Some(input),
                _ => None,
            }
        };
        type NoodleParts = (
            DensityNodeId,
            DensityNodeId,
            DensityNodeId,
            DensityNodeId,
            f32,
            f32,
            f32,
            f32,
        );
        let match_noodle = |noodle_id: DensityNodeId| -> Option<NoodleParts> {
            let CompiledDensityOp::Range {
                input: toggle_interp,
                min,
                max,
                inside,
                outside,
            } = nodes[noodle_id].op
            else {
                return None;
            };
            let noodle_toggle = interp484(toggle_interp)?;
            let CompiledDensityOp::Constant(in_range) = nodes[inside].op else {
                return None;
            };
            let CompiledDensityOp::Binary(DensityBinary::Add, left, right) = nodes[outside].op
            else {
                return None;
            };
            let noodle_thickness = interp484(left)?;
            let CompiledDensityOp::Binary(DensityBinary::Mul, max_node, mul_const) =
                nodes[right].op
            else {
                return None;
            };
            let CompiledDensityOp::Constant(noodle_mul) = nodes[mul_const].op else {
                return None;
            };
            let CompiledDensityOp::Binary(DensityBinary::Max, abs_a, abs_b) = nodes[max_node].op
            else {
                return None;
            };
            let CompiledDensityOp::Unary(DensityUnary::Abs, interp_a) = nodes[abs_a].op else {
                return None;
            };
            let CompiledDensityOp::Unary(DensityUnary::Abs, interp_b) = nodes[abs_b].op else {
                return None;
            };
            let noodle_ridge_a = interp484(interp_a)?;
            let noodle_ridge_b = interp484(interp_b)?;
            Some((
                noodle_toggle,
                noodle_thickness,
                noodle_ridge_a,
                noodle_ridge_b,
                min,
                max,
                in_range,
                noodle_mul,
            ))
        };
        match nodes[root_id].op {
            CompiledDensityOp::Interpolate {
                input,
                cell: [4, 8, 4],
            } => FinalDensityFastTop::Interp(input),
            CompiledDensityOp::Unary(DensityUnary::Squeeze, inner) => match nodes[inner].op {
                CompiledDensityOp::Interpolate {
                    input,
                    cell: [4, 8, 4],
                } => FinalDensityFastTop::SqueezeInterp(input),
                CompiledDensityOp::Binary(DensityBinary::Add, a, b) => {
                    if let (Some(input), CompiledDensityOp::Beardifier) =
                        (interp484(a), &nodes[b].op)
                    {
                        FinalDensityFastTop::SqueezeAddBeardifier(input)
                    } else if let (CompiledDensityOp::Beardifier, Some(input)) =
                        (&nodes[a].op, interp484(b))
                    {
                        FinalDensityFastTop::SqueezeAddBeardifier(input)
                    } else {
                        FinalDensityFastTop::Generic
                    }
                }
                _ => FinalDensityFastTop::Generic,
            },
            CompiledDensityOp::Binary(DensityBinary::Add, left, right) => {
                let min_node = if matches!(nodes[right].op, CompiledDensityOp::Beardifier) {
                    left
                } else if matches!(nodes[left].op, CompiledDensityOp::Beardifier) {
                    right
                } else {
                    return FinalDensityFastTop::Generic;
                };
                if let CompiledDensityOp::Binary(DensityBinary::Min, a, b) = nodes[min_node].op {
                    for (sq_cand, noodle_cand) in [(a, b), (b, a)] {
                        if let CompiledDensityOp::Unary(DensityUnary::Squeeze, sq_in) =
                            nodes[sq_cand].op
                            && let Some(terrain_input) = interp484(sq_in)
                            && let Some((
                                noodle_toggle,
                                noodle_thickness,
                                noodle_ridge_a,
                                noodle_ridge_b,
                                noodle_min,
                                noodle_max,
                                noodle_in_range,
                                noodle_mul,
                            )) = match_noodle(noodle_cand)
                        {
                            return FinalDensityFastTop::OverworldNoodleBeardifier {
                                terrain_input,
                                noodle_toggle,
                                noodle_thickness,
                                noodle_ridge_a,
                                noodle_ridge_b,
                                noodle_min,
                                noodle_max,
                                noodle_in_range,
                                noodle_mul,
                            };
                        }
                    }
                }
                FinalDensityFastTop::Generic
            }
            _ => FinalDensityFastTop::Generic,
        }
    }
    pub fn has_aquifers(&self) -> bool {
        !self.aquifers.is_empty()
    }
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    #[inline(always)]
    pub(in crate::worldgen) fn named_id(&self, name: &str) -> Option<DensityNodeId> {
        self.names.get(name).copied()
    }
    pub(in crate::worldgen) fn analyze_ore_density(
        &self,
        id: DensityNodeId,
    ) -> Option<OreDensityFastGuard> {
        let CompiledDensityOp::Range {
            input: y_node,
            min,
            max,
            inside,
            outside,
        } = &self.nodes[id].op
        else {
            return None;
        };
        if !matches!(self.nodes[*outside].op, CompiledDensityOp::Constant(c) if c <= 0.0) {
            return None;
        }
        let CompiledDensityOp::Gradient {
            axis: 1,
            from,
            to,
            start,
            slope,
            tiling: DensityTiling::Clamp,
        } = self.nodes[*y_node].op
        else {
            return None;
        };
        if (from as f32) != start || slope != 1.0 || from > -64 || to < 320 {
            return None;
        }
        let y_min = min.ceil() as i32;
        let y_max = max.ceil() as i32;
        let strip_cache = |mut id: DensityNodeId| {
            while let CompiledDensityOp::Cache(inner) = self.nodes[id].op {
                id = inner;
            }
            id
        };
        let interp484 = |id: DensityNodeId| -> Option<DensityNodeId> {
            match self.nodes[strip_cache(id)].op {
                CompiledDensityOp::Interpolate {
                    input,
                    cell: [4, 8, 4],
                } => Some(input),
                _ => None,
            }
        };
        let mut toggle_interp = None;
        let mut toggle_sign = 0i8;
        let mut ridge_interps = None;
        if let CompiledDensityOp::Range {
            input: mask_id,
            min: m_min,
            inside: m_in,
            outside: m_out,
            ..
        } = &self.nodes[*inside].op
            && *m_min >= 0.0
            && matches!(self.nodes[*m_out].op, CompiledDensityOp::Constant(c) if c <= 0.0)
            && let CompiledDensityOp::Range {
                input: toggle_id,
                min: t_min,
                max: t_max,
                inside: t_in,
                outside: t_out,
            } = &self.nodes[strip_cache(*mask_id)].op
            && matches!(self.nodes[*t_in].op, CompiledDensityOp::Constant(c) if c <= 0.0)
            && let Some(toggle_src) = interp484(*toggle_id)
        {
            toggle_interp = Some((toggle_src, *t_min, *t_max));
            // Detect ridge bound: `limit - max(abs(interp(a)), abs(interp(b))) >= m_min`.
            if let CompiledDensityOp::Binary(DensityBinary::Sub, lim_id, max_id) =
                self.nodes[strip_cache(*t_out)].op
                && let CompiledDensityOp::Constant(lim) = self.nodes[lim_id].op
                && let CompiledDensityOp::Binary(DensityBinary::Max, abs_a, abs_b) =
                    self.nodes[strip_cache(max_id)].op
                && let (
                    CompiledDensityOp::Unary(DensityUnary::Abs, ia),
                    CompiledDensityOp::Unary(DensityUnary::Abs, ib),
                ) = (
                    &self.nodes[strip_cache(abs_a)].op,
                    &self.nodes[strip_cache(abs_b)].op,
                )
                && let (Some(ra), Some(rb)) = (interp484(*ia), interp484(*ib))
            {
                let bound = lim - *m_min;
                if bound.is_finite() && bound >= 0.0 {
                    ridge_interps = Some((ra, rb, bound));
                }
            }
            // Detect copper (`toggle - c + non_pos >= 0`) vs iron (`(-toggle) - c + non_pos >= 0`).
            if let CompiledDensityOp::Range {
                input: sign_expr,
                min: s_min,
                outside: s_out,
                ..
            } = self.nodes[strip_cache(*m_in)].op
                && s_min >= 0.0
                && matches!(self.nodes[s_out].op, CompiledDensityOp::Constant(c) if c <= 0.0)
                && let CompiledDensityOp::Binary(DensityBinary::Add, lhs, rhs) =
                    self.nodes[strip_cache(sign_expr)].op
            {
                let rhs_non_pos = match self.nodes[strip_cache(rhs)].op {
                    CompiledDensityOp::Binary(DensityBinary::Add, mul_id, off_id) => {
                        match (&self.nodes[strip_cache(mul_id)].op, &self.nodes[off_id].op) {
                            (
                                CompiledDensityOp::Binary(DensityBinary::Mul, cl_id, k_id),
                                CompiledDensityOp::Constant(off),
                            ) => match (&self.nodes[strip_cache(*cl_id)].op, &self.nodes[*k_id].op)
                            {
                                (
                                    CompiledDensityOp::Clamp { max: cmax, .. },
                                    CompiledDensityOp::Constant(k),
                                ) if *k >= 0.0 => *cmax * *k + *off <= 1.0e-6,
                                _ => false,
                            },
                            _ => false,
                        }
                    }
                    _ => false,
                };
                if rhs_non_pos
                    && let CompiledDensityOp::Binary(DensityBinary::Sub, t_ref, sub_c) =
                        self.nodes[strip_cache(lhs)].op
                    && let CompiledDensityOp::Constant(sc) = self.nodes[sub_c].op
                {
                    let tref_clean = strip_cache(t_ref);
                    if tref_clean == strip_cache(*toggle_id) && sc >= *t_max - 1.0e-5 {
                        toggle_sign = 1;
                    } else if let CompiledDensityOp::Unary(DensityUnary::Negate, neg_in) =
                        self.nodes[tref_clean].op
                        && strip_cache(neg_in) == strip_cache(*toggle_id)
                        && sc >= -(*t_min) - 1.0e-5
                    {
                        toggle_sign = -1;
                    }
                }
            }
        }
        Some(OreDensityFastGuard {
            y_min,
            y_max,
            toggle_interp,
            toggle_sign,
            ridge_interps,
        })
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
            blended_cols: vec![Col49Entry::default(); self.blended.len()],
            noise_cols: vec![Col49Entry::default(); self.noise_col49_count],
            col_49_mode: false,
        }
    }
}
