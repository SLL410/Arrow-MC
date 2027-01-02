use crate::{
    anvil::DecodedChunk,
    types::{MAX_Y_EXCLUSIVE, MIN_Y},
    worldgen::WorldgenRandom,
    worldgen_p1::{P1Box, TemplateTransform},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::worldgen_features_ext) type Pos = [i32; 3];
pub(in crate::worldgen_features_ext) const MAX_REGION_CHUNKS: usize = 256;
pub(in crate::worldgen_features_ext) const MAX_WRITES: usize = 262_144;
pub(in crate::worldgen_features_ext) const MAX_RECURSION: usize = 32;
pub(in crate::worldgen_features_ext) const MAX_PROVIDER_COUNT: usize = 512;
pub(in crate::worldgen_features_ext) const MASK: u64 = (1u64 << 48) - 1;
pub(in crate::worldgen_features_ext) const DIRECTIONS: [Pos; 6] = [
    [0, -1, 0],
    [0, 1, 0],
    [0, 0, -1],
    [0, 0, 1],
    [-1, 0, 0],
    [1, 0, 0],
];
pub(in crate::worldgen_features_ext) const HORIZONTAL: [Pos; 4] =
    [[0, 0, -1], [1, 0, 0], [0, 0, 1], [-1, 0, 0]];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtFeatureError {
    #[error("invalid feature data: {0}")]
    Invalid(String),
    #[error("unverified feature branch: {0}")]
    UnverifiedFeature(String),
    #[error("missing owner facts: {0}")]
    MissingContext(String),
    #[error("feature bounds or operation capacity")]
    Capacity,
    #[error("coordinate arithmetic overflow")]
    Overflow,
    #[error("stale or inconsistent owner snapshot")]
    Stale,
}
pub(in crate::worldgen_features_ext) type R<T> = Result<T, ExtFeatureError>;
pub(in crate::worldgen_features_ext) fn invalid(v: impl Into<String>) -> ExtFeatureError {
    ExtFeatureError::Invalid(v.into())
}
pub(in crate::worldgen_features_ext) fn missing(v: impl Into<String>) -> ExtFeatureError {
    ExtFeatureError::MissingContext(v.into())
}
pub(in crate::worldgen_features_ext) fn add(a: Pos, b: Pos) -> R<Pos> {
    Ok([
        a[0].checked_add(b[0]).ok_or(ExtFeatureError::Overflow)?,
        a[1].checked_add(b[1]).ok_or(ExtFeatureError::Overflow)?,
        a[2].checked_add(b[2]).ok_or(ExtFeatureError::Overflow)?,
    ])
}
pub(in crate::worldgen_features_ext) fn mul(v: i32, n: i32) -> R<i32> {
    v.checked_mul(n).ok_or(ExtFeatureError::Overflow)
}
pub(in crate::worldgen_features_ext) fn int(v: &Value) -> R<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| invalid("integer"))
}
pub(in crate::worldgen_features_ext) fn field<'a>(v: &'a Value, k: &str) -> R<&'a Value> {
    v.get(k).ok_or_else(|| invalid(format!("missing {k}")))
}
pub(in crate::worldgen_features_ext) fn text(v: &Value) -> R<&str> {
    v.as_str().ok_or_else(|| invalid("string"))
}
pub(in crate::worldgen_features_ext) fn array(v: &Value) -> R<&[Value]> {
    let data = v.as_array().ok_or_else(|| invalid("array"))?;
    if data.len() > MAX_PROVIDER_COUNT {
        return Err(ExtFeatureError::Capacity);
    }
    Ok(data)
}
pub(in crate::worldgen_features_ext) fn flag(v: &Value, k: &str, default: bool) -> R<bool> {
    v.get(k)
        .map_or(Ok(default), |x| x.as_bool().ok_or_else(|| invalid(k)))
}
pub(in crate::worldgen_features_ext) fn opt_int(v: &Value, k: &str, d: i32) -> R<i32> {
    v.get(k).map_or(Ok(d), int)
}
pub(in crate::worldgen_features_ext) fn pos(v: &Value) -> R<Pos> {
    let a = array(v)?;
    if a.len() != 3 {
        return Err(invalid("triplet"));
    }
    Ok([int(&a[0])?, int(&a[1])?, int(&a[2])?])
}
pub(in crate::worldgen_features_ext) fn probability(v: &Value) -> R<f32> {
    let n = v.as_f64().ok_or_else(|| invalid("probability"))?;
    if !(0.0..=1.0).contains(&n) {
        return Err(invalid("probability range"));
    }
    Ok(n as f32)
}
pub(in crate::worldgen_features_ext) fn names(v: &Value) -> R<Vec<String>> {
    if let Some(s) = v.as_str() {
        return Ok(vec![s.into()]);
    }
    array(v)?.iter().map(|x| Ok(text(x)?.to_owned())).collect()
}

/// Java WorldgenRandom wraps either a Legacy bit source or xoroshiro. Its inherited
/// BitRandomSource methods draw high bits with Java's rejection rule; they are NOT
/// the direct xoroshiro nextInt/Lemire or single-draw nextLong/nextDouble API.
#[derive(Debug, Clone)]
pub enum ExtFeatureRandom {
    Legacy { state: u64 },
    WorldgenXoroshiro(WorldgenRandom),
}
impl ExtFeatureRandom {
    pub fn legacy(seed: i64) -> Self {
        Self::Legacy {
            state: (seed as u64 ^ 0x5deece66d) & MASK,
        }
    }
    pub fn from_legacy_state(state: u64) -> R<Self> {
        if state > MASK {
            return Err(invalid("legacy RNG state"));
        }
        Ok(Self::Legacy { state })
    }
    pub fn xoroshiro(random: WorldgenRandom) -> Self {
        Self::WorldgenXoroshiro(random)
    }
    fn bits(&mut self, n: u32) -> u32 {
        match self {
            Self::Legacy { state } => {
                *state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & MASK;
                (*state >> (48 - n)) as u32
            }
            Self::WorldgenXoroshiro(r) => (r.next_long() >> (64 - n)) as u32,
        }
    }
    pub fn bounded(&mut self, bound: u32) -> R<u32> {
        if bound == 0 || bound > i32::MAX as u32 {
            return Err(invalid("positive Java bound"));
        }
        if bound.is_power_of_two() {
            return Ok(((u64::from(bound) * u64::from(self.bits(31))) >> 31) as u32);
        }
        // Java signed overflow test; no modulo-biased fallback.
        for _ in 0..1_048_576 {
            let a = self.bits(31);
            let b = a % bound;
            if (a.wrapping_sub(b).wrapping_add(bound - 1) as i32) >= 0 {
                return Ok(b);
            }
        }
        Err(ExtFeatureError::Capacity)
    }
    pub fn boolean(&mut self) -> bool {
        self.bits(1) != 0
    }
    pub fn float(&mut self) -> f32 {
        self.bits(24) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn double(&mut self) -> f64 {
        let a = u64::from(self.bits(26));
        let b = u64::from(self.bits(27));
        ((a << 27) | b) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn long(&mut self) -> i64 {
        let a = self.bits(32) as i32;
        let b = self.bits(32) as i32;
        (i64::from(a) << 32).wrapping_add(i64::from(b))
    }
    pub(super) fn inclusive(&mut self, lo: i32, hi: i32) -> R<i32> {
        let n = i64::from(hi) - i64::from(lo) + 1;
        let n = u32::try_from(n).map_err(|_| ExtFeatureError::Overflow)?;
        lo.checked_add(self.bounded(n)? as i32)
            .ok_or(ExtFeatureError::Overflow)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtStamp {
    pub world_epoch: u64,
    pub region_revision: u64,
    pub attempt_id: u64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FluidWitness {
    pub id: String,
    pub properties: BTreeMap<String, String>,
}
/// Exact native state facts, not collision-shape approximations. State-only facts
/// must be supplied for each encountered state; survival is position-specific.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StateFacts {
    pub solid: bool,
    pub solid_render: bool,
    pub replaceable: bool,
    pub fluid: Option<FluidWitness>,
}
pub struct ExtRegion<'a> {
    pub stamp: ExtStamp,
    pub min_y: i32,
    pub max_y_exclusive: i32,
    pub chunks: BTreeMap<(i32, i32), &'a DecodedChunk>,
    pub writable_chunks: BTreeSet<(i32, i32)>,
    pub ocean_floor_wg: BTreeMap<(i32, i32), i32>,
    pub state_facts: BTreeMap<u32, StateFacts>,
    /// Exact canSurvive in the supplied unchanged neighborhood. Callers may not
    /// reuse this for a modified neighborhood without new facts.
    pub survival: BTreeMap<(Pos, u32), bool>,
}
impl ExtRegion<'_> {
    pub fn validate(&self) -> R<()> {
        if self.stamp.world_epoch == 0
            || self.stamp.attempt_id == 0
            || self.min_y < MIN_Y
            || self.max_y_exclusive > MAX_Y_EXCLUSIVE
            || self.min_y >= self.max_y_exclusive
            || self.chunks.len() > MAX_REGION_CHUNKS
            || self.state_facts.len() > 35_723
            || self.survival.len() > MAX_WRITES
            || self.ocean_floor_wg.len() > MAX_WRITES
        {
            return Err(ExtFeatureError::Stale);
        }
        for (id, chunk) in &self.chunks {
            if *id != (chunk.chunk_x, chunk.chunk_z) {
                return Err(ExtFeatureError::Stale);
            }
        }
        if self
            .writable_chunks
            .iter()
            .any(|id| !self.chunks.contains_key(id))
        {
            return Err(missing("writable chunk snapshot"));
        }
        if self
            .ocean_floor_wg
            .values()
            .any(|&y| y < self.min_y || y > self.max_y_exclusive)
        {
            return Err(ExtFeatureError::Stale);
        }
        Ok(())
    }
    fn inside(&self, p: Pos) -> bool {
        p[1] >= self.min_y && p[1] < self.max_y_exclusive
    }
    pub(super) fn writable(&self, p: Pos) -> bool {
        self.inside(p)
            && self
                .writable_chunks
                .contains(&(p[0].div_euclid(16), p[2].div_euclid(16)))
    }
    pub(super) fn read(&self, p: Pos) -> R<u32> {
        if !self.inside(p) {
            return Err(missing(format!("outside witnessed build height: {p:?}")));
        }
        let c = self
            .chunks
            .get(&(p[0].div_euclid(16), p[2].div_euclid(16)))
            .ok_or_else(|| missing(format!("chunk for {p:?}")))?;
        Ok(c.get_block(
            p[0].rem_euclid(16) as usize,
            p[1],
            p[2].rem_euclid(16) as usize,
        ))
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtBlockWrite {
    pub pos: Pos,
    pub before: u32,
    pub state_id: u32,
    pub flags: u8,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChestLootIntent {
    pub pos: Pos,
    pub loot_table: String,
    pub loot_seed: i64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpawnerIntent {
    pub pos: Pos,
    pub entity_id: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayIntent {
    pub pos: Pos,
    pub exit: Pos,
    pub exact: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickIntent {
    pub pos: Pos,
    pub id: String,
    pub fluid: bool,
    pub delay: i32,
}
/// What a placed feature needs beyond its blocks. The owner of the chunk turns
/// these into block entities and scheduled ticks. A later feature may replace
/// the block, so apply one only if its block is still there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecorationEffect {
    Chest(ChestLootIntent),
    Spawner(SpawnerIntent),
    Tick(TickIntent),
}
#[derive(Clone, Debug)]
pub struct TemplateIntent {
    pub template_id: String,
    pub transform: TemplateTransform,
    pub bounds: P1Box,
    pub ignore_structure_and_air: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChildLocator {
    Index(usize),
    True,
    False,
    Default,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeatureContinuation {
    pub configured_id: String,
    pub child: ChildLocator,
    pub placed_reference: Option<String>,
    pub origin: Pos,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AttemptOutcome {
    Completed(bool),
    Deferred(FeatureContinuation),
}
#[derive(Clone, Debug)]
pub struct ExtFeatureWritePlan {
    pub stamp: ExtStamp,
    pub chunk: (i32, i32),
    pub writes: Vec<ExtBlockWrite>,
    pub ordered_writes: Vec<ExtBlockWrite>,
    pub chest_loot: Vec<ChestLootIntent>,
    pub spawners: Vec<SpawnerIntent>,
    pub templates: Vec<TemplateIntent>,
    pub gateways: Vec<GatewayIntent>,
    pub ticks: Vec<TickIntent>,
    pub postprocess: Vec<Pos>,
}
#[derive(Clone, Debug)]
pub struct ExtFeatureAttempt {
    pub stamp: ExtStamp,
    pub outcome: AttemptOutcome,
    pub random_after: ExtFeatureRandom,
    pub(super) min_y: i32,
    pub(super) max_y: i32,
    pub(super) writes: BTreeMap<Pos, ExtBlockWrite>,
    pub(super) ordered: Vec<ExtBlockWrite>,
    pub(super) chest: Vec<ChestLootIntent>,
    pub(super) spawner: Vec<SpawnerIntent>,
    pub(super) templates: Vec<TemplateIntent>,
    pub(super) gateway: Vec<GatewayIntent>,
    pub(super) ticks: Vec<TickIntent>,
    pub(super) post: BTreeSet<Pos>,
}
impl ExtFeatureAttempt {
    pub fn clip(&self, cx: i32, cz: i32) -> R<ExtFeatureWritePlan> {
        let start = [mul(cx, 16)?, self.min_y, mul(cz, 16)?];
        let clip = P1Box::half_open(start, add(start, [16, self.max_y - self.min_y, 16])?)
            .map_err(|e| invalid(e.to_string()))?;
        let templates = self
            .templates
            .iter()
            .filter(|v| v.bounds.intersection(clip).is_some())
            .cloned()
            .collect();
        Ok(ExtFeatureWritePlan {
            stamp: self.stamp,
            chunk: (cx, cz),
            writes: self
                .writes
                .values()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            ordered_writes: self
                .ordered
                .iter()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            chest_loot: self
                .chest
                .iter()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            spawners: self
                .spawner
                .iter()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            templates,
            gateways: self
                .gateway
                .iter()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            ticks: self
                .ticks
                .iter()
                .filter(|v| clip.contains(v.pos))
                .cloned()
                .collect(),
            postprocess: self
                .post
                .iter()
                .copied()
                .filter(|p| clip.contains(*p))
                .collect(),
        })
    }
}
