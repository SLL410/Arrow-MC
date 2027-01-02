use super::*;

/// Six sampled climate coordinates plus the seventh fixed-zero comparison
/// coordinate for the ParameterPoint offset. The reference quantizer
/// multiplies in f32 before truncating toward zero.
pub fn quantize_climate_coordinate(value: f32) -> i64 {
    (value * 10_000.0) as i64
}
pub(super) type ClimateBounds = [(i64, i64); 7];
#[derive(Debug)]
pub(super) struct ClimateLeaf {
    bounds: ClimateBounds,
    biome: String,
}
#[derive(Debug)]
pub(super) struct ClimateNode {
    bounds: ClimateBounds,
    branch: ClimateBranch,
}
#[derive(Debug)]
pub(super) enum ClimateBranch {
    Leaf(usize),
    Children(Vec<ClimateNode>),
}
pub(super) fn climate_bounds<'a>(
    mut spaces: impl Iterator<Item = &'a ClimateBounds>,
) -> AssetResult<ClimateBounds> {
    let mut out = *spaces
        .next()
        .ok_or_else(|| invalid("empty climate tree branch"))?;
    for bounds in spaces {
        for (target, input) in out.iter_mut().zip(bounds) {
            target.0 = target.0.min(input.0);
            target.1 = target.1.max(input.1);
        }
    }
    Ok(out)
}
pub(super) fn climate_sort_key(bounds: &ClimateBounds, axis: usize, absolute: bool) -> [i64; 7] {
    std::array::from_fn(|i| {
        let (lo, hi) = bounds[(axis + i) % 7];
        let center = (lo + hi) / 2;
        if absolute { center.abs() } else { center }
    })
}
pub(super) fn climate_cost(bounds: &ClimateBounds) -> i64 {
    bounds.iter().map(|(lo, hi)| hi - lo).sum()
}
pub(super) fn climate_distance(bounds: &ClimateBounds, target: &[i64; 7]) -> AssetResult<i64> {
    // The actual climate register uses long squared distance. Reject overflow
    // rather than returning a biome unrelated to a malformed query.
    let mut total = 0i64;
    for ((lo, hi), &p) in bounds.iter().zip(target) {
        let upper = p
            .checked_sub(*hi)
            .ok_or_else(|| invalid("climate distance overflow"))?;
        let lower = lo
            .checked_sub(p)
            .ok_or_else(|| invalid("climate distance overflow"))?;
        let d = upper.max(lower).max(0);
        total = total
            .checked_add(
                d.checked_mul(d)
                    .ok_or_else(|| invalid("climate squared distance overflow"))?,
            )
            .ok_or_else(|| invalid("climate summed distance overflow"))?;
    }
    Ok(total)
}
impl ClimateNode {
    fn build(leaves: &[ClimateLeaf], mut ids: Vec<usize>) -> AssetResult<Self> {
        const FANOUT: usize = 19;
        let bounds = climate_bounds(ids.iter().map(|&i| &leaves[i].bounds))?;
        if ids.len() == 1 {
            return Ok(Self {
                bounds,
                branch: ClimateBranch::Leaf(ids[0]),
            });
        }
        if ids.len() <= FANOUT {
            ids.sort_by_key(|&i| {
                leaves[i]
                    .bounds
                    .iter()
                    .map(|(lo, hi)| ((lo + hi) / 2).abs())
                    .sum::<i64>()
            });
            return Ok(Self {
                bounds,
                branch: ClimateBranch::Children(
                    ids.into_iter()
                        .map(|i| Self {
                            bounds: leaves[i].bounds,
                            branch: ClimateBranch::Leaf(i),
                        })
                        .collect(),
                ),
            });
        }
        // The reference bucket size is the largest fanout power strictly
        // below N (its log formula uses N - 0.01). Integer computation
        // avoids rounding at exact powers of 19.
        let mut size = 1usize;
        while size <= (ids.len() - 1) / FANOUT {
            size *= FANOUT;
        }
        let mut best_cost = i64::MAX;
        let mut best_axis = 0usize;
        let mut best = Vec::<(ClimateBounds, Vec<usize>)>::new();
        for axis in 0..7 {
            // Stable, cyclic comparisons are needed for equal-range rows.
            ids.sort_by_key(|&i| climate_sort_key(&leaves[i].bounds, axis, false));
            let mut buckets = Vec::new();
            let mut cost = 0i64;
            for chunk in ids.chunks(size) {
                let space = climate_bounds(chunk.iter().map(|&i| &leaves[i].bounds))?;
                cost += climate_cost(&space);
                buckets.push((space, chunk.to_vec()));
            }
            if cost < best_cost {
                best_cost = cost;
                best_axis = axis;
                best = buckets;
            }
        }
        best.sort_by_key(|(space, _)| climate_sort_key(space, best_axis, true));
        let children = best
            .into_iter()
            .map(|(_, ids)| Self::build(leaves, ids))
            .collect::<AssetResult<Vec<_>>>()?;
        Ok(Self {
            bounds,
            branch: ClimateBranch::Children(children),
        })
    }
    #[inline(always)]
    fn distance_fast(bounds: &ClimateBounds, target: &[i64; 7]) -> i64 {
        let mut total = 0i64;
        let mut i = 0;
        while i < 7 {
            let (lo, hi) = bounds[i];
            let p = target[i];
            let d = (p - hi).max(lo - p).max(0);
            total += d * d;
            i += 1;
        }
        total
    }
    fn nearest_fast(&self, target: &[i64; 7], best: &mut (usize, i64)) {
        let bound = Self::distance_fast(&self.bounds, target);
        if bound >= best.1 {
            return;
        }
        match &self.branch {
            ClimateBranch::Leaf(i) => {
                *best = (*i, bound);
            }
            ClimateBranch::Children(children) => {
                for child in children {
                    child.nearest_fast(target, best);
                }
            }
        }
    }
    fn any_within(
        &self,
        target: &[i64; 7],
        distance: i64,
        matches: &mut impl FnMut(usize) -> bool,
    ) -> bool {
        if Self::distance_fast(&self.bounds, target) > distance {
            return false;
        }
        match &self.branch {
            ClimateBranch::Leaf(i) => matches(*i),
            ClimateBranch::Children(children) => children
                .iter()
                .any(|child| child.any_within(target, distance, matches)),
        }
    }
    fn nearest(&self, target: &[i64; 7], best: &mut Option<(usize, i64)>) -> AssetResult<()> {
        let bound = climate_distance(&self.bounds, target)?;
        if best.is_some_and(|(_, d)| bound >= d) {
            return Ok(());
        }
        match &self.branch {
            ClimateBranch::Leaf(i) => {
                *best = Some((*i, bound));
            }
            ClimateBranch::Children(children) => {
                for child in children {
                    child.nearest(target, best)?;
                }
            }
        }
        Ok(())
    }
}
/// The 26.3 MultiNoise climate index over the actual 7,594 pinned rows.
/// Six climate coordinates are input; an offset interval participates in the
/// squared-distance comparison as the seventh axis.
#[derive(Debug)]
pub struct BiomeClimateTree {
    leaves: Vec<ClimateLeaf>,
    root: ClimateNode,
}
impl BiomeClimateTree {
    pub fn from_assets(assets: &WorldgenAssets) -> AssetResult<Self> {
        checked(
            assets.biome_parameters.len() == 7594,
            "official Overworld climate entry count mismatch",
        )?;
        let mut leaves = Vec::with_capacity(assets.biome_parameters.len());
        for p in &assets.biome_parameters {
            checked(
                assets.biomes.contains_key(&p.biome),
                "climate row references unknown biome",
            )?;
            let ranges = [
                p.temperature,
                p.humidity,
                p.continentalness,
                p.erosion,
                p.depth,
                p.weirdness,
                ClimateRange {
                    min: p.offset,
                    max: p.offset,
                },
            ];
            let mut bounds = [(0, 0); 7];
            for (bound, r) in bounds.iter_mut().zip(ranges) {
                checked(
                    r.min.is_finite() && r.max.is_finite() && r.min <= r.max,
                    "invalid climate interval",
                )?;
                let a = quantize_climate_coordinate(r.min as f32);
                let b = quantize_climate_coordinate(r.max as f32);
                // Loaded official intervals are in [-1.2,1.1]; reject
                // hostile modified in-memory params before arithmetic.
                checked(
                    a >= -20_000 && b <= 20_000,
                    "climate parameter outside supported physical registry range",
                )?;
                *bound = (a, b);
            }
            leaves.push(ClimateLeaf {
                bounds,
                biome: p.biome.clone(),
            });
        }
        let root = ClimateNode::build(&leaves, (0..leaves.len()).collect())?;
        Ok(Self { leaves, root })
    }
    pub fn entry_count(&self) -> usize {
        self.leaves.len()
    }
    #[inline(always)]
    pub(super) fn biome_name(&self, idx: usize) -> &str {
        &self.leaves[idx].biome
    }
    /// Use one explicit cursor per sampling traversal. Vanilla retains the
    /// last result per thread; equal distances preserve that prior leaf.
    /// A cursor avoids sharing order-dependent tie state between threads.
    pub fn cursor(&self) -> BiomeClimateCursor<'_> {
        BiomeClimateCursor {
            tree: self,
            last: None,
        }
    }
}
pub struct BiomeClimateCursor<'a> {
    tree: &'a BiomeClimateTree,
    last: Option<usize>,
}
impl<'a> BiomeClimateCursor<'a> {
    /// Order: temperature, humidity (vegetation), continentalness, erosion,
    /// depth, weirdness (ridges); all are actual world density outputs.
    pub(super) fn find_index(&mut self, coordinates: [f32; 6]) -> AssetResult<usize> {
        checked(
            coordinates.iter().all(|v| v.is_finite()),
            "nonfinite climate query",
        )?;
        let mut target = [0i64; 7];
        for (out, v) in target.iter_mut().zip(coordinates) {
            *out = quantize_climate_coordinate(v);
        }
        let safe_fast = target
            .iter()
            .all(|&v| (-100_000_000..=100_000_000).contains(&v));
        let idx = if safe_fast {
            let mut best = if let Some(i) = self.last {
                (
                    i,
                    ClimateNode::distance_fast(&self.tree.leaves[i].bounds, &target),
                )
            } else {
                (usize::MAX, i64::MAX)
            };
            self.tree.root.nearest_fast(&target, &mut best);
            checked(best.0 != usize::MAX, "empty climate search")?;
            best.0
        } else {
            let mut best = self
                .last
                .map(|i| climate_distance(&self.tree.leaves[i].bounds, &target).map(|d| (i, d)))
                .transpose()?;
            self.tree.root.nearest(&target, &mut best)?;
            best.ok_or_else(|| invalid("empty climate search"))?.0
        };
        self.last = Some(idx);
        Ok(idx)
    }
    /// Like [`Self::find_index`], but `None` when a different biome is equally
    /// close: that result depends on the query order, so the caller must keep it.
    pub(super) fn find_index_untied(
        &mut self,
        coordinates: [f32; 6],
    ) -> AssetResult<Option<usize>> {
        let idx = self.find_index(coordinates)?;
        let mut target = [0i64; 7];
        for (out, v) in target.iter_mut().zip(coordinates) {
            *out = quantize_climate_coordinate(v);
        }
        if !target
            .iter()
            .all(|&v| (-100_000_000..=100_000_000).contains(&v))
        {
            return Ok(None);
        }
        let leaves = &self.tree.leaves;
        let distance = ClimateNode::distance_fast(&leaves[idx].bounds, &target);
        let tied = self.tree.root.any_within(&target, distance, &mut |i| {
            leaves[i].biome != leaves[idx].biome
        });
        Ok((!tied).then_some(idx))
    }
    /// The leaf that wins the next tie.
    pub(super) fn tie_leaf(&self) -> Option<usize> {
        self.last
    }
    pub(super) fn set_tie_leaf(&mut self, leaf: Option<usize>) {
        self.last = leaf;
    }
    pub fn find(&mut self, coordinates: [f32; 6]) -> AssetResult<&'a str> {
        let idx = self.find_index(coordinates)?;
        Ok(&self.tree.leaves[idx].biome)
    }
}
