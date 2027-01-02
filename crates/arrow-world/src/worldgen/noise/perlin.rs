//! Hot-path Perlin / improved-noise gradient sampling and blended terrain noise.

use super::super::*;

#[derive(Debug, Clone)]
pub(in crate::worldgen) struct GradientLayer {
    offsets: [f64; 3],
    permutation: [u8; 256],
}
#[inline(always)]
pub(in crate::worldgen) fn lerp_f32(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}
#[inline(always)]
pub(in crate::worldgen) fn quintic_f32(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}
#[inline(always)]
pub(in crate::worldgen) fn noise_wrap(x: f64) -> f64 {
    const PERIOD: f64 = 33_554_432.0;
    const INV_PERIOD: f64 = 1.0 / PERIOD;
    let half = f64::from_bits((PERIOD / 2.0).to_bits() - 1);
    if x >= -half && x < half {
        x
    } else {
        x - (x * INV_PERIOD + 0.5).floor() * PERIOD
    }
}
impl GradientLayer {
    fn new(rng: &mut DimensionRandom) -> Self {
        let offsets = std::array::from_fn(|_| rng.next_double() * 256.0);
        let mut permutation = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + rng.bounded_nonzero((256 - i) as u32) as usize;
            permutation.swap(i, j);
        }
        Self {
            offsets,
            permutation,
        }
    }
    #[inline(always)]
    fn perm(&self, i: i32) -> i32 {
        i32::from(self.permutation[(i & 255) as usize])
    }
    const GX: [f32; 16] = [
        1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0,
    ];
    const GY: [f32; 16] = [
        1.0, 1.0, -1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0,
    ];
    const GZ: [f32; 16] = [
        0.0, 0.0, 0.0, 0.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 0.0, 1.0, 0.0, -1.0,
    ];
    #[inline(always)]
    fn grad_dot(hash: i32, x: f32, y: f32, z: f32) -> f32 {
        let h = (hash & 15) as usize;
        Self::GX[h] * x + Self::GY[h] * y + Self::GZ[h] * z
    }
    #[inline(always)]
    fn eval_lattice(&self, b: [i32; 3], d0: [f32; 3], t: [f32; 3]) -> f32 {
        let [bx, by, bz] = b;
        let [dx0, dy0, dz0] = d0;
        let [tx, ty, tz] = t;
        let dx1 = dx0 - 1.0;
        let dy1 = dy0 - 1.0;
        let dz1 = dz0 - 1.0;

        let p0 = self.perm(bx);
        let p1 = self.perm(bx.wrapping_add(1));
        let p00 = self.perm(p0.wrapping_add(by));
        let p01 = self.perm(p0.wrapping_add(by.wrapping_add(1)));
        let p10 = self.perm(p1.wrapping_add(by));
        let p11 = self.perm(p1.wrapping_add(by.wrapping_add(1)));

        let bz1 = bz.wrapping_add(1);
        let c000 = Self::grad_dot(self.perm(p00.wrapping_add(bz)), dx0, dy0, dz0);
        let c100 = Self::grad_dot(self.perm(p10.wrapping_add(bz)), dx1, dy0, dz0);
        let c010 = Self::grad_dot(self.perm(p01.wrapping_add(bz)), dx0, dy1, dz0);
        let c110 = Self::grad_dot(self.perm(p11.wrapping_add(bz)), dx1, dy1, dz0);

        let c001 = Self::grad_dot(self.perm(p00.wrapping_add(bz1)), dx0, dy0, dz1);
        let c101 = Self::grad_dot(self.perm(p10.wrapping_add(bz1)), dx1, dy0, dz1);
        let c011 = Self::grad_dot(self.perm(p01.wrapping_add(bz1)), dx0, dy1, dz1);
        let c111 = Self::grad_dot(self.perm(p11.wrapping_add(bz1)), dx1, dy1, dz1);

        let plane0 = lerp_f32(ty, lerp_f32(tx, c000, c100), lerp_f32(tx, c010, c110));
        let plane1 = lerp_f32(ty, lerp_f32(tx, c001, c101), lerp_f32(tx, c011, c111));
        lerp_f32(tz, plane0, plane1)
    }
    #[inline(always)]
    fn sample_no_smear(&self, px: f64, py: f64, pz: f64) -> f32 {
        let sx = noise_wrap(px) + self.offsets[0];
        let sy = noise_wrap(py) + self.offsets[1];
        let sz = noise_wrap(pz) + self.offsets[2];
        let bx = sx.floor() as i32;
        let by = sy.floor() as i32;
        let bz = sz.floor() as i32;
        let fx = (sx - f64::from(bx)) as f32;
        let fy = (sy - f64::from(by)) as f32;
        let fz = (sz - f64::from(bz)) as f32;
        let tx = quintic_f32(fx);
        let ty = quintic_f32(fy);
        let tz = quintic_f32(fz);
        self.eval_lattice([bx, by, bz], [fx, fy, fz], [tx, ty, tz])
    }
    #[inline(always)]
    fn sample_smear(&self, px: f64, py: f64, pz: f64, s: f64) -> f32 {
        let sx = noise_wrap(px) + self.offsets[0];
        let sy = noise_wrap(py) + self.offsets[1];
        let sz = noise_wrap(pz) + self.offsets[2];
        let bx = sx.floor() as i32;
        let by = sy.floor() as i32;
        let bz = sz.floor() as i32;
        let fx = sx - f64::from(bx);
        let fy = sy - f64::from(by);
        let fz = sz - f64::from(bz);
        let chosen = if py >= 0.0 && py < fy { py } else { fy };
        let offset = (chosen / s + f64::from(1.0e-7_f32)).floor() * s;
        let dx0 = fx as f32;
        let dy0 = (fy - offset) as f32;
        let dz0 = fz as f32;
        let tx = quintic_f32(dx0);
        let ty = quintic_f32(fy as f32);
        let tz = quintic_f32(dz0);
        self.eval_lattice([bx, by, bz], [dx0, dy0, dz0], [tx, ty, tz])
    }
    #[inline(always)]
    fn accum_smear_col49(
        &self,
        [px, pz]: [f64; 2],
        [y_scale, freq]: [f64; 2],
        amp: f32,
        smear: f64,
        mask: Option<&[bool; 49]>,
        acc: &mut [f32; 49],
    ) {
        let sx = noise_wrap(px) + self.offsets[0];
        let sz = noise_wrap(pz) + self.offsets[2];
        let bx = sx.floor() as i32;
        let bz = sz.floor() as i32;
        let dx0 = (sx - f64::from(bx)) as f32;
        let dz0 = (sz - f64::from(bz)) as f32;
        let dx1 = dx0 - 1.0;
        let dz1 = dz0 - 1.0;
        let tx = quintic_f32(dx0);
        let tz = quintic_f32(dz0);
        let p0 = self.perm(bx);
        let p1 = self.perm(bx.wrapping_add(1));
        let bz1 = bz.wrapping_add(1);
        let off_y = self.offsets[1];
        let no_wrap = (320.0 * y_scale.abs() * freq.abs()) < 16_000_000.0;
        let eps = f64::from(1.0e-7_f32);
        let mut prev_by = i32::MIN;
        let (mut xd, mut gy, mut zd) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        for iy in 0..49usize {
            if let Some(m) = mask
                && !m[iy]
            {
                continue;
            }
            let py = (f64::from(-64 + (iy as i32) * 8) * y_scale) * freq;
            let sy = if no_wrap {
                py + off_y
            } else {
                noise_wrap(py) + off_y
            };
            let by = sy.floor() as i32;
            let fy = sy - f64::from(by);
            let chosen = if py >= 0.0 && py < fy { py } else { fy };
            let offset = (chosen / smear + eps).floor() * smear;
            let dy0 = (fy - offset) as f32;
            let dy1 = dy0 - 1.0;
            let ty = quintic_f32(fy as f32);
            if by != prev_by {
                prev_by = by;
                let by1 = by.wrapping_add(1);
                let p00 = self.perm(p0.wrapping_add(by));
                let p01 = self.perm(p0.wrapping_add(by1));
                let p10 = self.perm(p1.wrapping_add(by));
                let p11 = self.perm(p1.wrapping_add(by1));
                let hs = [
                    (self.perm(p00.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p10.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p01.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p11.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p00.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p10.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p01.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p11.wrapping_add(bz1)) & 15) as usize,
                ];
                xd = [
                    Self::GX[hs[0]] * dx0,
                    Self::GX[hs[1]] * dx1,
                    Self::GX[hs[2]] * dx0,
                    Self::GX[hs[3]] * dx1,
                    Self::GX[hs[4]] * dx0,
                    Self::GX[hs[5]] * dx1,
                    Self::GX[hs[6]] * dx0,
                    Self::GX[hs[7]] * dx1,
                ];
                gy = [
                    Self::GY[hs[0]],
                    Self::GY[hs[1]],
                    Self::GY[hs[2]],
                    Self::GY[hs[3]],
                    Self::GY[hs[4]],
                    Self::GY[hs[5]],
                    Self::GY[hs[6]],
                    Self::GY[hs[7]],
                ];
                zd = [
                    Self::GZ[hs[0]] * dz0,
                    Self::GZ[hs[1]] * dz0,
                    Self::GZ[hs[2]] * dz0,
                    Self::GZ[hs[3]] * dz0,
                    Self::GZ[hs[4]] * dz1,
                    Self::GZ[hs[5]] * dz1,
                    Self::GZ[hs[6]] * dz1,
                    Self::GZ[hs[7]] * dz1,
                ];
            }
            let c000 = (xd[0] + gy[0] * dy0) + zd[0];
            let c100 = (xd[1] + gy[1] * dy0) + zd[1];
            let c010 = (xd[2] + gy[2] * dy1) + zd[2];
            let c110 = (xd[3] + gy[3] * dy1) + zd[3];
            let c001 = (xd[4] + gy[4] * dy0) + zd[4];
            let c101 = (xd[5] + gy[5] * dy0) + zd[5];
            let c011 = (xd[6] + gy[6] * dy1) + zd[6];
            let c111 = (xd[7] + gy[7] * dy1) + zd[7];
            let plane0 = lerp_f32(ty, lerp_f32(tx, c000, c100), lerp_f32(tx, c010, c110));
            let plane1 = lerp_f32(ty, lerp_f32(tx, c001, c101), lerp_f32(tx, c011, c111));
            acc[iy] += amp * lerp_f32(tz, plane0, plane1);
        }
    }
    #[inline]
    fn add_col49_no_smear(
        &self,
        px: f64,
        pz: f64,
        y_scale: f64,
        freq: f64,
        amp: f32,
        acc: &mut [f32; 49],
    ) {
        let sx = noise_wrap(px) + self.offsets[0];
        let sz = noise_wrap(pz) + self.offsets[2];
        let bx = sx.floor() as i32;
        let bz = sz.floor() as i32;
        let dx0 = (sx - f64::from(bx)) as f32;
        let dz0 = (sz - f64::from(bz)) as f32;
        let dx1 = dx0 - 1.0;
        let dz1 = dz0 - 1.0;
        let tx = quintic_f32(dx0);
        let tz = quintic_f32(dz0);
        let p0 = self.perm(bx);
        let p1 = self.perm(bx.wrapping_add(1));
        let bz1 = bz.wrapping_add(1);
        let off_y = self.offsets[1];
        let no_wrap = (320.0 * y_scale.abs() * freq.abs()) < 16_000_000.0;
        let mut prev_by = i32::MIN;
        let (mut xd, mut gy, mut zd) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        for (iy, out) in acc.iter_mut().enumerate() {
            let py = (f64::from(-64 + (iy as i32) * 8) * y_scale) * freq;
            let sy = if no_wrap {
                py + off_y
            } else {
                noise_wrap(py) + off_y
            };
            let by = sy.floor() as i32;
            let dy0 = (sy - f64::from(by)) as f32;
            let dy1 = dy0 - 1.0;
            let ty = quintic_f32(dy0);
            if by != prev_by {
                prev_by = by;
                let by1 = by.wrapping_add(1);
                let p00 = self.perm(p0.wrapping_add(by));
                let p01 = self.perm(p0.wrapping_add(by1));
                let p10 = self.perm(p1.wrapping_add(by));
                let p11 = self.perm(p1.wrapping_add(by1));
                let hs = [
                    (self.perm(p00.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p10.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p01.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p11.wrapping_add(bz)) & 15) as usize,
                    (self.perm(p00.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p10.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p01.wrapping_add(bz1)) & 15) as usize,
                    (self.perm(p11.wrapping_add(bz1)) & 15) as usize,
                ];
                xd = [
                    Self::GX[hs[0]] * dx0,
                    Self::GX[hs[1]] * dx1,
                    Self::GX[hs[2]] * dx0,
                    Self::GX[hs[3]] * dx1,
                    Self::GX[hs[4]] * dx0,
                    Self::GX[hs[5]] * dx1,
                    Self::GX[hs[6]] * dx0,
                    Self::GX[hs[7]] * dx1,
                ];
                gy = [
                    Self::GY[hs[0]],
                    Self::GY[hs[1]],
                    Self::GY[hs[2]],
                    Self::GY[hs[3]],
                    Self::GY[hs[4]],
                    Self::GY[hs[5]],
                    Self::GY[hs[6]],
                    Self::GY[hs[7]],
                ];
                zd = [
                    Self::GZ[hs[0]] * dz0,
                    Self::GZ[hs[1]] * dz0,
                    Self::GZ[hs[2]] * dz0,
                    Self::GZ[hs[3]] * dz0,
                    Self::GZ[hs[4]] * dz1,
                    Self::GZ[hs[5]] * dz1,
                    Self::GZ[hs[6]] * dz1,
                    Self::GZ[hs[7]] * dz1,
                ];
            }
            let c000 = (xd[0] + gy[0] * dy0) + zd[0];
            let c100 = (xd[1] + gy[1] * dy0) + zd[1];
            let c010 = (xd[2] + gy[2] * dy1) + zd[2];
            let c110 = (xd[3] + gy[3] * dy1) + zd[3];
            let c001 = (xd[4] + gy[4] * dy0) + zd[4];
            let c101 = (xd[5] + gy[5] * dy0) + zd[5];
            let c011 = (xd[6] + gy[6] * dy1) + zd[6];
            let c111 = (xd[7] + gy[7] * dy1) + zd[7];
            let plane0 = lerp_f32(ty, lerp_f32(tx, c000, c100), lerp_f32(tx, c010, c110));
            let plane1 = lerp_f32(ty, lerp_f32(tx, c001, c101), lerp_f32(tx, c011, c111));
            *out += amp * lerp_f32(tz, plane0, plane1);
        }
    }
}
#[derive(Debug, Clone)]
pub(in crate::worldgen) struct NoiseLayer {
    gradient: GradientLayer,
    frequency: f64,
    amplitude: f32,
    smear: Option<f64>,
}
#[inline]
pub(in crate::worldgen) fn sample_stack(layers: &[NoiseLayer], pos: [f64; 3]) -> f32 {
    let mut result = 0.0f32;
    let [x, y, z] = pos;
    for l in layers {
        let f = l.frequency;
        result += l.amplitude * l.gradient.sample_no_smear(x * f, y * f, z * f);
    }
    result
}
#[inline]
pub(in crate::worldgen) fn sample_stack_smear(layers: &[NoiseLayer], pos: [f64; 3]) -> f32 {
    let mut result = 0.0f32;
    let [x, y, z] = pos;
    for l in layers {
        let f = l.frequency;
        let s = l.smear.unwrap();
        result += l.amplitude * l.gradient.sample_smear(x * f, y * f, z * f, s);
    }
    result
}
/// Named vanilla 26.3 normal noise, built from the actual loaded noise registry.
/// The pinned 64 definitions all use the codec's ENABLED normalization.
#[derive(Debug, Clone)]
pub struct NamedWorldgenNoise {
    layers: Vec<NoiseLayer>,
}
impl NamedWorldgenNoise {
    pub fn from_assets(
        assets: &WorldgenAssets,
        random: &WorldgenRandomFactory,
        name: &str,
    ) -> AssetResult<Self> {
        let p = assets
            .noises
            .get(name)
            .ok_or_else(|| invalid(format!("unknown noise {name}")))?;
        Self::from_parameters(random, name, p)
    }
    pub fn from_parameters(
        random: &WorldgenRandomFactory,
        name: &str,
        p: &NoiseParameters,
    ) -> AssetResult<Self> {
        Self::from_dim_params(DimensionRandomFactory::Xoroshiro(*random), name, p, None)
    }
    pub(in crate::worldgen) fn from_dimension_assets(
        assets: &WorldgenAssets,
        random: DimensionRandomFactory,
        name: &str,
        legacy_climate_seed: Option<i64>,
    ) -> AssetResult<Self> {
        let p = assets
            .noises
            .get(name)
            .ok_or_else(|| invalid(format!("unknown noise {name}")))?;
        Self::from_dim_params(random, name, p, legacy_climate_seed)
    }
    fn from_dim_params(
        random: DimensionRandomFactory,
        name: &str,
        p: &NoiseParameters,
        legacy_climate_seed: Option<i64>,
    ) -> AssetResult<Self> {
        let count = p.octave_count.unwrap_or(1);
        checked(
            (1..=32).contains(&count)
                && (-32..=32).contains(&p.base_octave)
                && p.base_amplitude.is_finite()
                && p.base_amplitude >= 0.0,
            "invalid normal noise parameters",
        )?;
        if let Some(m) = &p.amplitude_modifiers {
            checked(
                m.len() == count as usize && m.iter().all(|x| x.is_finite()),
                "invalid octave amplitude modifiers",
            )?;
        }
        let mut freq = 2.0f64.powi(p.base_octave);
        let mut amp = p.base_amplitude * (0.5f64.powi(1 - count) / (0.5f64.powi(-count) - 1.0));
        let mut octaves = Vec::new();
        let mut deviation_sq = 0.0;
        let mut absolute_sum = 0.0;
        let mut compensation = 0.0;
        for i in 0..count {
            let m = p
                .amplitude_modifiers
                .as_ref()
                .map_or(1.0, |v| v[i as usize]);
            if m != 0.0 {
                let a = amp * m;
                let term = 0.2702247831245211 * a.abs();
                deviation_sq += term * term;
                let compensated = a.abs() - compensation;
                let t = absolute_sum + compensated;
                compensation = (t - absolute_sum) - compensated;
                absolute_sum = t;
                octaves.push((p.base_octave + i, freq, a));
            }
            amp *= 0.5;
            freq *= 2.0;
        }
        let norm = if deviation_sq == 0.0 {
            0.0
        } else {
            ((absolute_sum - compensation) * (1.0 / 3.0)) / (deviation_sq.sqrt() * 2.0f64.sqrt())
        };
        checked(norm.is_finite(), "nonfinite noise normalization")?;
        if let Some(seed) = legacy_climate_seed {
            // 26.3 LegacyFbmInitializer: zero octave is drawn even when
            // outside the actual array, then lower octaves descend through
            // the range. Missing slots consume exactly 262 nextInt calls.
            // NormalNoise adds the two whole stacks in sequence, with a
            // float layer amplitude multiplied by a float global factor.
            let zero = -p.base_octave;
            checked(
                zero >= count - 1,
                "legacy nether positive octave unsupported by official initializer",
            )?;
            let modifier = |i: i32| {
                p.amplitude_modifiers
                    .as_ref()
                    .map_or(1.0, |v| v[i as usize])
            };
            let mut rng = DimensionRandom::legacy(seed);
            let mut layers = Vec::with_capacity(octaves.len() * 2);
            for scale in [1.0, 1.0181268882175227] {
                let mut gradients = vec![None; count as usize];
                let first = GradientLayer::new(&mut rng);
                if zero < count && modifier(zero) != 0.0 {
                    gradients[zero as usize] = Some(first);
                }
                for i in (0..zero).rev() {
                    if i < count && modifier(i) != 0.0 {
                        gradients[i as usize] = Some(GradientLayer::new(&mut rng));
                    } else {
                        rng.consume_legacy_ints(262)?;
                    }
                }
                let mut f = 2.0f64.powi(p.base_octave);
                let mut a = 2.0f64.powi(count - 1) / (2.0f64.powi(count) - 1.0);
                let factor = (norm * p.base_amplitude) as f32;
                for (i, g) in gradients.into_iter().enumerate() {
                    if let Some(gradient) = g {
                        layers.push(NoiseLayer {
                            gradient,
                            frequency: f * scale,
                            amplitude: (a * modifier(i as i32)) as f32 * factor,
                            smear: None,
                        });
                    }
                    f *= 2.0;
                    a /= 2.0;
                }
            }
            return Ok(Self { layers });
        }
        let mut rng = random.random_for_hash(name);
        let first = rng.fork_positional();
        let second = rng.fork_positional();
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for (index, frequency, a) in octaves {
            let key = format!("octave_{index}");
            let amplitude = (a * norm) as f32;
            checked(amplitude.is_finite(), "nonfinite octave amplitude")?;
            for (factory, scale) in [(first, 1.0), (second, 1.0181268882175227)] {
                layers.push(NoiseLayer {
                    gradient: GradientLayer::new(&mut factory.random_for_hash(&key)),
                    frequency: frequency * scale,
                    amplitude,
                    smear: None,
                });
            }
        }
        Ok(Self { layers })
    }
    #[inline]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f32 {
        sample_stack(&self.layers, [x, y, z])
    }
    #[inline]
    pub(in crate::worldgen) fn sample_y_grid_49(
        &self,
        x: f64,
        z: f64,
        y_scale: f64,
        out: &mut [f32; 49],
    ) {
        out.fill(0.0);
        for l in &self.layers {
            let f = l.frequency;
            l.gradient
                .add_col49_no_smear(x * f, z * f, y_scale, f, l.amplitude, out);
        }
    }
}
/// Official 26.3 old_blended_noise terrain sampler, including smeared
/// vertical gradient layers and the three independently drawn FBM stacks.
#[derive(Debug, Clone)]
pub struct BlendedTerrainNoise {
    min: Vec<NoiseLayer>,
    max: Vec<NoiseLayer>,
    main: Vec<NoiseLayer>,
    xz: f64,
    y: f64,
    xz_factor: f64,
    y_factor: f64,
}
impl BlendedTerrainNoise {
    pub fn from_world_seed(
        random: &WorldgenRandomFactory,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> AssetResult<Self> {
        Self::from_random(
            DimensionRandom::Xoroshiro(random.from_hash("minecraft:terrain")),
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        )
    }
    pub(in crate::worldgen) fn from_random(
        mut rng: DimensionRandom,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> AssetResult<Self> {
        checked(
            [xz_scale, y_scale, xz_factor, y_factor]
                .iter()
                .all(|v| (0.001..=1000.0).contains(v))
                && (1.0..=8.0).contains(&smear_scale_multiplier),
            "invalid blended noise scale",
        )?;
        fn fbm(rng: &mut DimensionRandom, count: i32, smear: f64, total: f64) -> Vec<NoiseLayer> {
            let mut frequency = 1.0;
            let mut amplitude = total / (2.0f64.powi(count) - 1.0);
            let mut layers = Vec::with_capacity(count as usize);
            for _ in 0..count {
                layers.push(NoiseLayer {
                    gradient: GradientLayer::new(rng),
                    frequency,
                    amplitude: amplitude as f32,
                    smear: Some(smear * frequency),
                });
                frequency *= 0.5;
                amplitude *= 2.0;
            }
            layers
        }
        let xz = 684.412 * xz_scale;
        let y = 684.412 * y_scale;
        let smear = y * smear_scale_multiplier;
        let min = fbm(&mut rng, 16, smear, 0.9999847412109375);
        let max = fbm(&mut rng, 16, smear, 0.9999847412109375);
        let main = fbm(&mut rng, 8, smear / y_factor, 12.75);
        Ok(Self {
            min,
            max,
            main,
            xz,
            y,
            xz_factor,
            y_factor,
        })
    }
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        let pos = [
            f64::from(x) * self.xz,
            f64::from(y) * self.y,
            f64::from(z) * self.xz,
        ];
        let main = [
            f64::from(x) * (self.xz / self.xz_factor),
            f64::from(y) * (self.y / self.y_factor),
            f64::from(z) * (self.xz / self.xz_factor),
        ];
        let alpha = (sample_stack_smear(&self.main, main) + 0.5).clamp(0.0, 1.0);
        if alpha == 0.0 {
            return sample_stack_smear(&self.min, pos);
        }
        if alpha == 1.0 {
            return sample_stack_smear(&self.max, pos);
        }
        lerp_f32(
            alpha,
            sample_stack_smear(&self.min, pos),
            sample_stack_smear(&self.max, pos),
        )
    }
    pub(in crate::worldgen) fn sample_y_grid_49(&self, x: i32, z: i32, out: &mut [f32; 49]) {
        let main_x = f64::from(x) * (self.xz / self.xz_factor);
        let main_z = f64::from(z) * (self.xz / self.xz_factor);
        let main_y_scale = self.y / self.y_factor;
        let mut main_acc = [0.0f32; 49];
        for l in &self.main {
            let f = l.frequency;
            l.gradient.accum_smear_col49(
                [main_x * f, main_z * f],
                [main_y_scale, f],
                l.amplitude,
                l.smear.unwrap(),
                None,
                &mut main_acc,
            );
        }
        let mut alpha = [0.0f32; 49];
        let mut need_min = [false; 49];
        let mut need_max = [false; 49];
        let mut any_min = false;
        let mut any_max = false;
        for iy in 0..49usize {
            let a = (main_acc[iy] + 0.5).clamp(0.0, 1.0);
            alpha[iy] = a;
            if a < 1.0 {
                need_min[iy] = true;
                any_min = true;
            }
            if a > 0.0 {
                need_max[iy] = true;
                any_max = true;
            }
        }
        let pos_x = f64::from(x) * self.xz;
        let pos_z = f64::from(z) * self.xz;
        let mut min_acc = [0.0f32; 49];
        if any_min {
            for l in &self.min {
                let f = l.frequency;
                l.gradient.accum_smear_col49(
                    [pos_x * f, pos_z * f],
                    [self.y, f],
                    l.amplitude,
                    l.smear.unwrap(),
                    Some(&need_min),
                    &mut min_acc,
                );
            }
        }
        let mut max_acc = [0.0f32; 49];
        if any_max {
            for l in &self.max {
                let f = l.frequency;
                l.gradient.accum_smear_col49(
                    [pos_x * f, pos_z * f],
                    [self.y, f],
                    l.amplitude,
                    l.smear.unwrap(),
                    Some(&need_max),
                    &mut max_acc,
                );
            }
        }
        for iy in 0..49usize {
            let a = alpha[iy];
            out[iy] = if a == 0.0 {
                min_acc[iy]
            } else if a == 1.0 {
                max_acc[iy]
            } else {
                lerp_f32(a, min_acc[iy], max_acc[iy])
            };
        }
    }
}
