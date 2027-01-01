//! Hot-path 4x8x4 cell interpolation and chunk corner-grid density evaluators.

use super::eval::{density_max, density_min, squeeze_f32};
use super::*;

impl<'a> DensityCursor<'a> {
    pub(in crate::worldgen) fn cell_corners_4x8x4(
        &mut self,
        input: DensityNodeId,
        bx: i32,
        by: i32,
        bz: i32,
    ) -> [f32; 8] {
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
    pub(in crate::worldgen) fn fill_final_cell(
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
    pub(in crate::worldgen) fn chunk_surface_level(&mut self, x: i32, z: i32) -> f32 {
        self.eval(self.graph.router_ids.chunk_surface_level, [x, 0, z])
    }
    #[inline(always)]
    pub(in crate::worldgen) fn final_fast_top(&self) -> FinalDensityFastTop {
        self.graph.final_fast_top
    }
    /// Evaluates the full 5x5x49 cell corner lattice of `input` for a chunk at `(bx, bz)`
    /// in `(ix, iz, iy)` column-major order so 2D `Cache` nodes hit `last_cache` 48/49 times.
    pub(in crate::worldgen) fn fill_corner_grid(
        &mut self,
        bx: i32,
        bz: i32,
        input: DensityNodeId,
        grid: &mut [f32; 5 * 5 * 49],
    ) {
        self.col_49_mode = true;
        for ix in 0..5usize {
            let x = bx.wrapping_add((ix * 4) as i32);
            for iz in 0..5usize {
                let z = bz.wrapping_add((iz * 4) as i32);
                let col_off = (ix * 5 + iz) * 49;
                for iy in 0..49usize {
                    let y = -64 + (iy * 8) as i32;
                    grid[col_off + iy] = self.eval(input, [x, y, z]);
                }
            }
        }
        self.col_49_mode = false;
    }
    #[inline]
    pub(in crate::worldgen) fn fill_cell_corners(
        &self,
        fast: FinalDensityFastTop,
        c: [f32; 8],
        bx: i32,
        by: i32,
        bz: i32,
        out: &mut [f32; 128],
    ) {
        const TX: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        const TY: [f32; 8] = [0.0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875];
        const TZ: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        match fast {
            FinalDensityFastTop::Interp(_) => {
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
            FinalDensityFastTop::SqueezeInterp(_) => {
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
            FinalDensityFastTop::SqueezeAddBeardifier(_) => {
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
                        if let Some(b) = beard {
                            for lz in 0..4usize {
                                let v = if lx == 0 && ly == 0 && lz == 0 {
                                    c[0]
                                } else {
                                    lerp_f32(TZ[lz], p0, p1)
                                };
                                out[(lx << 5) | (lz << 3) | ly] =
                                    squeeze_f32(v + b.sample(gx, gy, bz + lz as i32));
                            }
                        } else {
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
            }
            FinalDensityFastTop::OverworldNoodleBeardifier { .. }
            | FinalDensityFastTop::Generic => {}
        }
    }
    #[inline]
    pub(in crate::worldgen) fn fill_noodle_cell(
        &mut self,
        tc: [f32; 8],
        nc: [f32; 8],
        [noodle_thickness, noodle_ridge_a, noodle_ridge_b]: [DensityNodeId; 3],
        [noodle_min, noodle_max, noodle_in_range, noodle_mul]: [f32; 4],
        [bx, by, bz]: [i32; 3],
        out: &mut [f32; 128],
    ) {
        const TX: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        const TY: [f32; 8] = [0.0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875];
        const TZ: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
        let mut n_lo = f32::INFINITY;
        let mut n_hi = f32::NEG_INFINITY;
        for &v in &nc {
            if v < n_lo {
                n_lo = v;
            }
            if v > n_hi {
                n_hi = v;
            }
        }
        let all_in_range = n_lo >= noodle_min + 1.0e-4 && n_hi <= noodle_max - 1.0e-4;
        let beard = self.beardifier;
        if all_in_range && noodle_in_range > 0.5 {
            // Squeeze output is strictly <= 11/24 < 0.5, so min(squeeze(t), noodle_in_range) == squeeze(t).
            for lx in 0..4usize {
                let tx = TX[lx];
                let r00 = lerp_f32(tx, tc[0], tc[1]);
                let r01 = lerp_f32(tx, tc[2], tc[3]);
                let r10 = lerp_f32(tx, tc[4], tc[5]);
                let r11 = lerp_f32(tx, tc[6], tc[7]);
                let gx = bx + lx as i32;
                for ly in 0..8usize {
                    let ty = TY[ly];
                    let p0 = lerp_f32(ty, r00, r01);
                    let p1 = lerp_f32(ty, r10, r11);
                    let gy = by + ly as i32;
                    if let Some(b) = beard {
                        for lz in 0..4usize {
                            let tv = if lx == 0 && ly == 0 && lz == 0 {
                                tc[0]
                            } else {
                                lerp_f32(TZ[lz], p0, p1)
                            };
                            out[(lx << 5) | (lz << 3) | ly] =
                                squeeze_f32(tv) + b.sample(gx, gy, bz + lz as i32);
                        }
                    } else {
                        for lz in 0..4usize {
                            let tv = if lx == 0 && ly == 0 && lz == 0 {
                                tc[0]
                            } else {
                                lerp_f32(TZ[lz], p0, p1)
                            };
                            out[(lx << 5) | (lz << 3) | ly] = squeeze_f32(tv) + 0.0;
                        }
                    }
                }
            }
            return;
        }
        let thc = self.cell_corners_4x8x4(noodle_thickness, bx, by, bz);
        let rac = self.cell_corners_4x8x4(noodle_ridge_a, bx, by, bz);
        let rbc = self.cell_corners_4x8x4(noodle_ridge_b, bx, by, bz);
        for lx in 0..4usize {
            let tx = TX[lx];
            let tr00 = lerp_f32(tx, tc[0], tc[1]);
            let tr01 = lerp_f32(tx, tc[2], tc[3]);
            let tr10 = lerp_f32(tx, tc[4], tc[5]);
            let tr11 = lerp_f32(tx, tc[6], tc[7]);

            let nr00 = lerp_f32(tx, nc[0], nc[1]);
            let nr01 = lerp_f32(tx, nc[2], nc[3]);
            let nr10 = lerp_f32(tx, nc[4], nc[5]);
            let nr11 = lerp_f32(tx, nc[6], nc[7]);

            let thr00 = lerp_f32(tx, thc[0], thc[1]);
            let thr01 = lerp_f32(tx, thc[2], thc[3]);
            let thr10 = lerp_f32(tx, thc[4], thc[5]);
            let thr11 = lerp_f32(tx, thc[6], thc[7]);

            let rar00 = lerp_f32(tx, rac[0], rac[1]);
            let rar01 = lerp_f32(tx, rac[2], rac[3]);
            let rar10 = lerp_f32(tx, rac[4], rac[5]);
            let rar11 = lerp_f32(tx, rac[6], rac[7]);

            let rbr00 = lerp_f32(tx, rbc[0], rbc[1]);
            let rbr01 = lerp_f32(tx, rbc[2], rbc[3]);
            let rbr10 = lerp_f32(tx, rbc[4], rbc[5]);
            let rbr11 = lerp_f32(tx, rbc[6], rbc[7]);

            let gx = bx + lx as i32;
            for ly in 0..8usize {
                let ty = TY[ly];
                let tp0 = lerp_f32(ty, tr00, tr01);
                let tp1 = lerp_f32(ty, tr10, tr11);
                let np0 = lerp_f32(ty, nr00, nr01);
                let np1 = lerp_f32(ty, nr10, nr11);
                let thp0 = lerp_f32(ty, thr00, thr01);
                let thp1 = lerp_f32(ty, thr10, thr11);
                let rap0 = lerp_f32(ty, rar00, rar01);
                let rap1 = lerp_f32(ty, rar10, rar11);
                let rbp0 = lerp_f32(ty, rbr00, rbr01);
                let rbp1 = lerp_f32(ty, rbr10, rbr11);
                let gy = by + ly as i32;
                for lz in 0..4usize {
                    let tz = TZ[lz];
                    let origin = lx == 0 && ly == 0 && lz == 0;
                    let tv = if origin {
                        tc[0]
                    } else {
                        lerp_f32(tz, tp0, tp1)
                    };
                    let nv = if origin {
                        nc[0]
                    } else {
                        lerp_f32(tz, np0, np1)
                    };
                    let sq = squeeze_f32(tv);
                    let noodle_val = if nv >= noodle_min && nv < noodle_max {
                        noodle_in_range
                    } else {
                        let thv = if origin {
                            thc[0]
                        } else {
                            lerp_f32(tz, thp0, thp1)
                        };
                        let rav = if origin {
                            rac[0]
                        } else {
                            lerp_f32(tz, rap0, rap1)
                        };
                        let rbv = if origin {
                            rbc[0]
                        } else {
                            lerp_f32(tz, rbp0, rbp1)
                        };
                        thv + density_max(rav.abs(), rbv.abs()) * noodle_mul
                    };
                    let combined = density_min(sq, noodle_val);
                    let bval = beard.map_or(0.0, |b| b.sample(gx, gy, bz + lz as i32));
                    out[(lx << 5) | (lz << 3) | ly] = combined + bval;
                }
            }
        }
    }
}
