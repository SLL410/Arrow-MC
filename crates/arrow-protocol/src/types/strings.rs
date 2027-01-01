use super::*;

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
    if s.len() > max_chars {
        let utf16_len = s.encode_utf16().count();
        if utf16_len > max_chars {
            return Err(ProtocolError::StringTooLong {
                len: utf16_len,
                max: max_chars,
                max_chars,
            });
        }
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
    if s.len() > max_chars {
        let utf16_len = s.encode_utf16().count();
        if utf16_len > max_chars {
            return Err(ProtocolError::StringTooLong {
                len: utf16_len,
                max: max_chars,
                max_chars,
            });
        }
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
pub(super) const fn is_valid_namespace_byte(b: u8) -> bool {
    matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.')
}

#[inline]
pub(super) const fn is_valid_path_byte(b: u8) -> bool {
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
pub(super) fn md5_rfc1321(input: &[u8]) -> [u8; 16] {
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
            *word =
                u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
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
