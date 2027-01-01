use super::*;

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
    let Some(&first) = input.first() else {
        return Err(ProtocolError::UnexpectedEof {
            needed: 1,
            remaining: 0,
        });
    };
    *input = &input[1..];
    if (first & 0x80) == 0 {
        return Ok(i32::from(first));
    }
    let mut result: u32 = u32::from(first & 0x7F);
    let mut shift: u32 = 7;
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
