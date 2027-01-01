use super::*;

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

pub(super) const LP_VEC3_MAX_QUANTIZED: f64 = 32_766.0;
pub(super) const LP_VEC3_ABS_MAX: f64 = 1.717_986_918_3e10;
pub(super) const LP_VEC3_ABS_MIN: f64 = 3.051_944_088_384_301e-5;

#[inline]
pub(super) fn lp_vec3_sanitize(v: f64) -> f64 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-LP_VEC3_ABS_MAX, LP_VEC3_ABS_MAX)
    }
}

#[inline]
pub(super) fn lp_vec3_pack_axis(normalized: f64) -> u64 {
    // Matches Java `Math.round((d * 0.5 + 0.5) * 32766.0)`.
    ((normalized * 0.5 + 0.5) * LP_VEC3_MAX_QUANTIZED + 0.5).floor() as u64
}

#[inline]
pub(super) fn lp_vec3_unpack_axis(bits: u64) -> f64 {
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
