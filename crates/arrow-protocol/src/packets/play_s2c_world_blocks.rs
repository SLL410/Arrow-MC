#![forbid(unsafe_code)]
//! Play clientbound world packet bodies, protocol 777. This module neither
//! mutates a world nor admits packets. Registry/world scope, native edit
//! receipts and reliable queue admission are separate from client ACK.
//! Complex missing STREAM_CODEC bodies require actual typed verified
//! bindings; no guessed opaque NBT/holder/particle/respawn payload accepted.
use crate::generated::packet_ids::play;
use crate::packets::ClientboundPacket;
use crate::state::ProtocolState;
use crate::types::{
    BitSet, BlockPos, Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};
use bytes::BytesMut;
use std::collections::BTreeSet;

const MAX_SECTIONS: usize = 512; // local allocation policy, not fixed Overworld height
const MAX_COMPLEX_BODY: usize = 2 * 1024 * 1024; // local conservative cap
const MAX_CHUNK_BIOMES: usize = 4096;
const MAX_LIGHT_ARRAY: usize = 2048;
fn check_len(n: usize, max: usize) -> ProtocolResult<()> {
    if n > max {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    } else {
        Ok(())
    }
}
fn invalid(kind: &'static str, v: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value: v }
}
fn end(r: &PacketReader<'_>, id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: id,
            remaining: r.remaining(),
        })
    }
}
fn need(r: &PacketReader<'_>, len: usize) -> ProtocolResult<()> {
    if r.remaining() < len {
        Err(ProtocolError::UnexpectedEof {
            needed: len,
            remaining: r.remaining(),
        })
    } else {
        Ok(())
    }
}
fn read_vi_exact(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut v = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        v |= u32::from(b & 0x7f) << (i * 7);
        if b & 0x80 == 0 {
            if i > 0 && b == 0 {
                return Err(invalid("noncanonical VarInt", v as i32));
            }
            return Ok(v as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}

fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = read_vi_exact(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let n = n as usize;
    check_len(n, max)?;
    Ok(n)
}
fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    check_len(n, max)?;
    let n = i32::try_from(n).map_err(|_| ProtocolError::LengthExceedsLimit { len: n, max })?;
    w.write_varint(n);
    Ok(())
}
fn check_pos(p: BlockPos) -> ProtocolResult<()> {
    if BlockPos::unpack(p.pack()) != p {
        return Err(invalid("packed BlockPos out of range", 0));
    }
    Ok(())
}
fn id_nonnegative(n: i32) -> ProtocolResult<i32> {
    if n < 0 {
        Err(invalid("negative registry id", n))
    } else {
        Ok(n)
    }
}

// ----- Fully evidenced primitive packets -----
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelEvent {
    pub event_type: i32,
    pub pos: BlockPos,
    pub data: i32,
    pub global_event: bool,
}
impl LevelEvent {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Javap read 6/16/22/30: BE int, packed BlockPos, BE int, bool.
        let p = Self {
            event_type: r.read_i32()?,
            pos: r.read_block_pos()?,
            data: r.read_i32()?,
            global_event: r.read_bool()?,
        };
        end(r, <Self as ClientboundPacket>::PACKET_ID)?;
        Ok(p)
    }
}
impl ClientboundPacket for LevelEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LEVEL_EVENT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        check_pos(self.pos)?;
        let mut w = PacketWriter::new(b);
        w.write_i32(self.event_type);
        w.write_block_pos(self.pos);
        w.write_i32(self.data);
        w.write_bool(self.global_event);
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetChunkCacheRadius {
    pub radius: i32,
}
impl SetChunkCacheRadius {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self {
            radius: read_vi_exact(r)?,
        };
        end(r, <Self as ClientboundPacket>::PACKET_ID)?;
        Ok(p)
    }
}
impl ClientboundPacket for SetChunkCacheRadius {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_CHUNK_CACHE_RADIUS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(b).write_varint(self.radius);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetSimulationDistance {
    pub simulation_distance: i32,
}
impl SetSimulationDistance {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self {
            simulation_distance: read_vi_exact(r)?,
        };
        end(r, <Self as ClientboundPacket>::PACKET_ID)?;
        Ok(p)
    }
}
impl ClientboundPacket for SetSimulationDistance {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_SIMULATION_DISTANCE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(b).write_varint(self.simulation_distance);
        Ok(())
    }
}

// Signed VarInt per actual read/write; negotiated semantic radius/sim limits
// belong to native caller, not an invented wire clamp.

// ----- Light: prior supplied 26.3 verification incl BIT_SET$15 -----
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightProfile {
    pub section_min_y: i32,
    pub section_count: u16,
    pub has_sky: bool,
}
impl LightProfile {
    pub fn sections(self) -> ProtocolResult<usize> {
        let n = usize::from(self.section_count);
        if n == 0
            || n > MAX_SECTIONS
            || self.section_min_y.checked_sub(1).is_none()
            || self
                .section_min_y
                .checked_add(i32::from(self.section_count))
                .is_none()
        {
            return Err(invalid(
                "light dimension profile",
                i32::from(self.section_count),
            ));
        }
        Ok(n + 2)
    }
    pub fn index(self, section_y: i32) -> ProtocolResult<usize> {
        let n = self.sections()?;
        let i = i64::from(section_y) - (i64::from(self.section_min_y) - 1);
        if i < 0 || i >= n as i64 {
            return Err(invalid("light section y", section_y));
        }
        Ok(i as usize)
    }
}
pub struct LightUpdateData {
    pub sky_y_mask: BitSet,
    pub block_y_mask: BitSet,
    pub empty_sky_y_mask: BitSet,
    pub empty_block_y_mask: BitSet,
    pub sky_updates: Vec<[u8; MAX_LIGHT_ARRAY]>,
    pub block_updates: Vec<[u8; MAX_LIGHT_ARRAY]>,
}
fn mask_count(m: &BitSet, n: usize) -> ProtocolResult<usize> {
    // Local representation cap before allocating trimmed byte array.
    check_len(m.words().len(), n.div_ceil(64))?;
    let bytes = m.to_byte_array();
    check_len(bytes.len(), n.div_ceil(8))?;
    for i in n..bytes.len() * 8 {
        if m.get(i) {
            return Err(invalid("light mask outside dimension", i as i32));
        }
    }
    Ok(bytes.iter().map(|b| b.count_ones() as usize).sum())
}
fn disjoint(a: &BitSet, b: &BitSet, n: usize) -> ProtocolResult<()> {
    for i in 0..n {
        if a.get(i) && b.get(i) {
            return Err(invalid("data and empty light overlap", i as i32));
        }
    }
    Ok(())
}
fn read_light_arrays(
    r: &mut PacketReader<'_>,
    n: usize,
    expected: usize,
) -> ProtocolResult<Vec<[u8; MAX_LIGHT_ARRAY]>> {
    let len = count(r, n)?;
    if len != expected {
        return Err(invalid("light data-mask array count", len as i32));
    }
    // Every valid array has at least the 2-byte VarInt(2048) and 2048 bytes.
    need(r, len * (MAX_LIGHT_ARRAY + 2))?;
    let mut a = Vec::with_capacity(len);
    for _ in 0..len {
        let size = count(r, MAX_LIGHT_ARRAY)?;
        if size != MAX_LIGHT_ARRAY {
            return Err(invalid("light array size", size as i32));
        }
        let b = r.read_bytes(size)?;
        let fixed: [u8; MAX_LIGHT_ARRAY] = b
            .try_into()
            .map_err(|_| invalid("light array size", b.len() as i32))?;
        a.push(fixed);
    }
    Ok(a)
}
fn write_light_arrays(
    w: &mut PacketWriter<'_>,
    a: &[[u8; MAX_LIGHT_ARRAY]],
    n: usize,
) -> ProtocolResult<()> {
    put_count(w, a.len(), n)?;
    for v in a {
        w.write_prefixed_bytes(v)?;
    }
    Ok(())
}
impl LightUpdateData {
    pub fn validate(&self, p: LightProfile) -> ProtocolResult<()> {
        let n = p.sections()?;
        let sky = mask_count(&self.sky_y_mask, n)?;
        let block = mask_count(&self.block_y_mask, n)?;
        mask_count(&self.empty_sky_y_mask, n)?;
        mask_count(&self.empty_block_y_mask, n)?;
        disjoint(&self.sky_y_mask, &self.empty_sky_y_mask, n)?;
        disjoint(&self.block_y_mask, &self.empty_block_y_mask, n)?;
        if sky != self.sky_updates.len() || block != self.block_updates.len() {
            return Err(invalid("light masks/arrays count", 0));
        }
        if !p.has_sky && sky != 0 {
            return Err(invalid("sky data in no-sky dimension", 0));
        }
        // Empty sky bits within bounds are allowed here; actual no-sky empty
        // mask policy comes from native light engine. No guessed full mask.
        Ok(())
    }
    /// Extra native initial-snapshot gate, not required on incremental update.
    pub fn validate_initial_full(&self, p: LightProfile) -> ProtocolResult<()> {
        self.validate(p)?;
        for i in 0..p.sections()? {
            if !(self.block_y_mask.get(i) || self.empty_block_y_mask.get(i))
                || (p.has_sky && !(self.sky_y_mask.get(i) || self.empty_sky_y_mask.get(i)))
            {
                return Err(invalid("initial light coverage missing", i as i32));
            }
        }
        Ok(())
    }
    pub fn write_data(&self, w: &mut PacketWriter<'_>, p: LightProfile) -> ProtocolResult<()> {
        self.validate(p)?;
        let n = p.sections()?;
        // ByteBufCodecs.BIT_SET: VarInt BYTE count + trimmed LE BitSet bytes,
        // NOT legacy VarInt word count + BE u64s.
        w.write_bitset_bytes(&self.sky_y_mask)?;
        w.write_bitset_bytes(&self.block_y_mask)?;
        w.write_bitset_bytes(&self.empty_sky_y_mask)?;
        w.write_bitset_bytes(&self.empty_block_y_mask)?;
        write_light_arrays(w, &self.sky_updates, n)?;
        write_light_arrays(w, &self.block_updates, n)
    }
    pub fn read_data(r: &mut PacketReader<'_>, p: LightProfile) -> ProtocolResult<Self> {
        let n = p.sections()?;
        let cap = n.div_ceil(8);
        // BIT_SET is prefixed bytes; use the same strict length reader
        // as the outer packet, rather than permitting overflowing aliases.
        let mask = |r: &mut PacketReader<'_>| -> ProtocolResult<BitSet> {
            let size = count(r, cap)?;
            Ok(BitSet::from_byte_array(r.read_bytes(size)?))
        };
        let sky_y_mask = mask(r)?;
        let block_y_mask = mask(r)?;
        let empty_sky_y_mask = mask(r)?;
        let empty_block_y_mask = mask(r)?;
        let sn = mask_count(&sky_y_mask, n)?;
        let bn = mask_count(&block_y_mask, n)?;
        mask_count(&empty_sky_y_mask, n)?;
        mask_count(&empty_block_y_mask, n)?;
        disjoint(&sky_y_mask, &empty_sky_y_mask, n)?;
        disjoint(&block_y_mask, &empty_block_y_mask, n)?;
        if !p.has_sky && sn != 0 {
            return Err(invalid("sky in no-sky dimension", 0));
        }
        let sky_updates = read_light_arrays(r, n, sn)?;
        let block_updates = read_light_arrays(r, n, bn)?;
        let x = Self {
            sky_y_mask,
            block_y_mask,
            empty_sky_y_mask,
            empty_block_y_mask,
            sky_updates,
            block_updates,
        };
        x.validate(p)?;
        Ok(x)
    }
}
pub struct LightUpdate {
    pub x: i32,
    pub z: i32,
    pub light: LightUpdateData,
    pub profile: LightProfile,
}
impl LightUpdate {
    pub fn decode_body(r: &mut PacketReader<'_>, profile: LightProfile) -> ProtocolResult<Self> {
        // Actual standalone x,z are signed VarInts (prior 26.3 verification).
        let x = read_vi_exact(r)?;
        let z = read_vi_exact(r)?;
        let light = LightUpdateData::read_data(r, profile)?;
        end(r, <Self as ClientboundPacket>::PACKET_ID)?;
        Ok(Self {
            x,
            z,
            light,
            profile,
        })
    }
}
impl ClientboundPacket for LightUpdate {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LIGHT_UPDATE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.light.validate(self.profile)?;
        let mut temp = BytesMut::new();
        let mut w = PacketWriter::new(&mut temp);
        w.write_varint(self.x);
        w.write_varint(self.z);
        self.light.write_data(&mut w, self.profile)?;
        b.extend_from_slice(&temp);
        Ok(())
    }
}
// Utility ONLY for existing combined LevelChunkWithLight outer codec: its
// x,z are fixed BE i32, not standalone LightUpdate's VarInts. No extra packet.
pub fn write_combined_chunk_coords(w: &mut PacketWriter<'_>, x: i32, z: i32) {
    w.write_i32(x);
    w.write_i32(z)
}
pub fn read_combined_chunk_coords(r: &mut PacketReader<'_>) -> ProtocolResult<(i32, i32)> {
    Ok((r.read_i32()?, r.read_i32()?))
}

// ----- Fixed-size PalettedContainer payload utility -----
// Prior supplied chunk.rs/source audit: bits byte, single/indirect palette,
// no palette for global, then non-spanning fixed BE words with NO word count.
// Caller provides actual negotiated palette rules/registry; not inferred from
// max sparse id or guessed 24 sections/global width. This is NOT the missing
// ChunkBiomeData.STREAM_CODEC (we don't guess its coordinates/length wrapper).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteRules {
    pub cells: usize,
    pub min_indirect: u8,
    pub max_indirect: u8,
    pub global_bits: u8,
}
impl PaletteRules {
    fn validate(self) -> ProtocolResult<()> {
        if !matches!(self.cells, 64 | 4096)
            || self.min_indirect == 0
            || self.min_indirect > self.max_indirect
            || self.max_indirect > 16
            || self.global_bits > 31
        {
            return Err(invalid("palette rules", i32::from(self.global_bits)));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PalettedPayload {
    Single(i32),
    Indirect {
        bits: u8,
        palette: Vec<i32>,
        words: Vec<u64>,
    },
    Global {
        bits: u8,
        words: Vec<u64>,
    },
}
fn words_for(cells: usize, bits: u8) -> usize {
    cells.div_ceil(64 / usize::from(bits))
}
fn validate_cells(
    bits: u8,
    words: &[u64],
    rules: PaletteRules,
    palette_len: Option<usize>,
    valid_id: &impl Fn(i32) -> bool,
) -> ProtocolResult<()> {
    let n = words_for(rules.cells, bits);
    if words.len() != n {
        return Err(invalid("fixed palette word count", words.len() as i32));
    }
    let per = 64 / usize::from(bits);
    let mask = (1u64 << bits) - 1;
    for i in 0..rules.cells {
        let v = ((words[i / per] >> ((i % per) * usize::from(bits))) & mask) as i32;
        if let Some(len) = palette_len {
            if v as usize >= len {
                return Err(invalid("local palette index", v));
            }
        } else if !valid_id(v) {
            return Err(invalid("unknown global palette id", v));
        }
    }
    // Preserve untouched padding bits in raw words; do not invent a packed
    // length, cross-long spanning, or normalize actual values.
    Ok(())
}
impl PalettedPayload {
    pub fn validate(
        &self,
        rules: PaletteRules,
        valid_id: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<()> {
        rules.validate()?;
        match self {
            Self::Single(id) => {
                id_nonnegative(*id)?;
                if !valid_id(*id) {
                    return Err(invalid("single palette id", *id));
                }
                Ok(())
            }
            Self::Indirect {
                bits,
                palette,
                words,
            } => {
                if !(rules.min_indirect..=rules.max_indirect).contains(bits) {
                    return Err(invalid("indirect bits", i32::from(*bits)));
                }
                let max = (1usize << *bits).min(rules.cells);
                if palette.is_empty() || palette.len() > max {
                    return Err(invalid("local palette size", palette.len() as i32));
                }
                let mut seen = BTreeSet::new();
                for &id in palette {
                    id_nonnegative(id)?;
                    if !valid_id(id) || !seen.insert(id) {
                        return Err(invalid("local palette id", id));
                    }
                }
                validate_cells(*bits, words, rules, Some(palette.len()), valid_id)
            }
            Self::Global { bits, words } => {
                if *bits != rules.global_bits || *bits <= rules.max_indirect {
                    return Err(invalid("direct palette width", i32::from(*bits)));
                }
                validate_cells(*bits, words, rules, None, valid_id)
            }
        }
    }
    pub fn write(
        &self,
        w: &mut PacketWriter<'_>,
        rules: PaletteRules,
        valid_id: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<()> {
        self.validate(rules, valid_id)?;
        match self {
            Self::Single(id) => {
                w.write_u8(0);
                w.write_varint(*id);
            }
            Self::Indirect {
                bits,
                palette,
                words,
            } => {
                w.write_u8(*bits);
                put_count(w, palette.len(), rules.cells)?;
                for &id in palette {
                    w.write_varint(id);
                }
                for &word in words {
                    w.write_i64(word as i64);
                }
            }
            Self::Global { bits, words } => {
                w.write_u8(*bits);
                for &word in words {
                    w.write_i64(word as i64);
                }
            }
        }
        Ok(())
    }
    pub fn read(
        r: &mut PacketReader<'_>,
        rules: PaletteRules,
        valid_id: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<Self> {
        rules.validate()?;
        let bits = r.read_u8()?;
        let value = if bits == 0 {
            Self::Single(read_vi_exact(r)?)
        } else {
            let palette = if (rules.min_indirect..=rules.max_indirect).contains(&bits) {
                let n = count(r, (1usize << bits).min(rules.cells))?;
                if n == 0 {
                    return Err(invalid("empty indirect palette", 0));
                }
                need(r, n)?;
                let mut p = Vec::with_capacity(n);
                for _ in 0..n {
                    p.push(read_vi_exact(r)?);
                }
                Some(p)
            } else if bits == rules.global_bits && bits > rules.max_indirect {
                None
            } else {
                return Err(invalid("palette bits", i32::from(bits)));
            };
            let n = words_for(rules.cells, bits);
            need(r, n * 8)?;
            let mut words = Vec::with_capacity(n);
            for _ in 0..n {
                words.push(r.read_u64()?);
            }
            match palette {
                Some(p) => Self::Indirect {
                    bits,
                    palette: p,
                    words,
                },
                None => Self::Global { bits, words },
            }
        };
        value.validate(rules, valid_id)?;
        Ok(value)
    }
}
pub fn encode_biome_sections(
    sections: &[PalettedPayload],
    section_count: u16,
    rules: PaletteRules,
    valid: &impl Fn(i32) -> bool,
) -> ProtocolResult<Vec<u8>> {
    let n = usize::from(section_count);
    if n == 0 || n > MAX_SECTIONS || sections.len() != n || rules.cells != 64 {
        return Err(invalid("biome section profile", n as i32));
    }
    let mut b = BytesMut::new();
    for p in sections {
        p.write(&mut PacketWriter::new(&mut b), rules, valid)?;
        check_len(b.len(), MAX_COMPLEX_BODY)?;
    }
    Ok(b.to_vec())
}
pub fn decode_biome_sections(
    bytes: &[u8],
    section_count: u16,
    rules: PaletteRules,
    valid: &impl Fn(i32) -> bool,
) -> ProtocolResult<Vec<PalettedPayload>> {
    check_len(bytes.len(), MAX_COMPLEX_BODY)?;
    let n = usize::from(section_count);
    if n == 0 || n > MAX_SECTIONS || rules.cells != 64 {
        return Err(invalid("biome section profile", n as i32));
    }
    let mut r = PacketReader::new(bytes);
    let mut sections = Vec::with_capacity(n);
    for _ in 0..n {
        sections.push(PalettedPayload::read(&mut r, rules, valid)?);
    }
    end(&r, play::clientbound::CHUNKS_BIOMES)?;
    Ok(sections)
}

// Existing prior verified ordinary registry codec used VarInt actual ID (NOT
// Holder direct-or-reference id+1). These helpers only apply iff the actual
// field is that codec; the supplied idMapper nested body is not independently
// shown for AddTransientBlock. known must use exact negotiated registry.
pub fn read_ordinary_registry_id(
    r: &mut PacketReader<'_>,
    known: impl Fn(i32) -> bool,
) -> ProtocolResult<i32> {
    let id = id_nonnegative(read_vi_exact(r)?)?;
    if !known(id) {
        Err(invalid("unknown ordinary registry id", id))
    } else {
        Ok(id)
    }
}
pub fn write_ordinary_registry_id(
    w: &mut PacketWriter<'_>,
    id: i32,
    known: impl Fn(i32) -> bool,
) -> ProtocolResult<()> {
    id_nonnegative(id)?;
    if !known(id) {
        return Err(invalid("unknown ordinary registry id", id));
    }
    w.write_varint(id);
    Ok(())
}
// Official registries.json SHA256 51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6:
// minecraft:block has 1286 distinct IDs, exactly 0..=1285. Block states are
// a separate table (blocks.json), consulted through the generated exact map.
const BLOCK_REGISTRY_COUNT: i32 = 1286;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEventFields {
    pub pos: BlockPos,
    pub b0: u8,
    pub b1: u8,
    pub block_id: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEvent(BlockEventFields);
impl BlockEvent {
    pub fn prepare(p: BlockEventFields) -> ProtocolResult<Self> {
        check_pos(p.pos)?;
        if !(0..BLOCK_REGISTRY_COUNT).contains(&p.block_id) {
            return Err(invalid("block registry ID", p.block_id));
        }
        Ok(Self(p))
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::prepare(BlockEventFields {
            pos: r.read_block_pos()?,
            b0: r.read_u8()?,
            b1: r.read_u8()?,
            block_id: read_vi_exact(r)?,
        })?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
    pub fn fields(&self) -> &BlockEventFields {
        &self.0
    }
}
impl ClientboundPacket for BlockEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BLOCK_EVENT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_block_pos(self.0.pos);
        w.write_u8(self.0.b0);
        w.write_u8(self.0.b1);
        w.write_varint(self.0.block_id);
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddTransientBlockFields {
    pub pos: BlockPos,
    pub state_id: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddTransientBlock(AddTransientBlockFields);
impl AddTransientBlock {
    pub fn prepare(p: AddTransientBlockFields) -> ProtocolResult<Self> {
        check_pos(p.pos)?;
        if crate::generated::block_name_for_state(p.state_id).is_none() {
            return Err(invalid("block state registry ID", p.state_id));
        }
        Ok(Self(p))
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::prepare(AddTransientBlockFields {
            pos: r.read_block_pos()?,
            state_id: read_vi_exact(r)?,
        })?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
    pub fn fields(&self) -> &AddTransientBlockFields {
        &self.0
    }
}
impl ClientboundPacket for AddTransientBlock {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ADD_TRANSIENT_BLOCK;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_block_pos(self.0.pos);
        w.write_varint(self.0.state_id);
        b.extend_from_slice(&tmp);
        Ok(())
    }
}

// Trusted compound wire in MC 26.3: ByteBufCodecs$18 -> FriendlyByteBuf
// read/writeNbt -> NbtIo.read/writeAnyTag, anonymous root, Java MUTF-8.
// ListTag.write wraps heterogeneous members in compound {"":tag}; wrapper
// compounds themselves are double-wrapped. Decode unwraps only one level.
// Local depth/node/byte caps are deliberately more restrictive than trusted Java.
const MAX_BE_NBT_DEPTH: usize = 64;
const MAX_BE_NBT_NODES: usize = 32768;
fn nbt_fault(s: &str) -> ProtocolError {
    ProtocolError::Nbt(s.into())
}
fn nbt_visit(depth: usize, nodes: &mut usize) -> ProtocolResult<()> {
    check_len(depth, MAX_BE_NBT_DEPTH)?;
    *nodes = nodes
        .checked_add(1)
        .ok_or_else(|| nbt_fault("NBT node overflow"))?;
    check_len(*nodes, MAX_BE_NBT_NODES)
}
fn nbt_write_string(s: &str, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
    let raw = super::play_s2c_combat_effects::mutf8_encode(s)?;
    w.write_u16(raw.len() as u16);
    w.inner_mut().extend_from_slice(&raw);
    check_len(w.inner_mut().len(), MAX_COMPLEX_BODY)
}
fn nbt_read_string(r: &mut PacketReader<'_>) -> ProtocolResult<String> {
    let n = r.read_u16()? as usize;
    super::play_s2c_combat_effects::mutf8_decode(r.read_bytes(n)?)
}
fn nbt_write_size(w: &mut PacketWriter<'_>, n: usize, width: usize) -> ProtocolResult<()> {
    let bytes = n
        .checked_mul(width)
        .ok_or_else(|| nbt_fault("NBT length overflow"))?;
    let total = w
        .inner_mut()
        .len()
        .checked_add(4)
        .and_then(|v| v.checked_add(bytes))
        .ok_or_else(|| nbt_fault("NBT size overflow"))?;
    check_len(total, MAX_COMPLEX_BODY)?;
    w.write_i32(i32::try_from(n).map_err(|_| nbt_fault("NBT length overflow"))?);
    Ok(())
}
fn nbt_read_size(r: &mut PacketReader<'_>, width: usize) -> ProtocolResult<usize> {
    let n = r.read_i32()?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    let bytes = n
        .checked_mul(width)
        .ok_or_else(|| nbt_fault("NBT length overflow"))?;
    check_len(bytes, MAX_COMPLEX_BODY)?;
    need(r, bytes)?;
    Ok(n)
}
fn nbt_payload_write(
    tag: &crate::nbt::NbtTag,
    w: &mut PacketWriter<'_>,
    depth: usize,
    nodes: &mut usize,
) -> ProtocolResult<()> {
    use crate::nbt::NbtTag::*;
    nbt_visit(depth, nodes)?;
    match tag {
        Byte(v) => w.write_i8(*v),
        Short(v) => w.write_i16(*v),
        Int(v) => w.write_i32(*v),
        Long(v) => w.write_i64(*v),
        Float(v) => w.write_f32(if v.is_nan() {
            f32::from_bits(0x7fc00000)
        } else {
            *v
        }),
        Double(v) => w.write_f64(if v.is_nan() {
            f64::from_bits(0x7ff8000000000000)
        } else {
            *v
        }),
        ByteArray(a) => {
            nbt_write_size(w, a.len(), 1)?;
            for &v in a {
                w.write_i8(v);
            }
        }
        String(s) => nbt_write_string(s, w)?,
        IntArray(a) => {
            nbt_write_size(w, a.len(), 4)?;
            for &v in a {
                w.write_i32(v);
            }
        }
        LongArray(a) => {
            nbt_write_size(w, a.len(), 8)?;
            for &v in a {
                w.write_i64(v);
            }
        }
        Compound(c) => {
            let mut seen = BTreeSet::new();
            for (name, value) in c.entries() {
                if !seen.insert(name.as_str()) {
                    return Err(nbt_fault("duplicate compound name"));
                }
                w.write_u8(value.tag_id());
                nbt_write_string(name, w)?;
                nbt_payload_write(value, w, depth + 1, nodes)?;
            }
            w.write_u8(0);
        }
        List(a) => {
            check_len(a.len(), MAX_BE_NBT_NODES)?;
            let raw_id = a.first().map(|v| v.tag_id()).map_or(0, |id| {
                if a.iter().all(|v| v.tag_id() == id) {
                    id
                } else {
                    10
                }
            });
            w.write_u8(raw_id);
            nbt_write_size(w, a.len(), 1)?;
            for value in a {
                let wrapper_like = matches!(value,Compound(c) if c.len()==1&&c.get("").is_some());
                if raw_id == 10 && (value.tag_id() != 10 || wrapper_like) {
                    // A real wire compound containing exactly one empty-name item.
                    nbt_visit(depth + 1, nodes)?;
                    w.write_u8(value.tag_id());
                    w.write_u16(0);
                    nbt_payload_write(value, w, depth + 2, nodes)?;
                    w.write_u8(0);
                } else {
                    nbt_payload_write(value, w, depth + 1, nodes)?;
                }
            }
        }
    }
    check_len(w.inner_mut().len(), MAX_COMPLEX_BODY)
}
fn nbt_payload_read(
    id: u8,
    r: &mut PacketReader<'_>,
    depth: usize,
    nodes: &mut usize,
) -> ProtocolResult<crate::nbt::NbtTag> {
    use crate::nbt::{NbtCompound, NbtTag::*};
    nbt_visit(depth, nodes)?;
    Ok(match id {
        1 => Byte(r.read_i8()?),
        2 => Short(r.read_i16()?),
        3 => Int(r.read_i32()?),
        4 => Long(r.read_i64()?),
        5 => Float(r.read_f32()?),
        6 => Double(r.read_f64()?),
        7 => {
            let n = nbt_read_size(r, 1)?;
            ByteArray(r.read_bytes(n)?.iter().map(|b| *b as i8).collect())
        }
        8 => String(nbt_read_string(r)?),
        9 => {
            let kind = r.read_u8()?;
            let n = nbt_read_size(r, 1)?;
            check_len(n, MAX_BE_NBT_NODES)?;
            if kind > 12 || n > 0 && kind == 0 {
                return Err(nbt_fault("invalid list element tag"));
            }
            let mut a = Vec::with_capacity(n);
            for _ in 0..n {
                let val = nbt_payload_read(kind, r, depth + 1, nodes)?;
                // Java ListTag.tryUnwrap on a raw compound element.
                let val = if let Compound(ref c) = val {
                    if c.len() == 1 {
                        c.get("").cloned().unwrap_or(val)
                    } else {
                        val
                    }
                } else {
                    val
                };
                a.push(val);
            }
            List(a)
        }
        10 => {
            let mut out = NbtCompound::new();
            let mut seen = BTreeSet::new();
            loop {
                let id = r.read_u8()?;
                if id == 0 {
                    break;
                }
                if id > 12 {
                    return Err(nbt_fault("unknown compound child tag"));
                }
                let name = nbt_read_string(r)?;
                if !seen.insert(name.clone()) {
                    return Err(nbt_fault("duplicate compound name"));
                }
                let value = nbt_payload_read(id, r, depth + 1, nodes)?;
                out.push_unchecked(name, value);
            }
            Compound(out)
        }
        11 => {
            let n = nbt_read_size(r, 4)?;
            let mut a = Vec::with_capacity(n);
            for _ in 0..n {
                a.push(r.read_i32()?);
            }
            IntArray(a)
        }
        12 => {
            let n = nbt_read_size(r, 8)?;
            let mut a = Vec::with_capacity(n);
            for _ in 0..n {
                a.push(r.read_i64()?);
            }
            LongArray(a)
        }
        _ => return Err(nbt_fault("unknown NBT tag")),
    })
}
#[derive(Clone, Debug, PartialEq)]
pub struct BlockEntityFields {
    pub pos: BlockPos,
    pub type_id: i32,
    pub tag: crate::nbt::NbtCompound,
}
#[derive(Clone, Debug, PartialEq)]
pub struct BlockEntityData(BlockEntityFields);
impl BlockEntityData {
    pub fn prepare(p: BlockEntityFields) -> ProtocolResult<Self> {
        check_pos(p.pos)?;
        if crate::generated::registries::block_entity_type::by_id(p.type_id).is_none() {
            return Err(invalid("block entity registry ID", p.type_id));
        }
        Ok(Self(p))
    }
    pub fn fields(&self) -> &BlockEntityFields {
        &self.0
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        check_len(r.remaining(), MAX_COMPLEX_BODY)?;
        let pos = r.read_block_pos()?;
        let type_id = read_vi_exact(r)?;
        if crate::generated::registries::block_entity_type::by_id(type_id).is_none() {
            return Err(invalid("block entity registry ID", type_id));
        }
        if r.read_u8()? != 10 {
            return Err(nbt_fault("trusted NBT requires compound root"));
        }
        let mut nodes = 0;
        let crate::nbt::NbtTag::Compound(tag) = nbt_payload_read(10, r, 0, &mut nodes)? else {
            return Err(nbt_fault("compound root"));
        };
        end(r, Self::PACKET_ID)?;
        Self::prepare(BlockEntityFields { pos, type_id, tag })
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_block_pos(self.0.pos);
        w.write_varint(self.0.type_id);
        w.write_u8(10);
        let mut nodes = 0;
        // Avoid cloning the caller tree as an unbounded staging operation.
        nbt_visit(0, &mut nodes)?;
        let mut seen = BTreeSet::new();
        for (name, tag) in self.0.tag.entries() {
            if !seen.insert(name.as_str()) {
                return Err(nbt_fault("duplicate compound name"));
            }
            w.write_u8(tag.tag_id());
            nbt_write_string(name, &mut w)?;
            nbt_payload_write(tag, &mut w, 1, &mut nodes)?;
        }
        w.write_u8(0);
        check_len(tmp.len(), MAX_COMPLEX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ClientboundPacket for BlockEntityData {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BLOCK_ENTITY_DATA;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(b)
    }
}

/// Bytecode: ChunkBiomeData.STREAM_CODEC = ChunkPos.STREAM_CODEC then
/// byteArray(2097152). FriendlyByteBuf.writeChunkPos writes one BE packed
/// long (Z high/X low), NOT the combined chunk packet's two i32 X,Z fields.
/// Keep actual per-section palettes validated against the supplied dimension
/// and biome registry, not an unchecked opaque blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkBiomeData {
    pub chunk_x: i32,
    pub chunk_z: i32,
    sections: Vec<PalettedPayload>,
    wire: Vec<u8>,
}
impl ChunkBiomeData {
    pub fn from_sections(
        chunk_x: i32,
        chunk_z: i32,
        sections: Vec<PalettedPayload>,
        section_count: u16,
        rules: PaletteRules,
        valid: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<Self> {
        let wire = encode_biome_sections(&sections, section_count, rules, valid)?;
        Ok(Self {
            chunk_x,
            chunk_z,
            sections,
            wire,
        })
    }
    pub fn sections(&self) -> &[PalettedPayload] {
        &self.sections
    }
    fn read(
        r: &mut PacketReader<'_>,
        section_count: u16,
        rules: PaletteRules,
        valid: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<Self> {
        let packed = r.read_i64()? as u64;
        let chunk_x = packed as u32 as i32;
        let chunk_z = (packed >> 32) as u32 as i32;
        let n = count(r, MAX_COMPLEX_BODY)?;
        let raw = r.read_bytes(n)?;
        let sections = decode_biome_sections(raw, section_count, rules, valid)?;
        let p = Self::from_sections(chunk_x, chunk_z, sections, section_count, rules, valid)?;
        if p.wire != raw {
            return Err(invalid("noncanonical biome payload", 0));
        }
        Ok(p)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunksBiomes(Vec<ChunkBiomeData>);
impl ChunksBiomes {
    pub fn prepare(entries: Vec<ChunkBiomeData>) -> ProtocolResult<Self> {
        check_len(entries.len(), MAX_CHUNK_BIOMES)?;
        let mut total = 5usize;
        for entry in &entries {
            total = total.checked_add(13 + entry.wire.len()).ok_or(
                ProtocolError::LengthExceedsLimit {
                    len: usize::MAX,
                    max: MAX_COMPLEX_BODY,
                },
            )?;
            check_len(total, MAX_COMPLEX_BODY)?;
        }
        Ok(Self(entries))
    }
    pub fn decode_body(
        r: &mut PacketReader<'_>,
        section_count: u16,
        rules: PaletteRules,
        valid: &impl Fn(i32) -> bool,
    ) -> ProtocolResult<Self> {
        check_len(r.remaining(), MAX_COMPLEX_BODY)?;
        let n = count(r, MAX_CHUNK_BIOMES)?;
        need(r, n * 9)?;
        let mut rows = Vec::with_capacity(n);
        for _ in 0..n {
            rows.push(ChunkBiomeData::read(r, section_count, rules, valid)?);
        }
        end(r, Self::PACKET_ID)?;
        Self::prepare(rows)
    }
    pub fn entries(&self) -> &[ChunkBiomeData] {
        &self.0
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        put_count(&mut w, self.0.len(), MAX_CHUNK_BIOMES)?;
        for e in &self.0 {
            let packed = ((e.chunk_z as u32 as u64) << 32) | (e.chunk_x as u32 as u64);
            w.write_i64(packed as i64);
            w.write_prefixed_bytes(&e.wire)?;
        }
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ClientboundPacket for ChunksBiomes {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CHUNKS_BIOMES;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(b)
    }
}

// Virtual Minecraft explosion packet visuals only. Pinned named 26.3 JAR
// a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
// ParticleTypes.STREAM_CODEC dispatches ordinary registry ID to its
// unframed type codec. 106 simple / 22 specialized rows were joined by
// actual registration name against official registries.json (128/128).
// The ItemStackTemplate branch inherits inventory.rs' remaining DCP
// coverage limitation; unknown unframed component IDs fail closed.
const SIMPLE_PARTICLES: &[i32] = &[
    0, 3, 4, 5, 6, 11, 12, 13, 14, 16, 17, 18, 19, 20, 24, 25, 26, 27, 29, 30, 31, 32, 33, 34, 35,
    37, 38, 39, 40, 41, 42, 43, 44, 45, 47, 49, 50, 51, 53, 54, 55, 60, 61, 62, 63, 64, 65, 66, 67,
    68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91,
    92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111,
    112, 113, 114, 116, 117, 118, 119, 120, 122, 123, 124, 126, 127,
];
pub const EXPLODE_ALL_NESTED_COMPONENTS_VERIFIED: bool = false;
const MAX_EXPLOSION_PARTICLE_ENTRIES: usize = 4096;
fn strict_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(invalid("noncanonical boolean", i32::from(n))),
    }
}
fn finite32(v: f32) -> ProtocolResult<f32> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid("nonfinite visual float", 0))
    }
}
fn vec3_read(r: &mut PacketReader<'_>) -> ProtocolResult<[f64; 3]> {
    let v = [r.read_f64()?, r.read_f64()?, r.read_f64()?];
    if !v.iter().all(|x| x.is_finite()) {
        return Err(invalid("nonfinite Vec3", 0));
    }
    Ok(v)
}
fn vec3_write(w: &mut PacketWriter<'_>, v: [f64; 3]) -> ProtocolResult<()> {
    if !v.iter().all(|x| x.is_finite()) {
        return Err(invalid("nonfinite Vec3", 0));
    }
    for x in v {
        w.write_f64(x);
    }
    Ok(())
}
fn dust_scale(v: f32) -> ProtocolResult<f32> {
    // ScalableParticleOptionsBase constructor clamps .01..4; valid canonical
    // server outputs are within this interval. Local strict rejection of a
    // noncanonical scale prevents accepting semantically changed bytes.
    if (0.01..=4.0).contains(&v) {
        Ok(v)
    } else {
        Err(invalid("dust scale", 0))
    }
}
fn block_state_id(id: i32) -> ProtocolResult<i32> {
    if crate::generated::block_name_for_state(id).is_none() {
        Err(invalid("particle block state", id))
    } else {
        Ok(id)
    }
}
fn identifier_read(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    let n = count(r, 32767 * 3)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    if s.encode_utf16().count() > 32767 {
        return Err(invalid("identifier UTF16 length", 0));
    }
    Identifier::parse(s)
}
#[derive(Clone, Debug, PartialEq)]
pub enum VibrationDestination {
    Block(BlockPos),
    Entity { entity_id: i32, y_offset: f32 },
}
#[derive(Clone, Debug, PartialEq)]
pub enum ExplosionParticle {
    Simple(i32),
    Block {
        type_id: i32,
        state_id: i32,
    },
    Geyser {
        type_id: i32,
        water_blocks: i32,
    },
    GeyserBase {
        type_id: i32,
        water_blocks: i32,
        burst_impulse_base: f32,
    },
    DragonBreath {
        power: f32,
    },
    Dust {
        color: i32,
        scale: f32,
    },
    DustTransition {
        from_color: i32,
        to_color: i32,
        scale: f32,
    },
    Spell {
        type_id: i32,
        color: i32,
        power: f32,
    },
    Colored {
        type_id: i32,
        color: i32,
    },
    SculkCharge {
        roll: f32,
    },
    Item(crate::packets::inventory::ItemStackTemplate),
    Vibration {
        destination: VibrationDestination,
        arrival_ticks: i32,
    },
    Trail {
        target: [f64; 3],
        color: i32,
        duration: i32,
    },
    Shriek {
        delay: i32,
    },
}
impl ExplosionParticle {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = read_vi_exact(r)?;
        Ok(match id {
            1 | 2 | 36 | 121 | 125 => Self::Block {
                type_id: id,
                state_id: block_state_id(read_vi_exact(r)?)?,
            },
            7 | 10 => Self::Geyser {
                type_id: id,
                water_blocks: r.read_i32()?,
            },
            8 | 9 => Self::GeyserBase {
                type_id: id,
                water_blocks: r.read_i32()?,
                burst_impulse_base: finite32(r.read_f32()?)?,
            },
            15 => Self::DragonBreath {
                power: finite32(r.read_f32()?)?,
            },
            21 => Self::Dust {
                color: r.read_i32()?,
                scale: dust_scale(r.read_f32()?)?,
            },
            22 => Self::DustTransition {
                from_color: r.read_i32()?,
                to_color: r.read_i32()?,
                scale: dust_scale(r.read_f32()?)?,
            },
            23 | 56 => Self::Spell {
                type_id: id,
                color: r.read_i32()?,
                power: finite32(r.read_f32()?)?,
            },
            28 | 46 | 52 => Self::Colored {
                type_id: id,
                color: r.read_i32()?,
            },
            48 => Self::SculkCharge {
                roll: finite32(r.read_f32()?)?,
            },
            57 => {
                let item = crate::packets::inventory::ItemStackTemplate::read(r)?;
                if crate::generated::registries::item::by_id(item.item_id).is_none() {
                    return Err(invalid("particle item registry ID", item.item_id));
                }
                Self::Item(item)
            }
            58 => {
                let destination = match read_vi_exact(r)? {
                    0 => VibrationDestination::Block(r.read_block_pos()?),
                    1 => VibrationDestination::Entity {
                        entity_id: read_vi_exact(r)?,
                        y_offset: finite32(r.read_f32()?)?,
                    },
                    n => return Err(invalid("vibration position source type", n)),
                };
                Self::Vibration {
                    destination,
                    arrival_ticks: read_vi_exact(r)?,
                }
            }
            59 => Self::Trail {
                target: vec3_read(r)?,
                color: r.read_i32()?,
                duration: read_vi_exact(r)?,
            },
            115 => Self::Shriek {
                delay: read_vi_exact(r)?,
            },
            n if SIMPLE_PARTICLES.binary_search(&n).is_ok() => Self::Simple(n),
            n => return Err(invalid("unknown particle registry ID", n)),
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Simple(n) => {
                if SIMPLE_PARTICLES.binary_search(n).is_err() {
                    return Err(invalid("not a simple particle", *n));
                }
                w.write_varint(*n);
            }
            Self::Block { type_id, state_id } => {
                if !matches!(type_id, 1 | 2 | 36 | 121 | 125) {
                    return Err(invalid("block particle type", *type_id));
                }
                w.write_varint(*type_id);
                w.write_varint(block_state_id(*state_id)?);
            }
            Self::Geyser {
                type_id,
                water_blocks,
            } => {
                if !matches!(type_id, 7 | 10) {
                    return Err(invalid("geyser type", *type_id));
                }
                w.write_varint(*type_id);
                w.write_i32(*water_blocks);
            }
            Self::GeyserBase {
                type_id,
                water_blocks,
                burst_impulse_base,
            } => {
                if !matches!(type_id, 8 | 9) {
                    return Err(invalid("geyser base type", *type_id));
                }
                w.write_varint(*type_id);
                w.write_i32(*water_blocks);
                w.write_f32(finite32(*burst_impulse_base)?);
            }
            Self::DragonBreath { power } => {
                w.write_varint(15);
                w.write_f32(finite32(*power)?);
            }
            Self::Dust { color, scale } => {
                w.write_varint(21);
                w.write_i32(*color);
                w.write_f32(dust_scale(*scale)?);
            }
            Self::DustTransition {
                from_color,
                to_color,
                scale,
            } => {
                w.write_varint(22);
                w.write_i32(*from_color);
                w.write_i32(*to_color);
                w.write_f32(dust_scale(*scale)?);
            }
            Self::Spell {
                type_id,
                color,
                power,
            } => {
                if !matches!(type_id, 23 | 56) {
                    return Err(invalid("spell particle type", *type_id));
                }
                w.write_varint(*type_id);
                w.write_i32(*color);
                w.write_f32(finite32(*power)?);
            }
            Self::Colored { type_id, color } => {
                if !matches!(type_id, 28 | 46 | 52) {
                    return Err(invalid("colored particle type", *type_id));
                }
                w.write_varint(*type_id);
                w.write_i32(*color);
            }
            Self::SculkCharge { roll } => {
                w.write_varint(48);
                w.write_f32(finite32(*roll)?);
            }
            Self::Item(item) => {
                if crate::generated::registries::item::by_id(item.item_id).is_none() {
                    return Err(invalid("particle item registry ID", item.item_id));
                }
                w.write_varint(57);
                item.write(w.inner_mut())?;
            }
            Self::Vibration {
                destination,
                arrival_ticks,
            } => {
                w.write_varint(58);
                match destination {
                    VibrationDestination::Block(pos) => {
                        check_pos(*pos)?;
                        w.write_varint(0);
                        w.write_block_pos(*pos);
                    }
                    VibrationDestination::Entity {
                        entity_id,
                        y_offset,
                    } => {
                        w.write_varint(1);
                        w.write_varint(*entity_id);
                        w.write_f32(finite32(*y_offset)?);
                    }
                }
                w.write_varint(*arrival_ticks);
            }
            Self::Trail {
                target,
                color,
                duration,
            } => {
                w.write_varint(59);
                vec3_write(w, *target)?;
                w.write_i32(*color);
                w.write_varint(*duration);
            }
            Self::Shriek { delay } => {
                w.write_varint(115);
                w.write_varint(*delay);
            }
        }
        check_len(w.inner_mut().len(), MAX_COMPLEX_BODY)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum ExplosionSound {
    Registry(i32),
    Direct {
        location: Identifier,
        fixed_range: Option<f32>,
    },
}
impl ExplosionSound {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = read_vi_exact(r)?;
        match v {
            0 => {
                let location = identifier_read(r)?;
                let fixed_range = if strict_bool(r)? {
                    Some(finite32(r.read_f32()?)?)
                } else {
                    None
                };
                Ok(Self::Direct {
                    location,
                    fixed_range,
                })
            }
            n if n > 0 && crate::generated::registries::sound_event::by_id(n - 1).is_some() => {
                Ok(Self::Registry(n - 1))
            }
            n => Err(invalid("sound holder", n)),
        }
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Registry(id) => {
                if crate::generated::registries::sound_event::by_id(*id).is_none() {
                    return Err(invalid("sound registry ID", *id));
                }
                w.write_varint(
                    id.checked_add(1)
                        .ok_or_else(|| invalid("sound registry ID overflow", *id))?,
                );
            }
            Self::Direct {
                location,
                fixed_range,
            } => {
                w.write_varint(0);
                w.write_identifier(location)?;
                w.write_bool(fixed_range.is_some());
                if let Some(r) = fixed_range {
                    w.write_f32(finite32(*r)?);
                }
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WeightedExplosionParticle {
    pub particle: ExplosionParticle,
    pub scaling: f32,
    pub speed: f32,
    pub weight: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ExplodeFields {
    pub center: [f64; 3],
    pub radius: f32,
    pub block_count: i32,
    pub player_knockback: Option<[f64; 3]>,
    pub explosion_particle: ExplosionParticle,
    pub explosion_sound: ExplosionSound,
    pub block_particles: Vec<WeightedExplosionParticle>,
    pub play_sound: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Explode(ExplodeFields);
impl Explode {
    fn write_fields(p: &ExplodeFields, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        vec3_write(w, p.center)?;
        if p.radius < 0.0 {
            return Err(invalid("negative visual radius", 0));
        }
        w.write_f32(finite32(p.radius)?);
        id_nonnegative(p.block_count)?;
        check_len(p.block_count as usize, 1_048_576)?;
        w.write_i32(p.block_count);
        w.write_bool(p.player_knockback.is_some());
        if let Some(v) = p.player_knockback {
            vec3_write(w, v)?;
        }
        p.explosion_particle.write(w)?;
        p.explosion_sound.write(w)?;
        put_count(w, p.block_particles.len(), MAX_EXPLOSION_PARTICLE_ENTRIES)?;
        let mut total = 0i32;
        for e in &p.block_particles {
            e.particle.write(w)?;
            w.write_f32(finite32(e.scaling)?);
            w.write_f32(finite32(e.speed)?);
            total = total
                .checked_add(id_nonnegative(e.weight)?)
                .ok_or_else(|| invalid("particle weight overflow", e.weight))?;
            w.write_varint(e.weight);
        }
        w.write_bool(p.play_sound);
        check_len(w.inner_mut().len(), MAX_COMPLEX_BODY)
    }
    pub fn prepare(p: ExplodeFields) -> ProtocolResult<Self> {
        let mut b = BytesMut::new();
        Self::write_fields(&p, &mut PacketWriter::new(&mut b))?;
        Ok(Self(p))
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        check_len(r.remaining(), MAX_COMPLEX_BODY)?;
        let center = vec3_read(r)?;
        let radius = finite32(r.read_f32()?)?;
        if radius < 0.0 {
            return Err(invalid("negative visual radius", 0));
        }
        let block_count = id_nonnegative(r.read_i32()?)?;
        check_len(block_count as usize, 1_048_576)?;
        let player_knockback = if strict_bool(r)? {
            Some(vec3_read(r)?)
        } else {
            None
        };
        let explosion_particle = ExplosionParticle::read(r)?;
        let explosion_sound = ExplosionSound::read(r)?;
        let n = count(r, MAX_EXPLOSION_PARTICLE_ENTRIES)?;
        need(r, n * 10 + 1)?;
        let mut total = 0i32;
        let mut block_particles = Vec::with_capacity(n);
        for _ in 0..n {
            let particle = ExplosionParticle::read(r)?;
            let scaling = finite32(r.read_f32()?)?;
            let speed = finite32(r.read_f32()?)?;
            let weight = id_nonnegative(read_vi_exact(r)?)?;
            total = total
                .checked_add(weight)
                .ok_or_else(|| invalid("particle weight overflow", weight))?;
            block_particles.push(WeightedExplosionParticle {
                particle,
                scaling,
                speed,
                weight,
            });
        }
        let play_sound = strict_bool(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self(ExplodeFields {
            center,
            radius,
            block_count,
            player_knockback,
            explosion_particle,
            explosion_sound,
            block_particles,
            play_sound,
        }))
    }
    pub fn fields(&self) -> &ExplodeFields {
        &self.0
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        Self::write_fields(&self.0, &mut PacketWriter::new(&mut tmp))?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ClientboundPacket for Explode {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::EXPLODE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(b)
    }
}

// SetDefaultSpawnPosition is LevelData.RespawnData (not ClientboundRespawn):
// GlobalPos(ResourceKey dimension, packed BlockPos), FLOAT yaw, FLOAT pitch.
#[derive(Clone, Debug, PartialEq)]
pub struct RespawnData {
    pub dimension: Identifier,
    pub pos: BlockPos,
    pub yaw: f32,
    pub pitch: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SetDefaultSpawnPosition(RespawnData);
impl SetDefaultSpawnPosition {
    pub fn prepare(p: RespawnData) -> ProtocolResult<Self> {
        check_pos(p.pos)?;
        finite32(p.yaw)?;
        finite32(p.pitch)?;
        Ok(Self(p))
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::prepare(RespawnData {
            dimension: identifier_read(r)?,
            pos: r.read_block_pos()?,
            yaw: finite32(r.read_f32()?)?,
            pitch: finite32(r.read_f32()?)?,
        })?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
    pub fn respawn_data(&self) -> &RespawnData {
        &self.0
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_identifier(&self.0.dimension)?;
        w.write_block_pos(self.0.pos);
        w.write_f32(self.0.yaw);
        w.write_f32(self.0.pitch);
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ClientboundPacket for SetDefaultSpawnPosition {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_DEFAULT_SPAWN_POSITION;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_body(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reader(b: &[u8]) -> PacketReader<'_> {
        PacketReader::new(b)
    }
    fn pos() -> BlockPos {
        BlockPos::new(0, 0, 0)
    }
    #[test]
    fn distance_ids_roundtrip() {
        let r = SetChunkCacheRadius { radius: 300 };
        let s = SetSimulationDistance {
            simulation_distance: 8,
        };
        let mut b = BytesMut::new();
        r.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[0xac, 0x02]);
        assert_eq!(
            SetChunkCacheRadius::decode_body(&mut reader(&b)).unwrap(),
            r
        );
        b.clear();
        s.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[8]);
        assert_eq!(
            SetSimulationDistance::decode_body(&mut reader(&b)).unwrap(),
            s
        );
        assert_eq!(<SetChunkCacheRadius as ClientboundPacket>::PACKET_ID, 97);
        assert_eq!(<SetSimulationDistance as ClientboundPacket>::PACKET_ID, 113);
    }
    #[test]
    fn level_event_fixed_fields() {
        let p = LevelEvent {
            event_type: 0x12345678,
            pos: pos(),
            data: -5,
            global_event: true,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(
            &b[..],
            &[
                0x12, 0x34, 0x56, 0x78, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xfb, 1
            ]
        );
        assert_eq!(LevelEvent::decode_body(&mut reader(&b)).unwrap(), p);
        b.extend_from_slice(&[0]);
        assert!(matches!(
            LevelEvent::decode_body(&mut reader(&b)),
            Err(ProtocolError::TrailingBytes { .. })
        ));
        assert_eq!(<LevelEvent as ClientboundPacket>::PACKET_ID, 47);
    }
    fn profile() -> LightProfile {
        LightProfile {
            section_min_y: -4,
            section_count: 24,
            has_sky: true,
        }
    }
    fn all_empty() -> LightUpdateData {
        LightUpdateData {
            sky_y_mask: BitSet::new(),
            block_y_mask: BitSet::new(),
            empty_sky_y_mask: BitSet::from_words(vec![0x03ff_ffff]),
            empty_block_y_mask: BitSet::from_words(vec![0x03ff_ffff]),
            sky_updates: vec![],
            block_updates: vec![],
        }
    }
    #[test]
    fn real_light_bitset_byte_golden_and_coords() {
        let p = LightUpdate {
            x: 300,
            z: -1,
            profile: profile(),
            light: all_empty(),
        };
        p.light.validate_initial_full(p.profile).unwrap();
        assert_eq!(p.profile.index(-5).unwrap(), 0);
        assert_eq!(p.profile.index(20).unwrap(), 25);
        assert!(p.profile.index(21).is_err());
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(
            &b[..],
            &[
                0xac, 0x02, 0xff, 0xff, 0xff, 0xff, 0x0f, 0, 0, 4, 0xff, 0xff, 0xff, 0x03, 4, 0xff,
                0xff, 0xff, 0x03, 0, 0
            ]
        );
        let got = LightUpdate::decode_body(&mut reader(&b), profile()).unwrap();
        let mut same = BytesMut::new();
        got.encode(&mut same).unwrap();
        assert_eq!(b, same);
        let mut combined = BytesMut::new();
        write_combined_chunk_coords(&mut PacketWriter::new(&mut combined), 300, -1);
        assert_eq!(&combined[..], &[0, 0, 1, 0x2c, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(
            read_combined_chunk_coords(&mut reader(&combined)).unwrap(),
            (300, -1)
        );
        assert_eq!(<LightUpdate as ClientboundPacket>::PACKET_ID, 49);
    }
    #[test]
    fn light_arrays_count_and_mask_validation() {
        let mut l = all_empty();
        l.empty_block_y_mask.set(25, false);
        l.block_y_mask.set(25, true);
        l.block_updates.push([7; 2048]);
        l.validate_initial_full(profile()).unwrap();
        let p = LightUpdate {
            x: 0,
            z: 0,
            profile: profile(),
            light: l,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let got = LightUpdate::decode_body(&mut reader(&b), profile()).unwrap();
        assert_eq!(got.light.block_updates, vec![[7; 2048]]);
        assert!(LightUpdate::decode_body(&mut reader(&b[..b.len() - 1]), profile()).is_err());
        // Reject a complete length-prefixed light section shorter than 2048 bytes (VarInt(1024) + 1024 zeros).
        let mut short_wire = BytesMut::new();
        {
            let mut w = PacketWriter::new(&mut short_wire);
            w.write_varint(0);
            w.write_varint(0);
            let mut short_block_mask = BitSet::new();
            short_block_mask.set(25, true);
            let mut short_empty_block = BitSet::from_words(vec![0x03ff_ffff]);
            short_empty_block.set(25, false);
            w.write_bitset_bytes(&BitSet::new()).unwrap();
            w.write_bitset_bytes(&short_block_mask).unwrap();
            w.write_bitset_bytes(&BitSet::from_words(vec![0x03ff_ffff]))
                .unwrap();
            w.write_bitset_bytes(&short_empty_block).unwrap();
            w.write_varint(0);
            w.write_varint(1);
            w.write_prefixed_bytes(&[0u8; 1024]).unwrap();
        }
        assert!(LightUpdate::decode_body(&mut reader(&short_wire), profile()).is_err());
        let mut bad = all_empty();
        bad.block_y_mask.set(0, true);
        assert!(bad.validate(profile()).is_err());
        bad.empty_block_y_mask.set(0, false);
        assert!(bad.validate(profile()).is_err()); // no data array
        let mut bad = all_empty();
        bad.empty_sky_y_mask.set(26, true);
        assert!(bad.validate(profile()).is_err());
        let mut bad = all_empty();
        bad.empty_sky_y_mask.set(0, false);
        bad.sky_y_mask.set(0, true);
        bad.sky_updates.push([1; 2048]);
        assert!(
            bad.validate(LightProfile {
                has_sky: false,
                ..profile()
            })
            .is_err()
        );
    }
    #[test]
    fn light_non_overworld_profile() {
        let p = LightProfile {
            section_min_y: 0,
            section_count: 8,
            has_sky: false,
        };
        let l = LightUpdateData {
            sky_y_mask: BitSet::new(),
            block_y_mask: BitSet::new(),
            empty_sky_y_mask: BitSet::new(),
            empty_block_y_mask: BitSet::from_words(vec![0x3ff]),
            sky_updates: vec![],
            block_updates: vec![],
        };
        l.validate_initial_full(p).unwrap();
        assert_eq!(p.index(-1).unwrap(), 0);
        assert_eq!(p.index(8).unwrap(), 9);
        assert!(
            l.validate_initial_full(LightProfile {
                section_count: 9,
                ..p
            })
            .is_err()
        );
    }
    fn biome_rules() -> PaletteRules {
        PaletteRules {
            cells: 64,
            min_indirect: 1,
            max_indirect: 3,
            global_bits: 7,
        }
    }
    #[test]
    fn palette_fixed_words_no_length_prefix() {
        let r = biome_rules();
        let p = PalettedPayload::Indirect {
            bits: 1,
            palette: vec![1, 2],
            words: vec![0xaaaa_aaaa_aaaa_aaaa],
        };
        let mut b = BytesMut::new();
        p.write(&mut PacketWriter::new(&mut b), r, &|id| {
            (0..100).contains(&id)
        })
        .unwrap();
        assert_eq!(
            &b[..],
            &[1, 2, 1, 2, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa]
        );
        assert_eq!(
            PalettedPayload::read(&mut reader(&b), r, &|id| (0..100).contains(&id)).unwrap(),
            p
        );
        let g = PalettedPayload::Global {
            bits: 7,
            words: vec![0; 8],
        };
        b.clear();
        g.write(&mut PacketWriter::new(&mut b), r, &|id| id == 0)
            .unwrap();
        assert_eq!(b.len(), 65);
        assert_eq!(
            PalettedPayload::read(&mut reader(&b), r, &|id| id == 0).unwrap(),
            g
        );
    }
    #[test]
    fn palette_bounds_and_dimension_count() {
        let r = biome_rules();
        assert!(
            PalettedPayload::Indirect {
                bits: 1,
                palette: vec![1],
                words: vec![1]
            }
            .validate(r, &|_| true)
            .is_err()
        );
        assert!(
            PalettedPayload::Global {
                bits: 7,
                words: vec![0; 7]
            }
            .validate(r, &|_| true)
            .is_err()
        );
        let sections = vec![PalettedPayload::Single(1); 2];
        let b = encode_biome_sections(&sections, 2, r, &|id| id == 1).unwrap();
        assert_eq!(b, vec![0, 1, 0, 1]);
        assert_eq!(
            decode_biome_sections(&b, 2, r, &|id| id == 1).unwrap(),
            sections
        );
        assert!(decode_biome_sections(&b, 24, r, &|_| true).is_err());
        assert!(encode_biome_sections(&sections, 2, r, &|_| false).is_err());
    }
    #[test]
    fn block_event_unsigned_bytes_ordinary_registry() {
        // Actual piston registry ID 149, distinct from its default state.
        let p = BlockEventFields {
            pos: pos(),
            b0: 200,
            b1: 255,
            block_id: 149,
        };
        let a = BlockEvent::prepare(p.clone()).unwrap();
        let mut b = BytesMut::new();
        a.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[0, 0, 0, 0, 0, 0, 0, 0, 200, 255, 0x95, 1]);
        assert_eq!(
            BlockEvent::decode_body(&mut reader(&b)).unwrap().fields(),
            &p
        );
        assert!(
            BlockEvent::prepare(BlockEventFields {
                block_id: 1286,
                ..p
            })
            .is_err()
        );
        assert!(BlockEvent::decode_body(&mut reader(&b[..b.len() - 1])).is_err());
        b.extend_from_slice(&[0]);
        assert!(BlockEvent::decode_body(&mut reader(&b)).is_err());
        assert_eq!(<BlockEvent as ClientboundPacket>::PACKET_ID, 7);
    }
    #[test]
    fn transient_actual_idmapper_varint() {
        let p = AddTransientBlockFields {
            pos: pos(),
            state_id: crate::generated::blocks::STONE,
        };
        let a = AddTransientBlock::prepare(p.clone()).unwrap();
        let mut b = BytesMut::new();
        a.encode(&mut b).unwrap();
        assert_eq!(&b[..8], &[0; 8]);
        assert_eq!(&b[8..], &[1]);
        assert_eq!(
            AddTransientBlock::decode_body(&mut reader(&b))
                .unwrap()
                .fields(),
            &p
        );
        assert!(AddTransientBlock::prepare(AddTransientBlockFields { state_id: -1, ..p }).is_err());
        b.extend_from_slice(&[0]);
        assert!(AddTransientBlock::decode_body(&mut reader(&b)).is_err());
        assert_eq!(<AddTransientBlock as ClientboundPacket>::PACKET_ID, 37);
    }

    #[test]
    fn block_entity_compound_mutf8_heterogeneous_list_and_bounds() {
        use crate::nbt::{NbtCompound, NbtTag};
        let tag = NbtCompound::new()
            .with("x", NbtTag::Int(42))
            .with("s", NbtTag::String("\0\u{1f600}".into()))
            .with(
                "mixed",
                NbtTag::List(vec![
                    NbtTag::Byte(1),
                    NbtTag::String("q".into()),
                    NbtTag::Compound(NbtCompound::new().with("", NbtTag::Int(7))),
                ]),
            );
        let ty = crate::generated::registries::block_entity_type::CHEST;
        let p = BlockEntityData::prepare(BlockEntityFields {
            pos: pos(),
            type_id: ty,
            tag,
        })
        .unwrap();
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert!(
            b.windows(8)
                .any(|v| v == [0xc0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80])
        );
        assert_eq!(BlockEntityData::decode_body(&mut reader(&b)).unwrap(), p);
        for n in 0..b.len() {
            assert!(BlockEntityData::decode_body(&mut reader(&b[..n])).is_err());
        }
        b.extend_from_slice(&[0]);
        assert!(BlockEntityData::decode_body(&mut reader(&b)).is_err());
        let bad = BlockEntityData::prepare(BlockEntityFields {
            pos: pos(),
            type_id: 49,
            tag: NbtCompound::new(),
        });
        assert!(bad.is_err());
        assert_eq!(<BlockEntityData as ClientboundPacket>::PACKET_ID, 6);
    }
    #[test]
    fn chunks_biomes_actual_packed_coords_and_prefixed_palettes() {
        let rules = biome_rules();
        let valid = |id| id == 1;
        let e = ChunkBiomeData::from_sections(
            -2,
            5,
            vec![PalettedPayload::Single(1)],
            1,
            rules,
            &valid,
        )
        .unwrap();
        let p = ChunksBiomes::prepare(vec![e]).unwrap();
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[1, 0, 0, 0, 5, 0xff, 0xff, 0xff, 0xfe, 2, 0, 1]);
        assert_eq!(
            ChunksBiomes::decode_body(&mut reader(&b), 1, rules, &valid).unwrap(),
            p
        );
        assert!(ChunksBiomes::decode_body(&mut reader(&b), 2, rules, &valid).is_err());
        assert!(
            ChunksBiomes::decode_body(&mut reader(&b[..b.len() - 1]), 1, rules, &valid).is_err()
        );
        b.extend_from_slice(&[0]);
        assert!(ChunksBiomes::decode_body(&mut reader(&b), 1, rules, &valid).is_err());
        assert_eq!(<ChunksBiomes as ClientboundPacket>::PACKET_ID, 13);
    }

    #[test]
    fn explode_26_3_particles_sound_and_weighted_list_roundtrip() {
        for knockback in [None, Some([0.0, 0.5, -0.25])] {
            let p = Explode::prepare(ExplodeFields {
                center: [1.5, 64.0, -2.0],
                radius: 4.0,
                block_count: 12,
                player_knockback: knockback,
                explosion_particle: ExplosionParticle::Simple(25),
                explosion_sound: ExplosionSound::Registry(10),
                block_particles: vec![
                    WeightedExplosionParticle {
                        particle: ExplosionParticle::Dust {
                            color: 0x112233,
                            scale: 1.5,
                        },
                        scaling: 1.0,
                        speed: 0.5,
                        weight: 2,
                    },
                    WeightedExplosionParticle {
                        particle: ExplosionParticle::Geyser {
                            type_id: 7,
                            water_blocks: 4,
                        },
                        scaling: 0.5,
                        speed: 0.25,
                        weight: 1,
                    },
                    WeightedExplosionParticle {
                        particle: ExplosionParticle::GeyserBase {
                            type_id: 8,
                            water_blocks: 3,
                            burst_impulse_base: 1.25,
                        },
                        scaling: 0.5,
                        speed: 0.25,
                        weight: 1,
                    },
                    WeightedExplosionParticle {
                        particle: ExplosionParticle::Vibration {
                            destination: VibrationDestination::Block(pos()),
                            arrival_ticks: 10,
                        },
                        scaling: 1.0,
                        speed: 0.1,
                        weight: 1,
                    },
                ],
                play_sound: true,
            })
            .unwrap();
            let mut b = BytesMut::new();
            p.encode_body(&mut b).unwrap();
            let q = Explode::decode_body(&mut reader(&b)).unwrap();
            assert_eq!(q, p);
            for cut in 0..b.len() {
                assert!(Explode::decode_body(&mut reader(&b[..cut])).is_err());
            }
            b.extend_from_slice(&[0]);
            assert!(Explode::decode_body(&mut reader(&b)).is_err());
        }
        assert!(
            Explode::prepare(ExplodeFields {
                center: [0., 0., 0.],
                radius: 1.0,
                block_count: 0,
                player_knockback: None,
                explosion_particle: ExplosionParticle::Dust {
                    color: 0,
                    scale: 5.0
                },
                explosion_sound: ExplosionSound::Direct {
                    location: Identifier::minecraft("entity.generic.explode").unwrap(),
                    fixed_range: Some(16.0)
                },
                block_particles: vec![],
                play_sound: false,
            })
            .is_err()
        );
        assert_eq!(<Explode as ClientboundPacket>::PACKET_ID, 36);
    }

    #[test]
    fn default_spawn_respawn_data_roundtrip() {
        let data = RespawnData {
            dimension: Identifier::minecraft("overworld").unwrap(),
            pos: BlockPos::new(-12, 64, 34),
            yaw: 90.0,
            pitch: -15.0,
        };
        let p = SetDefaultSpawnPosition::prepare(data.clone()).unwrap();
        let mut b = BytesMut::new();
        p.encode_body(&mut b).unwrap();
        assert_eq!(
            SetDefaultSpawnPosition::decode_body(&mut reader(&b))
                .unwrap()
                .respawn_data(),
            &data
        );
        for cut in 0..b.len() {
            assert!(SetDefaultSpawnPosition::decode_body(&mut reader(&b[..cut])).is_err());
        }
        b.extend_from_slice(&[0]);
        assert!(SetDefaultSpawnPosition::decode_body(&mut reader(&b)).is_err());
        assert!(
            SetDefaultSpawnPosition::prepare(RespawnData {
                yaw: f32::NAN,
                ..data
            })
            .is_err()
        );
        assert_eq!(
            <SetDefaultSpawnPosition as ClientboundPacket>::PACKET_ID,
            99
        );
    }
}
