//! Hot-path chunk generation pipeline (biomes, noise cells, aquifers, carving, surface).

use super::cache::ChunkGenWorkspace;
use super::*;

impl<'a> OverworldGenerator<'a> {
    pub(super) fn gen_stages_ws(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
        carve: bool,
        ws: &mut ChunkGenWorkspace,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        let [bx, bz] = aq_coords(chunk_x, chunk_z)?;
        let mut chunk = crate::anvil::DecodedChunk::empty(chunk_x, chunk_z);
        let d_scratch = ws
            .density
            .take()
            .unwrap_or_else(|| DensityScratch::new(self.graph.node_count()));
        let mut d = DensityCursor::from_scratch(&self.graph, beardifier, d_scratch);
        let mut climates = self.climate.cursor();
        let qbx = bx.div_euclid(4);
        let qbz = bz.div_euclid(4);
        let cache = &mut ws.biome_cache;
        cache.reset(qbx, qbz);
        let fast_2d_climate = d.is_climate_2d();
        let mut climate_2d_grid = [[0.0f32; 5]; 16];
        if fast_2d_climate {
            for x in 0..4usize {
                let gx = (qbx + x as i32).wrapping_mul(4);
                for z in 0..4usize {
                    let gz = (qbz + z as i32).wrapping_mul(4);
                    climate_2d_grid[(x << 2) | z] = d.climate_sample_2d(gx, gz);
                }
            }
        }
        for (section, sec) in chunk.sections.iter_mut().enumerate() {
            let mut palette = Vec::<String>::new();
            let mut palette_idx = Vec::<usize>::new();
            let mut indices = [0u8; 64];
            let qby = section as i32 * 4 - 16;
            for x in 0..4usize {
                let gx = (qbx + x as i32).wrapping_mul(4);
                for y in 0..4usize {
                    let gy = (qby + y as i32).wrapping_mul(4);
                    for z in 0..4usize {
                        let bidx = if fast_2d_climate {
                            let c2d = climate_2d_grid[(x << 2) | z];
                            let gz = (qbz + z as i32).wrapping_mul(4);
                            let depth = d.climate_depth(gx, gy, gz);
                            climates.find_index([c2d[0], c2d[1], c2d[2], c2d[3], depth, c2d[4]])?
                        } else {
                            let p = [qbx + x as i32, qby + y as i32, qbz + z as i32];
                            self.quart_biome_idx(&mut d, &mut climates, p)?
                        };
                        cache.set_interior(
                            x,
                            section * 4 + y,
                            z,
                            bidx,
                            self.climate_to_material_biome[bidx],
                        );
                        let id = if let Some(pos) = palette_idx.iter().position(|&k| k == bidx) {
                            pos as u8
                        } else {
                            let name = self.climate.biome_name(bidx);
                            if let Some(pos) = palette.iter().position(|s| s == name) {
                                pos as u8
                            } else {
                                let i = u8::try_from(palette.len())
                                    .map_err(|_| invalid("biome palette exceeds quart volume"))?;
                                palette.push(name.to_owned());
                                palette_idx.push(bidx);
                                i
                            }
                        };
                        indices[crate::types::section_biome_index(x, y, z)] = id;
                    }
                }
            }
            sec.biomes = if palette.len() == 1 {
                crate::anvil::DecodedBiomeSection::Uniform(palette.remove(0))
            } else {
                crate::anvil::DecodedBiomeSection::Paletted { palette, indices }
            };
        }
        let aquifer = ws
            .aquifer
            .get_or_insert_with(|| NoiseBasedAquifer::new_empty(&self.aquifer_config));
        aquifer.reset_for_chunk(&self.aquifer_config, [bx, bz], &mut d)?;
        let scratch = &mut ws.scratch;
        scratch.reset();
        let initial_fluids = &mut ws.initial_fluids;
        initial_fluids.clear();
        let mut cell_densities = [0.0f32; 128];
        let fast_top = d.final_fast_top();
        let corner_grid = &mut ws.corner_grid;
        let noodle_grid = &mut ws.noodle_grid;
        match fast_top {
            FinalDensityFastTop::Interp(input)
            | FinalDensityFastTop::SqueezeInterp(input)
            | FinalDensityFastTop::SqueezeAddBeardifier(input) => {
                d.fill_corner_grid(bx, bz, input, corner_grid);
            }
            FinalDensityFastTop::OverworldNoodleBeardifier {
                terrain_input,
                noodle_toggle,
                ..
            } => {
                d.fill_corner_grid(bx, bz, terrain_input, corner_grid);
                d.fill_corner_grid(bx, bz, noodle_toggle, noodle_grid);
            }
            FinalDensityFastTop::Generic => {}
        }
        for cx in 0..4usize {
            let cell_x = bx + (cx * 4) as i32;
            for cz in 0..4usize {
                let cell_z = bz + (cz * 4) as i32;
                let g00 = (cx * 5 + cz) * 49;
                let g10 = ((cx + 1) * 5 + cz) * 49;
                let g01 = (cx * 5 + (cz + 1)) * 49;
                let g11 = ((cx + 1) * 5 + (cz + 1)) * 49;
                for cy in 0..48usize {
                    let cell_y = -64 + (cy * 8) as i32;
                    match fast_top {
                        FinalDensityFastTop::Interp(_)
                        | FinalDensityFastTop::SqueezeInterp(_)
                        | FinalDensityFastTop::SqueezeAddBeardifier(_) => {
                            let c = [
                                corner_grid[g00 + cy],
                                corner_grid[g10 + cy],
                                corner_grid[g00 + cy + 1],
                                corner_grid[g10 + cy + 1],
                                corner_grid[g01 + cy],
                                corner_grid[g11 + cy],
                                corner_grid[g01 + cy + 1],
                                corner_grid[g11 + cy + 1],
                            ];
                            d.fill_cell_corners(
                                fast_top,
                                c,
                                cell_x,
                                cell_y,
                                cell_z,
                                &mut cell_densities,
                            );
                        }
                        FinalDensityFastTop::OverworldNoodleBeardifier {
                            noodle_thickness,
                            noodle_ridge_a,
                            noodle_ridge_b,
                            noodle_min,
                            noodle_max,
                            noodle_in_range,
                            noodle_mul,
                            ..
                        } => {
                            let tc = [
                                corner_grid[g00 + cy],
                                corner_grid[g10 + cy],
                                corner_grid[g00 + cy + 1],
                                corner_grid[g10 + cy + 1],
                                corner_grid[g01 + cy],
                                corner_grid[g11 + cy],
                                corner_grid[g01 + cy + 1],
                                corner_grid[g11 + cy + 1],
                            ];
                            let nc = [
                                noodle_grid[g00 + cy],
                                noodle_grid[g10 + cy],
                                noodle_grid[g00 + cy + 1],
                                noodle_grid[g10 + cy + 1],
                                noodle_grid[g01 + cy],
                                noodle_grid[g11 + cy],
                                noodle_grid[g01 + cy + 1],
                                noodle_grid[g11 + cy + 1],
                            ];
                            d.fill_noodle_cell(
                                tc,
                                nc,
                                [noodle_thickness, noodle_ridge_a, noodle_ridge_b],
                                [noodle_min, noodle_max, noodle_in_range, noodle_mul],
                                [cell_x, cell_y, cell_z],
                                &mut cell_densities,
                            );
                        }
                        FinalDensityFastTop::Generic => {
                            d.fill_final_cell(cell_x, cell_y, cell_z, &mut cell_densities);
                        }
                    }
                    for lx in 0..4usize {
                        let x = cx * 4 + lx;
                        let gx = cell_x + lx as i32;
                        for lz in 0..4usize {
                            let z = cz * 4 + lz;
                            let gz = cell_z + lz as i32;
                            let col = (x << 4) | z;
                            let col_base = col * 384;
                            for ly in 0..8usize {
                                let y = cell_y + ly as i32;
                                let value = cell_densities[(lx << 5) | (lz << 3) | ly];
                                if value > 0.0 && value.is_finite() {
                                    scratch.blocks[col_base + (y + 64) as usize] = self.stone;
                                    if y > scratch.top_y[col] {
                                        scratch.top_y[col] = y;
                                    }
                                    continue;
                                }
                                let sample = aquifer.compute_in_bounds(&mut d, gx, y, gz, value)?;
                                let state = sample.block_override.unwrap_or(self.stone);
                                scratch.blocks[col_base + (y + 64) as usize] = state;
                                if !self.is_air_fast(state) && y > scratch.top_y[col] {
                                    scratch.top_y[col] = y;
                                }
                                if sample.schedule_fluid_update && self.has_fluid_fast(state) {
                                    initial_fluids.push([gx, y, gz]);
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut fluid_updates: BTreeSet<[i32; 3]> = initial_fluids.iter().copied().collect();
        let mat_scratch = &mut ws.mat_scratch;
        let res = (|| -> Result<(), WorldgenError> {
            self.apply_materials(
                chunk_x,
                chunk_z,
                scratch,
                &mut d,
                &mut climates,
                cache,
                mat_scratch,
                &mut fluid_updates,
            )?;
            if carve {
                let mask = if let Some(carvers) = &self.uniform_carvers {
                    crate::worldgen_p1::overworld_mask_uniform(
                        self.seed, -64, 384, carvers, chunk_x, chunk_z,
                    )?
                } else {
                    crate::worldgen_p1::generate_overworld_carving_mask(self, chunk_x, chunk_z)?
                };
                self.apply_carving_mask(
                    chunk_x,
                    chunk_z,
                    scratch,
                    &mask,
                    aquifer,
                    CarvingCursors {
                        density: &mut d,
                        climate: &mut climates,
                    },
                    cache,
                    &mut fluid_updates,
                )?;
            }
            scratch.write_to_chunk(&mut chunk);
            Ok(())
        })();
        ws.density = Some(d.into_scratch());
        res?;
        Ok(GeneratedOverworldChunk {
            chunk,
            fluid_updates,
        })
    }
}
