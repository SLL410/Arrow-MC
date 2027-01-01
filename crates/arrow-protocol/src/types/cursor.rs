use super::*;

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
