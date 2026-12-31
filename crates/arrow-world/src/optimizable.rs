//! Equivalence contract for optimizable hot-path operations.
//!
//! Every vectorized, unrolled, or parallelized hot-path kernel in Arrow implements
//! [`OptimizableOp`] with a simple reference [`OptimizableOp::eval_scalar`] alongside
//! [`OptimizableOp::eval_fast`]. Bit-exact parity is verified across deterministic
//! boundary and pseudo-random test vectors so optimizations can never silently drift
//! from vanilla Minecraft 26.3 semantics.

use std::fmt::Debug;

use crate::heightmap::{
    HEIGHTMAP_BITS_PER_ENTRY, HEIGHTMAP_LONGS_LEN, HEIGHTMAP_VALUES_PER_LONG,
};

/// Contract for any hot-path kernel with a scalar reference and an optimized fast path.
pub trait OptimizableOp {
    type Input: ?Sized;
    type Output: PartialEq + Debug;

    /// Clear, minimal scalar reference implementation matching vanilla 26.3 semantics.
    fn eval_scalar(input: &Self::Input) -> Self::Output;

    /// Optimized implementation (unrolled, branchless, or future profile-approved SIMD).
    /// Must produce bit-exact identical output to [`Self::eval_scalar`] for every input.
    fn eval_fast(input: &Self::Input) -> Self::Output;
}

/// Bit-exact 9-bit non-spanning heightmap packer (256 columns -> 37 `u64` words).
pub struct HeightmapPack9Bit;

impl OptimizableOp for HeightmapPack9Bit {
    type Input = [u16; 256];
    type Output = Vec<u64>;

    fn eval_scalar(values: &[u16; 256]) -> Vec<u64> {
        let mut longs = vec![0u64; HEIGHTMAP_LONGS_LEN];
        const MASK: u64 = (1u64 << HEIGHTMAP_BITS_PER_ENTRY) - 1;
        for (idx, &val) in values.iter().enumerate() {
            let word_idx = idx / HEIGHTMAP_VALUES_PER_LONG;
            let bit_offset = (idx % HEIGHTMAP_VALUES_PER_LONG) * HEIGHTMAP_BITS_PER_ENTRY;
            longs[word_idx] |= (u64::from(val) & MASK) << bit_offset;
        }
        longs
    }

    fn eval_fast(values: &[u16; 256]) -> Vec<u64> {
        const MASK: u64 = (1u64 << HEIGHTMAP_BITS_PER_ENTRY) - 1;
        let mut longs = Vec::with_capacity(HEIGHTMAP_LONGS_LEN);
        // 36 full 7-entry words (252 columns) with zero division/modulo on hot loop.
        for chunk in values[..252].as_chunks::<7>().0 {
            let word = (u64::from(chunk[0]) & MASK)
                | ((u64::from(chunk[1]) & MASK) << 9)
                | ((u64::from(chunk[2]) & MASK) << 18)
                | ((u64::from(chunk[3]) & MASK) << 27)
                | ((u64::from(chunk[4]) & MASK) << 36)
                | ((u64::from(chunk[5]) & MASK) << 45)
                | ((u64::from(chunk[6]) & MASK) << 54);
            longs.push(word);
        }
        // Final 4 columns (252..256) packed into word 36.
        let tail = (u64::from(values[252]) & MASK)
            | ((u64::from(values[253]) & MASK) << 9)
            | ((u64::from(values[254]) & MASK) << 18)
            | ((u64::from(values[255]) & MASK) << 27);
        longs.push(tail);
        debug_assert_eq!(longs.len(), HEIGHTMAP_LONGS_LEN);
        longs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic SplitMix64 generator (zero `thread_rng` dependency).
    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
    }

    #[test]
    fn heightmap_pack_9bit_fast_matches_scalar_over_1000_seeded_and_boundary_vectors() {
        let boundaries: [[u16; 256]; 5] = [
            [0; 256],
            [384; 256],
            [511; 256],
            [u16::MAX; 256],
            std::array::from_fn(|i| (i * 3) as u16),
        ];
        for vec in &boundaries {
            assert_eq!(
                HeightmapPack9Bit::eval_fast(vec),
                HeightmapPack9Bit::eval_scalar(vec)
            );
        }

        let mut rng = SplitMix64(0xA440_2630_7770_0001);
        for case in 0..1_000u32 {
            let input: [u16; 256] = std::array::from_fn(|_| (rng.next_u64() & 0x0FFF) as u16);
            assert_eq!(
                HeightmapPack9Bit::eval_fast(&input),
                HeightmapPack9Bit::eval_scalar(&input),
                "scalar vs fast mismatch on seeded case {case}"
            );
        }
    }
}
