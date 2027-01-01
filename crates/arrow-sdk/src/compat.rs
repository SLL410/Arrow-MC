//! Java behavior a ported plugin depends on.

/// Iterates in key order on every run, unlike a hash map.
pub type OrderedMap<K, V> = std::collections::BTreeMap<K, V>;

const MULTIPLIER: u64 = 0x5_DEEC_E66D;
const MASK: u64 = (1 << 48) - 1;

/// `java.util.Random`: the same 48-bit generator, so the same seed gives the same sequence.
///
/// `nextGaussian` is not provided. Java defines it through `StrictMath.log`, and the platform
/// logarithm available here may differ in the last bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaRng {
    state: u64,
}

impl JavaRng {
    /// `new Random(seed)`.
    #[must_use]
    pub const fn new(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ MULTIPLIER) & MASK,
        }
    }

    /// `Random.next(bits)`, for `bits` in `1..=32`.
    fn next(&mut self, bits: u32) -> i32 {
        self.state = self.state.wrapping_mul(MULTIPLIER).wrapping_add(0xB) & MASK;
        (self.state >> (48 - bits)) as i32
    }

    /// `nextInt()`.
    pub fn next_int(&mut self) -> i32 {
        self.next(32)
    }

    /// `nextInt(bound)`.
    ///
    /// # Panics
    /// If `bound` is not positive, where Java throws `IllegalArgumentException`.
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "bound must be positive");
        let mut bits = self.next(31);
        let last = bound - 1;
        if bound & last == 0 {
            return ((i64::from(bound) * i64::from(bits)) >> 31) as i32;
        }
        loop {
            let value = bits % bound;
            // Java detects the biased tail of the range through this overflow.
            if bits.wrapping_sub(value).wrapping_add(last) >= 0 {
                return value;
            }
            bits = self.next(31);
        }
    }

    /// `nextLong()`.
    pub fn next_long(&mut self) -> i64 {
        let high = i64::from(self.next(32)) << 32;
        high.wrapping_add(i64::from(self.next(32)))
    }

    /// `nextBoolean()`.
    pub fn next_boolean(&mut self) -> bool {
        self.next(1) != 0
    }

    /// `nextFloat()`.
    pub fn next_float(&mut self) -> f32 {
        self.next(24) as f32 / (1u32 << 24) as f32
    }

    /// `nextDouble()`.
    pub fn next_double(&mut self) -> f64 {
        let high = i64::from(self.next(26)) << 27;
        (high + i64::from(self.next(27))) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Printed by OpenJDK 25 `java.util.Random` for the same calls in the same order.
    #[test]
    fn matches_java_util_random() {
        type Row = (i64, i32, i32, i32, i32, i64, bool, u32, u64, i64);
        let rows: [Row; 4] = [
            (
                42,
                -1170105035,
                3,
                10,
                102948884,
                5694868678511409995,
                false,
                0x3f352c85,
                0x3fe54c2d50bb0864,
                7007539562552924240,
            ),
            (
                0,
                -1155484576,
                8,
                3,
                1302116447,
                -6688467811848818630,
                true,
                0x3defa128,
                0x3fe31f174640953b,
                -2594489465545282711,
            ),
            (
                -1,
                1155099827,
                5,
                0,
                1176895439,
                -6233441030884181172,
                false,
                0x3ecc6f8a,
                0x3fea6ff37873c9c7,
                -3016604666839917435,
            ),
            (
                8682522807148012,
                1398255702,
                5,
                3,
                433165373,
                3334917849659536196,
                false,
                0x3f6c1338,
                0x3fd372a2af457e7c,
                -1641703050080039142,
            ),
        ];
        for (seed, int, ten, sixteen, biased, long, boolean, float, double, hash) in rows {
            let mut rng = JavaRng::new(seed);
            assert_eq!(rng.next_int(), int, "seed {seed}");
            assert_eq!(rng.next_int_bound(10), ten);
            assert_eq!(rng.next_int_bound(16), sixteen);
            assert_eq!(rng.next_int_bound(1_610_612_737), biased);
            assert_eq!(rng.next_long(), long);
            assert_eq!(rng.next_boolean(), boolean);
            assert_eq!(rng.next_float().to_bits(), float);
            assert_eq!(rng.next_double().to_bits(), double);
            // This bound rejects a quarter of the draws, so the retry loop runs thousands of times.
            let digest = (0..100_000).fold(0i64, |h, _| {
                h.wrapping_mul(31)
                    .wrapping_add(i64::from(rng.next_int_bound(1_610_612_737)))
            });
            assert_eq!(digest, hash, "seed {seed}");
        }
    }
}
