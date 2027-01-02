//! Hot-path lazy material rule and condition evaluator.

use super::compile::{MaterialConditionNode, MaterialRuleNode};
use super::*;

impl DimensionMaterialProgram {
    #[inline]
    pub(super) fn resolve_biome_idx<F>(
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        resolve_biome: &mut F,
    ) -> AssetResult<usize>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        if let Some(idx) = point.biome_idx {
            return Ok(idx);
        }
        let idx = resolve_biome(d)?;
        point.biome_idx = Some(idx);
        Ok(idx)
    }
    pub(super) fn condition_lazy<F>(
        &self,
        condition: &MaterialConditionNode,
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        scratch: Option<&mut MaterialEvalScratch>,
        resolve_biome: &mut F,
    ) -> AssetResult<bool>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        let [x, y, z] = point.pos;
        Ok(match condition {
            MaterialConditionNode::AboveSurface => y >= point.min_surface,
            MaterialConditionNode::Biome(set) => {
                if point.in_interior
                    && !point.interior_has_extra
                    && set.extra.is_empty()
                    && (set.mask & point.interior_biome_mask) == 0
                {
                    return Ok(false);
                }
                let idx = Self::resolve_biome_idx(point, d, resolve_biome)?;
                set.contains(idx)
            }
            MaterialConditionNode::Hole => point.surface_depth <= 0,
            MaterialConditionNode::Steep => point.gradient_x <= -4 || point.gradient_z >= 4,
            MaterialConditionNode::Temperature => {
                let idx = Self::resolve_biome_idx(point, d, resolve_biome)?;
                self.temperature
                    .temperature(&self.biome_defs[idx], x, y, z, self.sea)?
                    < 0.15
            }
            MaterialConditionNode::Noise {
                noise_idx,
                min,
                max,
                three_d,
            } => {
                let v = if !*three_d {
                    if let Some(sc) = scratch {
                        sc.col_2d_noise
                            .get_or_sample(&self.noises_vec, *noise_idx, x, z)
                    } else {
                        f64::from(self.noises_vec[*noise_idx].sample(
                            f64::from(x),
                            0.0,
                            f64::from(z),
                        ))
                    }
                } else {
                    f64::from(self.noises_vec[*noise_idx].sample(
                        f64::from(x),
                        f64::from(y),
                        f64::from(z),
                    ))
                };
                v >= *min && v <= *max
            }
            MaterialConditionNode::StoneDepth {
                ceiling,
                offset,
                add_depth,
                secondary,
            } => {
                let d_val = if *ceiling { point.below } else { point.above };
                let depth = if *add_depth { point.surface_depth } else { 0 };
                let extra = if *secondary == 0 {
                    0
                } else {
                    ((point.secondary + 1.0) / 2.0 * f64::from(*secondary)) as i32
                };
                d_val <= 1 + offset + depth + extra
            }
            MaterialConditionNode::Water {
                add_depth,
                offset,
                multiplier,
            } => {
                point.water_height == i32::MIN
                    || y + (if *add_depth { point.above } else { 0 })
                        >= point.water_height + offset + point.surface_depth * multiplier
            }
            MaterialConditionNode::Y {
                add_depth,
                anchor,
                multiplier,
            } => {
                y + (if *add_depth { point.above } else { 0 })
                    >= anchor + point.surface_depth * multiplier
            }
            MaterialConditionNode::Vertical {
                true_y,
                false_y,
                random,
            } => {
                if y <= *true_y {
                    true
                } else if y >= *false_y {
                    false
                } else {
                    let prob = 1.0 - (f64::from(y - true_y) / f64::from(false_y - true_y));
                    f64::from(random.at(x, y, z).next_float()) < prob
                }
            }
            MaterialConditionNode::Not(inner) => {
                !self.condition_lazy(inner, point, d, scratch, resolve_biome)?
            }
        })
    }
    #[inline]
    pub(in crate::worldgen) fn eval_overworld_ores(
        &self,
        pos: [i32; 3],
        d: &mut DensityCursor<'_>,
        mat_scratch: &mut MaterialEvalScratch,
    ) -> AssetResult<Option<u32>> {
        let MaterialRuleNode::Sequence(top) = &self.root else {
            return Ok(None);
        };
        let mut dummy = FastMaterialPoint {
            pos,
            above: 0,
            below: 0,
            water_height: i32::MIN,
            surface_depth: 0,
            secondary: 0.0,
            min_surface: 0,
            gradient_x: 0,
            gradient_z: 0,
            biome_idx: None,
            interior_biome_mask: 0,
            interior_has_extra: false,
            in_interior: false,
        };
        if let Some(s) =
            self.eval_scratch(&top[1], &mut dummy, d, Some(mat_scratch), &mut |_| Ok(0))?
        {
            return Ok(Some(s));
        }
        self.eval_scratch(&top[2], &mut dummy, d, Some(mat_scratch), &mut |_| Ok(0))
    }
    pub(in crate::worldgen) fn eval_lazy<F>(
        &self,
        rule: &MaterialRuleNode,
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        resolve_biome: &mut F,
    ) -> AssetResult<Option<u32>>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        self.eval_scratch(rule, point, d, None, resolve_biome)
    }
    pub(in crate::worldgen) fn eval_scratch<F>(
        &self,
        rule: &MaterialRuleNode,
        point: &mut FastMaterialPoint,
        d: &mut DensityCursor<'_>,
        mut scratch: Option<&mut MaterialEvalScratch>,
        resolve_biome: &mut F,
    ) -> AssetResult<Option<u32>>
    where
        F: FnMut(&mut DensityCursor<'_>) -> AssetResult<usize>,
    {
        let [x, y, z] = point.pos;
        Ok(match rule {
            MaterialRuleNode::Block(id) => Some(*id),
            MaterialRuleNode::Bands => {
                let idx = self.clay_bands_noise.ok_or_else(|| {
                    invalid("missing seeded material noise minecraft:clay_bands_offset")
                })?;
                let raw = if let Some(sc) = scratch.as_deref_mut() {
                    sc.col_2d_noise.get_or_sample(&self.noises_vec, idx, x, z) as f32
                } else {
                    self.noises_vec[idx].sample(f64::from(x), 0.0, f64::from(z))
                };
                let n = raw * 4.0;
                let offset = (f64::from(n) + 0.5).floor() as i32;
                Some(self.bands[(y + offset).rem_euclid(self.bands.len() as i32) as usize])
            }
            MaterialRuleNode::Sequence(rules) => {
                for r in rules {
                    if let Some(state) =
                        self.eval_scratch(r, point, d, scratch.as_deref_mut(), resolve_biome)?
                    {
                        return Ok(Some(state));
                    }
                }
                None
            }
            MaterialRuleNode::Conditional { condition, rule } => {
                if self.condition_lazy(
                    condition,
                    point,
                    d,
                    scratch.as_deref_mut(),
                    resolve_biome,
                )? {
                    self.eval_scratch(rule, point, d, scratch, resolve_biome)?
                } else {
                    None
                }
            }
            MaterialRuleNode::Ore {
                density,
                richness,
                gap,
                density_id,
                richness_id,
                gap_id,
                fast_guard,
                raw_chance,
                ore,
                raw,
                filler,
            } => {
                if let Some(guard) = fast_guard {
                    if y < guard.y_min || y >= guard.y_max {
                        return Ok(None);
                    }
                    if let (Some((toggle_src, t_min, t_max)), Some(sc)) =
                        (guard.toggle_interp, scratch.as_mut())
                        && !sc.ore_toggle.cell_active(
                            d,
                            toggle_src,
                            [t_min, t_max],
                            guard.toggle_sign,
                            guard.ridge_interps,
                            [x, y, z],
                        )
                    {
                        return Ok(None);
                    }
                }
                let q = if let Some(did) = *density_id {
                    d.eval_id(did, [x, y, z])
                } else {
                    d.named(density, x, y, z)?
                };
                if q <= 0.0 {
                    None
                } else {
                    let mut rng = self.ore_random.at(x, y, z);
                    if rng.next_float() > q {
                        None
                    } else {
                        let rich = if let Some(rid) = *richness_id {
                            d.eval_id(rid, [x, y, z])
                        } else {
                            d.named(richness, x, y, z)?
                        };
                        if rng.next_float() < rich {
                            let gval = if let Some(gid) = *gap_id {
                                d.eval_id(gid, [x, y, z])
                            } else {
                                d.named(gap, x, y, z)?
                            };
                            if gval < 0.0 {
                                Some(if rng.next_float() < *raw_chance {
                                    *raw
                                } else {
                                    *ore
                                })
                            } else {
                                Some(*filler)
                            }
                        } else {
                            Some(*filler)
                        }
                    }
                }
            }
        })
    }
}
