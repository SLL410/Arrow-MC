//! Hot-path decoration region and O(1) undo-log feature transaction.

use super::super::*;
use crate::anvil::DecodedChunk;
use crate::heightmap::{HeightmapKind, WorldgenHeights};
use crate::types::{MAX_Y_EXCLUSIVE, MIN_SECTION_Y, MIN_Y};
use crate::worldgen_features_ext::DecorationEffect;
use std::collections::{BTreeMap, BTreeSet};

/// Actual caller-owned generated chunks. Missing neighbors are errors,
/// never synthesized air or implicit loads. The stored section layout
/// spans the Overworld range, while a caller can specify narrower official
/// build and noise-generator heights (e.g. Nether/End).
#[derive(Debug)]
pub struct DecorationRegion {
    pub(in crate::worldgen_features) chunks: BTreeMap<(i32, i32), DecodedChunk>,
    pub(super) worldgen_heights: BTreeMap<(i32, i32), WorldgenHeights>,
    pub(super) sea_level: i32,
    pub(super) postprocess: BTreeSet<Pos>,
    pub(super) effects: Vec<DecorationEffect>,
    pub(in crate::worldgen_features) build_height: std::ops::Range<i32>,
    pub(super) generation_height: std::ops::Range<i32>,
}
impl DecorationRegion {
    /// Uses the heights the chunks have now as their worldgen heights. Correct
    /// only while no chunk of the region is decorated; see
    /// [`Self::with_worldgen_heights`].
    pub fn new(chunks: BTreeMap<(i32, i32), DecodedChunk>, sea_level: i32) -> FeatureResult<Self> {
        Self::with_height_context(
            chunks,
            sea_level,
            MIN_Y..MAX_Y_EXCLUSIVE,
            MIN_Y..MAX_Y_EXCLUSIVE,
        )
    }
    /// WorldGenerationContext stores generator/level intersection for
    /// VerticalAnchor; writes still respect the actual level build range.
    /// Do not infer either range from biome or sea level.
    pub fn with_height_context(
        chunks: BTreeMap<(i32, i32), DecodedChunk>,
        sea_level: i32,
        build_height: std::ops::Range<i32>,
        generation_height: std::ops::Range<i32>,
    ) -> FeatureResult<Self> {
        if chunks.is_empty()
            || chunks
                .iter()
                .any(|(&(x, z), c)| c.chunk_x != x || c.chunk_z != z)
        {
            return Err(invalid("generated region coordinates"));
        }
        if build_height.start < MIN_Y
            || build_height.end > MAX_Y_EXCLUSIVE
            || build_height.start >= build_height.end
            || build_height.start.rem_euclid(16) != 0
            || build_height.end.rem_euclid(16) != 0
            || generation_height.start < build_height.start
            || generation_height.end > build_height.end
            || generation_height.start >= generation_height.end
        {
            return Err(invalid("generated height context"));
        }
        let worldgen_heights = chunks
            .iter()
            .map(|(&at, c)| WorldgenHeights::capture(c).map(|h| (at, h)))
            .collect::<Option<_>>()
            .ok_or_else(|| invalid("heightmap state"))?;
        Ok(Self {
            chunks,
            worldgen_heights,
            sea_level,
            postprocess: BTreeSet::new(),
            effects: Vec::new(),
            build_height,
            generation_height,
        })
    }
    /// Replaces the heights with the ones captured before decoration. Needed as
    /// soon as a neighbour has already been decorated.
    pub fn with_worldgen_heights(
        mut self,
        heights: BTreeMap<(i32, i32), WorldgenHeights>,
    ) -> FeatureResult<Self> {
        if !heights.keys().eq(self.chunks.keys()) {
            return Err(invalid("worldgen heights do not cover the region"));
        }
        self.worldgen_heights = heights;
        Ok(self)
    }
    pub(crate) fn worldgen_heights(&self) -> &BTreeMap<(i32, i32), WorldgenHeights> {
        &self.worldgen_heights
    }
    pub(crate) fn build_bounds(&self) -> std::ops::Range<i32> {
        self.build_height.clone()
    }
    pub(in crate::worldgen_features) fn in_height(&self, p: Pos) -> bool {
        self.build_height.contains(&p.y)
    }
    pub fn chunks(&self) -> &BTreeMap<(i32, i32), DecodedChunk> {
        &self.chunks
    }
    pub fn postprocessing(&self) -> &BTreeSet<Pos> {
        &self.postprocess
    }
    /// Block entities and scheduled ticks of the features placed so far, in
    /// placement order.
    pub fn take_effects(&mut self) -> Vec<DecorationEffect> {
        std::mem::take(&mut self.effects)
    }
    pub fn into_parts(self) -> (BTreeMap<(i32, i32), DecodedChunk>, BTreeSet<Pos>) {
        (self.chunks, self.postprocess)
    }
    pub fn state_at(&self, p: Pos) -> FeatureResult<u32> {
        if !self.in_height(p) {
            return Err(FeatureError::Outside(p));
        }
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        Ok(c.get_block(x, p.y, z))
    }
    pub fn biome_at(&self, p: Pos) -> FeatureResult<&str> {
        let y =
            p.y.clamp(self.build_height.start, self.build_height.end - 1);
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        let sec = ((y >> 4) - MIN_SECTION_Y) as usize;
        Ok(c.sections[sec]
            .biomes
            .get_biome(x >> 2, ((y & 15) as usize) >> 2, z >> 2))
    }
    pub(in crate::worldgen_features) fn contains_entity(&self, p: Pos) -> FeatureResult<bool> {
        let c = self
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        Ok(c.block_entities.iter().any(|b| {
            usize::from(b.local_x) == x && i32::from(b.y) == p.y && usize::from(b.local_z) == z
        }))
    }
}
/// One real staged postimage. Commit validation is complete before touching
/// chunk storage. No native BE/NBT/outbox authority is fabricated.
pub(in crate::worldgen_features) struct FeatureTxn<'r, 'a> {
    pub(in crate::worldgen_features) region: &'r mut DecorationRegion,
    pub(in crate::worldgen_features) data: &'r OfficialFeatureData<'a>,
    pub(in crate::worldgen_features) writes: BTreeMap<Pos, u32>,
    pub(in crate::worldgen_features) postprocess: BTreeSet<Pos>,
    pub(in crate::worldgen_features) effects: Vec<DecorationEffect>,
    pub(super) write_undo: Vec<(Pos, Option<u32>)>,
    pub(super) post_undo: Vec<Pos>,
}
impl<'r, 'a> FeatureTxn<'r, 'a> {
    pub(in crate::worldgen_features) fn new(
        region: &'r mut DecorationRegion,
        data: &'r OfficialFeatureData<'a>,
    ) -> Self {
        Self {
            region,
            data,
            writes: BTreeMap::new(),
            postprocess: BTreeSet::new(),
            effects: Vec::new(),
            write_undo: Vec::new(),
            post_undo: Vec::new(),
        }
    }
    #[inline]
    pub(in crate::worldgen_features) fn checkpoint(&self) -> (usize, usize, usize) {
        (
            self.write_undo.len(),
            self.post_undo.len(),
            self.effects.len(),
        )
    }
    #[inline]
    pub(in crate::worldgen_features) fn rollback(&mut self, mark: (usize, usize, usize)) {
        self.effects.truncate(mark.2);
        while self.write_undo.len() > mark.0 {
            if let Some((p, prev)) = self.write_undo.pop() {
                match prev {
                    Some(v) => {
                        self.writes.insert(p, v);
                    }
                    None => {
                        self.writes.remove(&p);
                    }
                }
            }
        }
        while self.post_undo.len() > mark.1 {
            if let Some(p) = self.post_undo.pop() {
                self.postprocess.remove(&p);
            }
        }
    }
    pub(in crate::worldgen_features) fn read(&self, p: Pos) -> FeatureResult<u32> {
        let id = match self.writes.get(&p) {
            Some(v) => *v,
            None => self.region.state_at(p)?,
        };
        self.data.state(id)?;
        Ok(id)
    }
    pub(in crate::worldgen_features) fn write(&mut self, p: Pos, id: u32) -> FeatureResult<()> {
        self.data.state(id)?;
        let old = self.read(p)?;
        if old == id {
            return Ok(());
        }
        if self.region.contains_entity(p)? {
            return Err(FeatureError::BlockEntity(p));
        }
        if self.writes.len() >= MAX_ATTEMPT_WRITES && !self.writes.contains_key(&p) {
            return Err(FeatureError::Capacity("block changes"));
        }
        if self.region.state_at(p)? == id {
            if let Some(prev) = self.writes.remove(&p) {
                self.write_undo.push((p, Some(prev)));
            }
        } else {
            let prev = self.writes.insert(p, id);
            self.write_undo.push((p, prev));
        }
        Ok(())
    }
    pub(in crate::worldgen_features) fn mark_postprocess(&mut self, p: Pos) -> FeatureResult<()> {
        self.read(p)?;
        if self.postprocess.len() >= MAX_ATTEMPT_WRITES && !self.postprocess.contains(&p) {
            return Err(FeatureError::Capacity("postprocess positions"));
        }
        if self.postprocess.insert(p) {
            self.post_undo.push(p);
        }
        Ok(())
    }
    pub(in crate::worldgen_features) fn discard(&mut self) {
        self.writes.clear();
        self.postprocess.clear();
        self.effects.clear();
        self.write_undo.clear();
        self.post_undo.clear();
    }
    pub(in crate::worldgen_features) fn commit(&mut self) -> FeatureResult<(usize, usize)> {
        for (&p, &id) in &self.writes {
            self.data.state(id)?;
            self.data.state(self.region.state_at(p)?)?;
            if self.region.contains_entity(p)? {
                return Err(FeatureError::BlockEntity(p));
            }
        }
        for &p in &self.postprocess {
            self.region.state_at(p)?;
        }
        let count = self.writes.len();
        let effects = self.postprocess.len();
        for (p, id) in std::mem::take(&mut self.writes) {
            // All keys were checked under this exclusive region borrow.
            let c = self
                .region
                .chunks
                .get_mut(&p.chunk())
                .ok_or(FeatureError::MissingChunk(p.chunk()))?;
            let (x, z) = p.local();
            c.set_block(x, p.y, z, id);
        }
        self.region.postprocess.append(&mut self.postprocess);
        self.region.effects.append(&mut self.effects);
        self.write_undo.clear();
        self.post_undo.clear();
        Ok((count, effects))
    }
}

pub(in crate::worldgen_features) fn height_at(
    tx: &FeatureTxn<'_, '_>,
    p: Pos,
    kind: &str,
) -> FeatureResult<i32> {
    if let "WORLD_SURFACE_WG" | "OCEAN_FLOOR_WG" = kind {
        let heights = tx
            .region
            .worldgen_heights
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (x, z) = p.local();
        let y = if kind == "OCEAN_FLOOR_WG" {
            heights.ocean_floor(x, z)
        } else {
            heights.world_surface(x, z)
        };
        return Ok(y.max(tx.region.build_height.start));
    }
    // The integrated pinned 35,723-state LUT supplies these exact vanilla
    // heightmap predicates. Scan the same staged postimage as the feature.
    let kind =
        HeightmapKind::from_name(kind).ok_or_else(|| missing(format!("heightmap {kind}")))?;
    if tx.writes.is_empty() {
        let chunk = tx
            .region
            .chunks
            .get(&p.chunk())
            .ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let (lx, lz) = p.local();
        let xz_off = (lz << 4) | lx;
        let min_y = tx.region.build_height.start;
        let max_y = tx.region.build_height.end;
        let min_sec = (min_y >> 4) - MIN_SECTION_Y;
        let max_sec = ((max_y - 1) >> 4) - MIN_SECTION_Y;
        for sec_idx in (min_sec..=max_sec).rev() {
            let sec_base_y = (sec_idx + MIN_SECTION_Y) << 4;
            match &chunk.sections[sec_idx as usize].blocks {
                crate::anvil::DecodedBlockSection::Uniform(id) => {
                    let id = *id;
                    tx.data.state(id)?;
                    if kind
                        .matches_state(id)
                        .ok_or_else(|| missing(format!("heightmap state {id}")))?
                    {
                        return Ok((sec_base_y + 15).min(max_y - 1) + 1);
                    }
                }
                crate::anvil::DecodedBlockSection::Dense(arr) => {
                    let top_ly = ((max_y - 1) - sec_base_y).min(15) as usize;
                    let bot_ly = (min_y - sec_base_y).max(0) as usize;
                    for ly in (bot_ly..=top_ly).rev() {
                        let id = arr[(ly << 8) | xz_off];
                        tx.data.state(id)?;
                        if kind
                            .matches_state(id)
                            .ok_or_else(|| missing(format!("heightmap state {id}")))?
                        {
                            return Ok(sec_base_y + ly as i32 + 1);
                        }
                    }
                }
            }
        }
        return Ok(min_y);
    }
    for y in tx.region.build_height.clone().rev() {
        let id = tx.read(Pos::new(p.x, y, p.z))?;
        if kind
            .matches_state(id)
            .ok_or_else(|| missing(format!("heightmap state {id}")))?
        {
            return Ok(y + 1);
        }
    }
    Ok(tx.region.build_height.start)
}
