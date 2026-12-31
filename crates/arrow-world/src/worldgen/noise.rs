use super::*;

// The world-seed stream is separate from the random stream of a named noise
// and the coordinate-addressed stream of a worldgen operation.
#[derive(Debug, Clone)]
pub struct WorldgenRandom {
    lo: u64,
    hi: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct WorldgenRandomFactory {
    lo: u64,
    hi: u64,
}
impl WorldgenRandom {
    pub fn from_seed(seed: i64) -> Self {
        fn mix(x: u64) -> u64 {
            let x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            let x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^ (x >> 31)
        }
        let lo = seed as u64 ^ 0x6a09e667f3bcc909;
        Self::from_words(mix(lo), mix(lo.wrapping_add(0x9e3779b97f4a7c15)))
    }
    fn from_words(lo: u64, hi: u64) -> Self {
        if (lo | hi) == 0 {
            Self {
                lo: 0x9e3779b97f4a7c15,
                hi: 0x6a09e667f3bcc909,
            }
        } else {
            Self { lo, hi }
        }
    }
    pub fn next_long(&mut self) -> u64 {
        let out = self
            .lo
            .wrapping_add(self.hi)
            .rotate_left(17)
            .wrapping_add(self.lo);
        let q = self.hi ^ self.lo;
        self.lo = self.lo.rotate_left(49) ^ q ^ (q << 21);
        self.hi = q.rotate_left(28);
        out
    }
    pub fn next_bounded(&mut self, bound: u32) -> AssetResult<u32> {
        checked(
            bound > 0 && bound <= i32::MAX as u32,
            "random bound outside Java positive int",
        )?;
        Ok(self.bounded_nonzero(bound))
    }
    pub(super) fn bounded_nonzero(&mut self, bound: u32) -> u32 {
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let product = u64::from(self.next_long() as u32) * u64::from(bound);
            if product as u32 >= threshold {
                return (product >> 32) as u32;
            }
        }
    }
    pub fn next_float(&mut self) -> f32 {
        (self.next_long() >> 40) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_double(&mut self) -> f64 {
        (self.next_long() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn fork_positional(&mut self) -> WorldgenRandomFactory {
        WorldgenRandomFactory {
            lo: self.next_long(),
            hi: self.next_long(),
        }
    }
}
/// Structure starts use the Java 48-bit LegacyRandomSource stream, not
/// the xoroshiro noise stream. Reuse the existing legacy state transition
/// while keeping the two RNG types distinct at the call site.
#[derive(Debug, Clone)]
pub struct LegacyWorldgenRandom {
    state: u64,
}
impl WorldgenRandom {
    pub fn legacy(seed: i64) -> LegacyWorldgenRandom {
        LegacyWorldgenRandom {
            state: EndIslandNoise::legacy_state(seed),
        }
    }
}
impl LegacyWorldgenRandom {
    pub fn set_seed(&mut self, seed: i64) {
        self.state = EndIslandNoise::legacy_state(seed);
    }
    fn bits(&mut self, n: u32) -> u32 {
        EndIslandNoise::legacy_next(&mut self.state, n)
    }
    pub fn next_int(&mut self) -> i32 {
        self.bits(32) as i32
    }
    pub fn next_long(&mut self) -> i64 {
        let hi = i64::from(self.next_int());
        let lo = i64::from(self.next_int());
        (hi << 32).wrapping_add(lo)
    }
    pub fn next_bounded(&mut self, bound: u32) -> AssetResult<u32> {
        checked(
            bound > 0 && bound <= i32::MAX as u32,
            "random bound outside Java positive int",
        )?;
        if bound.is_power_of_two() {
            return Ok(((u64::from(bound) * u64::from(self.bits(31))) >> 31) as u32);
        }
        loop {
            let bits = self.bits(31);
            let remainder = bits % bound;
            if (bits.wrapping_sub(remainder).wrapping_add(bound - 1) as i32) >= 0 {
                return Ok(remainder);
            }
        }
    }
    pub fn next_float(&mut self) -> f32 {
        self.bits(24) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_double(&mut self) -> f64 {
        let hi = u64::from(self.bits(26));
        let lo = u64::from(self.bits(27));
        ((hi << 27) | lo) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn next_boolean(&mut self) -> bool {
        self.bits(1) != 0
    }
    pub fn set_large_feature_seed(&mut self, world_seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(world_seed);
        let a = self.next_long();
        let b = self.next_long();
        self.set_seed(
            i64::from(chunk_x).wrapping_mul(a) ^ i64::from(chunk_z).wrapping_mul(b) ^ world_seed,
        );
    }
    pub fn set_large_feature_with_salt(
        &mut self,
        world_seed: i64,
        chunk_x: i32,
        chunk_z: i32,
        salt: i32,
    ) {
        self.set_seed(
            i64::from(chunk_x)
                .wrapping_mul(341_873_128_712)
                .wrapping_add(i64::from(chunk_z).wrapping_mul(132_897_987_541))
                .wrapping_add(world_seed)
                .wrapping_add(i64::from(salt)),
        );
    }
}
impl WorldgenRandomFactory {
    pub fn from_world_seed(seed: i64) -> Self {
        WorldgenRandom::from_seed(seed).fork_positional()
    }
    pub fn from_hash(&self, name: &str) -> WorldgenRandom {
        let [a, b] = worldgen_name_hash(name.as_bytes());
        WorldgenRandom::from_words(self.lo ^ a, self.hi ^ b)
    }
    pub fn at(&self, x: i32, y: i32, z: i32) -> WorldgenRandom {
        // The X product overflows an i32 before extension. The final shift
        // is arithmetic, not unsigned. This matters for distant coordinates.
        let v = i64::from(x.wrapping_mul(3_129_871)) ^ (i64::from(z) * 116_129_781) ^ i64::from(y);
        let h = v
            .wrapping_mul(v)
            .wrapping_mul(42_317_861)
            .wrapping_add(v.wrapping_mul(11))
            >> 16;
        WorldgenRandom::from_words(self.lo ^ h as u64, self.hi)
    }
    pub fn named_factory(&self, name: &str) -> Self {
        self.from_hash(name).fork_positional()
    }
}
/// Shared concrete random implementation for the actual dimension settings.
/// The existing public WorldgenRandomFactory remains the Overworld xoroshiro
/// API; only the dimension-selected compiler/material paths use this enum.
#[derive(Debug, Clone)]
pub(super) enum DimensionRandom {
    Xoroshiro(WorldgenRandom),
    Legacy(u64),
}
#[derive(Debug, Clone, Copy)]
pub(super) enum DimensionRandomFactory {
    Xoroshiro(WorldgenRandomFactory),
    Legacy(i64),
}
impl DimensionRandom {
    pub(super) fn legacy(seed: i64) -> Self {
        Self::Legacy(EndIslandNoise::legacy_state(seed))
    }
    fn legacy_bits(s: &mut u64, bits: u32) -> u32 {
        EndIslandNoise::legacy_next(s, bits)
    }
    pub(super) fn next_long(&mut self) -> u64 {
        match self {
            Self::Xoroshiro(r) => r.next_long(),
            Self::Legacy(s) => {
                let hi = Self::legacy_bits(s, 32) as i32;
                let lo = Self::legacy_bits(s, 32) as i32;
                ((i64::from(hi) << 32).wrapping_add(i64::from(lo))) as u64
            }
        }
    }
    pub(super) fn next_double(&mut self) -> f64 {
        match self {
            Self::Xoroshiro(r) => r.next_double(),
            Self::Legacy(s) => {
                let hi = u64::from(Self::legacy_bits(s, 26));
                let lo = u64::from(Self::legacy_bits(s, 27));
                ((hi << 27) | lo) as f64 * (1.0 / 9_007_199_254_740_992.0)
            }
        }
    }
    pub(super) fn next_float(&mut self) -> f32 {
        match self {
            Self::Xoroshiro(r) => r.next_float(),
            Self::Legacy(s) => Self::legacy_bits(s, 24) as f32 * (1.0 / 16_777_216.0),
        }
    }
    pub(super) fn bounded_nonzero(&mut self, n: u32) -> u32 {
        match self {
            Self::Xoroshiro(r) => r.bounded_nonzero(n),
            Self::Legacy(s) => {
                if n.is_power_of_two() {
                    return ((u64::from(n) * u64::from(Self::legacy_bits(s, 31))) >> 31) as u32;
                }
                loop {
                    let a = Self::legacy_bits(s, 31);
                    let b = a % n;
                    if (a.wrapping_sub(b).wrapping_add(n - 1) as i32) >= 0 {
                        return b;
                    }
                }
            }
        }
    }
    fn fork_positional(&mut self) -> DimensionRandomFactory {
        match self {
            Self::Xoroshiro(r) => DimensionRandomFactory::Xoroshiro(r.fork_positional()),
            Self::Legacy(_) => DimensionRandomFactory::Legacy(self.next_long() as i64),
        }
    }
    fn consume_legacy_ints(&mut self, count: usize) -> AssetResult<()> {
        if let Self::Legacy(s) = self {
            for _ in 0..count {
                Self::legacy_bits(s, 32);
            }
            Ok(())
        } else {
            Err(invalid("legacy octave skip requires LegacyRandomSource"))
        }
    }
}
impl DimensionRandomFactory {
    pub(super) fn from_world_seed(seed: i64, legacy: bool) -> Self {
        if legacy {
            DimensionRandom::legacy(seed).fork_positional()
        } else {
            Self::Xoroshiro(WorldgenRandomFactory::from_world_seed(seed))
        }
    }
    pub(super) fn random_for_hash(self, name: &str) -> DimensionRandom {
        match self {
            Self::Xoroshiro(r) => DimensionRandom::Xoroshiro(r.from_hash(name)),
            Self::Legacy(seed) => {
                // Java String.hashCode is the legacy positional identifier
                // hash, not MD5 and not a Rust hash seed.
                let hash = name
                    .encode_utf16()
                    .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)));
                DimensionRandom::legacy(i64::from(hash) ^ seed)
            }
        }
    }
    pub(super) fn at(self, x: i32, y: i32, z: i32) -> DimensionRandom {
        match self {
            Self::Xoroshiro(r) => DimensionRandom::Xoroshiro(r.at(x, y, z)),
            Self::Legacy(seed) => {
                let v = i64::from(x.wrapping_mul(3_129_871))
                    ^ (i64::from(z) * 116_129_781)
                    ^ i64::from(y);
                let hash = v
                    .wrapping_mul(v)
                    .wrapping_mul(42_317_861)
                    .wrapping_add(v.wrapping_mul(11))
                    >> 16;
                DimensionRandom::legacy(hash ^ seed)
            }
        }
    }
    pub(super) fn named_factory(self, name: &str) -> Self {
        self.random_for_hash(name).fork_positional()
    }
}
// RFC 1321 MD5, exclusively as Minecraft's deterministic non-security
// identifier hash. Digest halves are interpreted as Java big-endian longs.
// arrow-world has no direct MD5 dependency; no Cargo edit is required.
pub(super) fn worldgen_name_hash(input: &[u8]) -> [u64; 2] {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    const SHIFTS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    fn block(state: &mut [u32; 4], bytes: &[u8]) {
        let w: [u32; 16] = std::array::from_fn(|i| {
            let n = i * 4;
            u32::from_le_bytes([bytes[n], bytes[n + 1], bytes[n + 2], bytes[n + 3]])
        });
        let [mut a, mut b, mut c, mut d] = *state;
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | (!b & d), i)
            } else if i < 32 {
                ((d & b) | (!d & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | !d), (7 * i) % 16)
            };
            let new_b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(w[g])
                    .rotate_left(SHIFTS[i / 16][i % 4]),
            );
            (a, b, c, d) = (d, new_b, b, c);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let (chunks, last) = input.as_chunks::<64>();
    for b in chunks {
        block(&mut state, b);
    }
    let mut pad = [0u8; 128];
    pad[..last.len()].copy_from_slice(last);
    pad[last.len()] = 0x80;
    let end = if last.len() < 56 { 64 } else { 128 };
    pad[end - 8..end].copy_from_slice(&(input.len() as u64).wrapping_mul(8).to_le_bytes());
    for b in pad[..end].as_chunks::<64>().0 {
        block(&mut state, b);
    }

    let [a, b, c, d] = state;
    // Explicit word byte reversal is host-independent: convert little-endian bytes to big-endian integers.
    [
        ((u32::from_be_bytes(a.to_le_bytes()) as u64) << 32)
            | u64::from(u32::from_be_bytes(b.to_le_bytes())),
        ((u32::from_be_bytes(c.to_le_bytes()) as u64) << 32)
            | u64::from(u32::from_be_bytes(d.to_le_bytes())),
    ]
}
#[derive(Debug, Clone)]
pub(super) struct GradientLayer {
    offsets: [f64; 3],
    permutation: [u8; 256],
}
pub(super) fn lerp_f32(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}
pub(super) fn quintic_f32(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}
pub(super) fn noise_wrap(x: f64) -> f64 {
    const PERIOD: f64 = 33_554_432.0;
    let half = f64::from_bits((PERIOD / 2.0).to_bits() - 1);
    if x >= -half && x < half {
        x
    } else {
        x - (x / PERIOD + 0.5).floor() * PERIOD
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
    fn perm(&self, i: i32) -> i32 {
        i32::from(self.permutation[(i & 255) as usize])
    }
    fn sample(&self, pos: [f64; 3], smear: Option<f64>) -> f32 {
        const G: [[f32; 3]; 16] = [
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
        let shifted: [f64; 3] = std::array::from_fn(|i| noise_wrap(pos[i]) + self.offsets[i]);
        let base: [i32; 3] = shifted.map(|v| v.floor() as i32);
        let f: [f64; 3] = std::array::from_fn(|i| shifted[i] - f64::from(base[i]));
        let mut d = f.map(|v| v as f32);
        if let Some(s) = smear {
            let chosen = if pos[1] >= 0.0 && pos[1] < f[1] {
                pos[1]
            } else {
                f[1]
            };
            let offset = (chosen / s + f64::from(1.0e-7_f32)).floor() * s;
            d[1] = (f[1] - offset) as f32;
        }
        let corner = |x: i32, y: i32, z: i32| {
            let g = G[(self.perm(self.perm(self.perm(base[0] + x) + base[1] + y) + base[2] + z)
                & 15) as usize];
            g[0] * (d[0] - x as f32) + g[1] * (d[1] - y as f32) + g[2] * (d[2] - z as f32)
        };
        let [tx, ty, tz] = f.map(|v| quintic_f32(v as f32));
        let plane = |z| {
            lerp_f32(
                ty,
                lerp_f32(tx, corner(0, 0, z), corner(1, 0, z)),
                lerp_f32(tx, corner(0, 1, z), corner(1, 1, z)),
            )
        };
        lerp_f32(tz, plane(0), plane(1))
    }
}
#[derive(Debug, Clone)]
pub(super) struct NoiseLayer {
    gradient: GradientLayer,
    frequency: f64,
    amplitude: f32,
    smear: Option<f64>,
}
pub(super) fn sample_noise_stack(layers: &[NoiseLayer], pos: [f64; 3]) -> f32 {
    let mut result = 0.0f32;
    for l in layers {
        result += l.amplitude * l.gradient.sample(pos.map(|v| v * l.frequency), l.smear);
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
        Self::from_dimension_parameters(DimensionRandomFactory::Xoroshiro(*random), name, p, None)
    }
    pub(super) fn from_dimension_assets(
        assets: &WorldgenAssets,
        random: DimensionRandomFactory,
        name: &str,
        legacy_climate_seed: Option<i64>,
    ) -> AssetResult<Self> {
        let p = assets
            .noises
            .get(name)
            .ok_or_else(|| invalid(format!("unknown noise {name}")))?;
        Self::from_dimension_parameters(random, name, p, legacy_climate_seed)
    }
    fn from_dimension_parameters(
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
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f32 {
        sample_noise_stack(&self.layers, [x, y, z])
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
    pub(super) fn from_random(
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
        let alpha = (sample_noise_stack(&self.main, main) + 0.5).clamp(0.0, 1.0);
        if alpha == 0.0 {
            return sample_noise_stack(&self.min, pos);
        }
        if alpha == 1.0 {
            return sample_noise_stack(&self.max, pos);
        }
        lerp_f32(
            alpha,
            sample_noise_stack(&self.min, pos),
            sample_noise_stack(&self.max, pos),
        )
    }
}
