//! Zero-copy / `BytesMut`-friendly wire primitives and codec helpers.

use bytes::{BufMut, BytesMut};
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

use crate::state::ProtocolState;

/// Default maximum string length in UTF-16 code units (standard Java protocol cap).
pub const DEFAULT_MAX_STRING_CHARS: usize = 32_767;

/// Default maximum length-prefixed collection / byte-array count to guard against DoS.
pub const DEFAULT_MAX_ARRAY_LEN: usize = 1_048_576;

/// Errors produced during wire decoding, encoding, framing, or NBT processing.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("unexpected end of buffer: needed {needed} bytes, had {remaining}")]
    UnexpectedEof { needed: usize, remaining: usize },

    #[error("varint exceeds maximum 5 bytes")]
    VarIntTooLong,

    #[error("varlong exceeds maximum 10 bytes")]
    VarLongTooLong,

    #[error("string length {len} exceeds maximum {max} (max_chars={max_chars})")]
    StringTooLong {
        len: usize,
        max: usize,
        max_chars: usize,
    },

    #[error("invalid utf-8 string: {0}")]
    InvalidUtf8(#[from] std::str::Utf8Error),

    #[error("invalid identifier: {0}")]
    InvalidIdentifier(String),

    #[error("length-prefixed array/bytes {len} exceeds maximum {max}")]
    LengthExceedsLimit { len: usize, max: usize },

    #[error("negative length prefix: {0}")]
    NegativeLength(i32),

    #[error("invalid enum discriminant {value} for {kind}")]
    InvalidDiscriminant { kind: &'static str, value: i32 },

    #[error("packet frame length {len} exceeds maximum {max}")]
    FrameTooLarge { len: usize, max: usize },

    #[error("compressed packet uncompressed length {len} below threshold {threshold}")]
    CompressedBelowThreshold { len: usize, threshold: usize },

    #[error("compression error: {0}")]
    Compression(String),

    #[error("nbt error: {0}")]
    Nbt(String),

    #[error("trailing bytes ({remaining}) after decoding packet id {packet_id:#x}")]
    TrailingBytes { packet_id: i32, remaining: usize },

    #[error("packet not valid in protocol state {state:?}")]
    WrongState { state: ProtocolState },
}

pub type ProtocolResult<T> = Result<T, ProtocolError>;

// ---------------------------------------------------------------------------
// VarInt / VarLong
// ---------------------------------------------------------------------------

/// Computes the exact encoded byte length (1..=5) of a protocol VarInt.
#[inline]
pub const fn varint_len(value: i32) -> usize {
    let bits = 32 - ((value as u32) | 1).leading_zeros();
    bits.div_ceil(7) as usize
}

/// Computes the exact encoded byte length (1..=10) of a protocol VarLong.
#[inline]
pub const fn varlong_len(value: i64) -> usize {
    let bits = 64 - ((value as u64) | 1).leading_zeros();
    bits.div_ceil(7) as usize
}

/// Encodes a protocol VarInt into a fixed 5-byte stack array, returning `(bytes, len)`.
///
/// Useful on hot paths that append into `&mut Vec<u8>` without allocating a temporary `BytesMut`.
#[inline]
pub const fn encode_varint_stack(value: i32) -> ([u8; 5], usize) {
    let mut v = value as u32;
    let mut tmp = [0u8; 5];
    let mut idx = 0;
    loop {
        if (v & !0x7F) == 0 {
            tmp[idx] = v as u8;
            idx += 1;
            break;
        }
        tmp[idx] = ((v & 0x7F) as u8) | 0x80;
        idx += 1;
        v >>= 7;
    }
    (tmp, idx)
}

/// Writes a protocol VarInt into a `BytesMut`.
#[inline]
pub fn write_varint(value: i32, buf: &mut BytesMut) {
    let (tmp, idx) = encode_varint_stack(value);
    buf.extend_from_slice(&tmp[..idx]);
}

/// Reads a protocol VarInt from a slice cursor.
#[inline]
pub fn read_varint(input: &mut &[u8]) -> ProtocolResult<i32> {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    loop {
        if input.is_empty() {
            return Err(ProtocolError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        let byte = input[0];
        *input = &input[1..];
        // The fifth byte may contain only the four remaining value bits.
        // Reject high-bit aliases rather than truncating into a different value.
        if shift == 28 && byte & 0xF0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result as i32);
        }
        shift += 7;
        if shift >= 32 {
            return Err(ProtocolError::VarIntTooLong);
        }
    }
}

/// Peeks a VarInt from a slice without advancing.
/// Returns `Ok(None)` if the buffer ends cleanly mid-VarInt (fewer than 5 bytes).
pub fn peek_varint(input: &[u8]) -> ProtocolResult<Option<(i32, usize)>> {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    for (i, &byte) in input.iter().enumerate() {
        // The fifth byte may contain only the four remaining value bits.
        // Reject high-bit aliases rather than truncating into a different value.
        if shift == 28 && byte & 0xF0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(Some((result as i32, i + 1)));
        }
        shift += 7;
        if shift >= 32 {
            return Err(ProtocolError::VarIntTooLong);
        }
    }
    Ok(None)
}

/// Reads an `OPTIONAL_VAR_INT` (`0 => None`, `n > 0 => Some(n - 1)`).
#[inline]
pub fn read_optional_varint(input: &mut &[u8]) -> ProtocolResult<Option<i32>> {
    let raw = read_varint(input)?;
    if raw < 0 {
        return Err(ProtocolError::NegativeLength(raw));
    }
    if raw == 0 {
        Ok(None)
    } else {
        Ok(Some(raw - 1))
    }
}

/// Writes an `OPTIONAL_VAR_INT` (`None => 0`, `Some(v) => v + 1`).
#[inline]
pub fn write_optional_varint(value: Option<i32>, buf: &mut BytesMut) {
    match value {
        None => write_varint(0, buf),
        Some(v) => write_varint(v.saturating_add(1), buf),
    }
}

/// Writes a protocol VarLong into a `BytesMut`.
#[inline]
pub fn write_varlong(value: i64, buf: &mut BytesMut) {
    let mut v = value as u64;
    let mut tmp = [0u8; 10];
    let mut idx = 0;
    loop {
        if (v & !0x7F) == 0 {
            tmp[idx] = v as u8;
            idx += 1;
            break;
        }
        tmp[idx] = ((v & 0x7F) as u8) | 0x80;
        idx += 1;
        v >>= 7;
    }
    buf.extend_from_slice(&tmp[..idx]);
}

/// Reads a protocol VarLong from a slice cursor.
#[inline]
pub fn read_varlong(input: &mut &[u8]) -> ProtocolResult<i64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    loop {
        if input.is_empty() {
            return Err(ProtocolError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        let byte = input[0];
        *input = &input[1..];
        // The tenth byte has just one remaining value bit.
        if shift == 63 && byte & 0xFE != 0 {
            return Err(ProtocolError::VarLongTooLong);
        }
        result |= u64::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result as i64);
        }
        shift += 7;
        if shift >= 64 {
            return Err(ProtocolError::VarLongTooLong);
        }
    }
}

// ---------------------------------------------------------------------------
// Prefixed strings & bytes
// ---------------------------------------------------------------------------

/// Writes a VarInt-byte-length-prefixed UTF-8 string with UTF-16 char bound check.
pub fn write_string(s: &str, max_chars: usize, buf: &mut BytesMut) -> ProtocolResult<()> {
    let max_bytes = max_chars.saturating_mul(3);
    if s.len() > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: max_bytes,
            max_chars,
        });
    }
    let utf16_len = s.encode_utf16().count();
    if utf16_len > max_chars {
        return Err(ProtocolError::StringTooLong {
            len: utf16_len,
            max: max_chars,
            max_chars,
        });
    }
    let wire_len = i32::try_from(s.len()).map_err(|_| ProtocolError::StringTooLong {
        len: s.len(),
        max: i32::MAX as usize,
        max_chars,
    })?;
    write_varint(wire_len, buf);
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

/// Zero-copy borrows a VarInt-length-prefixed UTF-8 string from the input cursor.
pub fn read_str<'a>(input: &mut &'a [u8], max_chars: usize) -> ProtocolResult<&'a str> {
    let raw_len = read_varint(input)?;
    if raw_len < 0 {
        return Err(ProtocolError::NegativeLength(raw_len));
    }
    let byte_len = raw_len as usize;
    let max_bytes = max_chars.saturating_mul(3);
    if byte_len > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: byte_len,
            max: max_bytes,
            max_chars,
        });
    }
    if input.len() < byte_len {
        return Err(ProtocolError::UnexpectedEof {
            needed: byte_len,
            remaining: input.len(),
        });
    }
    let (slice, rest) = input.split_at(byte_len);
    *input = rest;
    let s = std::str::from_utf8(slice)?;
    let utf16_len = s.encode_utf16().count();
    if utf16_len > max_chars {
        return Err(ProtocolError::StringTooLong {
            len: utf16_len,
            max: max_chars,
            max_chars,
        });
    }
    Ok(s)
}

/// Reads an owned VarInt-length-prefixed UTF-8 string.
#[inline]
pub fn read_string(input: &mut &[u8], max_chars: usize) -> ProtocolResult<String> {
    read_str(input, max_chars).map(ToOwned::to_owned)
}

/// Writes a VarInt-length-prefixed byte slice.
pub fn write_prefixed_bytes(data: &[u8], buf: &mut BytesMut) -> ProtocolResult<()> {
    let len = i32::try_from(data.len()).map_err(|_| ProtocolError::LengthExceedsLimit {
        len: data.len(),
        max: i32::MAX as usize,
    })?;
    write_varint(len, buf);
    buf.extend_from_slice(data);
    Ok(())
}

/// Zero-copy borrows a VarInt-length-prefixed byte slice.
pub fn read_prefixed_bytes<'a>(input: &mut &'a [u8], max_len: usize) -> ProtocolResult<&'a [u8]> {
    let raw_len = read_varint(input)?;
    if raw_len < 0 {
        return Err(ProtocolError::NegativeLength(raw_len));
    }
    let len = raw_len as usize;
    if len > max_len {
        return Err(ProtocolError::LengthExceedsLimit { len, max: max_len });
    }
    if input.len() < len {
        return Err(ProtocolError::UnexpectedEof {
            needed: len,
            remaining: input.len(),
        });
    }
    let (slice, rest) = input.split_at(len);
    *input = rest;
    Ok(slice)
}

// ---------------------------------------------------------------------------
// Identifier (namespaced resource location)
// ---------------------------------------------------------------------------

/// Namespaced Minecraft resource identifier (`namespace:path`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Identifier(String);

impl Identifier {
    /// Creates an identifier from `namespace` and `path`, validating allowed characters.
    pub fn new(namespace: &str, path: &str) -> ProtocolResult<Self> {
        if namespace.is_empty() || !namespace.bytes().all(is_valid_namespace_byte) {
            return Err(ProtocolError::InvalidIdentifier(format!(
                "{namespace}:{path}"
            )));
        }
        if path.is_empty() || !path.bytes().all(is_valid_path_byte) {
            return Err(ProtocolError::InvalidIdentifier(format!(
                "{namespace}:{path}"
            )));
        }
        let full = format!("{namespace}:{path}");
        if full.len() > DEFAULT_MAX_STRING_CHARS {
            return Err(ProtocolError::InvalidIdentifier(full));
        }
        Ok(Self(full))
    }

    /// Parses `"namespace:path"` or defaults to `"minecraft:<path>"` when `:` is absent.
    pub fn parse(raw: &str) -> ProtocolResult<Self> {
        match raw.split_once(':') {
            Some((ns, path)) => Self::new(ns, path),
            None => Self::new("minecraft", raw),
        }
    }

    /// Convenience constructor for built-in `minecraft:<path>` identifiers.
    pub fn minecraft(path: &str) -> ProtocolResult<Self> {
        Self::new("minecraft", path)
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[inline]
    pub fn namespace(&self) -> &str {
        self.0.split_once(':').map_or("minecraft", |(ns, _)| ns)
    }

    #[inline]
    pub fn path(&self) -> &str {
        self.0.split_once(':').map_or(self.0.as_str(), |(_, p)| p)
    }

    pub fn write(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        write_string(&self.0, DEFAULT_MAX_STRING_CHARS, buf)
    }

    pub fn read(input: &mut &[u8]) -> ProtocolResult<Self> {
        let s = read_str(input, DEFAULT_MAX_STRING_CHARS)?;
        Self::parse(s)
    }
}

impl fmt::Display for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[inline]
const fn is_valid_namespace_byte(b: u8) -> bool {
    matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.')
}

#[inline]
const fn is_valid_path_byte(b: u8) -> bool {
    matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/')
}

// ---------------------------------------------------------------------------
// UUID & offline UUID
// ---------------------------------------------------------------------------

/// Writes a 16-byte big-endian UUID.
#[inline]
pub fn write_uuid(uuid: &Uuid, buf: &mut BytesMut) {
    buf.extend_from_slice(uuid.as_bytes());
}

/// Reads a 16-byte big-endian UUID.
#[inline]
pub fn read_uuid(input: &mut &[u8]) -> ProtocolResult<Uuid> {
    if input.len() < 16 {
        return Err(ProtocolError::UnexpectedEof {
            needed: 16,
            remaining: input.len(),
        });
    }
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&input[..16]);
    *input = &input[16..];
    Ok(Uuid::from_bytes(raw))
}

/// Computes the deterministic offline-mode player UUID (`MD5("OfflinePlayer:<username>")`
/// formatted as an RFC 4122 Version 3 UUID).
pub fn offline_player_uuid(username: &str) -> Uuid {
    let mut msg = Vec::with_capacity("OfflinePlayer:".len() + username.len());
    msg.extend_from_slice(b"OfflinePlayer:");
    msg.extend_from_slice(username.as_bytes());
    let mut digest = md5_rfc1321(&msg);
    // Set version to 3 (MD5 name-based) and variant to RFC 4122.
    digest[6] = (digest[6] & 0x0F) | 0x30;
    digest[8] = (digest[8] & 0x3F) | 0x80;
    Uuid::from_bytes(digest)
}

/// Self-contained RFC 1321 MD5 digest for deterministic offline player UUID derivation.
fn md5_rfc1321(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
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

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word = u32::from_le_bytes([
                chunk[off],
                chunk[off + 1],
                chunk[off + 2],
                chunk[off + 3],
            ]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// BitSet (variable-length & fixed-length)
// ---------------------------------------------------------------------------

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
        let count = i32::try_from(self.words.len()).map_err(|_| {
            ProtocolError::LengthExceedsLimit {
                len: self.words.len(),
                max: i32::MAX as usize,
            }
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

/// Integer block coordinates packed into a single big-endian `i64` on the wire
/// (26-bit X at offset 38, 26-bit Z at offset 12, 12-bit Y at offset 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    #[inline]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn pack(self) -> i64 {
        let x = ((self.x as i64) & 0x03FF_FFFF) << 38;
        let z = ((self.z as i64) & 0x03FF_FFFF) << 12;
        let y = (self.y as i64) & 0x0FFF;
        x | z | y
    }

    #[inline]
    pub const fn unpack(packed: i64) -> Self {
        let x = (packed >> 38) as i32;
        let y = ((packed << 52) >> 52) as i32;
        let z = ((packed << 26) >> 38) as i32;
        Self { x, y, z }
    }

    #[inline]
    pub fn write(self, buf: &mut BytesMut) {
        buf.put_i64(self.pack());
    }

    #[inline]
    pub fn read(input: &mut &[u8]) -> ProtocolResult<Self> {
        if input.len() < 8 {
            return Err(ProtocolError::UnexpectedEof {
                needed: 8,
                remaining: input.len(),
            });
        }
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&input[..8]);
        *input = &input[8..];
        Ok(Self::unpack(i64::from_be_bytes(raw)))
    }
}

// ---------------------------------------------------------------------------
// Angle (1/256 turn)
// ---------------------------------------------------------------------------

/// Entity rotation angle encoded as a single byte in increments of 1/256 of a full turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Angle(pub u8);

impl Angle {
    #[inline]
    pub fn from_degrees(degrees: f32) -> Self {
        let normalized = degrees.rem_euclid(360.0);
        Self(((normalized * (256.0 / 360.0)).floor() as i32 & 0xFF) as u8)
    }

    #[inline]
    pub fn to_degrees(self) -> f32 {
        f32::from(self.0) * (360.0 / 256.0)
    }

    #[inline]
    pub fn write(self, buf: &mut BytesMut) {
        buf.put_u8(self.0);
    }

    #[inline]
    pub fn read(input: &mut &[u8]) -> ProtocolResult<Self> {
        if input.is_empty() {
            return Err(ProtocolError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        let v = input[0];
        *input = &input[1..];
        Ok(Self(v))
    }
}

// ---------------------------------------------------------------------------
// Vec3 / DVec3 / Quat wire codecs
// ---------------------------------------------------------------------------

#[inline]
pub fn write_vec3_f32(v: Vec3, buf: &mut BytesMut) {
    buf.put_f32(v.x);
    buf.put_f32(v.y);
    buf.put_f32(v.z);
}

#[inline]
pub fn read_vec3_f32(input: &mut &[u8]) -> ProtocolResult<Vec3> {
    let mut r = PacketReader::new(input);
    let x = r.read_f32()?;
    let y = r.read_f32()?;
    let z = r.read_f32()?;
    *input = r.remaining_slice();
    Ok(Vec3::new(x, y, z))
}

#[inline]
pub fn write_dvec3_f64(v: DVec3, buf: &mut BytesMut) {
    buf.put_f64(v.x);
    buf.put_f64(v.y);
    buf.put_f64(v.z);
}

#[inline]
pub fn read_dvec3_f64(input: &mut &[u8]) -> ProtocolResult<DVec3> {
    let mut r = PacketReader::new(input);
    let x = r.read_f64()?;
    let y = r.read_f64()?;
    let z = r.read_f64()?;
    *input = r.remaining_slice();
    Ok(DVec3::new(x, y, z))
}

/// Writes a quaternion in wire `(x, y, z, w)` f32 big-endian order.
#[inline]
pub fn write_quat_f32(q: Quat, buf: &mut BytesMut) {
    buf.put_f32(q.x);
    buf.put_f32(q.y);
    buf.put_f32(q.z);
    buf.put_f32(q.w);
}

/// Reads a quaternion in wire `(x, y, z, w)` f32 big-endian order.
#[inline]
pub fn read_quat_f32(input: &mut &[u8]) -> ProtocolResult<Quat> {
    let mut r = PacketReader::new(input);
    let x = r.read_f32()?;
    let y = r.read_f32()?;
    let z = r.read_f32()?;
    let w = r.read_f32()?;
    *input = r.remaining_slice();
    Ok(Quat::from_xyzw(x, y, z, w))
}

// ---------------------------------------------------------------------------
// Low-precision packed Vec3 (`LpVec3` in Minecraft 26.3)
// ---------------------------------------------------------------------------

const LP_VEC3_MAX_QUANTIZED: f64 = 32_766.0;
const LP_VEC3_ABS_MAX: f64 = 1.717_986_918_3e10;
const LP_VEC3_ABS_MIN: f64 = 3.051_944_088_384_301e-5;

#[inline]
fn lp_vec3_sanitize(v: f64) -> f64 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-LP_VEC3_ABS_MAX, LP_VEC3_ABS_MAX)
    }
}

#[inline]
fn lp_vec3_pack_axis(normalized: f64) -> u64 {
    // Matches Java `Math.round((d * 0.5 + 0.5) * 32766.0)`.
    ((normalized * 0.5 + 0.5) * LP_VEC3_MAX_QUANTIZED + 0.5).floor() as u64
}

#[inline]
fn lp_vec3_unpack_axis(bits: u64) -> f64 {
    let q = ((bits & 32_767) as f64).min(LP_VEC3_MAX_QUANTIZED);
    q * 2.0 / LP_VEC3_MAX_QUANTIZED - 1.0
}

/// Writes a 26.3 low-precision packed velocity vector (`LpVec3`).
///
/// Encodes near-zero vectors as a single `0x00` byte, small/medium vectors (`max_abs <= 3.0`)
/// as 6 bytes, and larger vectors as 6 bytes + a continuation VarInt scale factor.
pub fn write_lp_vec3(v: DVec3, buf: &mut BytesMut) {
    let x = lp_vec3_sanitize(v.x);
    let y = lp_vec3_sanitize(v.y);
    let z = lp_vec3_sanitize(v.z);
    let max_abs = x.abs().max(y.abs()).max(z.abs());
    if max_abs < LP_VEC3_ABS_MIN {
        buf.put_u8(0);
        return;
    }

    let scale = max_abs.ceil() as u64;
    let has_continuation = (scale & 3) != scale;
    let header_scale = if has_continuation {
        (scale & 3) | 4
    } else {
        scale
    };

    let scale_f = scale as f64;
    let packed: u64 = header_scale
        | (lp_vec3_pack_axis(x / scale_f) << 3)
        | (lp_vec3_pack_axis(y / scale_f) << 18)
        | (lp_vec3_pack_axis(z / scale_f) << 33);

    buf.put_u8((packed & 0xFF) as u8);
    buf.put_u8(((packed >> 8) & 0xFF) as u8);
    buf.put_u32(((packed >> 16) & 0xFFFF_FFFF) as u32);
    if has_continuation {
        write_varint((scale >> 2) as i32, buf);
    }
}

/// Reads a 26.3 low-precision packed velocity vector (`LpVec3`).
pub fn read_lp_vec3(input: &mut &[u8]) -> ProtocolResult<DVec3> {
    let mut r = PacketReader::new(input);
    let b0 = r.read_u8()?;
    if b0 == 0 {
        *input = r.remaining_slice();
        return Ok(DVec3::ZERO);
    }
    let b1 = r.read_u8()?;
    let hi = r.read_u32()?;
    let packed: u64 = (u64::from(hi) << 16) | (u64::from(b1) << 8) | u64::from(b0);
    let mut scale: u64 = u64::from(b0 & 3);
    if (b0 & 4) == 4 {
        let extra = r.read_varint()? as u32;
        scale |= u64::from(extra) << 2;
    }
    *input = r.remaining_slice();
    let scale_f = scale as f64;
    Ok(DVec3::new(
        lp_vec3_unpack_axis(packed >> 3) * scale_f,
        lp_vec3_unpack_axis(packed >> 18) * scale_f,
        lp_vec3_unpack_axis(packed >> 33) * scale_f,
    ))
}

// ---------------------------------------------------------------------------
// Zero-copy PacketReader & BytesMut PacketWriter
// ---------------------------------------------------------------------------

/// Zero-copy cursor over an immutable packet byte slice.
#[derive(Debug, Clone)]
pub struct PacketReader<'a> {
    slice: &'a [u8],
}

impl<'a> PacketReader<'a> {
    #[inline]
    pub const fn new(slice: &'a [u8]) -> Self {
        Self { slice }
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.slice.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.slice.is_empty()
    }

    #[inline]
    pub const fn remaining_slice(&self) -> &'a [u8] {
        self.slice
    }

    #[inline]
    pub fn read_bytes(&mut self, len: usize) -> ProtocolResult<&'a [u8]> {
        if self.slice.len() < len {
            return Err(ProtocolError::UnexpectedEof {
                needed: len,
                remaining: self.slice.len(),
            });
        }
        let (head, tail) = self.slice.split_at(len);
        self.slice = tail;
        Ok(head)
    }

    #[inline]
    pub fn read_u8(&mut self) -> ProtocolResult<u8> {
        let b = self.read_bytes(1)?;
        Ok(b[0])
    }

    #[inline]
    pub fn read_i8(&mut self) -> ProtocolResult<i8> {
        Ok(self.read_u8()? as i8)
    }

    #[inline]
    pub fn read_bool(&mut self) -> ProtocolResult<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "bool",
                value: i32::from(other),
            }),
        }
    }

    #[inline]
    pub fn read_u16(&mut self) -> ProtocolResult<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_i16(&mut self) -> ProtocolResult<i16> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_i32(&mut self) -> ProtocolResult<i32> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u32(&mut self) -> ProtocolResult<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_i64(&mut self) -> ProtocolResult<i64> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_u64(&mut self) -> ProtocolResult<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_f32(&mut self) -> ProtocolResult<f32> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_f64(&mut self) -> ProtocolResult<f64> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_varint(&mut self) -> ProtocolResult<i32> {
        read_varint(&mut self.slice)
    }

    #[inline]
    pub fn read_optional_varint(&mut self) -> ProtocolResult<Option<i32>> {
        read_optional_varint(&mut self.slice)
    }

    #[inline]
    pub fn read_varlong(&mut self) -> ProtocolResult<i64> {
        read_varlong(&mut self.slice)
    }

    #[inline]
    pub fn read_str(&mut self, max_chars: usize) -> ProtocolResult<&'a str> {
        read_str(&mut self.slice, max_chars)
    }

    #[inline]
    pub fn read_string(&mut self, max_chars: usize) -> ProtocolResult<String> {
        read_string(&mut self.slice, max_chars)
    }

    #[inline]
    pub fn read_prefixed_bytes(&mut self, max_len: usize) -> ProtocolResult<&'a [u8]> {
        read_prefixed_bytes(&mut self.slice, max_len)
    }

    #[inline]
    pub fn read_identifier(&mut self) -> ProtocolResult<Identifier> {
        Identifier::read(&mut self.slice)
    }

    #[inline]
    pub fn read_uuid(&mut self) -> ProtocolResult<Uuid> {
        read_uuid(&mut self.slice)
    }

    #[inline]
    pub fn read_block_pos(&mut self) -> ProtocolResult<BlockPos> {
        BlockPos::read(&mut self.slice)
    }

    #[inline]
    pub fn read_angle(&mut self) -> ProtocolResult<Angle> {
        Angle::read(&mut self.slice)
    }

    #[inline]
    pub fn read_vec3(&mut self) -> ProtocolResult<Vec3> {
        read_vec3_f32(&mut self.slice)
    }

    #[inline]
    pub fn read_dvec3(&mut self) -> ProtocolResult<DVec3> {
        read_dvec3_f64(&mut self.slice)
    }

    #[inline]
    pub fn read_lp_vec3(&mut self) -> ProtocolResult<DVec3> {
        read_lp_vec3(&mut self.slice)
    }

    #[inline]
    pub fn read_quat(&mut self) -> ProtocolResult<Quat> {
        read_quat_f32(&mut self.slice)
    }

    #[inline]
    pub fn read_bitset(&mut self, max_words: usize) -> ProtocolResult<BitSet> {
        BitSet::read(&mut self.slice, max_words)
    }

    /// Reads a bitset encoded via Minecraft 26.3 `ByteBufCodecs.BIT_SET`
    /// (`VarInt` byte-length + little-endian bytes).
    #[inline]
    pub fn read_bitset_bytes(&mut self, max_bytes: usize) -> ProtocolResult<BitSet> {
        BitSet::read_byte_array(&mut self.slice, max_bytes)
    }

    #[inline]
    pub fn read_option<T, F>(&mut self, f: F) -> ProtocolResult<Option<T>>
    where
        F: FnOnce(&mut Self) -> ProtocolResult<T>,
    {
        if self.read_bool()? {
            Ok(Some(f(self)?))
        } else {
            Ok(None)
        }
    }

    pub fn read_vec<T, F>(&mut self, max_len: usize, mut f: F) -> ProtocolResult<Vec<T>>
    where
        F: FnMut(&mut Self) -> ProtocolResult<T>,
    {
        let raw_len = self.read_varint()?;
        if raw_len < 0 {
            return Err(ProtocolError::NegativeLength(raw_len));
        }
        let len = raw_len as usize;
        if len > max_len {
            return Err(ProtocolError::LengthExceedsLimit { len, max: max_len });
        }
        let mut out = Vec::with_capacity(len.min(1024));
        for _ in 0..len {
            out.push(f(self)?);
        }
        Ok(out)
    }
}

/// Thin ergonomic writer over `&mut BytesMut`.
pub struct PacketWriter<'a> {
    buf: &'a mut BytesMut,
}

impl<'a> PacketWriter<'a> {
    #[inline]
    pub fn new(buf: &'a mut BytesMut) -> Self {
        Self { buf }
    }

    #[inline]
    pub fn inner_mut(&mut self) -> &mut BytesMut {
        self.buf
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.buf.put_u8(v);
    }

    #[inline]
    pub fn write_i8(&mut self, v: i8) {
        self.buf.put_i8(v);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.buf.put_u8(u8::from(v));
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.buf.put_u16(v);
    }

    #[inline]
    pub fn write_i16(&mut self, v: i16) {
        self.buf.put_i16(v);
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.buf.put_i32(v);
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.buf.put_i64(v);
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.buf.put_f32(v);
    }

    #[inline]
    pub fn write_f64(&mut self, v: f64) {
        self.buf.put_f64(v);
    }

    #[inline]
    pub fn write_varint(&mut self, v: i32) {
        write_varint(v, self.buf);
    }

    #[inline]
    pub fn write_optional_varint(&mut self, v: Option<i32>) {
        write_optional_varint(v, self.buf);
    }

    #[inline]
    pub fn write_varlong(&mut self, v: i64) {
        write_varlong(v, self.buf);
    }

    #[inline]
    pub fn write_string(&mut self, s: &str, max_chars: usize) -> ProtocolResult<()> {
        write_string(s, max_chars, self.buf)
    }

    #[inline]
    pub fn write_prefixed_bytes(&mut self, data: &[u8]) -> ProtocolResult<()> {
        write_prefixed_bytes(data, self.buf)
    }

    #[inline]
    pub fn write_identifier(&mut self, id: &Identifier) -> ProtocolResult<()> {
        id.write(self.buf)
    }

    #[inline]
    pub fn write_uuid(&mut self, uuid: &Uuid) {
        write_uuid(uuid, self.buf);
    }

    #[inline]
    pub fn write_block_pos(&mut self, pos: BlockPos) {
        pos.write(self.buf);
    }

    #[inline]
    pub fn write_angle(&mut self, angle: Angle) {
        angle.write(self.buf);
    }

    #[inline]
    pub fn write_vec3(&mut self, v: Vec3) {
        write_vec3_f32(v, self.buf);
    }

    #[inline]
    pub fn write_dvec3(&mut self, v: DVec3) {
        write_dvec3_f64(v, self.buf);
    }

    #[inline]
    pub fn write_lp_vec3(&mut self, v: DVec3) {
        write_lp_vec3(v, self.buf);
    }

    #[inline]
    pub fn write_quat(&mut self, q: Quat) {
        write_quat_f32(q, self.buf);
    }

    #[inline]
    pub fn write_bitset(&mut self, bits: &BitSet) -> ProtocolResult<()> {
        bits.write(self.buf)
    }

    /// Writes a bitset encoded via Minecraft 26.3 `ByteBufCodecs.BIT_SET`
    /// (`VarInt` byte-length + trimmed little-endian bytes).
    #[inline]
    pub fn write_bitset_bytes(&mut self, bits: &BitSet) -> ProtocolResult<()> {
        bits.write_byte_array(self.buf)
    }

    #[inline]
    pub fn write_slice(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }
}
