use super::super::*;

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
    pub(in crate::worldgen) fn bounded_nonzero(&mut self, bound: u32) -> u32 {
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
pub(in crate::worldgen) enum DimensionRandom {
    Xoroshiro(WorldgenRandom),
    Legacy(u64),
}
#[derive(Debug, Clone, Copy)]
pub(in crate::worldgen) enum DimensionRandomFactory {
    Xoroshiro(WorldgenRandomFactory),
    Legacy(i64),
}
impl DimensionRandom {
    pub(in crate::worldgen) fn legacy(seed: i64) -> Self {
        Self::Legacy(EndIslandNoise::legacy_state(seed))
    }
    fn legacy_bits(s: &mut u64, bits: u32) -> u32 {
        EndIslandNoise::legacy_next(s, bits)
    }
    pub(in crate::worldgen) fn next_long(&mut self) -> u64 {
        match self {
            Self::Xoroshiro(r) => r.next_long(),
            Self::Legacy(s) => {
                let hi = Self::legacy_bits(s, 32) as i32;
                let lo = Self::legacy_bits(s, 32) as i32;
                ((i64::from(hi) << 32).wrapping_add(i64::from(lo))) as u64
            }
        }
    }
    pub(in crate::worldgen) fn next_double(&mut self) -> f64 {
        match self {
            Self::Xoroshiro(r) => r.next_double(),
            Self::Legacy(s) => {
                let hi = u64::from(Self::legacy_bits(s, 26));
                let lo = u64::from(Self::legacy_bits(s, 27));
                ((hi << 27) | lo) as f64 * (1.0 / 9_007_199_254_740_992.0)
            }
        }
    }
    pub(in crate::worldgen) fn next_float(&mut self) -> f32 {
        match self {
            Self::Xoroshiro(r) => r.next_float(),
            Self::Legacy(s) => Self::legacy_bits(s, 24) as f32 * (1.0 / 16_777_216.0),
        }
    }
    pub(in crate::worldgen) fn bounded_nonzero(&mut self, n: u32) -> u32 {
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
    pub(super) fn fork_positional(&mut self) -> DimensionRandomFactory {
        match self {
            Self::Xoroshiro(r) => DimensionRandomFactory::Xoroshiro(r.fork_positional()),
            Self::Legacy(_) => DimensionRandomFactory::Legacy(self.next_long() as i64),
        }
    }
    pub(super) fn consume_legacy_ints(&mut self, count: usize) -> AssetResult<()> {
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
    pub(in crate::worldgen) fn from_world_seed(seed: i64, legacy: bool) -> Self {
        if legacy {
            DimensionRandom::legacy(seed).fork_positional()
        } else {
            Self::Xoroshiro(WorldgenRandomFactory::from_world_seed(seed))
        }
    }
    pub(in crate::worldgen) fn random_for_hash(self, name: &str) -> DimensionRandom {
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
    pub(in crate::worldgen) fn at(self, x: i32, y: i32, z: i32) -> DimensionRandom {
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
    pub(in crate::worldgen) fn named_factory(self, name: &str) -> Self {
        self.random_for_hash(name).fork_positional()
    }
}
// RFC 1321 MD5, exclusively as Minecraft's deterministic non-security
// identifier hash. Digest halves are interpreted as Java big-endian longs.
// arrow-world has no direct MD5 dependency; no Cargo edit is required.
pub(in crate::worldgen) fn worldgen_name_hash(input: &[u8]) -> [u64; 2] {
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
