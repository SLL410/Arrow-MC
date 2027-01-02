use super::*;

/// Chunk-local evaluator state, not shared between concurrent generation.
/// The explicit cache nodes are reused across points in the same traversal,
/// with irrelevant dimensions collapsed. Interpolation reuses its exact
/// corner lattice; it never replaces the official inner density graph.
#[derive(Clone, Copy, Default)]
pub(super) struct LastCellEntry {
    pub(super) base: [i32; 3],
    pub(super) corners: [f32; 8],
    pub(super) valid: bool,
}

#[inline(always)]
pub(in crate::worldgen) fn fast_rem_euclid(v: i32, cell: i32) -> i32 {
    if cell > 0 && (cell & (cell - 1)) == 0 {
        v & (cell - 1)
    } else {
        v.rem_euclid(cell)
    }
}

#[inline(always)]
pub(in crate::worldgen) fn squeeze_f32(v: f32) -> f32 {
    let q = density_clamp(v, -1.0, 1.0);
    q / 2.0 - q * q * q / 24.0
}

#[derive(Clone, Copy)]
pub(super) struct Col49Entry {
    x: i32,
    z: i32,
    pub(super) valid: bool,
    vals: [f32; 49],
}
impl Default for Col49Entry {
    fn default() -> Self {
        Self {
            x: 0,
            z: 0,
            valid: false,
            vals: [0.0; 49],
        }
    }
}

pub(in crate::worldgen) struct DensityScratch {
    pub(super) last_cache: Vec<LastNodeEntry>,
    pub(super) last_cell: Vec<LastCellEntry>,
    pub(super) cache: NodeCoordCache,
    pub(super) corners: NodeCoordCache,
    pub(super) blended_cols: Vec<Col49Entry>,
    pub(super) noise_cols: Vec<Col49Entry>,
}
impl DensityScratch {
    pub(in crate::worldgen) fn new(node_count: usize) -> Self {
        Self {
            last_cache: vec![LastNodeEntry::default(); node_count],
            last_cell: vec![LastCellEntry::default(); node_count],
            cache: NodeCoordCache::with_capacity(4096),
            corners: NodeCoordCache::with_capacity(4096),
            blended_cols: Vec::new(),
            noise_cols: Vec::new(),
        }
    }
    pub(in crate::worldgen) fn prepare(
        &mut self,
        node_count: usize,
        blended_count: usize,
        noise_col_count: usize,
    ) {
        if self.last_cache.len() != node_count {
            self.last_cache.resize(node_count, LastNodeEntry::default());
        }
        for e in &mut self.last_cache {
            e.valid = false;
        }
        if self.last_cell.len() != node_count {
            self.last_cell.resize(node_count, LastCellEntry::default());
        }
        for e in &mut self.last_cell {
            e.valid = false;
        }
        if self.blended_cols.len() != blended_count {
            self.blended_cols
                .resize(blended_count, Col49Entry::default());
        }
        for e in &mut self.blended_cols {
            e.valid = false;
        }
        if self.noise_cols.len() != noise_col_count {
            self.noise_cols
                .resize(noise_col_count, Col49Entry::default());
        }
        for e in &mut self.noise_cols {
            e.valid = false;
        }
        self.cache.clear();
        self.corners.clear();
    }
}

pub struct DensityCursor<'a> {
    pub(super) graph: &'a CompiledDensityGraph,
    pub(super) beardifier: Option<&'a crate::worldgen_p1::BeardifierDensity>,
    pub(super) last_cache: Vec<LastNodeEntry>,
    pub(super) last_cell: Vec<LastCellEntry>,
    pub(super) cache: NodeCoordCache,
    pub(super) corners: NodeCoordCache,
    pub(super) blended_cols: Vec<Col49Entry>,
    pub(super) noise_cols: Vec<Col49Entry>,
    pub(super) col_49_mode: bool,
}
impl<'a> DensityCursor<'a> {
    pub(in crate::worldgen) fn from_scratch(
        graph: &'a CompiledDensityGraph,
        beardifier: Option<&'a crate::worldgen_p1::BeardifierDensity>,
        mut scratch: DensityScratch,
    ) -> Self {
        scratch.prepare(
            graph.nodes.len(),
            graph.blended.len(),
            graph.noise_col49_count,
        );
        Self {
            graph,
            beardifier,
            last_cache: scratch.last_cache,
            last_cell: scratch.last_cell,
            cache: scratch.cache,
            corners: scratch.corners,
            blended_cols: scratch.blended_cols,
            noise_cols: scratch.noise_cols,
            col_49_mode: false,
        }
    }
    pub(in crate::worldgen) fn into_scratch(self) -> DensityScratch {
        DensityScratch {
            last_cache: self.last_cache,
            last_cell: self.last_cell,
            cache: self.cache,
            corners: self.corners,
            blended_cols: self.blended_cols,
            noise_cols: self.noise_cols,
        }
    }
}
pub(in crate::worldgen) fn density_min(a: f32, b: f32) -> f32 {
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
pub(in crate::worldgen) fn density_max(a: f32, b: f32) -> f32 {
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
pub(in crate::worldgen) fn density_clamp(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo { lo } else { density_min(x, hi) }
}
pub(in crate::worldgen) fn density_round(v: f32, mode: DensityRound) -> f32 {
    match mode {
        DensityRound::Ceil => v.ceil(),
        DensityRound::Floor => v.floor(),
        DensityRound::Round => ((f64::from(v) + 0.5).floor() as i32) as f32,
        DensityRound::Truncate => v.trunc(),
    }
}
pub(in crate::worldgen) fn density_floor_mod(a: i32, b: i32) -> i32 {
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
    pub(in crate::worldgen) fn eval_id(&mut self, id: DensityNodeId, p: [i32; 3]) -> f32 {
        self.eval(id, p)
    }
    #[inline(always)]
    pub(in crate::worldgen) fn final_density(&mut self, x: i32, y: i32, z: i32) -> f32 {
        self.eval(self.graph.router_ids.final_density, [x, y, z])
    }
    #[inline(always)]
    pub(in crate::worldgen) fn is_climate_2d(&self) -> bool {
        let r = self.graph.router_ids;
        (self.graph.nodes[r.temperature].axes & 2) == 0
            && (self.graph.nodes[r.vegetation].axes & 2) == 0
            && (self.graph.nodes[r.continents].axes & 2) == 0
            && (self.graph.nodes[r.erosion].axes & 2) == 0
            && (self.graph.nodes[r.ridges].axes & 2) == 0
    }
    #[inline(always)]
    pub(in crate::worldgen) fn climate_sample_2d(&mut self, x: i32, z: i32) -> [f32; 5] {
        let r = self.graph.router_ids;
        let p = [x, 0, z];
        [
            self.eval(r.temperature, p),
            self.eval(r.vegetation, p),
            self.eval(r.continents, p),
            self.eval(r.erosion, p),
            self.eval(r.ridges, p),
        ]
    }
    #[inline(always)]
    pub(in crate::worldgen) fn climate_depth(&mut self, x: i32, y: i32, z: i32) -> f32 {
        self.eval(self.graph.router_ids.depth, [x, y, z])
    }
    #[inline(always)]
    pub(in crate::worldgen) fn climate_sample(&mut self, x: i32, y: i32, z: i32) -> [f32; 6] {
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
    pub(in crate::worldgen) fn aquifer_barrier(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
    ) -> AssetResult<f32> {
        let id = self.aq_ids()?.barrier;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn aquifer_exclusion(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
    ) -> AssetResult<f32> {
        let id = self.aq_ids()?.exclusion;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn aquifer_floodedness(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
    ) -> AssetResult<f32> {
        let id = self.aq_ids()?.fluid_level_floodedness;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn aquifer_spread(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
    ) -> AssetResult<f32> {
        let id = self.aq_ids()?.fluid_level_spread;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn aquifer_lava(&mut self, x: i32, y: i32, z: i32) -> AssetResult<f32> {
        let id = self.aq_ids()?.lava;
        Ok(self.eval(id, [x, y, z]))
    }
    #[inline(always)]
    pub(in crate::worldgen) fn aquifer_surface_level(
        &mut self,
        x: i32,
        z: i32,
    ) -> AssetResult<f32> {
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
    pub(super) fn axis_key(&self, id: DensityNodeId, mut p: [i32; 3]) -> [i32; 3] {
        let mask = self.graph.nodes[id].axes;
        for (i, v) in p.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                *v = 0;
            }
        }
        p
    }
    #[inline(always)]
    pub(super) fn vertex(&mut self, id: DensityNodeId, p: [i32; 3]) -> f32 {
        let pos = self.axis_key(id, p);
        if let Some(v) = self.corners.get(id, pos) {
            return v;
        }
        let result = self.eval(id, p);
        self.corners.insert(id, pos, result);
        result
    }
    pub(super) fn eval(&mut self, id: DensityNodeId, p: [i32; 3]) -> f32 {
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
                let mask = self.graph.nodes[id].axes;
                let pos = [
                    if mask & 1 != 0 { p[0] } else { 0 },
                    if mask & 2 != 0 { p[1] } else { 0 },
                    if mask & 4 != 0 { p[2] } else { 0 },
                ];
                let last = self.last_cache[id];
                if last.valid && last.pos == pos {
                    return last.val;
                }
                let use_table = (mask & 2) == 0
                    || ((pos[0] & 3) == 0 && (pos[1] & 7) == 0 && (pos[2] & 3) == 0);
                if use_table && let Some(v) = self.cache.get(id, pos) {
                    self.last_cache[id] = LastNodeEntry {
                        pos,
                        val: v,
                        valid: true,
                    };
                    return v;
                }
                let v = self.eval(*input, p);
                if use_table {
                    self.cache.insert(id, pos, v);
                }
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
                if self.col_49_mode && p[1] >= -64 && p[1] <= 320 && ((p[1] + 64) & 7) == 0 {
                    let slot = self.graph.noise_col49_slot[id];
                    if slot != u16::MAX {
                        let entry = &mut self.noise_cols[slot as usize];
                        if !entry.valid || entry.x != p[0] || entry.z != p[2] {
                            self.graph.noises[*noise].sample_y_grid_49(
                                f64::from(p[0]) * *xz,
                                f64::from(p[2]) * *xz,
                                *y,
                                &mut entry.vals,
                            );
                            entry.x = p[0];
                            entry.z = p[2];
                            entry.valid = true;
                        }
                        return entry.vals[((p[1] + 64) >> 3) as usize];
                    }
                }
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
            CompiledDensityOp::Blended(n) => {
                if self.col_49_mode && p[1] >= -64 && p[1] <= 320 && ((p[1] + 64) & 7) == 0 {
                    let entry = &mut self.blended_cols[*n];
                    if !entry.valid || entry.x != p[0] || entry.z != p[2] {
                        self.graph.blended[*n].sample_y_grid_49(p[0], p[2], &mut entry.vals);
                        entry.x = p[0];
                        entry.z = p[2];
                        entry.valid = true;
                    }
                    return entry.vals[((p[1] + 64) >> 3) as usize];
                }
                self.graph.blended[*n].sample(p[0], p[1], p[2])
            }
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
