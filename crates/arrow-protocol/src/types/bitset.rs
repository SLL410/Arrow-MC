use super::*;

/// Variable-length protocol BitSet (`VarInt` long count + `u64` words).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    pub fn new() -> Self {
        Self { words: Vec::new() }
    }

    pub fn from_words(words: Vec<u64>) -> Self {
        Self { words }
    }

    #[inline]
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    #[inline]
    pub fn get(&self, bit: usize) -> bool {
        let word_idx = bit / 64;
        let bit_idx = bit % 64;
        self.words
            .get(word_idx)
            .is_some_and(|&w| (w & (1u64 << bit_idx)) != 0)
    }

    pub fn set(&mut self, bit: usize, value: bool) {
        let word_idx = bit / 64;
        let bit_idx = bit % 64;
        if value {
            if word_idx >= self.words.len() {
                self.words.resize(word_idx + 1, 0);
            }
            self.words[word_idx] |= 1u64 << bit_idx;
        } else if let Some(word) = self.words.get_mut(word_idx) {
            *word &= !(1u64 << bit_idx);
        }
    }

    /// Encodes this bitset matching Java `java.util.BitSet.toByteArray()`:
    /// little-endian bytes (`bit k` = `1 << (k % 8)` in `bytes[k / 8]`) with all
    /// trailing zero bytes trimmed (empty bitset -> empty `Vec`).
    #[must_use]
    pub fn to_byte_array(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.words.len() * 8);
        for &word in &self.words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        bytes
    }

    /// Decodes a bitset matching Java `java.util.BitSet.valueOf(byte[])`.
    #[must_use]
    pub fn from_byte_array(bytes: &[u8]) -> Self {
        let trimmed_len = bytes
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |last| last + 1);
        if trimmed_len == 0 {
            return Self::new();
        }
        let word_count = trimmed_len.div_ceil(8);
        let mut words = vec![0u64; word_count];
        for (i, &b) in bytes[..trimmed_len].iter().enumerate() {
            words[i / 8] |= u64::from(b) << ((i % 8) * 8);
        }
        Self { words }
    }

    /// Writes this bitset matching Minecraft 26.3 `ByteBufCodecs.BIT_SET`
    /// (`FriendlyByteBuf.writeByteArray(bitset.toByteArray())`):
    /// `VarInt` byte-length followed by trimmed little-endian bytes.
    pub fn write_byte_array(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let bytes = self.to_byte_array();
        write_prefixed_bytes(&bytes, buf)
    }

    /// Reads a bitset matching Minecraft 26.3 `ByteBufCodecs.BIT_SET`
    /// (`BitSet.valueOf(FriendlyByteBuf.readByteArray(buf))`).
    pub fn read_byte_array(input: &mut &[u8], max_bytes: usize) -> ProtocolResult<Self> {
        let bytes = read_prefixed_bytes(input, max_bytes)?;
        Ok(Self::from_byte_array(bytes))
    }

    /// Writes this bitset in `FriendlyByteBuf.writeBitSet` long-array format
    /// (`VarInt` u64-count + big-endian `u64` words). Note: `ByteBufCodecs.BIT_SET`
    /// (used by `ClientboundLightUpdatePacketData` in 26.3) uses [`Self::write_byte_array`].
    pub fn write(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let count =
            i32::try_from(self.words.len()).map_err(|_| ProtocolError::LengthExceedsLimit {
                len: self.words.len(),
                max: i32::MAX as usize,
            })?;
        write_varint(count, buf);
        for &word in &self.words {
            buf.put_u64(word);
        }
        Ok(())
    }

    pub fn read(input: &mut &[u8], max_words: usize) -> ProtocolResult<Self> {
        let raw_len = read_varint(input)?;
        if raw_len < 0 {
            return Err(ProtocolError::NegativeLength(raw_len));
        }
        let count = raw_len as usize;
        if count > max_words {
            return Err(ProtocolError::LengthExceedsLimit {
                len: count,
                max: max_words,
            });
        }
        let needed = count.saturating_mul(8);
        if input.len() < needed {
            return Err(ProtocolError::UnexpectedEof {
                needed,
                remaining: input.len(),
            });
        }
        let mut words = Vec::with_capacity(count);
        for _ in 0..count {
            let mut b = [0u8; 8];
            b.copy_from_slice(&input[..8]);
            *input = &input[8..];
            words.push(u64::from_be_bytes(b));
        }
        Ok(Self { words })
    }
}

/// Fixed-size protocol BitSet stored in `ceil(N / 8)` raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedBitSet<const BITS: usize> {
    bytes: Vec<u8>,
}

impl<const BITS: usize> FixedBitSet<BITS> {
    #[inline]
    pub const fn byte_len() -> usize {
        BITS.div_ceil(8)
    }

    pub fn new() -> Self {
        Self {
            bytes: vec![0u8; Self::byte_len()],
        }
    }

    #[inline]
    pub fn get(&self, bit: usize) -> bool {
        if bit >= BITS {
            return false;
        }
        (self.bytes[bit / 8] & (1u8 << (bit % 8))) != 0
    }

    #[inline]
    pub fn set(&mut self, bit: usize, value: bool) {
        if bit < BITS {
            if value {
                self.bytes[bit / 8] |= 1u8 << (bit % 8);
            } else {
                self.bytes[bit / 8] &= !(1u8 << (bit % 8));
            }
        }
    }

    pub fn write(&self, buf: &mut BytesMut) {
        buf.extend_from_slice(&self.bytes);
    }

    pub fn read(input: &mut &[u8]) -> ProtocolResult<Self> {
        let len = Self::byte_len();
        if input.len() < len {
            return Err(ProtocolError::UnexpectedEof {
                needed: len,
                remaining: input.len(),
            });
        }
        let bytes = input[..len].to_vec();
        *input = &input[len..];
        Ok(Self { bytes })
    }
}

impl<const BITS: usize> Default for FixedBitSet<BITS> {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Packed BlockPos
// ---------------------------------------------------------------------------
