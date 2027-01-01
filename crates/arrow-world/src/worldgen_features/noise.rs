use super::*;
use serde_json::Value;

// The official NoiseBasedStateProvider passes a WorldgenRandom wrapping
// LegacyRandomSource to NormalNoise.create. That delegates forkPositional
// to the 48-bit source; each octave hashes its name with Java String.hashCode.
// Gradient math/normalization uses the same source-evidenced MC 26.3
// equations as worldgen::NamedWorldgenNoise, but with the correct source
// and without a named Xoroshiro factory. Independent feature-noise vectors
// were not run in this no-new-tests ticket.
#[derive(Clone, Debug)]
pub(super) struct LegacyNoiseRandom {
    state: u64,
}
impl LegacyNoiseRandom {
    pub(super) fn new(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ 25_214_903_917) & ((1u64 << 48) - 1),
        }
    }
    pub(super) fn bits(&mut self, n: u32) -> i32 {
        self.state = self.state.wrapping_mul(25_214_903_917).wrapping_add(11) & ((1u64 << 48) - 1);
        (self.state >> (48 - n)) as i32
    }
    fn next_int(&mut self, bound: i32) -> i32 {
        if bound & (bound - 1) == 0 {
            return ((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32;
        }
        loop {
            let bits = self.bits(31);
            let v = bits % bound;
            if bits.wrapping_sub(v).wrapping_add(bound - 1) >= 0 {
                return v;
            }
        }
    }
    fn next_long(&mut self) -> i64 {
        (i64::from(self.bits(32)) << 32).wrapping_add(i64::from(self.bits(32)))
    }
    fn next_double(&mut self) -> f64 {
        ((i64::from(self.bits(26)) << 27) + i64::from(self.bits(27))) as f64
            * (1.0 / 9_007_199_254_740_992.0)
    }
    fn positional(seed: i64, name: &str) -> Self {
        let hash = name
            .encode_utf16()
            .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)));
        Self::new(seed ^ i64::from(hash))
    }
}
pub(super) const FEATURE_GRADIENTS: [[f32; 3]; 16] = [
    [1., 1., 0.],
    [-1., 1., 0.],
    [1., -1., 0.],
    [-1., -1., 0.],
    [1., 0., 1.],
    [-1., 0., 1.],
    [1., 0., -1.],
    [-1., 0., -1.],
    [0., 1., 1.],
    [0., -1., 1.],
    [0., 1., -1.],
    [0., -1., -1.],
    [1., 1., 0.],
    [0., -1., 1.],
    [-1., 1., 0.],
    [0., -1., -1.],
];
pub(super) fn noise_wrap(x: f64) -> f64 {
    const PERIOD: f64 = 33_554_432.0;
    let half = f64::from_bits((PERIOD / 2.).to_bits() - 1);
    if x >= -half && x < half {
        x
    } else {
        x - (x / PERIOD + 0.5).floor() * PERIOD
    }
}
#[derive(Debug, Clone)]
pub(super) struct LegacyGradient {
    offset: [f64; 3],
    perm: [u8; 256],
}
impl LegacyGradient {
    pub(super) fn new(r: &mut LegacyNoiseRandom, scale: f64) -> Self {
        let offset = std::array::from_fn(|_| r.next_double() * scale);
        let mut perm = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + r.next_int((256 - i) as i32) as usize;
            perm.swap(i, j);
        }
        Self { offset, perm }
    }
    fn permute(&self, i: i32) -> i32 {
        i32::from(self.perm[(i & 255) as usize])
    }
    fn perlin(&self, pos: [f64; 3]) -> f32 {
        let shifted: [f64; 3] = std::array::from_fn(|i| noise_wrap(pos[i]) + self.offset[i]);
        let base = shifted.map(|x| x.floor() as i32);
        let d: [f32; 3] = std::array::from_fn(|i| (shifted[i] - f64::from(base[i])) as f32);
        let lerp = |t: f32, a: f32, b: f32| a + t * (b - a);
        let q = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let corner = |x: i32, y: i32, z: i32| {
            let g = FEATURE_GRADIENTS[(self
                .permute(self.permute(self.permute(base[0] + x) + base[1] + y) + base[2] + z)
                & 15) as usize];
            g[0] * (d[0] - x as f32) + g[1] * (d[1] - y as f32) + g[2] * (d[2] - z as f32)
        };
        let [tx, ty, tz] = d.map(q);
        let plane = |z| {
            lerp(
                ty,
                lerp(tx, corner(0, 0, z), corner(1, 0, z)),
                lerp(tx, corner(0, 1, z), corner(1, 1, z)),
            )
        };
        lerp(tz, plane(0), plane(1))
    }
    fn simplex2(&self, x: f64, z: f64) -> f32 {
        let x = x + self.offset[0];
        let z = z + self.offset[1];
        let f2 = 0.5 * (3.0f64.sqrt() - 1.0);
        let g2 = (3.0 - 3.0f64.sqrt()) / 6.0;
        let skew = (x + z) * f2;
        let i = (x + skew).floor() as i32;
        let j = (z + skew).floor() as i32;
        let unskew = f64::from(i.wrapping_add(j)) * g2;
        let x0 = x - (f64::from(i) - unskew);
        let z0 = z - (f64::from(j) - unskew);
        let (ix, iz) = if x0 > z0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - f64::from(ix) + g2;
        let z1 = z0 - f64::from(iz) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let z2 = z0 - 1.0 + 2.0 * g2;
        let i = i & 255;
        let j = j & 255;
        let g0 = self.permute(i + self.permute(j)) % 12;
        let g1 = self.permute(i + ix + self.permute(j + iz)) % 12;
        let g2i = self.permute(i + 1 + self.permute(j + 1)) % 12;
        let corner = |g: i32, x: f64, z: f64| {
            let t = 0.5 - x * x - z * z - 0.0;
            if t < 0.0 {
                0.0
            } else {
                let t = t * t;
                let [a, b, c] = FEATURE_GRADIENTS[g as usize].map(f64::from);
                t * t * (a * x + b * z + c * 0.0)
            }
        };
        (70.0 * (corner(g0, x0, z0) + corner(g1, x1, z1) + corner(g2i, x2, z2))) as f32
    }
}
#[derive(Debug)]
pub(super) struct LegacyFeatureNoise {
    layers: Vec<(LegacyGradient, f64, f32)>,
}
impl LegacyFeatureNoise {
    pub(super) fn new(seed: i64, params: &Value) -> FeatureResult<Self> {
        let base = int(get(params, "base_octave")?)?;
        let amplitude = get(params, "base_amplitude")?
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| invalid("noise base amplitude"))?;
        let count = int_field(params, "octave_count", 1)?;
        if !(-32..=32).contains(&base) || !(1..=32).contains(&count) {
            return Err(invalid("normal noise octave range"));
        }
        if let Some(n) = params.get("normalization")
            && !matches!(n.as_str(), Some("enabled") | Some("minecraft:enabled"))
        {
            return Err(missing("normal noise normalization variant"));
        }
        let modifiers = if let Some(v) = params.get("amplitude_modifiers") {
            let list = array(v)?;
            if list.len() != count as usize {
                return Err(invalid("octave modifier count"));
            }
            list.iter()
                .map(|v| {
                    v.as_f64()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| invalid("octave modifier"))
                })
                .collect::<FeatureResult<Vec<_>>>()?
        } else {
            vec![1.0; count as usize]
        };
        let mut r = LegacyNoiseRandom::new(seed);
        let factories = [r.next_long(), r.next_long()];
        let mut frequency = 2.0f64.powi(base);
        let mut amp = amplitude * (0.5f64.powi(1 - count) / (0.5f64.powi(-count) - 1.0));
        let mut deviation = 0.0;
        let mut abs_sum = 0.0;
        let mut compensation = 0.0;
        let mut octaves = Vec::new();
        for (i, m) in modifiers.into_iter().enumerate() {
            if m != 0.0 {
                let a = amp * m;
                let term = 0.2702247831245211 * a.abs();
                deviation += term * term;
                let compensated = a.abs() - compensation;
                let s = abs_sum + compensated;
                compensation = (s - abs_sum) - compensated;
                abs_sum = s;
                octaves.push((base + i as i32, frequency, a));
            }
            amp *= 0.5;
            frequency *= 2.0;
        }
        let norm = if deviation == 0.0 {
            0.0
        } else {
            ((abs_sum - compensation) * (1.0 / 3.0)) / (deviation.sqrt() * 2.0f64.sqrt())
        };
        if !norm.is_finite() {
            return Err(invalid("normal noise normalization"));
        }
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for (i, f, a) in octaves {
            let key = format!("octave_{i}");
            let amplitude = (a * norm) as f32;
            for (factory, scale) in [(factories[0], 1.0), (factories[1], 1.0181268882175227)] {
                layers.push((
                    LegacyGradient::new(&mut LegacyNoiseRandom::positional(factory, &key), 256.0),
                    f * scale,
                    amplitude,
                ));
            }
        }
        Ok(Self { layers })
    }
    fn sample(&self, p: [f64; 3]) -> f32 {
        let mut result = 0.0f32;
        for (g, f, a) in &self.layers {
            result += *a * g.perlin(p.map(|v| v * *f));
        }
        result
    }
}
pub(super) fn noise_sample(
    data: &OfficialFeatureData<'_>,
    seed: i64,
    params: &Value,
    scale: f32,
    p: Pos,
) -> FeatureResult<f32> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid("noise provider scale"));
    }
    let key = (seed, params.to_string());
    let mut cache = data.feature_noise.lock();
    if !cache.contains_key(&key) {
        cache.insert(key.clone(), LegacyFeatureNoise::new(seed, params)?);
    }
    let noise = cache
        .get(&key)
        .ok_or_else(|| invalid("feature noise cache invariant"))?;
    let scale = f64::from(scale);
    Ok(noise.sample([
        f64::from(p.x) * scale,
        f64::from(p.y) * scale,
        f64::from(p.z) * scale,
    ]))
}
pub(super) fn noise_index(value: f32, len: usize) -> FeatureResult<usize> {
    if len == 0 || !value.is_finite() {
        return Err(invalid("noise provider state list/value"));
    }
    let v = ((1.0 + value) / 2.0).clamp(0.0, 0.9999);
    Ok((v * len as f32) as usize)
}
pub(super) fn finite_f64(v: &Value) -> FeatureResult<f64> {
    v.as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| invalid("expected finite double"))
}
pub(super) fn finite_f32(v: &Value) -> FeatureResult<f32> {
    let f = finite_f64(v)? as f32;
    if f.is_finite() {
        Ok(f)
    } else {
        Err(invalid("expected finite float"))
    }
}
pub(super) fn noise_provider(
    data: &OfficialFeatureData<'_>,
    r: &mut FeatureRandom,
    v: &Value,
    p: Pos,
    kind: &str,
) -> FeatureResult<u32> {
    let seed = get(v, "seed")?
        .as_i64()
        .ok_or_else(|| invalid("noise seed"))?;
    let scale = finite_f32(get(v, "scale")?)?;
    let params = get(v, "noise")?;
    let sample = |pos| noise_sample(data, seed, params, scale, pos);
    match kind {
        "minecraft:noise" => {
            let states = array(get(v, "states")?)?;
            data.state_spec(&states[noise_index(sample(p)?, states.len())?])
        }
        "minecraft:noise_threshold" => {
            let threshold = finite_f32(get(v, "threshold")?)?;
            let values = if sample(p)? < threshold {
                get(v, "low_states")?
            } else if r.next_float() < probability(get(v, "high_chance")?)? {
                get(v, "high_states")?
            } else {
                return data.state_spec(get(v, "default_state")?);
            };
            let states = array(values)?;
            let len = i32::try_from(states.len()).map_err(|_| invalid("noise state list"))?;
            data.state_spec(&states[r.next_int(len)? as usize])
        }
        "minecraft:dual_noise" => {
            let slow_scale = finite_f32(get(v, "slow_scale")?)?;
            let slow = get(v, "slow_noise")?;
            let range = array(get(v, "variety")?)?;
            if range.len() != 2 {
                return Err(invalid("noise variety range"));
            }
            let lo = int(&range[0])?;
            let hi = int(&range[1])?;
            if lo < 1 || hi < lo || hi > 64 {
                return Err(invalid("noise variety bounds"));
            }
            let slow_value = |p| noise_sample(data, seed, slow, slow_scale, p);
            let value = slow_value(p)?;
            let t = ((f64::from(value) + 1.0) / 2.0).clamp(0.0, 1.0);
            let count = (f64::from(lo) + t * f64::from(hi + 1 - lo)) as usize;
            let states = array(get(v, "states")?)?;
            let mut selected = Vec::with_capacity(count);
            for i in 0..count {
                let q = p.offset(i as i32 * 54_545, 0, i as i32 * 34_234)?;
                selected
                    .push(data.state_spec(&states[noise_index(slow_value(q)?, states.len())?])?);
            }
            Ok(selected[noise_index(sample(p)?, selected.len())?])
        }
        _ => Err(invalid("wrong noise provider dispatch")),
    }
}
pub(super) fn biome_noise(data: &OfficialFeatureData<'_>, x: f64, z: f64) -> f32 {
    // Biome.BIOME_INFO_NOISE is SimplexNoise(WorldgenRandom(Legacy(2345)), true).
    // true means zero offsets, but GradientNoise still consumes all three
    // nextDouble draws before the 256-entry permutation.
    data.biome_info.simplex2(x, z)
}
