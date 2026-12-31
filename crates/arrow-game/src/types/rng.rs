/// Seeded xoshiro256++ stream, initialized with SplitMix64.
/// No external randomness or hidden state; the caller owns the stream.
#[derive(Clone, Debug)]
pub struct DeterministicRng {
    state: [u64; 4],
}

impl DeterministicRng {
    pub fn from_seed(seed: u64) -> Self {
        let mut splitmix_state = seed;
        let state = std::array::from_fn(|_| {
            splitmix_state = splitmix_state.wrapping_add(0x9e3779b97f4a7c15);
            let mut value = splitmix_state;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
            value ^ (value >> 31)
        });
        Self { state }
    }

    pub fn next_u64(&mut self) -> u64 {
        let [mut s0, mut s1, mut s2, mut s3] = self.state;
        let result = s0.wrapping_add(s3).rotate_left(23).wrapping_add(s0);
        let shift = s1 << 17;

        s2 ^= s0;
        s3 ^= s1;
        s1 ^= s2;
        s0 ^= s3;
        s2 ^= shift;
        s3 = s3.rotate_left(45);
        self.state = [s0, s1, s2, s3];

        result
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform [0, 1); 24 significant random bits ensure the result cannot round to 1.
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u32() >> 8) as f32) * (1.0 / 16_777_216.0)
    }

    /// Uniform [0, upper), using rejection to avoid modulo bias.
    /// Panics on an empty range.
    pub fn gen_range_u32(&mut self, upper: u32) -> u32 {
        assert!(upper > 0, "random range must be non-empty");
        let threshold = upper.wrapping_neg() % upper;
        loop {
            let value = self.next_u32();
            if value >= threshold {
                return value % upper;
            }
        }
    }
}
