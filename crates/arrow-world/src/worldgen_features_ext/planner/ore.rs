//! Hot-path feature builder, staged region reads, and ore vein generation.

use super::types::*;
use crate::anvil::DecodedChunk;
use crate::block_props::{
    SturdyFace263, SturdySupport263, is_face_sturdy, official_block_physics_26_3,
};
use crate::heightmap::{HeightmapKind, WorldgenHeights};
use crate::resolve_block_state_id;
use crate::worldgen::WorldgenAssets;
use crate::worldgen_features::Pos as DecorationPos;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Concrete read source: external stamped snapshot or the already-open local
/// decoration transaction. Staged reads include all earlier nested writes.
pub(in crate::worldgen_features_ext) enum FeatureInput<'a> {
    Witnessed(&'a ExtRegion<'a>),
    Decoration {
        chunks: &'a BTreeMap<(i32, i32), DecodedChunk>,
        heights: Option<&'a BTreeMap<(i32, i32), WorldgenHeights>>,
        staged: &'a BTreeMap<DecorationPos, u32>,
        min_y: i32,
        max_y: i32,
    },
}
impl FeatureInput<'_> {
    pub(super) fn min_y(&self) -> i32 {
        match self {
            Self::Witnessed(r) => r.min_y,
            Self::Decoration { min_y, .. } => *min_y,
        }
    }
    pub(super) fn max_y(&self) -> i32 {
        match self {
            Self::Witnessed(r) => r.max_y_exclusive,
            Self::Decoration { max_y, .. } => *max_y,
        }
    }
    pub(super) fn inside(&self, p: Pos) -> bool {
        (self.min_y()..self.max_y()).contains(&p[1])
    }
    pub(super) fn read(&self, p: Pos) -> R<u32> {
        if !self.inside(p) {
            return Err(missing(format!("outside feature height {p:?}")));
        }
        match self {
            Self::Witnessed(r) => r.read(p),
            Self::Decoration { chunks, staged, .. } => {
                if let Some(id) = staged.get(&DecorationPos::new(p[0], p[1], p[2])) {
                    return Ok(*id);
                }
                let chunk = chunks
                    .get(&(p[0].div_euclid(16), p[2].div_euclid(16)))
                    .ok_or_else(|| missing(format!("generated chunk {p:?}")))?;
                Ok(chunk.get_block(
                    p[0].rem_euclid(16) as usize,
                    p[1],
                    p[2].rem_euclid(16) as usize,
                ))
            }
        }
    }
    pub(super) fn writable(&self, p: Pos) -> R<bool> {
        if !self.inside(p) {
            return Ok(false);
        }
        match self {
            Self::Witnessed(r) => Ok(r.writable(p)),
            Self::Decoration { chunks, .. } => {
                if !chunks.contains_key(&(p[0].div_euclid(16), p[2].div_euclid(16))) {
                    return Err(missing(format!("missing local write chunk {p:?}")));
                }
                Ok(true)
            }
        }
    }
    pub(super) fn facts(&self, s: u32) -> R<&StateFacts> {
        match self {
            Self::Witnessed(r) => r
                .state_facts
                .get(&s)
                .ok_or_else(|| missing(format!("native state facts {s}"))),
            Self::Decoration { .. } => Err(missing(format!(
                "witnessed state facts in decoration mode ({s})"
            ))),
        }
    }
}

pub(in crate::worldgen_features_ext) struct Builder<'a> {
    pub(super) assets: &'a WorldgenAssets,
    pub(super) input: FeatureInput<'a>,
    pub(super) random: ExtFeatureRandom,
    pub(super) writes: BTreeMap<Pos, ExtBlockWrite>,
    ordered: Vec<ExtBlockWrite>,
    pub(super) chest: Vec<ChestLootIntent>,
    pub(super) spawner: Vec<SpawnerIntent>,
    pub(super) templates: Vec<TemplateIntent>,
    pub(super) gateway: Vec<GatewayIntent>,
    pub(super) ticks: Vec<TickIntent>,
    pub(super) post: BTreeSet<Pos>,
}
impl<'a> Builder<'a> {
    pub(super) fn new(
        assets: &'a WorldgenAssets,
        region: &'a ExtRegion<'a>,
        random: ExtFeatureRandom,
    ) -> R<Self> {
        region.validate()?;
        Ok(Self::with_input(
            assets,
            FeatureInput::Witnessed(region),
            random,
        ))
    }
    pub(super) fn with_input(
        assets: &'a WorldgenAssets,
        input: FeatureInput<'a>,
        random: ExtFeatureRandom,
    ) -> Self {
        Self {
            assets,
            input,
            random,
            writes: BTreeMap::new(),
            ordered: Vec::new(),
            chest: Vec::new(),
            spawner: Vec::new(),
            templates: Vec::new(),
            gateway: Vec::new(),
            ticks: Vec::new(),
            post: BTreeSet::new(),
        }
    }
    pub(super) fn state(&self, p: Pos) -> R<u32> {
        if let Some(v) = self.writes.get(&p) {
            Ok(v.state_id)
        } else {
            let s = self.input.read(p)?;
            self.name(s)?;
            Ok(s)
        }
    }
    pub(super) fn name(&self, s: u32) -> R<&str> {
        self.assets
            .transforms
            .describe(s)
            .map(|d| d.name.as_str())
            .ok_or_else(|| invalid(format!("state id {s}")))
    }
    pub(super) fn air_state(&self, s: u32) -> R<bool> {
        Ok(matches!(
            self.name(s)?,
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ))
    }
    pub(super) fn air(&self, p: Pos) -> R<bool> {
        self.air_state(self.state(p)?)
    }
    pub(super) fn facts(&self, s: u32) -> R<&StateFacts> {
        self.input.facts(s)
    }
    pub(super) fn solid(&self, p: Pos) -> R<bool> {
        self.solid_state(self.state(p)?)
    }
    pub(super) fn solid_state(&self, s: u32) -> R<bool> {
        if let FeatureInput::Witnessed(_) = self.input {
            return Ok(self.facts(s)?.solid);
        }
        crate::block_props::is_solid(s).ok_or_else(|| invalid("solid state"))
    }
    pub(super) fn solid_render(&self, p: Pos) -> R<bool> {
        let s = self.state(p)?;
        if let FeatureInput::Witnessed(_) = self.input {
            return Ok(self.facts(s)?.solid_render);
        }
        crate::block_props::official_26_3::official_block_props_26_3(s as usize)
            .map(|v| v.is_solid_render())
            .ok_or_else(|| invalid("solid render state"))
    }

    pub(super) fn fluid(&self, s: u32) -> R<Option<FluidWitness>> {
        if let FeatureInput::Witnessed(_) = self.input {
            return Ok(self.input.facts(s)?.fluid.clone());
        }
        let features = official_block_physics_26_3(s)
            .ok_or_else(|| invalid("unknown official physics state"))?;
        if !features.has_fluid() {
            return Ok(None);
        }
        let state = self
            .assets
            .transforms
            .describe(s)
            .ok_or_else(|| invalid("fluid state"))?;
        let name = state.name.as_str();
        let source = |name: &str| {
            Some(FluidWitness {
                id: name.into(),
                properties: BTreeMap::from([("falling".into(), "false".into())]),
            })
        };
        // Pinned LiquidBlock stateCache maps level 0 to Source(false),
        // 1..7 to Flowing(8-level,false), >=8 to Flowing(8,true).
        if matches!(name, "minecraft:water" | "minecraft:lava") {
            let level = state
                .properties
                .get("level")
                .and_then(|n| n.parse::<u8>().ok())
                .ok_or_else(|| invalid("liquid level"))?;
            if level == 0 {
                return Ok(source(name));
            }
            if level > 15 {
                return Err(invalid("liquid level domain"));
            }
            let id = if name == "minecraft:water" {
                "minecraft:flowing_water"
            } else {
                "minecraft:flowing_lava"
            };
            return Ok(Some(FluidWitness {
                id: id.into(),
                properties: BTreeMap::from([
                    ("falling".into(), (level >= 8).to_string()),
                    (
                        "level".into(),
                        if level >= 8 {
                            "8".into()
                        } else {
                            (8 - level).to_string()
                        },
                    ),
                ]),
            }));
        }
        if (features.is_waterlogged()
            || matches!(
                name,
                "minecraft:seagrass"
                    | "minecraft:tall_seagrass"
                    | "minecraft:kelp"
                    | "minecraft:kelp_plant"
                    | "minecraft:bubble_column"
            ))
            && features.has_water()
        {
            return Ok(source("minecraft:water"));
        }
        Err(missing(format!("exact FluidState for {name}")))
    }
    pub(super) fn replaceable(&self, s: u32) -> R<bool> {
        if let FeatureInput::Witnessed(_) = self.input {
            return Ok(self.input.facts(s)?.replaceable);
        }
        official_block_physics_26_3(s)
            .map(|v| v.is_replaceable())
            .ok_or_else(|| invalid("replaceable state"))
    }
    pub(super) fn ocean_floor(&self, x: i32, z: i32) -> R<i32> {
        match self.input {
            FeatureInput::Witnessed(r) => {
                return r
                    .ocean_floor_wg
                    .get(&(x, z))
                    .copied()
                    .ok_or_else(|| missing(format!("OCEAN_FLOOR_WG ({x},{z})")));
            }
            FeatureInput::Decoration {
                heights: Some(heights),
                min_y,
                ..
            } => {
                let at = (x.div_euclid(16), z.div_euclid(16));
                return heights
                    .get(&at)
                    .map(|h| h.ocean_floor(x.rem_euclid(16) as usize, z.rem_euclid(16) as usize))
                    .map(|y| y.max(min_y))
                    .ok_or_else(|| missing(format!("missing chunk {at:?}")));
            }
            FeatureInput::Decoration {
                chunks,
                staged,
                min_y,
                max_y,
                ..
            } if self.writes.is_empty() && staged.is_empty() => {
                let cx = x.div_euclid(16);
                let cz = z.div_euclid(16);
                let chunk = chunks
                    .get(&(cx, cz))
                    .ok_or_else(|| missing(format!("missing chunk ({cx},{cz})")))?;
                let lx = x.rem_euclid(16) as usize;
                let lz = z.rem_euclid(16) as usize;
                let xz_off = (lz << 4) | lx;
                let min_sec = (min_y >> 4) - crate::types::MIN_SECTION_Y;
                let max_sec = ((max_y - 1) >> 4) - crate::types::MIN_SECTION_Y;
                for sec_idx in (min_sec..=max_sec).rev() {
                    let sec_base_y = (sec_idx + crate::types::MIN_SECTION_Y) << 4;
                    match &chunk.sections[sec_idx as usize].blocks {
                        crate::anvil::DecodedBlockSection::Uniform(id) => {
                            let id = *id;
                            self.name(id)?;
                            if HeightmapKind::OceanFloor
                                .matches_state(id)
                                .ok_or_else(|| invalid("heightmap state"))?
                            {
                                return Ok((sec_base_y + 15).min(max_y - 1) + 1);
                            }
                        }
                        crate::anvil::DecodedBlockSection::Dense(arr) => {
                            let top_ly = ((max_y - 1) - sec_base_y).min(15) as usize;
                            let bot_ly = (min_y - sec_base_y).max(0) as usize;
                            for ly in (bot_ly..=top_ly).rev() {
                                let id = arr[(ly << 8) | xz_off];
                                self.name(id)?;
                                if HeightmapKind::OceanFloor
                                    .matches_state(id)
                                    .ok_or_else(|| invalid("heightmap state"))?
                                {
                                    return Ok(sec_base_y + ly as i32 + 1);
                                }
                            }
                        }
                    }
                }
                return Ok(min_y);
            }
            _ => {}
        }
        for y in (self.input.min_y()..self.input.max_y()).rev() {
            let id = self.state([x, y, z])?;
            if HeightmapKind::OceanFloor
                .matches_state(id)
                .ok_or_else(|| invalid("heightmap state"))?
            {
                return Ok(y + 1);
            }
        }
        Ok(self.input.min_y())
    }
    pub(super) fn aquatic_survives(&self, p: Pos, s: u32) -> R<bool> {
        if let FeatureInput::Witnessed(r) = self.input {
            if !self.writes.is_empty() {
                return Err(missing("updated native survival neighborhood"));
            }
            return r
                .survival
                .get(&(p, s))
                .copied()
                .ok_or_else(|| missing(format!("native canSurvive {p:?}/{s}")));
        }
        let name = self.name(s)?;
        let below = self.state(add(p, [0, -1, 0])?)?;
        if name == "minecraft:tall_seagrass" {
            let state = self
                .assets
                .transforms
                .describe(s)
                .ok_or_else(|| invalid("tall seagrass state"))?;
            if state.properties.get("half").is_some_and(|v| v == "upper") {
                return Ok(self.assets.transforms.describe(below).is_some_and(|v| {
                    v.name == name && v.properties.get("half").is_some_and(|h| h == "lower")
                }));
            }
        }
        let sturdy = is_face_sturdy(below, SturdyFace263::Up, SturdySupport263::Full);
        if name == "minecraft:sea_pickle" {
            // Native uses nonempty collision UP face OR sturdy UP. The LUT
            // proves positive sturdy or cached FULL collision only. Missing
            // face-shape data is not a false survival outcome.
            if sturdy == Some(true) {
                return Ok(true);
            }
            let facts =
                official_block_physics_26_3(below).ok_or_else(|| invalid("pickle floor"))?;
            if facts.has_cached_support() && facts.full_collision_in_empty_context() {
                return Ok(true);
            }
            return Err(missing(format!("SeaPickle UP collision face {below}")));
        }
        if !sturdy.ok_or_else(|| missing(format!("dynamic seagrass support {below}")))?
            || self.tag("minecraft:cannot_support_seagrass", below)?
        {
            return Ok(false);
        }
        if name == "minecraft:tall_seagrass" {
            let fluid = self.fluid(self.state(p)?)?;
            return Ok(fluid.is_some_and(|v| {
                v.id == "minecraft:water"
                    || (v.id == "minecraft:flowing_water"
                        && v.properties.get("level").is_some_and(|n| n == "8"))
            }));
        }
        Ok(true)
    }

    pub(super) fn default_state(&self, name: &str) -> R<u32> {
        let s =
            resolve_block_state_id(name, &[]).ok_or_else(|| invalid(format!("block {name}")))?;
        if self.name(s)? != name {
            return Err(invalid(format!("noncanonical block {name}")));
        }
        Ok(s)
    }
    pub(super) fn property(&self, s: u32, k: &str, v: &str) -> R<u32> {
        let mut desc = self
            .assets
            .transforms
            .describe(s)
            .ok_or_else(|| invalid("state"))?
            .clone();
        if !desc.properties.contains_key(k) {
            return Err(invalid(format!("property {k}")));
        }
        desc.properties.insert(k.into(), v.into());
        self.assets
            .transforms
            .resolve_exact(&desc)
            .ok_or_else(|| invalid("exact state property"))
    }
    pub(super) fn config_state(&self, v: &Value) -> R<u32> {
        if let Some(name) = v.as_str() {
            return self.default_state(name);
        }
        let mut s = self.default_state(text(field(v, "id")?)?)?;
        if let Some(props) = v.get("properties") {
            let props = props
                .as_object()
                .ok_or_else(|| invalid("state properties"))?;
            let mut d = self
                .assets
                .transforms
                .describe(s)
                .ok_or_else(|| invalid("state"))?
                .clone();
            for (k, val) in props {
                if !d.properties.contains_key(k) {
                    return Err(invalid(format!("property {k}")));
                }
                d.properties.insert(k.clone(), text(val)?.into());
            }
            s = self
                .assets
                .transforms
                .resolve_exact(&d)
                .ok_or_else(|| invalid("exact configured state"))?;
        }
        Ok(s)
    }
    pub(super) fn write(&mut self, p: Pos, s: u32, flags: u8) -> R<()> {
        if !self.input.writable(p)? {
            return Err(missing(format!("native write permission at {p:?}")));
        }
        self.name(s)?;
        if self.ordered.len() >= MAX_WRITES {
            return Err(ExtFeatureError::Capacity);
        }
        let old = self.state(p)?;
        let before = self.writes.get(&p).map_or(old, |w| w.before);
        self.ordered.push(ExtBlockWrite {
            pos: p,
            before: old,
            state_id: s,
            flags,
        });
        self.writes.insert(
            p,
            ExtBlockWrite {
                pos: p,
                before,
                state_id: s,
                flags,
            },
        );
        Ok(())
    }
    pub(super) fn tag(&self, name: &str, s: u32) -> R<bool> {
        let tag = self
            .assets
            .block_tags
            .get(name.trim_start_matches('#'))
            .ok_or_else(|| invalid(format!("unknown tag {name}")))?;
        Ok(tag.contains(self.name(s)?))
    }
    pub(super) fn holder_blocks(&self, v: &Value, s: u32) -> R<bool> {
        for n in names(v)? {
            if let Some(t) = n.strip_prefix('#') {
                if self.tag(t, s)? {
                    return Ok(true);
                }
            } else if self.name(s)? == n {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn safe_write(&mut self, p: Pos, s: u32) -> R<bool> {
        if self.tag("minecraft:features_cannot_replace", self.state(p)?)? {
            return Ok(false);
        }
        self.write(p, s, 2)?;
        Ok(true)
    }
    pub(super) fn finish(self, stamp: ExtStamp, outcome: AttemptOutcome) -> ExtFeatureAttempt {
        ExtFeatureAttempt {
            stamp,
            outcome,
            random_after: self.random,
            min_y: self.input.min_y(),
            max_y: self.input.max_y(),
            writes: self.writes,
            ordered: self.ordered,
            chest: self.chest,
            spawner: self.spawner,
            templates: self.templates,
            gateway: self.gateway,
            ticks: self.ticks,
            post: self.post,
        }
    }
}

impl Builder<'_> {
    pub(super) fn replace_ore(
        &mut self,
        p: Pos,
        targets: &[Value],
        discard: f32,
        flags: u8,
    ) -> R<bool> {
        // LevelHeightAccessor outside build height is known, unlike a
        // missing chunk. No ore write may escape this physical region.
        if !self.input.inside(p) {
            return Ok(false);
        }
        let state = self.state(p)?;
        for target in targets {
            if !self.rule_test(field(target, "target")?, p, state, 0)? {
                continue;
            }
            let skip = discard <= 0.0 || (discard < 1.0 && self.random.float() >= discard);
            if !skip {
                let mut adjacent = false;
                for d in DIRECTIONS {
                    let neighbor = add(p, d)?;
                    if !self.input.inside(neighbor) || self.air(neighbor)? {
                        adjacent = true;
                        break;
                    }
                }
                if adjacent {
                    continue;
                }
            }
            let s = self.config_state(field(target, "state")?)?;
            self.write(p, s, flags)?;
            return Ok(true);
        }
        Ok(false)
    }
    pub(super) fn ore(&mut self, v: &Value, origin: Pos, scattered: bool) -> R<bool> {
        let size = int(field(v, "size")?)?;
        if !(0..=64).contains(&size) {
            return Err(invalid("ore size range"));
        }
        let discard = probability(field(v, "discard_chance_on_air_exposure")?)?;
        let targets = array(field(v, "targets")?)?;
        if scattered {
            let n = self.random.bounded((size + 1) as u32)?;
            for i in 0..n {
                let d = i.min(7) as f32;
                let mut offset = [0; 3];
                for x in &mut offset {
                    let n = (self.random.float() - self.random.float()) * d;
                    *x = (f64::from(n) + 0.5).floor() as i32;
                }
                self.replace_ore(add(origin, offset)?, targets, discard, 2)?;
            }
            // Java returns true even for zero attempts / no successful replacement.
            return Ok(true);
        }
        let angle = self.random.float() * std::f32::consts::PI;
        let width = size as f32 / 8.0;
        let pad = ((size as f32 / 16.0 * 2.0 + 1.0) / 2.0).ceil() as i32;
        let (a, b) = (
            f64::from(angle).sin() * f64::from(width),
            f64::from(angle).cos() * f64::from(width),
        );
        let x1 = f64::from(origin[0]) + a;
        let x2 = f64::from(origin[0]) - a;
        let z1 = f64::from(origin[2]) + b;
        let z2 = f64::from(origin[2]) - b;
        let y1 = f64::from(add(origin, [0, self.random.bounded(3)? as i32 - 2, 0])?[1]);
        let y2 = f64::from(add(origin, [0, self.random.bounded(3)? as i32 - 2, 0])?[1]);
        let distance = width.ceil() as i32 + pad;
        let base = add(origin, [-distance, -2 - pad, -distance])?;
        let w = 2 * distance;
        let h = 2 * (2 + pad);
        let end = add(base, [w, h, w])?;
        let mut below = false;
        'height: for x in base[0]..=end[0] {
            for z in base[2]..=end[2] {
                let level = self.ocean_floor(x, z)?;
                if base[1] <= level {
                    below = true;
                    break 'height;
                }
            }
        }
        if !below {
            return Ok(false);
        }
        let mut spheres = Vec::new();
        for i in 0..size {
            let t = i as f32 / size as f32;
            let u = f64::from(t);
            let center = [x1 + u * (x2 - x1), y1 + u * (y2 - y1), z1 + u * (z2 - z1)];
            let delta = self.random.double() * f64::from(size) / 16.0;
            // Mth.sin uses a 65536-entry float table indexed from a double.
            let alpha = f64::from(std::f32::consts::PI * t);
            let index = ((alpha * 10430.378350470453) as i64 & 65535) as f64;
            let sine = (index / 10430.378350470453).sin() as f32;
            let radius = (f64::from(sine + 1.0) * delta + 1.0) / 2.0;
            spheres.push((center, radius));
        }
        for i in 0..spheres.len().saturating_sub(1) {
            if spheres[i].1 <= 0.0 {
                continue;
            }
            for j in i + 1..spheres.len() {
                if spheres[j].1 <= 0.0 {
                    continue;
                }
                let d = spheres[i].1 - spheres[j].1;
                let dx = spheres[i].0[0] - spheres[j].0[0];
                let dy = spheres[i].0[1] - spheres[j].0[1];
                let dz = spheres[i].0[2] - spheres[j].0[2];
                if d * d > dx * dx + dy * dy + dz * dz {
                    if d > 0.0 {
                        spheres[j].1 = -1.0
                    } else {
                        spheres[i].1 = -1.0
                    }
                }
            }
        }
        // Native BitSet index uses X + Y*w + Z*w*h; do not replace with an ordering
        // that changes target de-duplication/draw order at inclusive edges.
        let bit_cap = usize::try_from(i64::from(w) * i64::from(h) * i64::from(w))
            .unwrap_or(0)
            .min(65536);
        let mut seen_bits = vec![0u64; bit_cap.div_ceil(64)];
        let mut seen_overflow = BTreeSet::new();
        let mut replaced = false;
        for (p, r) in spheres {
            if r < 0.0 {
                continue;
            }
            let lo = std::array::from_fn::<_, 3, _>(|i| (p[i] - r).floor() as i32);
            let lo = [lo[0].max(base[0]), lo[1].max(base[1]), lo[2].max(base[2])];
            let hi = std::array::from_fn::<_, 3, _>(|i| ((p[i] + r).floor() as i32).max(lo[i]));
            for x in lo[0]..=hi[0] {
                let dx = (f64::from(x) + 0.5 - p[0]) / r;
                if dx * dx >= 1.0 {
                    continue;
                }
                for y in lo[1]..=hi[1] {
                    let dy = (f64::from(y) + 0.5 - p[1]) / r;
                    if dx * dx + dy * dy >= 1.0 {
                        continue;
                    }
                    for z in lo[2]..=hi[2] {
                        let dz = (f64::from(z) + 0.5 - p[2]) / r;
                        if dx * dx + dy * dy + dz * dz >= 1.0 || !self.input.inside([x, y, z]) {
                            continue;
                        }
                        let idx = i64::from(x - base[0])
                            + i64::from(y - base[1]) * i64::from(w)
                            + i64::from(z - base[2]) * i64::from(w) * i64::from(h);
                        if idx >= 0 && (idx as usize) < bit_cap {
                            let u = idx as usize;
                            let word = &mut seen_bits[u >> 6];
                            let mask = 1u64 << (u & 63);
                            if (*word & mask) != 0 {
                                continue;
                            }
                            *word |= mask;
                        } else if !seen_overflow.insert(idx) {
                            continue;
                        }
                        if !self.input.writable([x, y, z])? {
                            continue;
                        }
                        // Flags zero records the actual bulk-section write, not setBlock(flag2).
                        replaced |= self.replace_ore([x, y, z], targets, discard, 0)?;
                    }
                }
            }
        }
        Ok(replaced)
    }
}
