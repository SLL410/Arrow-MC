#![forbid(unsafe_code)]
//! ARWWLD02 fixed prefix and strict bounded little-endian fields.
//! Header (96 bytes): magic/version/grid/codec/profile, metadata length/CRC,
//! bucket count/reserved/directory CRC, exact file length, dictionary hash,
//! reserved u32, then CRC of the preceding 92 bytes. Metadata and directory
//! are uncompressed. Payload extents are contiguous: terrain then wire
//! for each bucket in x-fast directory order.

use super::{
    ArwContainerError as E, ArwV2Result as Result, BlockEntityKindTable, ChunkDurabilityMeta,
    DurableBePayload, GlobalPalettes, RegionCoord,
};
use crate::arw::{
    container::{
        CodecId, MAX_ARCHIVE_BYTES, MAX_DECODED_BYTES, MAX_STREAM_BYTES, MAX_TOTAL_RAW_BYTES,
    },
    crc::crc32,
    section_codec::{BitReader, BitWriter, SectionCodecError},
};
use std::{collections::BTreeSet, mem::size_of};

pub const ARW_V2_MAGIC: &[u8; 8] = b"ARWWLD02";
pub const ARW_V2_VERSION: u16 = 2;
pub const HEADER_LEN: usize = 96;
pub const BUCKET_ENTRY_LEN: usize = 44;
pub(super) const MAX_NAMES: usize = 1_048_576;
pub(super) const MAX_KINDS: usize = 65_536;
pub(super) const MAX_NAME_BYTES: usize = 65_535;
pub(super) const MAX_CODEC_ENTRY: usize = 65_536;
pub(super) const MAX_BIOME_ENTRY: usize = 1024;
pub(super) const MAX_BLOB: usize = 16 * 1024 * 1024;
pub(super) const MAX_ENTITIES: usize = 1_048_576;
pub(super) const MAX_SECTIONS: usize = 512;
pub(super) const TERRAIN_PRESENT: u32 = 1;
pub(super) const WIRE_PRESENT: u32 = 2;
// Optional trailing TERRAIN extension, covered by the existing raw extent
// CRC + length. No changes to the fixed header, directories or legacy
// terrain bytes. Unknown/truncated/trailing extension data fails closed.
pub(super) const DURABILITY_MAGIC: &[u8; 8] = b"ARWCD001";
pub(super) const MAX_DURABLE_BE_PER_CHUNK: usize = 16 * 16 * 384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BucketGrid {
    Grid4x4 = 4,
    Grid8x8 = 8,
}

impl BucketGrid {
    pub fn bucket_width(self) -> u8 {
        self as u8
    }
    pub fn side(self) -> u8 {
        32 / self.bucket_width()
    }
    pub fn bucket_count(self) -> usize {
        usize::from(self.side()).pow(2)
    }
    pub fn chunks_per_bucket(self) -> usize {
        usize::from(self.bucket_width()).pow(2)
    }
    pub fn bucket_index(self, bx: u8, bz: u8) -> Option<usize> {
        (bx < self.side() && bz < self.side())
            .then(|| usize::from(bz) * usize::from(self.side()) + usize::from(bx))
    }
    pub fn bucket_for(self, region: RegionCoord, cx: i32, cz: i32) -> Option<(u8, u8)> {
        if RegionCoord::from_chunk(cx, cz) != region {
            return None;
        }
        let w = i32::from(self.bucket_width());
        Some(((cx.rem_euclid(32) / w) as u8, (cz.rem_euclid(32) / w) as u8))
    }
    fn parse(tag: u8) -> Result<Self> {
        match tag {
            4 => Ok(Self::Grid4x4),
            8 => Ok(Self::Grid8x8),
            _ => Err(E::Invalid("v2 bucket grid")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum V2CodecId {
    None = 0,
    Zstd = 1,
    Zlib = 2,
    ZstdDict = 3,
}
impl V2CodecId {
    pub(super) fn ordinary(codec: CodecId) -> Self {
        match codec {
            CodecId::None => Self::None,
            CodecId::Zstd => Self::Zstd,
            CodecId::Zlib => Self::Zlib,
        }
    }
    fn parse(tag: u8) -> Result<Self> {
        match tag {
            0 => Ok(Self::None),
            1 => Ok(Self::Zstd),
            2 => Ok(Self::Zlib),
            3 => Ok(Self::ZstdDict),
            _ => Err(E::Codec),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwV2Header {
    pub version: u16,
    pub grid: BucketGrid,
    pub codec_id: V2CodecId,
    pub data_version: u32,
    pub region: RegionCoord,
    pub section_min_y: i16,
    pub section_count: u16,
    pub chunk_count: u32,
    pub metadata_len: u32,
    pub metadata_crc32: u32,
    pub bucket_count: u16,
    pub directory_crc32: u32,
    pub file_len: u64,
    pub dictionary_hash: [u8; 32],
    pub header_crc32: u32,
}

impl ArwV2Header {
    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Writer::default();
        w.put(ARW_V2_MAGIC)?;
        w.u16(self.version)?;
        w.u8(self.grid as u8)?;
        w.u8(self.codec_id as u8)?;
        w.u32(self.data_version)?;
        w.i32(self.region.rx)?;
        w.i32(self.region.rz)?;
        w.i16(self.section_min_y)?;
        w.u16(self.section_count)?;
        w.u32(self.chunk_count)?;
        w.u32(self.metadata_len)?;
        w.u32(self.metadata_crc32)?;
        w.u16(self.bucket_count)?;
        w.u16(0)?;
        w.u32(self.directory_crc32)?;
        w.u64(self.file_len)?;
        w.put(&self.dictionary_hash)?;
        w.u32(0)?;
        let crc = crc32(&w.0);
        w.u32(crc)?;
        Ok(w.0)
    }
    pub(super) fn parse(bytes: &[u8; HEADER_LEN]) -> Result<Self> {
        if crc32(&bytes[..92])
            != u32::from_le_bytes(
                bytes[92..]
                    .try_into()
                    .map_err(|_| E::Invalid("header CRC"))?,
            )
        {
            return Err(E::Crc);
        }
        let mut r = Reader::new(bytes);
        if r.take(8)? != ARW_V2_MAGIC {
            return Err(E::Invalid("v2 magic"));
        }
        let version = r.u16()?;
        let grid = BucketGrid::parse(r.u8()?)?;
        let codec_id = V2CodecId::parse(r.u8()?)?;
        let data_version = r.u32()?;
        let region = RegionCoord {
            rx: r.i32()?,
            rz: r.i32()?,
        };
        let section_min_y = r.i16()?;
        let section_count = r.u16()?;
        let chunk_count = r.u32()?;
        let metadata_len = r.u32()?;
        let metadata_crc32 = r.u32()?;
        let bucket_count = r.u16()?;
        if r.u16()? != 0 {
            return Err(E::Invalid("header reserved"));
        }
        let directory_crc32 = r.u32()?;
        let file_len = r.u64()?;
        let dictionary_hash = r.array()?;
        if r.u32()? != 0 {
            return Err(E::Invalid("header reserved"));
        }
        let header_crc32 = r.u32()?;
        r.finish()?;
        if version != ARW_V2_VERSION || usize::from(bucket_count) != grid.bucket_count() {
            return Err(E::Invalid("v2 version or bucket count"));
        }
        validate_profile(
            region,
            data_version,
            section_min_y,
            section_count,
            chunk_count as usize,
        )?;
        if (codec_id == V2CodecId::ZstdDict) == (dictionary_hash == [0; 32]) {
            return Err(E::Codec);
        }
        if metadata_len == 0
            || metadata_len as usize > MAX_STREAM_BYTES
            || file_len > MAX_ARCHIVE_BYTES as u64
        {
            return Err(E::Limit("v2 metadata or file size"));
        }
        Ok(Self {
            version,
            grid,
            codec_id,
            data_version,
            region,
            section_min_y,
            section_count,
            chunk_count,
            metadata_len,
            metadata_crc32,
            bucket_count,
            directory_crc32,
            file_len,
            dictionary_hash,
            header_crc32,
        })
    }
    pub fn directory_offset(&self) -> u64 {
        HEADER_LEN as u64 + u64::from(self.metadata_len)
    }
    pub fn payload_offset(&self) -> u64 {
        self.directory_offset() + u64::from(self.bucket_count) * BUCKET_ENTRY_LEN as u64
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BucketDirectoryEntry {
    pub terrain_offset: u64,
    pub terrain_compressed_len: u32,
    pub terrain_raw_len: u32,
    pub terrain_raw_crc32: u32,
    pub wire_offset: u64,
    pub wire_compressed_len: u32,
    pub wire_raw_len: u32,
    pub wire_raw_crc32: u32,
    pub flags: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketDirectory {
    pub entries: Vec<BucketDirectoryEntry>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Extent {
    pub(super) offset: u64,
    pub(super) compressed_len: u32,
    pub(super) raw_len: u32,
    pub(super) raw_crc32: u32,
}
impl BucketDirectoryEntry {
    pub fn has_terrain(&self) -> bool {
        self.flags & TERRAIN_PRESENT != 0
    }
    pub fn has_wire_cache(&self) -> bool {
        self.flags & WIRE_PRESENT != 0
    }
    pub(super) fn terrain_extent(&self) -> Extent {
        Extent {
            offset: self.terrain_offset,
            compressed_len: self.terrain_compressed_len,
            raw_len: self.terrain_raw_len,
            raw_crc32: self.terrain_raw_crc32,
        }
    }
    pub(super) fn wire_extent(&self) -> Extent {
        Extent {
            offset: self.wire_offset,
            compressed_len: self.wire_compressed_len,
            raw_len: self.wire_raw_len,
            raw_crc32: self.wire_raw_crc32,
        }
    }
}
impl BucketDirectory {
    pub fn get(&self, grid: BucketGrid, bx: u8, bz: u8) -> Option<&BucketDirectoryEntry> {
        self.entries.get(grid.bucket_index(bx, bz)?)
    }
    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Writer::default();
        for entry in &self.entries {
            for extent in [entry.terrain_extent(), entry.wire_extent()] {
                w.u64(extent.offset)?;
                w.u32(extent.compressed_len)?;
                w.u32(extent.raw_len)?;
                w.u32(extent.raw_crc32)?;
            }
            w.u32(entry.flags)?;
        }
        Ok(w.0)
    }
    pub(super) fn parse(bytes: &[u8], header: &ArwV2Header) -> Result<Self> {
        if bytes.len() != usize::from(header.bucket_count) * BUCKET_ENTRY_LEN {
            return Err(E::Invalid("v2 directory length"));
        }
        if crc32(bytes) != header.directory_crc32 {
            return Err(E::Crc);
        }
        let mut r = Reader::new(bytes);
        let mut entries = capacity(usize::from(header.bucket_count))?;
        for _ in 0..header.bucket_count {
            entries.push(BucketDirectoryEntry {
                terrain_offset: r.u64()?,
                terrain_compressed_len: r.u32()?,
                terrain_raw_len: r.u32()?,
                terrain_raw_crc32: r.u32()?,
                wire_offset: r.u64()?,
                wire_compressed_len: r.u32()?,
                wire_raw_len: r.u32()?,
                wire_raw_crc32: r.u32()?,
                flags: r.u32()?,
            });
        }
        r.finish()?;
        let directory = Self { entries };
        directory.validate(header)?;
        Ok(directory)
    }
    pub(super) fn validate(&self, header: &ArwV2Header) -> Result<()> {
        if self.entries.len() != header.grid.bucket_count() {
            return Err(E::Invalid("v2 directory count"));
        }
        let mut cursor = header.payload_offset();
        let mut total_raw = header.metadata_len as usize;
        let mut present = 0usize;
        for e in &self.entries {
            if e.flags & !(TERRAIN_PRESENT | WIRE_PRESENT) != 0
                || (e.has_wire_cache() && !e.has_terrain())
            {
                return Err(E::Invalid("v2 directory flags"));
            }
            present += usize::from(e.has_terrain());
            for (exists, extent) in [
                (e.has_terrain(), e.terrain_extent()),
                (e.has_wire_cache(), e.wire_extent()),
            ] {
                if !exists {
                    if extent != Extent::default() {
                        return Err(E::Invalid("absent stream extent"));
                    }
                    continue;
                }
                if extent.offset != cursor || extent.compressed_len == 0 || extent.raw_len == 0 {
                    return Err(E::Invalid("v2 stream offset/length"));
                }
                if extent.compressed_len as usize > MAX_STREAM_BYTES
                    || extent.raw_len as usize > MAX_STREAM_BYTES
                {
                    return Err(E::Limit("v2 stream length"));
                }
                if header.codec_id == V2CodecId::None && extent.compressed_len != extent.raw_len {
                    return Err(E::Invalid("none stream length"));
                }
                cursor = cursor
                    .checked_add(u64::from(extent.compressed_len))
                    .ok_or(E::Limit("v2 extent"))?;
                total_raw = checked_add(total_raw, extent.raw_len as usize)?;
                if cursor > header.file_len || total_raw > MAX_TOTAL_RAW_BYTES {
                    return Err(E::Limit("v2 extent budget"));
                }
            }
        }
        let chunks = header.chunk_count as usize;
        if cursor != header.file_len
            || chunks < present
            || chunks > present * header.grid.chunks_per_bucket()
        {
            return Err(E::Invalid("v2 directory size or chunk count"));
        }
        Ok(())
    }
}

pub(super) fn validate_profile(
    region: RegionCoord,
    data_version: u32,
    min: i16,
    count: u16,
    chunks: usize,
) -> Result<()> {
    let y0 = i32::from(min) * 16;
    let y1 = y0 + i32::from(count) * 16;
    if data_version == 0
        || count == 0
        || usize::from(count) > MAX_SECTIONS
        || chunks > 1024
        || y0 < i32::from(i16::MIN)
        || y1 > i32::from(i16::MAX) + 1
        || region
            .rx
            .checked_mul(32)
            .and_then(|x| x.checked_add(31))
            .is_none()
        || region
            .rz
            .checked_mul(32)
            .and_then(|z| z.checked_add(31))
            .is_none()
    {
        return Err(E::Invalid("v2 region/profile"));
    }
    Ok(())
}
pub(super) fn check_y(min: i16, count: u16, y: i16) -> Result<()> {
    let y0 = i32::from(min) * 16;
    if !(y0..y0 + i32::from(count) * 16).contains(&i32::from(y)) {
        return Err(E::Invalid("v2 block entity height"));
    }
    Ok(())
}
pub(super) fn checked_add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(E::Limit("addition"))
}
pub(super) fn checked_mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b).ok_or(E::Limit("multiplication"))
}
pub(super) fn as_u32(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| E::Limit("u32"))
}
pub(super) fn subcodec(e: SectionCodecError) -> E {
    E::SubCodec(e.to_string())
}
pub(super) fn capacity<T>(n: usize) -> Result<Vec<T>> {
    if checked_mul(n, size_of::<T>())? > MAX_DECODED_BYTES {
        return Err(E::Limit("v2 allocation"));
    }
    let mut result = Vec::new();
    result
        .try_reserve_exact(n)
        .map_err(|_| E::Limit("v2 allocation"))?;
    Ok(result)
}
pub(super) struct Budget(usize);
impl Budget {
    pub(super) fn new() -> Self {
        Self(0)
    }
    pub(super) fn charge(&mut self, bytes: usize) -> Result<()> {
        self.0 = checked_add(self.0, bytes)?;
        if self.0 > MAX_DECODED_BYTES {
            return Err(E::Limit("v2 decoded allocation"));
        }
        Ok(())
    }
    pub(super) fn items<T>(&mut self, n: usize) -> Result<()> {
        self.charge(checked_mul(n, size_of::<T>())?)
    }
}

pub(super) struct Reader<'a> {
    bytes: &'a [u8],
}
impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }
    pub(super) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .bytes
            .split_at_checked(n)
            .ok_or(E::Invalid("truncated v2 field"))?;
        self.bytes = tail;
        Ok(head)
    }
    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| E::Invalid("fixed field"))
    }
    pub(super) fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }
    pub(super) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub(super) fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.array()?))
    }
    pub(super) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub(super) fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    pub(super) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub(super) fn count(&mut self, limit: usize, min_record: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > limit || checked_mul(n, min_record)? > self.bytes.len() {
            return Err(E::Limit("v2 count/records"));
        }
        Ok(n)
    }
    pub(super) fn blob(&mut self, limit: usize) -> Result<&'a [u8]> {
        let n = self.count(limit, 1)?;
        self.take(n)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
    pub(super) fn finish(self) -> Result<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(E::Invalid("trailing v2 bytes"))
        }
    }
}

#[derive(Default)]
pub(super) struct Writer(pub(super) Vec<u8>);
impl Writer {
    pub(super) fn put(&mut self, bytes: &[u8]) -> Result<()> {
        if checked_add(self.0.len(), bytes.len())? > MAX_STREAM_BYTES {
            return Err(E::Limit("v2 stream bytes"));
        }
        self.0
            .try_reserve(bytes.len())
            .map_err(|_| E::Limit("v2 stream allocation"))?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    pub(super) fn u8(&mut self, v: u8) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn u16(&mut self, v: u16) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn i16(&mut self, v: i16) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn u32(&mut self, v: u32) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn i32(&mut self, v: i32) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn u64(&mut self, v: u64) -> Result<()> {
        self.put(&v.to_le_bytes())
    }
    pub(super) fn count(&mut self, n: usize) -> Result<()> {
        self.u32(as_u32(n)?)
    }
    pub(super) fn blob(&mut self, bytes: &[u8], limit: usize) -> Result<()> {
        if bytes.len() > limit {
            return Err(E::Limit("v2 blob"));
        }
        self.count(bytes.len())?;
        self.put(bytes)
    }
}
pub(super) fn validate_durability_meta(meta: &ChunkDurabilityMeta) -> Result<()> {
    if meta.save_gen == 0 && meta.last_input_sha256 != [0; 32] {
        return Err(E::Invalid("gen-zero durability digest"));
    }
    Ok(())
}
pub(super) fn validate_durable_be(
    be: &DurableBePayload,
    meta: &ChunkDurabilityMeta,
    min: i16,
    count: u16,
) -> Result<()> {
    if be.x >= 16
        || be.z >= 16
        || !(-64..=319).contains(&be.y)
        || be.kind.is_empty()
        || be.kind.len() > 256
        || be.kind.chars().any(char::is_control)
        || be.generation == 0
        || be.generation > meta.be_gen_high_water
        || be.payload_version == 0
    {
        return Err(E::Invalid("v2 durable BE envelope"));
    }
    check_y(min, count, be.y)?;
    if be.payload_bytes.len() > MAX_BLOB {
        return Err(E::Limit("v2 durable BE bytes"));
    }
    Ok(())
}
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_BYTES
}
fn write_names(w: &mut Writer, names: &[String], limit: usize) -> Result<()> {
    if names.len() > limit {
        return Err(E::Limit("v2 names"));
    }
    let mut seen = BTreeSet::new();
    w.count(names.len())?;
    for name in names {
        if !valid_name(name) || !seen.insert(name.as_str()) {
            return Err(E::Invalid("v2 name size/duplicate"));
        }
        w.blob(name.as_bytes(), MAX_NAME_BYTES)?;
    }
    Ok(())
}
fn read_names(r: &mut Reader<'_>, limit: usize, budget: &mut Budget) -> Result<Vec<String>> {
    let n = r.count(limit, 5)?;
    budget.items::<String>(n)?;
    budget.items::<&str>(n)?;
    let mut names = capacity(n)?;
    let mut seen = BTreeSet::new();
    for _ in 0..n {
        let name = std::str::from_utf8(r.blob(MAX_NAME_BYTES)?)
            .map_err(|_| E::Invalid("v2 name UTF-8"))?;
        if !valid_name(name) || !seen.insert(name) {
            return Err(E::Invalid("v2 name size/duplicate"));
        }
        budget.charge(name.len())?;
        names.push(name.to_owned());
    }
    Ok(names)
}
pub(super) fn encode_metadata(
    palettes: &GlobalPalettes,
    kinds: &BlockEntityKindTable,
    chunks: usize,
) -> Result<Vec<u8>> {
    if palettes.blocks.first().map(String::as_str) != Some("minecraft:air")
        || (chunks > 0 && palettes.biomes.is_empty())
        || kinds.kinds.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(E::Invalid("v2 palette/kind table"));
    }
    let mut w = Writer::default();
    write_names(&mut w, &palettes.blocks, MAX_NAMES)?;
    write_names(&mut w, &palettes.biomes, MAX_NAMES)?;
    write_names(&mut w, &kinds.kinds, MAX_KINDS)?;
    Ok(w.0)
}
pub(super) fn decode_metadata(
    bytes: &[u8],
    chunks: usize,
) -> Result<(GlobalPalettes, BlockEntityKindTable)> {
    let mut r = Reader::new(bytes);
    let mut budget = Budget::new();
    let blocks = read_names(&mut r, MAX_NAMES, &mut budget)?;
    let biomes = read_names(&mut r, MAX_NAMES, &mut budget)?;
    let kinds = read_names(&mut r, MAX_KINDS, &mut budget)?;
    r.finish()?;
    if blocks.first().map(String::as_str) != Some("minecraft:air")
        || (chunks > 0 && biomes.is_empty())
        || kinds.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(E::Invalid("v2 palette/kind table"));
    }
    Ok((
        GlobalPalettes { blocks, biomes },
        BlockEntityKindTable { kinds },
    ))
}
fn ref_width(pool_len: usize) -> u8 {
    (usize::BITS - pool_len.saturating_sub(1).leading_zeros()) as u8
}
pub(super) fn write_refs(w: &mut Writer, refs: &[u32], pool_len: usize) -> Result<()> {
    if pool_len == 0 {
        return Err(E::Invalid("empty section pool"));
    }
    w.count(refs.len())?;
    let width = ref_width(pool_len);
    let mut packed = BitWriter::new();
    for &id in refs {
        if id as usize >= pool_len {
            return Err(E::Invalid("section ref index"));
        }
        if width != 0 {
            packed.write(id, width).map_err(subcodec)?;
        }
    }
    w.put(&packed.finish())
}
pub(super) fn read_refs(
    r: &mut Reader<'_>,
    expected: usize,
    pool_len: usize,
    budget: &mut Budget,
) -> Result<Vec<u32>> {
    if pool_len == 0 || r.count(expected, 0)? != expected {
        return Err(E::Invalid("section ref count"));
    }
    budget.items::<u32>(expected)?;
    budget.charge(pool_len)?;
    let width = ref_width(pool_len);
    let len = checked_add(checked_mul(expected, usize::from(width))?, 7)? / 8;
    let mut packed = BitReader::new(r.take(len)?);
    let mut used = vec![false; pool_len];
    let mut refs = capacity(expected)?;
    for _ in 0..expected {
        let id = if width == 0 {
            0
        } else {
            packed.read(width).map_err(subcodec)?
        };
        *used
            .get_mut(id as usize)
            .ok_or(E::Invalid("section ref index"))? = true;
        refs.push(id);
    }
    packed.finish().map_err(subcodec)?;
    if used.iter().any(|&v| !v) {
        return Err(E::Invalid("unreferenced section pool entry"));
    }
    Ok(refs)
}
