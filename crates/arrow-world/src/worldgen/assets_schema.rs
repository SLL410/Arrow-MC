use super::*;
use crate::block_props::BlockStateTransforms;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub(super) type Object = Map<String, Value>;
pub(super) fn object(v: &Value) -> AssetResult<&Object> {
    v.as_object().ok_or_else(|| invalid("expected JSON object"))
}
pub(super) fn arr(v: &Value) -> AssetResult<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("expected JSON array"))
}
pub(super) fn get<'a>(o: &'a Object, k: &str) -> AssetResult<&'a Value> {
    o.get(k)
        .ok_or_else(|| invalid(format!("missing JSON field {k}")))
}
pub(super) fn strv(v: &Value) -> AssetResult<&str> {
    v.as_str().ok_or_else(|| invalid("expected JSON string"))
}
pub(super) fn string(v: &Value) -> AssetResult<String> {
    Ok(strv(v)?.to_owned())
}
pub(super) fn num(v: &Value) -> AssetResult<f64> {
    v.as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| invalid("expected finite JSON number"))
}
pub(super) fn int(v: &Value) -> AssetResult<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| invalid("expected JSON i32"))
}
pub(super) fn boolean(v: &Value) -> AssetResult<bool> {
    v.as_bool().ok_or_else(|| invalid("expected JSON bool"))
}
pub(super) fn id(v: &Value) -> AssetResult<String> {
    let s = strv(v)?;
    let plain = s.strip_prefix('#').unwrap_or(s);
    let Some((ns, path)) = plain.split_once(':') else {
        return Err(invalid(format!("invalid resource ID {s}")));
    };
    checked(
        !ns.is_empty()
            && !path.is_empty()
            && ns
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
            && path
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-/".contains(&b)),
        "invalid resource ID",
    )?;
    Ok(s.to_owned())
}
pub(super) fn keys(o: &Object, required: &[&str], optional: &[&str]) -> AssetResult<()> {
    for k in required {
        get(o, k)?;
    }
    for k in o.keys() {
        if !required.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            return Err(invalid(format!("unknown field {k}")));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub enum DensityValue {
    Number(f64),
    Integer(i32),
    Resource(String),
    Axis(String),
    Metric(String),
    Tiling(String),
    Expression(Box<DensityExpr>),
    Expressions(Vec<DensityExpr>),
    Numbers(Vec<f64>),
    Spline(Box<DensitySpline>),
}
#[derive(Debug, Clone)]
pub struct DensitySpline {
    pub coordinate: Box<DensityExpr>,
    pub points: Vec<DensityPoint>,
}
#[derive(Debug, Clone)]
pub struct DensityPoint {
    pub location: f64,
    pub derivative: f64,
    pub value: SplineValue,
}
#[derive(Debug, Clone)]
pub enum SplineValue {
    Constant(f64),
    Spline(Box<DensitySpline>),
}
#[derive(Debug, Clone)]
pub enum DensityExpr {
    Constant(f64),
    Reference(String),
    Node {
        kind: String,
        args: BTreeMap<String, DensityValue>,
    },
}
pub(super) const DENSITY_KINDS: [&str; 44] = [
    "abs",
    "add",
    "beardifier",
    "blend_alpha",
    "blend_density",
    "blend_offset",
    "cache",
    "ceil",
    "clamp",
    "constant",
    "cube",
    "distance_to_point",
    "div",
    "end_outer_islands",
    "find_top_surface",
    "floor",
    "gradient",
    "half_negative",
    "interpolated",
    "interval_select",
    "lerp",
    "log",
    "max",
    "min",
    "mul",
    "negate",
    "noise",
    "old_blended_noise",
    "pow",
    "quarter_negative",
    "range_choice",
    "reciprocal",
    "round",
    "shift",
    "shift_a",
    "shift_b",
    "sign",
    "slice",
    "spline",
    "sqrt",
    "square",
    "squeeze",
    "sub",
    "truncate",
];
impl DensitySpline {
    fn parse(v: &Value, depth: usize, observed: &mut BTreeSet<String>) -> AssetResult<Self> {
        checked(depth <= 128, "density spline nesting")?;
        let o = object(v)?;
        keys(o, &["coordinate", "points"], &[])?;
        let coordinate = Box::new(DensityExpr::parse(
            get(o, "coordinate")?,
            depth + 1,
            observed,
        )?);
        let mut points = Vec::new();
        for p in arr(get(o, "points")?)? {
            let p = object(p)?;
            keys(p, &["derivative", "location", "value"], &[])?;
            let location = num(get(p, "location")?)?;
            if points
                .last()
                .is_some_and(|prev: &DensityPoint| prev.location >= location)
            {
                return Err(invalid("spline locations not strictly increasing"));
            }
            let v = get(p, "value")?;
            let value = if v.is_number() {
                SplineValue::Constant(num(v)?)
            } else {
                SplineValue::Spline(Box::new(Self::parse(v, depth + 1, observed)?))
            };
            points.push(DensityPoint {
                location,
                derivative: num(get(p, "derivative")?)?,
                value,
            });
        }
        checked(!points.is_empty(), "empty density spline")?;
        Ok(Self { coordinate, points })
    }
}
impl DensityExpr {
    fn parse(v: &Value, depth: usize, observed: &mut BTreeSet<String>) -> AssetResult<Self> {
        checked(depth <= 128, "density expression nesting")?;
        if v.is_number() {
            return Ok(Self::Constant(num(v)?));
        }
        if v.is_string() {
            return Ok(Self::Reference(id(v)?));
        }
        let o = object(v)?;
        let full = id(get(o, "type")?)?;
        let kind = full
            .strip_prefix("minecraft:")
            .ok_or_else(|| invalid("density node namespace"))?;
        checked(DENSITY_KINDS.contains(&kind), "unknown density node type")?;
        observed.insert(full.clone());
        // 26.3 densityfunction generator/op MapCodecs, including the unused
        // round/constant/pow variants, discovered from pinned javap.
        // No arbitrary node-count cap: bounded bytes and nesting only.
        type DensityFields = (
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            &'static [&'static str],
            bool,
        );
        let (
            expression,
            number,
            integer,
            resource,
            axis,
            metric,
            expr_list,
            num_list,
            optional_expr,
            optional_number,
            spline,
        ): DensityFields = match kind {
            "beardifier" | "blend_alpha" | "blend_offset" | "end_outer_islands" => {
                (&[], &[], &[], &[], &[], &[], &[], &[], &[], &[], false)
            }
            "abs" | "blend_density" | "cache" | "cube" | "half_negative" | "log" | "negate"
            | "quarter_negative" | "reciprocal" | "sign" | "sqrt" | "square" | "squeeze" => (
                &["input"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "add" | "div" | "max" | "min" | "mul" | "sub" => (
                &["left", "right"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "pow" => (
                &["base", "exponent"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "constant" => (
                &[],
                &["value"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "ceil" | "floor" | "round" | "truncate" => (
                &["input"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &["multiple"],
                &[],
                false,
            ),
            "clamp" => (
                &["input"],
                &["min", "max"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "distance_to_point" => (
                &[],
                &[],
                &[],
                &[],
                &[],
                &["metric"],
                &[],
                &["point"],
                &[],
                &[],
                false,
            ),
            "find_top_surface" => (
                &["density", "upper_bound"],
                &[],
                &["cell_height", "lower_bound"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "gradient" => (
                &[],
                &["from_value", "to_value"],
                &["from_coordinate", "to_coordinate"],
                &[],
                &["axis"],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "interpolated" => (
                &["input"],
                &[],
                &["cell_size_xz", "cell_size_y"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "interval_select" => (
                &["input"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &["functions"],
                &["thresholds"],
                &[],
                &[],
                false,
            ),
            "lerp" => (
                &["alpha", "first", "second"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "noise" => (
                &[],
                &["xz_scale", "y_scale"],
                &[],
                &["noise"],
                &[],
                &[],
                &[],
                &[],
                &["shift_x", "shift_y", "shift_z"],
                &[],
                false,
            ),
            "old_blended_noise" => (
                &[],
                &[
                    "smear_scale_multiplier",
                    "xz_factor",
                    "xz_scale",
                    "y_factor",
                    "y_scale",
                ],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "range_choice" => (
                &["input", "when_in_range", "when_out_of_range"],
                &["max_exclusive", "min_inclusive"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "shift" | "shift_a" | "shift_b" => (
                &[],
                &[],
                &[],
                &["noise"],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "slice" => (
                &["input"],
                &[],
                &["coordinate"],
                &[],
                &["axis"],
                &[],
                &[],
                &[],
                &[],
                &[],
                false,
            ),
            "spline" => (&[], &[], &[], &[], &[], &[], &[], &[], &[], &[], true),
            _ => return Err(invalid("unimplemented density node schema")),
        };
        let mut required = vec!["type"];
        for a in [
            expression, number, integer, resource, axis, metric, expr_list, num_list,
        ] {
            required.extend_from_slice(a);
        }
        if spline {
            required.push("spline");
        }
        let mut optional = optional_expr.to_vec();
        optional.extend_from_slice(optional_number);
        if kind == "gradient" {
            optional.push("tiling");
        }
        keys(o, &required, &optional)?;
        let mut args = BTreeMap::new();
        if kind == "gradient"
            && let Some(v) = o.get("tiling")
        {
            let s = string(v)?;
            checked(
                matches!(s.as_str(), "clamp_to_edge" | "repeat" | "mirrored_repeat"),
                "density tiling",
            )?;
            args.insert("tiling".into(), DensityValue::Tiling(s));
        }
        for k in expression.iter().chain(optional_expr) {
            if let Some(v) = o.get(*k) {
                args.insert(
                    (*k).into(),
                    DensityValue::Expression(Box::new(Self::parse(v, depth + 1, observed)?)),
                );
            }
        }
        for k in number.iter().chain(optional_number) {
            if let Some(v) = o.get(*k) {
                args.insert((*k).into(), DensityValue::Number(num(v)?));
            }
        }
        for &k in integer {
            args.insert(k.into(), DensityValue::Integer(int(get(o, k)?)?));
        }
        for &k in resource {
            args.insert(k.into(), DensityValue::Resource(id(get(o, k)?)?));
        }
        for &k in axis {
            let s = string(get(o, k)?)?;
            checked(matches!(s.as_str(), "x" | "y" | "z"), "density axis")?;
            args.insert(k.into(), DensityValue::Axis(s));
        }
        for &k in metric {
            let s = string(get(o, k)?)?;
            checked(
                matches!(
                    s.as_str(),
                    "euclidean" | "euclidean_squared" | "manhattan" | "chebyshev"
                ),
                "density distance metric",
            )?;
            args.insert(k.into(), DensityValue::Metric(s));
        }
        for &k in expr_list {
            let a = arr(get(o, k)?)?
                .iter()
                .map(|v| Self::parse(v, depth + 1, observed))
                .collect::<AssetResult<Vec<_>>>()?;
            args.insert(k.into(), DensityValue::Expressions(a));
        }
        for &k in num_list {
            let a = arr(get(o, k)?)?
                .iter()
                .map(num)
                .collect::<AssetResult<Vec<_>>>()?;
            args.insert(k.into(), DensityValue::Numbers(a));
        }
        if spline {
            args.insert(
                "spline".into(),
                DensityValue::Spline(Box::new(DensitySpline::parse(
                    get(o, "spline")?,
                    depth + 1,
                    observed,
                )?)),
            );
        }
        if kind == "distance_to_point" {
            checked(
                matches!(args.get("point"),Some(DensityValue::Numbers(v)) if v.len()==3),
                "density distance point length",
            )?;
        }
        if kind == "interval_select"
            && let (Some(DensityValue::Numbers(t)), Some(DensityValue::Expressions(f))) =
                (args.get("thresholds"), args.get("functions"))
        {
            checked(
                t.windows(2).all(|w| w[0] < w[1]) && f.len() == t.len() + 1,
                "density interval count/order",
            )?;
        }
        Ok(Self::Node { kind: full, args })
    }
    fn verify_refs(
        &self,
        densities: &BTreeSet<String>,
        noises: &BTreeSet<String>,
    ) -> AssetResult<()> {
        match self {
            Self::Constant(_) => Ok(()),
            Self::Reference(id) => {
                if densities.contains(id) {
                    Ok(())
                } else {
                    Err(invalid(format!("missing density reference {id}")))
                }
            }
            Self::Node { args, .. } => {
                for (k, v) in args {
                    match v {
                        DensityValue::Expression(v) => v.verify_refs(densities, noises)?,
                        DensityValue::Expressions(v) => {
                            for x in v {
                                x.verify_refs(densities, noises)?;
                            }
                        }
                        DensityValue::Spline(v) => v.verify_refs(densities, noises)?,
                        DensityValue::Resource(id) if k == "noise" && !noises.contains(id) => {
                            return Err(invalid(format!("missing noise reference {id}")));
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
        }
    }
}
impl DensitySpline {
    fn verify_refs(&self, d: &BTreeSet<String>, n: &BTreeSet<String>) -> AssetResult<()> {
        self.coordinate.verify_refs(d, n)?;
        for point in &self.points {
            if let SplineValue::Spline(v) = &point.value {
                v.verify_refs(d, n)?;
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub struct NoiseParameters {
    pub base_octave: i32,
    pub base_amplitude: f64,
    pub octave_count: Option<i32>,
    pub amplitude_modifiers: Option<Vec<f64>>,
}
impl NoiseParameters {
    fn parse(v: &Value) -> AssetResult<Self> {
        let o = object(v)?;
        keys(
            o,
            &["base_octave", "base_amplitude"],
            &["octave_count", "amplitude_modifiers"],
        )?;
        let octave_count = o.get("octave_count").map(int).transpose()?;
        if let Some(n) = octave_count {
            checked(n > 0, "noise octave count")?;
        }
        let amplitude_modifiers = o
            .get("amplitude_modifiers")
            .map(|v| arr(v)?.iter().map(num).collect::<AssetResult<Vec<_>>>())
            .transpose()?;
        Ok(Self {
            base_octave: int(get(o, "base_octave")?)?,
            base_amplitude: num(get(o, "base_amplitude")?)?,
            octave_count,
            amplitude_modifiers,
        })
    }
}
#[derive(Debug, Clone)]
pub struct NoiseSettings {
    pub default_block: u32,
    pub default_fluid: u32,
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
    pub router: BTreeMap<String, DensityExpr>,
    pub aquifers: Option<BTreeMap<String, DensityExpr>>,
    pub debug_functions: Vec<(String, DensityExpr)>,
    pub disable_mob_generation: bool,
    pub legacy_random_source: bool,
    pub material_rule: Value,
    pub spawn_target: Vec<Value>,
}
pub(super) fn json_default_state(v: &Value, states: &BlockStateTransforms) -> AssetResult<u32> {
    let name = id(v)?;
    let raw = arrow_protocol::generated::blocks::default_state_id(&name)
        .ok_or_else(|| invalid(format!("unknown block {name}")))?;
    let raw = u32::try_from(raw).map_err(|_| invalid("bad default state id"))?;
    checked(
        states.describe(raw).is_some_and(|s| s.name == name),
        "default state report mismatch",
    )?;
    Ok(raw)
}
pub(super) fn density_map(
    v: &Value,
    observed: &mut BTreeSet<String>,
) -> AssetResult<BTreeMap<String, DensityExpr>> {
    object(v)?
        .iter()
        .map(|(k, v)| Ok((k.clone(), DensityExpr::parse(v, 0, observed)?)))
        .collect()
}
impl NoiseSettings {
    fn parse(
        v: &Value,
        states: &BlockStateTransforms,
        observed: &mut BTreeSet<String>,
    ) -> AssetResult<Self> {
        let o = object(v)?;
        keys(
            o,
            &[
                "debug_functions",
                "default_block",
                "default_fluid",
                "disable_mob_generation",
                "legacy_random_source",
                "material_rule",
                "noise",
                "noise_router",
                "sea_level",
                "spawn_target",
            ],
            &["aquifers"],
        )?;
        let shape = object(get(o, "noise")?)?;
        keys(shape, &["min_y", "height"], &[])?;
        let height = int(get(shape, "height")?)?;
        let min_y = int(get(shape, "min_y")?)?;
        checked(
            height > 0 && height % 16 == 0 && min_y % 16 == 0,
            "noise vertical shape",
        )?;
        let router = density_map(get(o, "noise_router")?, observed)?;
        let aquifers = o
            .get("aquifers")
            .map(|v| density_map(v, observed))
            .transpose()?;
        let debug_functions = arr(get(o, "debug_functions")?)?
            .iter()
            .map(|v| {
                let x = object(v)?;
                keys(x, &["label", "function"], &[])?;
                Ok((
                    string(get(x, "label")?)?,
                    DensityExpr::parse(get(x, "function")?, 0, observed)?,
                ))
            })
            .collect::<AssetResult<Vec<_>>>()?;
        Ok(Self {
            default_block: json_default_state(get(o, "default_block")?, states)?,
            default_fluid: json_default_state(get(o, "default_fluid")?, states)?,
            min_y,
            height,
            sea_level: int(get(o, "sea_level")?)?,
            router,
            aquifers,
            debug_functions,
            disable_mob_generation: boolean(get(o, "disable_mob_generation")?)?,
            legacy_random_source: boolean(get(o, "legacy_random_source")?)?,
            material_rule: get(o, "material_rule")?.clone(),
            spawn_target: arr(get(o, "spawn_target")?)?.to_vec(),
        })
    }
}

#[derive(Debug, Clone)]
pub enum HolderSet {
    Tag(String),
    Ids(Vec<String>),
}
pub(super) fn holder_set(v: &Value) -> AssetResult<HolderSet> {
    if let Some(s) = v.as_str() {
        let k = id(v)?;
        if s.starts_with('#') {
            Ok(HolderSet::Tag(k))
        } else {
            Ok(HolderSet::Ids(vec![k]))
        }
    } else {
        Ok(HolderSet::Ids(
            arr(v)?.iter().map(id).collect::<AssetResult<_>>()?,
        ))
    }
}
#[derive(Debug, Clone)]
pub struct BiomeDefinition {
    pub temperature: f64,
    pub downfall: f64,
    pub has_precipitation: bool,
    pub attributes: Value,
    pub effects: Value,
    pub carvers: HolderSet,
    pub features: Vec<HolderSet>,
    pub temperature_modifier: Option<String>,
}
impl BiomeDefinition {
    fn parse(v: &Value) -> AssetResult<Self> {
        let o = object(v)?;
        keys(
            o,
            &[
                "temperature",
                "downfall",
                "has_precipitation",
                "attributes",
                "effects",
                "carvers",
                "features",
            ],
            &["temperature_modifier"],
        )?;
        object(get(o, "attributes")?)?;
        object(get(o, "effects")?)?;
        Ok(Self {
            temperature: num(get(o, "temperature")?)?,
            downfall: num(get(o, "downfall")?)?,
            has_precipitation: boolean(get(o, "has_precipitation")?)?,
            attributes: get(o, "attributes")?.clone(),
            effects: get(o, "effects")?.clone(),
            carvers: holder_set(get(o, "carvers")?)?,
            features: arr(get(o, "features")?)?
                .iter()
                .map(holder_set)
                .collect::<AssetResult<_>>()?,
            temperature_modifier: o.get("temperature_modifier").map(string).transpose()?,
        })
    }
}
#[derive(Debug, Clone)]
pub struct StructureDefinition {
    pub kind: String,
    pub biomes: HolderSet,
    pub step: String,
    pub spawn_overrides: Value,
    pub parameters: BTreeMap<String, Value>,
}
impl StructureDefinition {
    fn parse(v: &Value, kinds: &BTreeSet<String>) -> AssetResult<Self> {
        let o = object(v)?;
        let kind = id(get(o, "type")?)?;
        checked(kinds.contains(&kind), "unknown structure kind")?;
        let biomes = holder_set(get(o, "biomes")?)?;
        let step = string(get(o, "step")?)?;
        object(get(o, "spawn_overrides")?)?;
        let parameters = o
            .iter()
            .filter(|(k, _)| !["type", "biomes", "step", "spawn_overrides"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if kind == "minecraft:jigsaw" {
            id(get(o, "start_pool")?)?;
            int(get(o, "size")?)?;
            get(o, "start_height")?;
        }
        Ok(Self {
            kind,
            biomes,
            step,
            spawn_overrides: get(o, "spawn_overrides")?.clone(),
            parameters,
        })
    }
}
#[derive(Debug, Clone)]
pub enum StructurePlacement {
    RandomSpread {
        spacing: i32,
        separation: i32,
        salt: i32,
        extras: BTreeMap<String, Value>,
    },
    ConcentricRings {
        distance: i32,
        spread: i32,
        count: i32,
        salt: i32,
        preferred_biomes: HolderSet,
    },
}
#[derive(Debug, Clone)]
pub struct StructureSet {
    pub structures: Vec<(String, i32)>,
    pub placement: StructurePlacement,
}
impl StructureSet {
    fn parse(v: &Value) -> AssetResult<Self> {
        let o = object(v)?;
        keys(o, &["structures", "placement"], &[])?;
        let structures = arr(get(o, "structures")?)?
            .iter()
            .map(|v| {
                let x = object(v)?;
                keys(x, &["structure", "weight"], &[])?;
                let weight = int(get(x, "weight")?)?;
                checked(weight > 0, "structure weight")?;
                Ok((id(get(x, "structure")?)?, weight))
            })
            .collect::<AssetResult<Vec<_>>>()?;
        checked(!structures.is_empty(), "empty structure set")?;
        let p = object(get(o, "placement")?)?;
        let salt = int(get(p, "salt")?)?;
        let placement = match strv(get(p, "type")?)? {
            "minecraft:random_spread" => {
                keys(
                    p,
                    &["type", "spacing", "separation", "salt"],
                    &[
                        "frequency",
                        "frequency_reduction_method",
                        "spread_type",
                        "locate_offset",
                        "exclusion_zone",
                    ],
                )?;
                let spacing = int(get(p, "spacing")?)?;
                let separation = int(get(p, "separation")?)?;
                checked(
                    spacing > separation && separation >= 0,
                    "bad spacing/separation",
                )?;
                if let Some(f) = p.get("frequency") {
                    checked((0.0..=1.0).contains(&num(f)?), "bad placement frequency")?;
                }
                let extras = p
                    .iter()
                    .filter(|(k, _)| {
                        !["type", "spacing", "separation", "salt"].contains(&k.as_str())
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                StructurePlacement::RandomSpread {
                    spacing,
                    separation,
                    salt,
                    extras,
                }
            }
            "minecraft:concentric_rings" => {
                keys(
                    p,
                    &[
                        "type",
                        "distance",
                        "spread",
                        "count",
                        "salt",
                        "preferred_biomes",
                    ],
                    &[],
                )?;
                let distance = int(get(p, "distance")?)?;
                let spread = int(get(p, "spread")?)?;
                let count = int(get(p, "count")?)?;
                checked(
                    distance > 0 && spread > 0 && count > 0,
                    "bad concentric placement",
                )?;
                StructurePlacement::ConcentricRings {
                    distance,
                    spread,
                    count,
                    salt,
                    preferred_biomes: holder_set(get(p, "preferred_biomes")?)?,
                }
            }
            other => return Err(invalid(format!("unknown structure placement {other}"))),
        };
        Ok(Self {
            structures,
            placement,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolProjection {
    Rigid,
    TerrainMatching,
}
pub(super) fn projection(v: &Value) -> AssetResult<PoolProjection> {
    match strv(v)? {
        "rigid" => Ok(PoolProjection::Rigid),
        "terrain_matching" => Ok(PoolProjection::TerrainMatching),
        _ => Err(invalid("unknown pool projection")),
    }
}
#[derive(Debug, Clone)]
pub enum PoolElement {
    Empty,
    Single {
        legacy: bool,
        location: String,
        processors: ProcessorBinding,
        projection: PoolProjection,
    },
    Feature {
        feature: String,
        projection: PoolProjection,
    },
    List {
        elements: Vec<PoolElement>,
        projection: PoolProjection,
    },
}
#[derive(Debug, Clone)]
pub enum ProcessorBinding {
    Reference(String),
    Inline(ProcessorList),
}
#[derive(Debug, Clone)]
pub struct ProcessorNode {
    pub kind: String,
    pub parameters: BTreeMap<String, Value>,
}
#[derive(Debug, Clone)]
pub struct ProcessorList {
    pub processors: Vec<ProcessorNode>,
}
impl ProcessorList {
    fn parse(v: &Value, kinds: &BTreeSet<String>) -> AssetResult<Self> {
        let o = object(v)?;
        keys(o, &["processors"], &[])?;
        let processors = arr(get(o, "processors")?)?
            .iter()
            .map(|v| {
                let p = object(v)?;
                let kind = id(get(p, "processor_type")?)?;
                checked(kinds.contains(&kind), "unknown structure processor")?;
                Ok(ProcessorNode {
                    kind,
                    parameters: p
                        .iter()
                        .filter(|(k, _)| k.as_str() != "processor_type")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                })
            })
            .collect::<AssetResult<_>>()?;
        Ok(Self { processors })
    }
}
impl PoolElement {
    fn parse(v: &Value, kinds: &BTreeSet<String>, depth: usize) -> AssetResult<Self> {
        checked(depth <= 128, "pool nesting")?;
        let o = object(v)?;
        Ok(match strv(get(o, "element_type")?)? {
            "minecraft:empty_pool_element" => {
                keys(o, &["element_type"], &[])?;
                Self::Empty
            }
            k @ ("minecraft:single_pool_element" | "minecraft:legacy_single_pool_element") => {
                keys(
                    o,
                    &["element_type", "location", "processors", "projection"],
                    &[],
                )?;
                let p = get(o, "processors")?;
                Self::Single {
                    legacy: k == "minecraft:legacy_single_pool_element",
                    location: id(get(o, "location")?)?,
                    processors: if p.is_string() {
                        ProcessorBinding::Reference(id(p)?)
                    } else {
                        ProcessorBinding::Inline(ProcessorList::parse(p, kinds)?)
                    },
                    projection: projection(get(o, "projection")?)?,
                }
            }
            "minecraft:feature_pool_element" => {
                keys(o, &["element_type", "feature", "projection"], &[])?;
                Self::Feature {
                    feature: id(get(o, "feature")?)?,
                    projection: projection(get(o, "projection")?)?,
                }
            }
            "minecraft:list_pool_element" => {
                keys(o, &["element_type", "elements", "projection"], &[])?;
                Self::List {
                    elements: arr(get(o, "elements")?)?
                        .iter()
                        .map(|v| Self::parse(v, kinds, depth + 1))
                        .collect::<AssetResult<_>>()?,
                    projection: projection(get(o, "projection")?)?,
                }
            }
            k => return Err(invalid(format!("unknown pool element {k}"))),
        })
    }
}
#[derive(Debug, Clone)]
pub struct TemplatePool {
    pub fallback: String,
    pub elements: Vec<(i32, PoolElement)>,
}
impl TemplatePool {
    fn parse(v: &Value, kinds: &BTreeSet<String>) -> AssetResult<Self> {
        let o = object(v)?;
        keys(o, &["fallback", "elements"], &[])?;
        let elements = arr(get(o, "elements")?)?
            .iter()
            .map(|v| {
                let x = object(v)?;
                keys(x, &["element", "weight"], &[])?;
                let n = int(get(x, "weight")?)?;
                checked(n > 0, "pool weight")?;
                Ok((n, PoolElement::parse(get(x, "element")?, kinds, 0)?))
            })
            .collect::<AssetResult<_>>()?;
        Ok(Self {
            fallback: id(get(o, "fallback")?)?,
            elements,
        })
    }
}
#[derive(Debug, Clone)]
pub struct CarverDefinition {
    pub kind: String,
    pub probability: f64,
    pub parameters: BTreeMap<String, Value>,
}
impl CarverDefinition {
    fn parse(v: &Value) -> AssetResult<Self> {
        let o = object(v)?;
        let kind = id(get(o, "type")?)?;
        checked(
            matches!(kind.as_str(), "minecraft:cave" | "minecraft:canyon"),
            "unknown carver kind",
        )?;
        let probability = num(get(o, "probability")?)?;
        checked((0.0..=1.0).contains(&probability), "carver probability")?;
        object(get(o, "y")?)?;
        Ok(Self {
            kind,
            probability,
            parameters: o
                .iter()
                .filter(|(k, _)| !["type", "probability"].contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClimateRange {
    pub min: f64,
    pub max: f64,
}
pub(super) fn climate_range(v: &Value) -> AssetResult<ClimateRange> {
    let (min, max) = if v.is_number() {
        let n = num(v)?;
        (n, n)
    } else {
        let a = arr(v)?;
        checked(a.len() == 2, "climate range arity")?;
        (num(&a[0])?, num(&a[1])?)
    };
    checked(min <= max, "inverted climate range")?;
    Ok(ClimateRange { min, max })
}
#[derive(Debug, Clone)]
pub struct BiomeParameter {
    pub biome: String,
    pub temperature: ClimateRange,
    pub humidity: ClimateRange,
    pub continentalness: ClimateRange,
    pub erosion: ClimateRange,
    pub depth: ClimateRange,
    pub weirdness: ClimateRange,
    pub offset: f64,
}
pub(super) fn biome_parameters(bytes: &[u8]) -> AssetResult<Vec<BiomeParameter>> {
    let v: Value = serde_json::from_slice(bytes)?;
    let o = object(&v)?;
    keys(o, &["biomes"], &[])?;
    arr(get(o, "biomes")?)?
        .iter()
        .map(|v| {
            let x = object(v)?;
            keys(x, &["biome", "parameters"], &[])?;
            let p = object(get(x, "parameters")?)?;
            keys(
                p,
                &[
                    "temperature",
                    "humidity",
                    "continentalness",
                    "erosion",
                    "depth",
                    "weirdness",
                    "offset",
                ],
                &[],
            )?;
            Ok(BiomeParameter {
                biome: id(get(x, "biome")?)?,
                temperature: climate_range(get(p, "temperature")?)?,
                humidity: climate_range(get(p, "humidity")?)?,
                continentalness: climate_range(get(p, "continentalness")?)?,
                erosion: climate_range(get(p, "erosion")?)?,
                depth: climate_range(get(p, "depth")?)?,
                weirdness: climate_range(get(p, "weirdness")?)?,
                offset: num(get(p, "offset")?)?,
            })
        })
        .collect()
}

pub(super) const WORLDGEN_COUNTS: [(&str, usize); 17] = [
    ("placed_feature", 273),
    ("template_pool", 245),
    ("feature", 240),
    ("biome", 67),
    ("noise", 64),
    ("density_function", 55),
    ("structure", 52),
    ("material_rule", 42),
    ("processor_list", 40),
    ("structure_set", 21),
    ("flat_level_generator_preset", 9),
    ("block_state_provider", 8),
    ("material_condition", 8),
    ("noise_settings", 7),
    ("world_preset", 7),
    ("carver", 4),
    ("multi_noise_biome_source_parameter_list", 2),
];
pub(super) fn registry_keys(reg: &Value, key: &str) -> AssetResult<BTreeSet<String>> {
    Ok(object(get(object(get(object(reg)?, key)?)?, "entries")?)?
        .keys()
        .cloned()
        .collect())
}
pub(super) fn validate_types(v: &Value, known: &BTreeSet<String>) -> AssetResult<()> {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                if matches!(
                    k.as_str(),
                    "type" | "processor_type" | "predicate_type" | "element_type"
                ) && let Some(s) = v.as_str()
                    && !known.contains(s)
                {
                    return Err(invalid(format!("unknown JSON type {s}")));
                }
                validate_types(v, known)?;
            }
        }
        Value::Array(a) => {
            for v in a {
                validate_types(v, known)?;
            }
        }
        _ => {}
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetCounts {
    pub structures: usize,
    pub placed_blocks: usize,
    pub multi_palette_templates: usize,
    pub templates_with_entities: usize,
    pub entities: usize,
    pub block_entities: usize,
    pub worldgen_json: usize,
    pub biome_parameters: usize,
    pub block_states: usize,
}
/// Resolves the pinned server archive's actual registry tag lists recursively.
/// Unknown required IDs, missing referenced tags and cycles fail closed.
pub(super) fn resolved_registry_tags(
    archive: &ZipArchive<'_>,
    prefix: &str,
    valid: &BTreeSet<String>,
) -> AssetResult<BTreeMap<String, BTreeSet<String>>> {
    let mut raw = BTreeMap::new();
    for name in archive.entries.keys() {
        if let Some(path) = name
            .strip_prefix(prefix)
            .and_then(|v| v.strip_suffix(".json"))
        {
            let key = format!("minecraft:{path}");
            let v: Value = serde_json::from_slice(&archive.member(name, 4 * MIB)?)?;
            let o = object(&v)?;
            keys(o, &["values"], &["replace"])?;
            if let Some(flag) = o.get("replace") {
                boolean(flag)?;
            }
            let entries = arr(get(o, "values")?)?
                .iter()
                .map(id)
                .collect::<AssetResult<Vec<_>>>()?;
            checked(raw.insert(key, entries).is_none(), "duplicate tag JSON")?;
        }
    }
    fn resolve(
        name: &str,
        raw: &BTreeMap<String, Vec<String>>,
        valid: &BTreeSet<String>,
        out: &mut BTreeMap<String, BTreeSet<String>>,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<BTreeSet<String>> {
        if let Some(found) = out.get(name) {
            return Ok(found.clone());
        }
        checked(visiting.insert(name.to_owned()), "cyclic tag reference")?;
        let list = raw
            .get(name)
            .ok_or_else(|| invalid(format!("missing tag {name}")))?;
        let mut members = BTreeSet::new();
        for entry in list {
            if let Some(tag) = entry.strip_prefix('#') {
                members.extend(resolve(tag, raw, valid, out, visiting)?);
            } else {
                if !valid.contains(entry) {
                    return Err(invalid(format!(
                        "tag {name} contains unknown registry ID {entry}"
                    )));
                }
                members.insert(entry.clone());
            }
        }
        visiting.remove(name);
        out.insert(name.to_owned(), members.clone());
        Ok(members)
    }
    let mut resolved = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    for name in raw.keys() {
        resolve(name, &raw, valid, &mut resolved, &mut visiting)?;
    }
    Ok(resolved)
}
#[derive(Debug)]
pub struct WorldgenAssets {
    pub transforms: Arc<BlockStateTransforms>,
    pub templates: TemplateStore,
    pub block_tags: BTreeMap<String, BTreeSet<String>>,
    pub biome_tags: BTreeMap<String, BTreeSet<String>>,
    /// Lossless parsed JSON, all 17 official registry directories; typed
    /// semantic views for P0 registries below retain selected fields.
    pub registries: BTreeMap<String, BTreeMap<String, Value>>,
    pub densities: BTreeMap<String, DensityExpr>,
    pub density_types_registered: BTreeSet<String>,
    pub density_types_observed: BTreeSet<String>,
    pub noises: BTreeMap<String, NoiseParameters>,
    pub noise_settings: BTreeMap<String, NoiseSettings>,
    pub biomes: BTreeMap<String, BiomeDefinition>,
    pub structures: BTreeMap<String, StructureDefinition>,
    pub structure_sets: BTreeMap<String, StructureSet>,
    pub pools: BTreeMap<String, TemplatePool>,
    pub processors: BTreeMap<String, ProcessorList>,
    pub carvers: BTreeMap<String, CarverDefinition>,
    pub biome_parameters: Vec<BiomeParameter>,
    /// Official vanilla template_pool references whose `.nbt` does not exist in `server.jar`
    /// (currently the single Mojang MC-252042 typo in `ancient_city/walls/no_corners`).
    pub unresolved_pool_templates: BTreeSet<(String, String)>,
    pub counts: AssetCounts,
}
impl WorldgenAssets {
    pub fn load(server_jar: &Path, reports_dir: &Path) -> AssetResult<Self> {
        let outer = read_bounded(server_jar, 128 * MIB)?;
        pinned(&outer, OUTER, "outer server.jar")?;
        let outer = ZipArchive::open(&outer)?;
        let inner = outer.member("META-INF/versions/26.3/server-26.3.jar", 64 * MIB)?;
        pinned(&inner, INNER, "inner server-26.3.jar")?;
        let archive = ZipArchive::open(&inner)?;
        let blocks = read_bounded(&reports_dir.join("blocks.json"), 16 * MIB)?;
        pinned(&blocks, BLOCKS, "blocks.json")?;
        let transforms = Arc::new(BlockStateTransforms::from_report(&blocks)?);
        let report = read_bounded(&reports_dir.join("registries.json"), 4 * MIB)?;
        pinned(&report, REGISTRIES, "registries.json")?;
        let report: Value = serde_json::from_slice(&report)?;
        let density_types_registered =
            registry_keys(&report, "minecraft:worldgen/density_function_type")?;
        checked(
            density_types_registered
                == DENSITY_KINDS
                    .iter()
                    .map(|k| format!("minecraft:{k}"))
                    .collect(),
            "density registered type mismatch",
        )?;
        let structure_kinds = registry_keys(&report, "minecraft:worldgen/structure_type")?;
        let processor_kinds = registry_keys(&report, "minecraft:worldgen/structure_processor")?;
        let mut known_types = BTreeSet::new();
        for v in object(&report)?.values() {
            if let Some(entries) = v.get("entries") {
                known_types.extend(object(entries)?.keys().cloned());
            }
        }
        let mut templates = BTreeMap::new();
        let mut template_planning = BTreeMap::new();
        let mut native_payload_blocks = BTreeSet::new();
        let mut placed_blocks = 0usize;
        let mut multi_palette_templates = 0usize;
        let mut templates_with_entities = 0usize;
        let mut entities = 0usize;
        let mut block_entities = 0usize;
        let mut registries: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        for name in archive.entries.keys() {
            if let Some(s) = name
                .strip_prefix("data/minecraft/dimension_type/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                known_types.insert(format!("minecraft:{s}"));
            }
        }
        for name in archive.entries.keys() {
            if let Some(s) = name
                .strip_prefix("data/minecraft/structure/")
                .and_then(|s| s.strip_suffix(".nbt"))
            {
                let raw = archive.member(name, 4 * MIB)?;
                let template = StructureTemplate::parse(raw, &transforms)
                    .map_err(|e| invalid(format!("{name}: {e}")))?;
                placed_blocks += template.blocks.len();
                multi_palette_templates += usize::from(template.palettes.len() > 1);
                templates_with_entities += usize::from(!template.entities.is_empty());
                entities += template.entities.len();
                block_entities += template
                    .blocks
                    .iter()
                    .filter(|b| b.block_entity.is_some())
                    .count();
                for palette in &template.palettes {
                    for block in template.blocks.iter().filter(|b| b.block_entity.is_some()) {
                        let state = *palette
                            .get(block.palette_index)
                            .ok_or_else(|| invalid("payload palette state absent"))?;
                        let desc = transforms
                            .describe(state)
                            .ok_or_else(|| invalid("payload block state absent"))?;
                        native_payload_blocks.insert(desc.name.clone());
                    }
                }
                let key = format!("minecraft:{s}");
                if template_planning
                    .insert(
                        key.clone(),
                        TemplatePlanningData::from_template(&template, &transforms)?,
                    )
                    .is_some()
                {
                    return Err(invalid("duplicate template planning key"));
                }
                if templates.insert(key, template.compressed_nbt).is_some() {
                    return Err(invalid("duplicate template"));
                }
            } else if let Some(s) = name
                .strip_prefix("data/minecraft/worldgen/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                let (registry, path) = s
                    .split_once('/')
                    .ok_or_else(|| invalid("invalid worldgen path"))?;
                checked(
                    WORLDGEN_COUNTS.iter().any(|(k, _)| *k == registry),
                    "unknown worldgen registry",
                )?;
                let raw = archive.member(name, 4 * MIB)?;
                let json: Value = serde_json::from_slice(&raw)?;
                validate_types(&json, &known_types).map_err(|e| invalid(format!("{name}: {e}")))?;
                if registries
                    .entry(registry.to_owned())
                    .or_default()
                    .insert(format!("minecraft:{path}"), json)
                    .is_some()
                {
                    return Err(invalid("duplicate worldgen file"));
                }
            }
        }
        for (registry, expected) in WORLDGEN_COUNTS {
            let actual = registries.get(registry).map_or(0, BTreeMap::len);
            if actual != expected {
                return Err(invalid(format!(
                    "{registry} count {actual}, expected {expected}"
                )));
            }
        }
        let get_reg = |name: &str| {
            registries
                .get(name)
                .ok_or_else(|| invalid(format!("missing registry {name}")))
        };
        let mut density_types_observed = BTreeSet::new();
        let densities = get_reg("density_function")?
            .iter()
            .map(|(id, v)| {
                Ok((
                    id.clone(),
                    DensityExpr::parse(v, 0, &mut density_types_observed)
                        .map_err(|e| invalid(format!("{id}: {e}")))?,
                ))
            })
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let noises = get_reg("noise")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), NoiseParameters::parse(v)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let noise_settings = get_reg("noise_settings")?
            .iter()
            .map(|(id, v)| {
                Ok((
                    id.clone(),
                    NoiseSettings::parse(v, &transforms, &mut density_types_observed)
                        .map_err(|e| invalid(format!("{id}: {e}")))?,
                ))
            })
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let dkeys = densities.keys().cloned().collect();
        let nkeys = noises.keys().cloned().collect();
        for v in densities.values() {
            v.verify_refs(&dkeys, &nkeys)?;
        }
        for v in noise_settings.values() {
            for e in v
                .router
                .values()
                .chain(v.aquifers.iter().flat_map(|x| x.values()))
                .chain(v.debug_functions.iter().map(|(_, x)| x))
            {
                e.verify_refs(&dkeys, &nkeys)?;
            }
        }
        let biomes = get_reg("biome")?
            .iter()
            .map(|(id, v)| {
                Ok((
                    id.clone(),
                    BiomeDefinition::parse(v).map_err(|e| invalid(format!("{id}: {e}")))?,
                ))
            })
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let block_ids = registry_keys(&report, "minecraft:block")?;
        let biome_ids = biomes.keys().cloned().collect();
        let block_tags =
            resolved_registry_tags(&archive, "data/minecraft/tags/block/", &block_ids)?;
        let biome_tags =
            resolved_registry_tags(&archive, "data/minecraft/tags/worldgen/biome/", &biome_ids)?;
        checked(
            block_tags.contains_key("minecraft:uncarvable"),
            "missing official UNCARVABLE block tag",
        )?;
        let structures = get_reg("structure")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), StructureDefinition::parse(v, &structure_kinds)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let structure_sets = get_reg("structure_set")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), StructureSet::parse(v)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        for set in structure_sets.values() {
            for (key, _) in &set.structures {
                if !structures.contains_key(key) {
                    return Err(invalid(format!("missing structure {key}")));
                }
            }
        }
        let pools = get_reg("template_pool")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), TemplatePool::parse(v, &processor_kinds)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let processors = get_reg("processor_list")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), ProcessorList::parse(v, &processor_kinds)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        // Exact known Mojang vanilla 26.3 asset typo (MC-252042): `ancient_city/walls/no_corners`
        // references `intact_horizontal_wall_stairs_5`, while only `_1..=_4` exist in server-26.3.jar.
        const KNOWN_VANILLA_MISSING_TEMPLATES: [(&str, &str); 1] = [(
            "minecraft:ancient_city/walls/no_corners",
            "minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5",
        )];
        fn validate_element(
            pool_id: &str,
            el: &PoolElement,
            templates: &BTreeMap<String, Vec<u8>>,
            processors: &BTreeMap<String, ProcessorList>,
            features: &BTreeMap<String, Value>,
            unresolved: &mut BTreeSet<(String, String)>,
        ) -> AssetResult<()> {
            match el {
                PoolElement::Empty => {}
                PoolElement::Single {
                    location,
                    processors: binding,
                    ..
                } => {
                    if !templates.contains_key(location) {
                        if KNOWN_VANILLA_MISSING_TEMPLATES.contains(&(pool_id, location.as_str())) {
                            unresolved.insert((pool_id.to_owned(), location.clone()));
                        } else {
                            return Err(invalid(format!(
                                "missing template {location} in pool {pool_id}"
                            )));
                        }
                    }
                    if let ProcessorBinding::Reference(key) = binding
                        && !processors.contains_key(key)
                    {
                        return Err(invalid(format!("missing processors {key}")));
                    }
                }
                PoolElement::Feature { feature, .. } => {
                    if !features.contains_key(feature) {
                        return Err(invalid(format!("missing placed feature {feature}")));
                    }
                }
                PoolElement::List { elements, .. } => {
                    for e in elements {
                        validate_element(pool_id, e, templates, processors, features, unresolved)?;
                    }
                }
            }
            Ok(())
        }
        let features = get_reg("placed_feature")?;
        let mut unresolved_pool_templates = BTreeSet::new();
        for (pool_id, pool) in &pools {
            if !pools.contains_key(&pool.fallback) {
                return Err(invalid(format!("missing fallback pool {}", pool.fallback)));
            }
            for (_, el) in &pool.elements {
                validate_element(
                    pool_id,
                    el,
                    &templates,
                    &processors,
                    features,
                    &mut unresolved_pool_templates,
                )?;
            }
        }
        let carvers = get_reg("carver")?
            .iter()
            .map(|(id, v)| Ok((id.clone(), CarverDefinition::parse(v)?)))
            .collect::<AssetResult<BTreeMap<_, _>>>()?;
        let params = read_bounded(
            &reports_dir.join("biome_parameters/minecraft/overworld.json"),
            16 * MIB,
        )?;
        pinned(&params, BIOME_PARAMS, "overworld biome_parameters")?;
        let biome_parameters = biome_parameters(&params)?;
        for p in &biome_parameters {
            if !biomes.contains_key(&p.biome) {
                return Err(invalid(format!("unknown parameter biome {}", p.biome)));
            }
        }
        let counts = AssetCounts {
            structures: templates.len(),
            placed_blocks,
            multi_palette_templates,
            templates_with_entities,
            entities,
            block_entities,
            worldgen_json: registries.values().map(BTreeMap::len).sum(),
            biome_parameters: biome_parameters.len(),
            block_states: transforms.len(),
        };
        let expected = AssetCounts {
            structures: 1511,
            placed_blocks: 1_170_664,
            multi_palette_templates: 20,
            templates_with_entities: 172,
            entities: 288,
            block_entities: 5597,
            worldgen_json: 1144,
            biome_parameters: 7594,
            block_states: 35_723,
        };
        if counts != expected {
            return Err(invalid(format!("official asset counts {counts:?}")));
        }
        let templates = TemplateStore::new(
            templates,
            template_planning,
            native_payload_blocks,
            Arc::clone(&transforms),
        );
        Ok(Self {
            transforms,
            templates,
            block_tags,
            biome_tags,
            registries,
            densities,
            density_types_registered,
            density_types_observed,
            noises,
            noise_settings,
            biomes,
            structures,
            structure_sets,
            pools,
            processors,
            carvers,
            biome_parameters,
            unresolved_pool_templates,
            counts,
        })
    }
}
