#![forbid(unsafe_code)]
use super::display_scene::DisplayScene;
use super::section_codec::{
    decode_biomes, decode_section, encode_biomes_best, encode_section_best,
};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    mem::size_of,
};

pub const ARW_MAGIC: &[u8; 8] = b"ARWWLD01";
pub const ARW_VERSION: u16 = 1;
pub const HEADER_LEN: usize = 64;
pub const STREAM_ENTRY_LEN: usize = 24;
pub const MAX_STREAM_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_ARCHIVE_BYTES: usize = 1024 * 1024 * 1024;
pub const MAX_TOTAL_RAW_BYTES: usize = MAX_ARCHIVE_BYTES;
pub const MAX_DECODED_BYTES: usize = MAX_ARCHIVE_BYTES;
const MAX_CHUNKS: usize = 262_144;
const MAX_SECTIONS: usize = 512;
const MAX_REFS: usize = 4_194_304;
const MAX_CODEC_WORK_CELLS: usize = 256 * 1024 * 1024;
const MAX_NAMES: usize = 1_048_576;
const MAX_NAME_BYTES: usize = 65_535;
const MAX_CODEC_ENTRY: usize = 65_536;
const MAX_BLOB: usize = 16 * 1024 * 1024;
const MAX_ENTITIES: usize = 1_048_576;

#[derive(Debug, thiserror::Error)]
pub enum ArwContainerError {
    #[error("invalid ARW: {0}")]
    Invalid(&'static str),
    #[error("ARW limit: {0}")]
    Limit(&'static str),
    #[error("ARW CRC mismatch")]
    Crc,
    #[error("ARW codec mismatch or unavailable")]
    Codec,
    #[error("ARW section or scene codec: {0}")]
    SubCodec(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}
type Result<T> = std::result::Result<T, ArwContainerError>;
use ArwContainerError as E;

pub struct ArwFlags;
impl ArwFlags {
    pub const MONOLITHIC: u16 = 1 << 0;
    pub const SHARDED_REGION: u16 = 1 << 1;
    pub const HAS_LIGHT: u16 = 1 << 2;
    pub const HAS_WIRE_CACHE: u16 = 1 << 3;
    pub const HAS_DISPLAY_SCENE: u16 = 1 << 4;
    pub const HAS_SOURCE_FINGERPRINT: u16 = 1 << 5;
    pub const ALL: u16 = (1 << 6) - 1;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CodecId {
    None = 0,
    Zstd = 1,
    Zlib = 2,
}
impl CodecId {
    fn parse(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::None),
            1 => Ok(Self::Zstd),
            2 => Ok(Self::Zlib),
            _ => Err(E::Codec),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum StreamId {
    ChunkIndex = 0,
    GlobalPalettes = 1,
    UniqueSectionPool = 2,
    ChunkSectionRefs = 3,
    BiomeSections = 4,
    DisplayScene = 5,
    InternedNbtEntities = 6,
    OptionalLightCache = 7,
    OptionalWireCache = 8,
}
impl StreamId {
    const REQUIRED: [Self; 6] = [
        Self::ChunkIndex,
        Self::GlobalPalettes,
        Self::UniqueSectionPool,
        Self::ChunkSectionRefs,
        Self::BiomeSections,
        Self::InternedNbtEntities,
    ];
    fn parse(x: u8) -> Result<Self> {
        Ok(match x {
            0 => Self::ChunkIndex,
            1 => Self::GlobalPalettes,
            2 => Self::UniqueSectionPool,
            3 => Self::ChunkSectionRefs,
            4 => Self::BiomeSections,
            5 => Self::DisplayScene,
            6 => Self::InternedNbtEntities,
            7 => Self::OptionalLightCache,
            8 => Self::OptionalWireCache,
            _ => return Err(E::Invalid("stream id")),
        })
    }
}
pub trait StreamCompressor: Send + Sync {
    fn codec_id(&self) -> CodecId;
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>>;
    fn decompress(&self, compressed: &[u8], expected_raw_len: usize) -> Result<Vec<u8>>;
}
#[derive(Debug, Clone, Copy, Default)]
pub struct NoneCompressor;
impl StreamCompressor for NoneCompressor {
    fn codec_id(&self) -> CodecId {
        CodecId::None
    }
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>> {
        copy_bytes(raw, MAX_STREAM_BYTES)
    }
    fn decompress(&self, compressed: &[u8], expected_raw_len: usize) -> Result<Vec<u8>> {
        if compressed.len() != expected_raw_len {
            return Err(E::Invalid("none length"));
        }
        copy_bytes(compressed, MAX_STREAM_BYTES)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct ZlibCompressor {
    pub level: u32,
}
impl Default for ZlibCompressor {
    fn default() -> Self {
        Self { level: 6 }
    }
}

// Strict, one zlib member only. Unlike checking decompressed byte count alone,
// insist on actual StreamEnd (including trailer), no unconsumed compressed bytes.
// Wrapping in Read::take limits output before a potentially adversarial stream expands.
struct StrictZlib<'a> {
    src: &'a [u8],
    z: Decompress,
    finished: bool,
}
impl Read for StrictZlib<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.finished {
            return Ok(0);
        }
        loop {
            let bi = self.z.total_in();
            let bo = self.z.total_out();
            let at = usize::try_from(bi)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zlib input"))?;
            let tail = self
                .src
                .get(at..)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zlib offset"))?;
            let status = self
                .z
                .decompress(tail, out, FlushDecompress::None)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let ai = self.z.total_in();
            let ao = self.z.total_out();
            let n = usize::try_from(
                ao.checked_sub(bo)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zlib counter"))?,
            )
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zlib output"))?;
            if n > out.len() || ai > self.src.len() as u64 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "zlib bounds"));
            }
            if status == Status::StreamEnd {
                if ai != self.src.len() as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zlib trailing bytes/member",
                    ));
                }
                self.finished = true;
                return Ok(n);
            }
            if n > 0 {
                return Ok(n);
            }
            if ai == bi {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "zlib member incomplete",
                ));
            }
        }
    }
}
impl StreamCompressor for ZlibCompressor {
    fn codec_id(&self) -> CodecId {
        CodecId::Zlib
    }
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>> {
        if raw.len() > MAX_STREAM_BYTES {
            return Err(E::Limit("raw stream"));
        }
        if self.level > 9 {
            return Err(E::Invalid("zlib level"));
        }
        let mut z = ZlibEncoder::new(Vec::new(), Compression::new(self.level));
        z.write_all(raw)?;
        let v = z.finish()?;
        if v.len() > MAX_STREAM_BYTES {
            return Err(E::Limit("compressed stream"));
        }
        Ok(v)
    }
    fn decompress(&self, compressed: &[u8], expected_raw_len: usize) -> Result<Vec<u8>> {
        if expected_raw_len > MAX_STREAM_BYTES || compressed.len() > MAX_STREAM_BYTES {
            return Err(E::Limit("zlib stream"));
        }
        let mut reader = StrictZlib {
            src: compressed,
            z: Decompress::new(true),
            finished: false,
        };
        let mut v = Vec::new();
        (&mut reader)
            .take((expected_raw_len as u64) + 1)
            .read_to_end(&mut v)?;
        if v.len() != expected_raw_len || !reader.finished {
            return Err(E::Invalid("zlib exact length/member"));
        }
        Ok(v)
    }
}
use super::crc::{crc32, crc32_update};
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32(data)
}
fn header_crc(bytes: &[u8], end: usize) -> u32 {
    !crc32_update(crc32_update(!0, &bytes[..60]), &bytes[64..end])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEntry {
    pub stream_id: StreamId,
    pub flags: u16,
    pub offset: u64,
    pub compressed_len: u32,
    pub raw_len: u32,
    pub raw_crc32: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwArchiveHeader {
    pub version: u16,
    pub flags: u16,
    pub data_version: i32,
    pub codec_id: CodecId,
    pub section_min_y: i16,
    pub section_count: u16,
    pub chunk_count: u32,
    pub source_fingerprint: [u8; 32],
    pub stream_count: u16,
    pub header_crc32: u32,
    pub streams: Vec<StreamEntry>,
}
fn checked_add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(E::Limit("addition"))
}
fn checked_mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b).ok_or(E::Limit("multiplication"))
}
fn as_u32(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| E::Limit("u32"))
}
fn validate_profile(
    flags: u16,
    data_version: i32,
    min: i16,
    count: u16,
    chunks: usize,
    fp: &[u8; 32],
) -> Result<usize> {
    let topology = flags & (ArwFlags::MONOLITHIC | ArwFlags::SHARDED_REGION);
    if flags & !ArwFlags::ALL != 0 || !matches!(topology, 1 | 2) {
        return Err(E::Invalid("flags/topology"));
    }
    if (flags & ArwFlags::HAS_SOURCE_FINGERPRINT != 0) == (*fp == [0; 32]) {
        return Err(E::Invalid("fingerprint flag"));
    }
    if data_version <= 0
        || count == 0
        || usize::from(count) > MAX_SECTIONS
        || i32::from(min) + i32::from(count) - 1 > i32::from(i16::MAX)
    {
        return Err(E::Invalid("dimension profile"));
    }
    if chunks > MAX_CHUNKS || (topology == ArwFlags::SHARDED_REGION && chunks > 1024) {
        return Err(E::Limit("chunks"));
    }
    let n = checked_mul(chunks, usize::from(count))?;
    if n > MAX_REFS {
        return Err(E::Limit("section refs"));
    }
    Ok(n)
}
fn check_shard(flags: u16, coords: &[(i32, i32)]) -> Result<()> {
    if flags & ArwFlags::SHARDED_REGION != 0
        && let Some(&(x, z)) = coords.first()
        && coords.iter().any(|&(cx, cz)| {
            cx.div_euclid(32) != x.div_euclid(32) || cz.div_euclid(32) != z.div_euclid(32)
        })
    {
        return Err(E::Invalid("mixed region shard"));
    }
    Ok(())
}
fn validate_presence(flags: u16, entries: &[StreamEntry]) -> Result<()> {
    let has = |id| entries.iter().any(|e| e.stream_id == id);
    for id in StreamId::REQUIRED {
        if !has(id) {
            return Err(E::Invalid("required stream missing"));
        }
    }
    for (flag, id) in [
        (ArwFlags::HAS_LIGHT, StreamId::OptionalLightCache),
        (ArwFlags::HAS_WIRE_CACHE, StreamId::OptionalWireCache),
        (ArwFlags::HAS_DISPLAY_SCENE, StreamId::DisplayScene),
    ] {
        if (flags & flag != 0) != has(id) {
            return Err(E::Invalid("optional stream flag"));
        }
    }
    Ok(())
}
impl ArwArchiveHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(E::Limit("archive bytes"));
        }
        let mut r = Reader::new(bytes);
        if r.take(8)? != ARW_MAGIC {
            return Err(E::Invalid("magic"));
        }
        let version = r.u16()?;
        if version != ARW_VERSION {
            return Err(E::Invalid("version"));
        }
        let flags = r.u16()?;
        let data_version = r.i32()?;
        let codec_id = CodecId::parse(r.u8()?)?;
        if r.u8()? != 0 {
            return Err(E::Invalid("header reserved"));
        }
        let section_min_y = r.i16()?;
        let section_count = r.u16()?;
        let chunk_count = r.u32()?;
        let source_fingerprint = r.array::<32>()?;
        let stream_count = r.u16()?;
        let header_crc32 = r.u32()?;
        validate_profile(
            flags,
            data_version,
            section_min_y,
            section_count,
            chunk_count as usize,
            &source_fingerprint,
        )?;
        if !(6..=9).contains(&stream_count) {
            return Err(E::Invalid("stream count"));
        }
        let end = checked_add(
            HEADER_LEN,
            checked_mul(stream_count as usize, STREAM_ENTRY_LEN)?,
        )?;
        if end > bytes.len() {
            return Err(E::Invalid("directory truncated"));
        }
        if header_crc(bytes, end) != header_crc32 {
            return Err(E::Crc);
        }
        let mut streams = Vec::with_capacity(stream_count as usize);
        let (mut cursor, mut total_raw) = (end, 0usize);
        let mut last = None;
        for _ in 0..stream_count {
            let stream_id = StreamId::parse(r.u8()?)?;
            if r.u8()? != 0 {
                return Err(E::Invalid("entry reserved"));
            }
            let entry_flags = r.u16()?;
            if entry_flags != 0 || last.is_some_and(|x| x >= stream_id) {
                return Err(E::Invalid("entry flags/order/duplicate"));
            }
            last = Some(stream_id);
            let offset = r.u64()?;
            let compressed_len = r.u32()?;
            let raw_len = r.u32()?;
            let raw_crc32 = r.u32()?;
            if compressed_len == 0
                || raw_len == 0
                || compressed_len as usize > MAX_STREAM_BYTES
                || raw_len as usize > MAX_STREAM_BYTES
            {
                return Err(E::Limit("entry lengths"));
            }
            if codec_id == CodecId::None && compressed_len != raw_len {
                return Err(E::Invalid("none entry length"));
            }
            // Canonical v1: strict ascending IDs, contiguous streams, no padding/gaps/overlaps.
            if offset != cursor as u64 {
                return Err(E::Invalid("stream offset"));
            }
            cursor = checked_add(cursor, compressed_len as usize)?;
            if cursor > bytes.len() {
                return Err(E::Invalid("stream truncated"));
            }
            total_raw = checked_add(total_raw, raw_len as usize)?;
            if total_raw > MAX_TOTAL_RAW_BYTES {
                return Err(E::Limit("total raw bytes"));
            }
            streams.push(StreamEntry {
                stream_id,
                flags: entry_flags,
                offset,
                compressed_len,
                raw_len,
                raw_crc32,
            });
        }
        if cursor != bytes.len() {
            return Err(E::Invalid("trailing archive bytes"));
        }
        validate_presence(flags, &streams)?;
        Ok(Self {
            version,
            flags,
            data_version,
            codec_id,
            section_min_y,
            section_count,
            chunk_count,
            source_fingerprint,
            stream_count,
            header_crc32,
            streams,
        })
    }
    pub fn stream(&self, id: StreamId) -> Option<&StreamEntry> {
        self.streams.iter().find(|x| x.stream_id == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkBlockSectionInput {
    Uniform(usize),
    Dense(Box<[usize; 4096]>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkBiomeSectionInput {
    Uniform(usize),
    Dense(Box<[usize; 64]>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternedBlockEntity {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub id: String,
    pub nbt_payload: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwChunkInput {
    pub cx: i32,
    pub cz: i32,
    pub block_palette: Vec<String>,
    pub block_sections: Vec<ChunkBlockSectionInput>,
    pub biome_palette: Vec<String>,
    pub biome_sections: Vec<ChunkBiomeSectionInput>,
    pub block_entities: Vec<InternedBlockEntity>,
    pub light_payload: Option<Vec<u8>>,
    pub wire_payload: Option<Vec<u8>>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwArchiveInput {
    pub flags: u16,
    pub data_version: i32,
    pub section_min_y: i16,
    pub section_count: u16,
    pub source_fingerprint: [u8; 32],
    pub chunks: Vec<ArwChunkInput>,
    pub display_scene_bytes: Option<Vec<u8>>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveBuildStats {
    pub chunk_count: usize,
    pub total_sections: usize,
    pub unique_sections: usize,
    pub unique_biome_sections: usize,
    pub total_raw_bytes: u64,
    pub total_compressed_bytes: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalPalettes {
    pub blocks: Vec<String>,
    pub biomes: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTerrainChunk {
    pub cx: i32,
    pub cz: i32,
    pub block_sections: Vec<ChunkBlockSectionInput>,
    pub biome_sections: Vec<ChunkBiomeSectionInput>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTerrainArchive {
    pub header: ArwArchiveHeader,
    pub palettes: GlobalPalettes,
    pub chunks: Vec<DecodedTerrainChunk>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedArwArchive {
    pub terrain: DecodedTerrainArchive,
    pub block_entities: Vec<Vec<InternedBlockEntity>>,
    pub light_payloads: Vec<Option<Vec<u8>>>,
    pub wire_payloads: Vec<Option<Vec<u8>>>,
    pub display_scene_bytes: Option<Vec<u8>>,
}

fn capacity<T>(n: usize) -> Result<Vec<T>> {
    if checked_mul(n, size_of::<T>())? > MAX_DECODED_BYTES {
        return Err(E::Limit("allocation"));
    }
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| E::Limit("allocation"))?;
    Ok(v)
}
fn copy_bytes(b: &[u8], cap: usize) -> Result<Vec<u8>> {
    if b.len() > cap {
        return Err(E::Limit("blob"));
    }
    let mut v = capacity(b.len())?;
    v.extend_from_slice(b);
    Ok(v)
}
// Logical decoded allocation budget (process allocator overhead is separate).
struct Budget(usize);
impl Budget {
    fn new() -> Self {
        Self(0)
    }
    fn charge(&mut self, n: usize) -> Result<()> {
        self.0 = checked_add(self.0, n)?;
        if self.0 > MAX_DECODED_BYTES {
            Err(E::Limit("expanded archive"))
        } else {
            Ok(())
        }
    }
    fn items<T>(&mut self, n: usize) -> Result<()> {
        self.charge(checked_mul(n, size_of::<T>())?)
    }
    // Keep the original inline-biome logical admission floor (64 usize cells
    // plus the variant tag), even for uniform rows. Boxed dense storage now
    // also has a heap array: charge any excess over that floor before allocating.
    fn biome_descriptor_bytes() -> usize {
        size_of::<[usize; 65]>().max(size_of::<ChunkBiomeSectionInput>())
    }
    fn biome_descriptors(&mut self, n: usize) -> Result<()> {
        self.charge(checked_mul(n, Self::biome_descriptor_bytes())?)
    }
    fn biome_dense_boxes(&mut self, n: usize) -> Result<()> {
        let actual = checked_add(
            size_of::<ChunkBiomeSectionInput>(),
            size_of::<[usize; 64]>(),
        )?;
        let additional = actual.saturating_sub(Self::biome_descriptor_bytes());
        self.charge(checked_mul(n, additional)?)
    }
}
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.at
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = checked_add(self.at, n)?;
        let v = self
            .b
            .get(self.at..end)
            .ok_or(E::Invalid("truncated field"))?;
        self.at = end;
        Ok(v)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| E::Invalid("fixed field"))
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn count(&mut self, limit: usize, min_record: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > limit || checked_mul(n, min_record)? > self.remaining() {
            return Err(E::Limit("count/truncated records"));
        }
        Ok(n)
    }
    fn blob(&mut self, limit: usize) -> Result<&'a [u8]> {
        let n = self.count(limit, 1)?;
        self.take(n)
    }
    fn name(&mut self) -> Result<&'a str> {
        let b = self.blob(MAX_NAME_BYTES)?;
        if b.is_empty() {
            return Err(E::Invalid("empty name"));
        }
        std::str::from_utf8(b).map_err(|_| E::Invalid("name UTF-8"))
    }
    fn finish(self) -> Result<()> {
        if self.at == self.b.len() {
            Ok(())
        } else {
            Err(E::Invalid("trailing stream bytes"))
        }
    }
}
#[derive(Default)]
struct Writer(Vec<u8>);
impl Writer {
    fn put(&mut self, b: &[u8]) -> Result<()> {
        if checked_add(self.0.len(), b.len())? > MAX_STREAM_BYTES {
            return Err(E::Limit("stream bytes"));
        }
        self.0
            .try_reserve(b.len())
            .map_err(|_| E::Limit("allocation"))?;
        self.0.extend_from_slice(b);
        Ok(())
    }
    fn u8(&mut self, n: u8) -> Result<()> {
        self.put(&[n])
    }
    fn u16(&mut self, n: u16) -> Result<()> {
        self.put(&n.to_le_bytes())
    }
    fn i16(&mut self, n: i16) -> Result<()> {
        self.put(&n.to_le_bytes())
    }
    fn u32(&mut self, n: u32) -> Result<()> {
        self.put(&n.to_le_bytes())
    }
    fn i32(&mut self, n: i32) -> Result<()> {
        self.put(&n.to_le_bytes())
    }
    fn u64(&mut self, n: u64) -> Result<()> {
        self.put(&n.to_le_bytes())
    }
    fn count(&mut self, n: usize) -> Result<()> {
        self.u32(as_u32(n)?)
    }
    fn blob(&mut self, b: &[u8], cap: usize) -> Result<()> {
        if b.len() > cap {
            return Err(E::Limit("blob"));
        }
        self.count(b.len())?;
        self.put(b)
    }
    fn name(&mut self, s: &str) -> Result<()> {
        validate_name(s)?;
        self.blob(s.as_bytes(), MAX_NAME_BYTES)
    }
}
fn validate_name(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > MAX_NAME_BYTES {
        Err(E::Invalid("name size"))
    } else {
        Ok(())
    }
}
// v1 stream payload integers and blob lengths are fixed-width LE u32/i32.
// Section payloads are strictly the sibling section codec's bytes. Pools are
// implicit sequential indices, not hashes on disk. SHA is only a build index.
fn add_weight<'a>(map: &mut BTreeMap<&'a str, u64>, s: &'a str, w: u64) -> Result<()> {
    validate_name(s)?;
    let old = map.get(s).copied().unwrap_or(0);
    if old == 0 && map.len() >= MAX_NAMES {
        return Err(E::Limit("dictionary names"));
    }
    map.insert(s, old.checked_add(w).ok_or(E::Limit("frequency"))?);
    Ok(())
}
fn local_name(p: &[String], i: usize) -> Result<&str> {
    p.get(i)
        .map(String::as_str)
        .ok_or(E::Invalid("local palette index"))
}
fn sort_names<'a>(
    m: BTreeMap<&'a str, u64>,
    pin_air: bool,
    budget: &mut Budget,
) -> Result<Vec<&'a str>> {
    let mut rows: Vec<_> = m
        .into_iter()
        .filter(|(s, _)| !pin_air || *s != "minecraft:air")
        .collect();
    rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let n = checked_add(rows.len(), pin_air as usize)?;
    if n > MAX_NAMES {
        return Err(E::Limit("global palette"));
    }
    budget.items::<&str>(n)?;
    let mut out = capacity(n)?;
    if pin_air {
        out.push("minecraft:air");
    }
    for (s, _) in rows {
        budget.charge(s.len())?;
        out.push(s);
    }
    Ok(out)
}
fn block_global(
    s: &ChunkBlockSectionInput,
    p: &[String],
    ids: &BTreeMap<&str, u32>,
) -> Result<[u32; 4096]> {
    let id = |i| {
        ids.get(local_name(p, i)?)
            .copied()
            .ok_or(E::Invalid("global block id"))
    };
    let mut out = [0; 4096];
    match s {
        ChunkBlockSectionInput::Uniform(i) => out.fill(id(*i)?),
        ChunkBlockSectionInput::Dense(v) => {
            for (o, &i) in out.iter_mut().zip(v.iter()) {
                *o = id(i)?;
            }
        }
    }
    Ok(out)
}
fn biome_global(
    s: &ChunkBiomeSectionInput,
    p: &[String],
    ids: &BTreeMap<&str, u32>,
) -> Result<[u32; 64]> {
    let id = |i| {
        ids.get(local_name(p, i)?)
            .copied()
            .ok_or(E::Invalid("global biome id"))
    };
    let mut out = [0; 64];
    match s {
        ChunkBiomeSectionInput::Uniform(i) => out.fill(id(*i)?),
        ChunkBiomeSectionInput::Dense(v) => {
            for (o, &i) in out.iter_mut().zip(v.iter()) {
                *o = id(i)?;
            }
        }
    }
    Ok(out)
}
#[derive(Default)]
struct Pool {
    entries: Vec<Vec<u8>>,
    by_hash: BTreeMap<[u8; 32], Vec<u32>>,
    encoded_bytes: usize,
}
impl Pool {
    fn intern(&mut self, bytes: Vec<u8>, max_entry: usize, max_count: usize) -> Result<u32> {
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        self.intern_hashed(hash, bytes, max_entry, max_count)
    }
    fn intern_hashed(
        &mut self,
        hash: [u8; 32],
        bytes: Vec<u8>,
        max_entry: usize,
        max_count: usize,
    ) -> Result<u32> {
        if bytes.len() > max_entry {
            return Err(E::Limit("pool entry"));
        }
        if let Some(candidates) = self.by_hash.get(&hash) {
            for &i in candidates {
                if self.entries.get(i as usize).is_some_and(|v| v == &bytes) {
                    return Ok(i);
                }
            }
        }
        if self.entries.len() >= max_count {
            return Err(E::Limit("pool count"));
        }
        let next = checked_add(self.encoded_bytes, checked_add(4, bytes.len())?)?;
        if checked_add(4, next)? > MAX_STREAM_BYTES {
            return Err(E::Limit("pool bytes"));
        }
        let id = as_u32(self.entries.len())?;
        self.entries
            .try_reserve(1)
            .map_err(|_| E::Limit("pool allocation"))?;
        self.entries.push(bytes);
        self.by_hash.entry(hash).or_default().push(id);
        self.encoded_bytes = next;
        Ok(id)
    }
    fn write(&self, w: &mut Writer, max_entry: usize) -> Result<()> {
        w.count(self.entries.len())?;
        for b in &self.entries {
            w.blob(b, max_entry)?;
        }
        Ok(())
    }
}
fn put_refs(w: &mut Writer, refs: &[u32]) -> Result<()> {
    w.count(refs.len())?;
    for &i in refs {
        w.u32(i)?;
    }
    Ok(())
}
fn check_be(cx: i32, cz: i32, min: i16, count: u16, x: i32, y: i32, z: i32) -> Result<()> {
    let y0 = i32::from(min) * 16;
    let y1 = y0 + i32::from(count) * 16;
    if x.div_euclid(16) != cx || z.div_euclid(16) != cz || y < y0 || y >= y1 {
        return Err(E::Invalid("block entity outside owning chunk/profile"));
    }
    Ok(())
}
fn optional_stream<'a>(
    chunks: &[&'a ArwChunkInput],
    f: impl Fn(&'a ArwChunkInput) -> Option<&'a Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    if !chunks.iter().any(|c| f(c).is_some()) {
        return Ok(None);
    }
    let mut w = Writer::default();
    w.count(chunks.len())?;
    for c in chunks {
        if let Some(b) = f(c) {
            w.u8(1)?;
            w.blob(b, MAX_BLOB)?;
        } else {
            w.u8(0)?;
        }
    }
    Ok(Some(w.0))
}
fn put_raw(
    raw: &mut BTreeMap<StreamId, Vec<u8>>,
    total: &mut usize,
    id: StreamId,
    b: Vec<u8>,
) -> Result<()> {
    let next = checked_add(*total, b.len())?;
    if b.is_empty() || b.len() > MAX_STREAM_BYTES || next > MAX_TOTAL_RAW_BYTES {
        return Err(E::Limit("raw streams"));
    }
    if raw.insert(id, b).is_some() {
        return Err(E::Invalid("duplicate build stream"));
    }
    *total = next;
    Ok(())
}
fn required_flags(input: &ArwArchiveInput) -> Result<u16> {
    let mut derived = 0;
    if input.chunks.iter().any(|x| x.light_payload.is_some()) {
        derived |= ArwFlags::HAS_LIGHT;
    }
    if input.chunks.iter().any(|x| x.wire_payload.is_some()) {
        derived |= ArwFlags::HAS_WIRE_CACHE;
    }
    if let Some(b) = &input.display_scene_bytes {
        if b.is_empty() || b.len() > MAX_STREAM_BYTES {
            return Err(E::Invalid("display stream length"));
        }
        derived |= ArwFlags::HAS_DISPLAY_SCENE;
    }
    let mask = ArwFlags::HAS_LIGHT | ArwFlags::HAS_WIRE_CACHE | ArwFlags::HAS_DISPLAY_SCENE;
    if input.flags & mask & !derived != 0 {
        return Err(E::Invalid("claimed optional stream absent"));
    }
    Ok(input.flags | derived)
}
pub fn build_archive(
    input: &ArwArchiveInput,
    compressor: &dyn StreamCompressor,
) -> Result<(Vec<u8>, ArchiveBuildStats)> {
    let flags = required_flags(input)?;
    let n = validate_profile(
        flags,
        input.data_version,
        input.section_min_y,
        input.section_count,
        input.chunks.len(),
        &input.source_fingerprint,
    )?;
    let count = usize::from(input.section_count);
    // Even a hugely compressed uniform archive still expands descriptors,
    // and each unique dense section requires a fixed-size sibling codec pass.
    let mut expansion = Budget::new();
    expansion.items::<ChunkBlockSectionInput>(n)?;
    expansion.biome_descriptors(n)?;
    expansion.items::<DecodedTerrainChunk>(input.chunks.len())?;
    let mut dense_cells = 0usize;
    for c in &input.chunks {
        if c.block_sections.len() != count || c.biome_sections.len() != count {
            return Err(E::Invalid("section count"));
        }
        for s in &c.block_sections {
            if matches!(s, ChunkBlockSectionInput::Dense(_)) {
                dense_cells = checked_add(dense_cells, 4096)?;
            }
        }
        for s in &c.biome_sections {
            if matches!(s, ChunkBiomeSectionInput::Dense(_)) {
                dense_cells = checked_add(dense_cells, 64)?;
            }
        }
    }
    if dense_cells > MAX_CODEC_WORK_CELLS {
        return Err(E::Limit("dense build work"));
    }
    expansion.items::<usize>(dense_cells)?;
    let mut chunks: Vec<_> = input.chunks.iter().collect();
    chunks.sort_unstable_by_key(|c| (c.cx, c.cz));
    let coords: Vec<_> = chunks.iter().map(|c| (c.cx, c.cz)).collect();
    if coords.windows(2).any(|p| p[0] >= p[1]) {
        return Err(E::Invalid("duplicate chunk"));
    }
    check_shard(flags, &coords)?;
    let mut block_counts = BTreeMap::new();
    let mut biome_counts = BTreeMap::new();
    for c in &chunks {
        if c.block_sections.len() != count
            || c.biome_sections.len() != count
            || c.block_palette.len() > MAX_NAMES
            || c.biome_palette.len() > MAX_NAMES
        {
            return Err(E::Invalid("chunk section/palette count"));
        }
        for s in &c.block_sections {
            match s {
                ChunkBlockSectionInput::Uniform(i) => {
                    add_weight(&mut block_counts, local_name(&c.block_palette, *i)?, 4096)?
                }
                ChunkBlockSectionInput::Dense(v) => {
                    for &i in v.iter() {
                        add_weight(&mut block_counts, local_name(&c.block_palette, i)?, 1)?;
                    }
                }
            }
        }
        for s in &c.biome_sections {
            match s {
                ChunkBiomeSectionInput::Uniform(i) => {
                    add_weight(&mut biome_counts, local_name(&c.biome_palette, *i)?, 64)?
                }
                ChunkBiomeSectionInput::Dense(v) => {
                    for &i in v.iter() {
                        add_weight(&mut biome_counts, local_name(&c.biome_palette, i)?, 1)?;
                    }
                }
            }
        }
    }
    let mut budget = Budget::new();
    let blocks = sort_names(block_counts, true, &mut budget)?;
    let biomes = sort_names(biome_counts, false, &mut budget)?;
    expansion.items::<(i32, i32)>(coords.len())?;
    for names in [&blocks, &biomes] {
        expansion.items::<String>(names.len())?;
        for s in names {
            expansion.charge(s.len())?;
        }
    }
    let block_ids: BTreeMap<_, _> = blocks
        .iter()
        .enumerate()
        .map(|(i, &s)| (s, i as u32))
        .collect();
    let biome_ids: BTreeMap<_, _> = biomes
        .iter()
        .enumerate()
        .map(|(i, &s)| (s, i as u32))
        .collect();
    let mut raw = BTreeMap::new();
    let mut raw_size = 0usize;
    let mut index = Writer::default();
    index.count(coords.len())?;
    for &(x, z) in &coords {
        index.i32(x)?;
        index.i32(z)?;
    }
    put_raw(&mut raw, &mut raw_size, StreamId::ChunkIndex, index.0)?;
    let mut palettes = Writer::default();
    for names in [&blocks, &biomes] {
        palettes.count(names.len())?;
        for &s in names {
            palettes.name(s)?;
        }
    }
    put_raw(
        &mut raw,
        &mut raw_size,
        StreamId::GlobalPalettes,
        palettes.0,
    )?;

    let (mut bp, mut mp) = (Pool::default(), Pool::default());
    let (mut br, mut mr) = (capacity(n)?, capacity(n)?);
    let (mut bu, mut mu) = (BTreeMap::<u32, u32>::new(), BTreeMap::<u32, u32>::new());
    let mut work = dense_cells;
    for c in &chunks {
        for s in &c.block_sections {
            let uniform = if let ChunkBlockSectionInput::Uniform(i) = s {
                Some(
                    *block_ids
                        .get(local_name(&c.block_palette, *i)?)
                        .ok_or(E::Invalid("global block id"))?,
                )
            } else {
                None
            };
            if let Some(id) = uniform {
                if let Some(&p) = bu.get(&id) {
                    br.push(p);
                    continue;
                }
                work = checked_add(work, 4096)?;
            }
            if work > MAX_CODEC_WORK_CELLS {
                return Err(E::Limit("section encode work"));
            }
            let encoded = encode_section_best(&block_global(s, &c.block_palette, &block_ids)?);
            if encoded.is_empty() {
                return Err(E::Invalid("empty block encoding"));
            }
            let p = bp.intern(encoded, MAX_CODEC_ENTRY, n)?;
            if let Some(id) = uniform {
                bu.insert(id, p);
            }
            br.push(p);
        }
        for s in &c.biome_sections {
            let uniform = if let ChunkBiomeSectionInput::Uniform(i) = s {
                Some(
                    *biome_ids
                        .get(local_name(&c.biome_palette, *i)?)
                        .ok_or(E::Invalid("global biome id"))?,
                )
            } else {
                None
            };
            if let Some(id) = uniform {
                if let Some(&p) = mu.get(&id) {
                    mr.push(p);
                    continue;
                }
                work = checked_add(work, 64)?;
            }
            if work > MAX_CODEC_WORK_CELLS {
                return Err(E::Limit("biome encode work"));
            }
            let encoded = encode_biomes_best(&biome_global(s, &c.biome_palette, &biome_ids)?);
            if encoded.is_empty() {
                return Err(E::Invalid("empty biome encoding"));
            }
            let p = mp.intern(encoded, 1024, n)?;
            if let Some(id) = uniform {
                mu.insert(id, p);
            }
            mr.push(p);
        }
    }
    if checked_add(
        checked_mul(bp.entries.len(), 4096)?,
        checked_mul(mp.entries.len(), 64)?,
    )? > MAX_CODEC_WORK_CELLS
    {
        return Err(E::Limit("pool decode work"));
    }
    // Conservative reader budget, including unique pool descriptors, reference
    // arrays, and an additional copy of every input dense cell.
    expansion.items::<&[u8]>(checked_add(bp.entries.len(), mp.entries.len())?)?;
    expansion.items::<ChunkBlockSectionInput>(bp.entries.len())?;
    expansion.biome_descriptors(mp.entries.len())?;
    expansion.items::<usize>(checked_mul(n, 2)?)?;
    expansion.charge(checked_add(bp.entries.len(), mp.entries.len())?)?;
    expansion.items::<usize>(dense_cells)?;
    let mut stat = ArchiveBuildStats {
        chunk_count: chunks.len(),
        total_sections: n,
        unique_sections: bp.entries.len(),
        unique_biome_sections: mp.entries.len(),
        ..Default::default()
    };
    let mut w = Writer::default();
    bp.write(&mut w, MAX_CODEC_ENTRY)?;
    put_raw(&mut raw, &mut raw_size, StreamId::UniqueSectionPool, w.0)?;
    drop(bp);
    let mut w = Writer::default();
    put_refs(&mut w, &br)?;
    put_raw(&mut raw, &mut raw_size, StreamId::ChunkSectionRefs, w.0)?;
    drop(br);
    let mut w = Writer::default();
    mp.write(&mut w, 1024)?;
    put_refs(&mut w, &mr)?;
    put_raw(&mut raw, &mut raw_size, StreamId::BiomeSections, w.0)?;
    drop(mp);
    drop(mr);

    let mut nbt = Pool::default();
    let mut rows = Writer::default();
    rows.count(chunks.len())?;
    expansion.items::<Vec<InternedBlockEntity>>(chunks.len())?;
    expansion.items::<Option<Vec<u8>>>(checked_mul(chunks.len(), 2)?)?;
    for c in &chunks {
        expansion.items::<InternedBlockEntity>(c.block_entities.len())?;
        if let Some(v) = &c.light_payload {
            expansion.charge(v.len())?;
        }
        if let Some(v) = &c.wire_payload {
            expansion.charge(v.len())?;
        }
    }
    if let Some(v) = &input.display_scene_bytes {
        expansion.charge(v.len())?;
    }
    let mut total_entities = 0usize;
    let mut expanded_nbt = 0usize;
    for c in &chunks {
        total_entities = checked_add(total_entities, c.block_entities.len())?;
        if total_entities > MAX_ENTITIES {
            return Err(E::Limit("block entities"));
        }
        rows.count(c.block_entities.len())?;
        let mut seen = BTreeSet::new();
        for be in &c.block_entities {
            check_be(
                c.cx,
                c.cz,
                input.section_min_y,
                input.section_count,
                be.x,
                be.y,
                be.z,
            )?;
            if !seen.insert((be.x, be.y, be.z)) {
                return Err(E::Invalid("duplicate block entity position"));
            }
            validate_name(&be.id)?;
            expanded_nbt = checked_add(
                expanded_nbt,
                checked_add(be.id.len(), be.nbt_payload.len())?,
            )?;
            if expanded_nbt > MAX_DECODED_BYTES {
                return Err(E::Limit("expanded NBT"));
            }
            expansion.charge(checked_add(be.id.len(), be.nbt_payload.len())?)?;
            let id = nbt.intern(
                copy_bytes(&be.nbt_payload, MAX_BLOB)?,
                MAX_BLOB,
                MAX_ENTITIES,
            )?;
            rows.i32(be.x)?;
            rows.i32(be.y)?;
            rows.i32(be.z)?;
            rows.name(&be.id)?;
            rows.u32(id)?;
        }
    }
    expansion.items::<&[u8]>(nbt.entries.len())?;
    expansion.charge(nbt.entries.len())?;
    let mut w = Writer::default();
    nbt.write(&mut w, MAX_BLOB)?;
    w.put(&rows.0)?;
    put_raw(&mut raw, &mut raw_size, StreamId::InternedNbtEntities, w.0)?;
    drop(nbt);
    drop(rows);
    if let Some(b) = &input.display_scene_bytes {
        put_raw(
            &mut raw,
            &mut raw_size,
            StreamId::DisplayScene,
            copy_bytes(b, MAX_STREAM_BYTES)?,
        )?;
    }
    if let Some(b) = optional_stream(&chunks, |c| c.light_payload.as_ref())? {
        put_raw(&mut raw, &mut raw_size, StreamId::OptionalLightCache, b)?;
    }
    if let Some(b) = optional_stream(&chunks, |c| c.wire_payload.as_ref())? {
        put_raw(&mut raw, &mut raw_size, StreamId::OptionalWireCache, b)?;
    }
    let raw_total = raw
        .values()
        .try_fold(0usize, |s, v| checked_add(s, v.len()))?;
    if raw_total > MAX_TOTAL_RAW_BYTES {
        return Err(E::Limit("total raw streams"));
    }
    stat.total_raw_bytes = raw_total as u64;
    let dir_end = checked_add(HEADER_LEN, checked_mul(raw.len(), STREAM_ENTRY_LEN)?)?;
    let mut offset = dir_end;
    let mut entries = Vec::new();
    let mut stored = Vec::new();
    for (stream_id, bytes) in raw {
        let blob = compressor.compress(&bytes)?;
        if blob.is_empty()
            || blob.len() > MAX_STREAM_BYTES
            || (compressor.codec_id() == CodecId::None && blob.len() != bytes.len())
        {
            return Err(E::Invalid("compressor output length"));
        }
        let e = StreamEntry {
            stream_id,
            flags: 0,
            offset: offset as u64,
            compressed_len: as_u32(blob.len())?,
            raw_len: as_u32(bytes.len())?,
            raw_crc32: crc32_ieee(&bytes),
        };
        offset = checked_add(offset, blob.len())?;
        if offset > MAX_ARCHIVE_BYTES {
            return Err(E::Limit("file length"));
        }
        entries.push(e);
        stored.push(blob);
    }
    validate_presence(flags, &entries)?;
    // Statistics exclude header/directory so sum of stream lengths is reproducible.
    stat.total_compressed_bytes = (offset - dir_end) as u64;
    let mut h = Writer::default();
    h.put(ARW_MAGIC)?;
    h.u16(ARW_VERSION)?;
    h.u16(flags)?;
    h.i32(input.data_version)?;
    h.u8(compressor.codec_id() as u8)?;
    h.u8(0)?;
    h.i16(input.section_min_y)?;
    h.u16(input.section_count)?;
    h.count(chunks.len())?;
    h.put(&input.source_fingerprint)?;
    h.u16(entries.len() as u16)?;
    h.u32(0)?;
    for e in &entries {
        h.u8(e.stream_id as u8)?;
        h.u8(0)?;
        h.u16(e.flags)?;
        h.u64(e.offset)?;
        h.u32(e.compressed_len)?;
        h.u32(e.raw_len)?;
        h.u32(e.raw_crc32)?;
    }
    let crc = header_crc(&h.0, dir_end);
    h.0[60..64].copy_from_slice(&crc.to_le_bytes());
    let mut out = h.0;
    out.try_reserve_exact(offset - out.len())
        .map_err(|_| E::Limit("archive allocation"))?;
    for b in stored {
        out.extend_from_slice(&b);
    }
    // Reuse reader's directory validation (no decompression / no native world write).
    ArwArchiveHeader::parse(&out)?;
    Ok((out, stat))
}
pub fn encode_archive(
    input: &ArwArchiveInput,
    compressor: &dyn StreamCompressor,
) -> Result<(Vec<u8>, ArchiveBuildStats)> {
    build_archive(input, compressor)
}

fn read_names(r: &mut Reader<'_>, budget: &mut Budget) -> Result<Vec<String>> {
    let n = r.count(MAX_NAMES, 5)?;
    budget.items::<String>(n)?;
    let mut names = capacity(n)?;
    let mut seen = BTreeSet::new();
    for _ in 0..n {
        let s = r.name()?;
        if !seen.insert(s) {
            return Err(E::Invalid("duplicate dictionary name"));
        }
        budget.charge(s.len())?;
        names.push(s.to_owned());
    }
    Ok(names)
}
fn read_pool<'a>(
    r: &mut Reader<'a>,
    count: usize,
    entry_limit: usize,
    nonempty: bool,
    budget: &mut Budget,
) -> Result<Vec<&'a [u8]>> {
    let n = r.count(count, 4)?;
    budget.items::<&[u8]>(n)?;
    let mut out = capacity(n)?;
    // Reject duplicate byte content independent of SHA collisions, without cloning payload.
    let mut seen = BTreeSet::new();
    for _ in 0..n {
        let b = r.blob(entry_limit)?;
        if nonempty && b.is_empty() {
            return Err(E::Invalid("empty codec entry"));
        }
        if !seen.insert(b) {
            return Err(E::Invalid("duplicate pool bytes"));
        }
        out.push(b);
    }
    Ok(out)
}
fn read_refs(
    r: &mut Reader<'_>,
    expected: usize,
    plen: usize,
    budget: &mut Budget,
) -> Result<Vec<usize>> {
    let n = r.count(expected, 4)?;
    if n != expected {
        return Err(E::Invalid("reference count"));
    }
    budget.items::<usize>(n)?;
    budget.charge(plen)?;
    let mut refs = capacity(n)?;
    let mut used = vec![false; plen];
    for _ in 0..n {
        let i = r.u32()? as usize;
        let b = used.get_mut(i).ok_or(E::Invalid("pool index"))?;
        *b = true;
        refs.push(i);
    }
    if used.iter().any(|&b| !b) {
        return Err(E::Invalid("unreferenced pool entry"));
    }
    Ok(refs)
}
pub struct ArwReader<'a> {
    bytes: &'a [u8],
    compressor: &'a dyn StreamCompressor,
    header: ArwArchiveHeader,
}
impl<'a> ArwReader<'a> {
    pub fn new(bytes: &'a [u8], compressor: &'a dyn StreamCompressor) -> Result<Self> {
        let header = ArwArchiveHeader::parse(bytes)?;
        if header.codec_id != compressor.codec_id() {
            return Err(E::Codec);
        }
        Ok(Self {
            bytes,
            compressor,
            header,
        })
    }
    pub fn header(&self) -> &ArwArchiveHeader {
        &self.header
    }
    pub fn read_stream(&self, id: StreamId) -> Result<Option<Vec<u8>>> {
        let Some(e) = self.header.stream(id) else {
            return Ok(None);
        };
        let start = usize::try_from(e.offset).map_err(|_| E::Limit("offset"))?;
        let end = checked_add(start, e.compressed_len as usize)?;
        let src = self
            .bytes
            .get(start..end)
            .ok_or(E::Invalid("offset bounds"))?;
        let raw = self.compressor.decompress(src, e.raw_len as usize)?;
        if raw.len() != e.raw_len as usize {
            return Err(E::Invalid("raw length"));
        }
        if crc32_ieee(&raw) != e.raw_crc32 {
            return Err(E::Crc);
        }
        Ok(Some(raw))
    }
    fn required(&self, id: StreamId) -> Result<Vec<u8>> {
        self.read_stream(id)?.ok_or(E::Invalid("missing stream"))
    }
    pub fn read_chunk_index(&self) -> Result<Vec<(i32, i32)>> {
        let raw = self.required(StreamId::ChunkIndex)?;
        let mut r = Reader::new(&raw);
        let n = r.count(self.header.chunk_count as usize, 8)?;
        if n != self.header.chunk_count as usize {
            return Err(E::Invalid("chunk count"));
        }
        let mut out = capacity(n)?;
        for _ in 0..n {
            let c = (r.i32()?, r.i32()?);
            if out.last().is_some_and(|last| *last >= c) {
                return Err(E::Invalid("chunk order/duplicate"));
            }
            out.push(c);
        }
        r.finish()?;
        check_shard(self.header.flags, &out)?;
        Ok(out)
    }
    fn palettes_budget(&self, budget: &mut Budget) -> Result<GlobalPalettes> {
        let bytes = self.required(StreamId::GlobalPalettes)?;
        let mut r = Reader::new(&bytes);
        let blocks = read_names(&mut r, budget)?;
        let biomes = read_names(&mut r, budget)?;
        r.finish()?;
        if blocks.first().map(String::as_str) != Some("minecraft:air")
            || (self.header.chunk_count > 0 && biomes.is_empty())
        {
            return Err(E::Invalid("air/biome dictionary"));
        }
        Ok(GlobalPalettes { blocks, biomes })
    }
    pub fn read_palettes(&self) -> Result<GlobalPalettes> {
        self.palettes_budget(&mut Budget::new())
    }
    pub fn read_display_scene_bytes(&self) -> Result<Option<Vec<u8>>> {
        self.read_stream(StreamId::DisplayScene)
    }
    pub fn read_display_scene(&self) -> Result<Option<DisplayScene>> {
        self.read_display_scene_bytes()?
            .map(|b| DisplayScene::decode(&b).map_err(|e| E::SubCodec(format!("{e:?}"))))
            .transpose()
    }
    fn terrain_budget(&self, budget: &mut Budget) -> Result<DecodedTerrainArchive> {
        let coords = self.read_chunk_index()?;
        budget.items::<(i32, i32)>(coords.len())?;
        let palettes = self.palettes_budget(budget)?;
        let n = checked_mul(coords.len(), usize::from(self.header.section_count))?;
        let raw = self.required(StreamId::UniqueSectionPool)?;
        let mut r = Reader::new(&raw);
        let encoded = read_pool(&mut r, n, MAX_CODEC_ENTRY, true, budget)?;
        r.finish()?;
        let block_work = checked_mul(encoded.len(), 4096)?;
        if block_work > MAX_CODEC_WORK_CELLS {
            return Err(E::Limit("pool decode work"));
        }
        let mut bp = capacity(encoded.len())?;
        budget.items::<ChunkBlockSectionInput>(encoded.len())?;
        for b in encoded {
            let v = decode_section(b).map_err(|e| E::SubCodec(format!("{e:?}")))?;
            if v.iter().any(|&i| i as usize >= palettes.blocks.len()) {
                return Err(E::Invalid("block palette index"));
            }
            if v.iter().all(|&i| i == v[0]) {
                bp.push(ChunkBlockSectionInput::Uniform(v[0] as usize));
            } else {
                budget.items::<usize>(4096)?;
                bp.push(ChunkBlockSectionInput::Dense(Box::new(
                    v.map(|x| x as usize),
                )));
            }
        }
        drop(raw);
        let raw = self.required(StreamId::ChunkSectionRefs)?;
        let mut r = Reader::new(&raw);
        let br = read_refs(&mut r, n, bp.len(), budget)?;
        r.finish()?;
        drop(raw);
        let raw = self.required(StreamId::BiomeSections)?;
        let mut r = Reader::new(&raw);
        let encoded = read_pool(&mut r, n, 1024, true, budget)?;
        if checked_add(block_work, checked_mul(encoded.len(), 64)?)? > MAX_CODEC_WORK_CELLS {
            return Err(E::Limit("biome pool decode work"));
        }
        budget.biome_descriptors(encoded.len())?;
        let mut mp = capacity(encoded.len())?;
        for b in encoded {
            let v = decode_biomes(b).map_err(|e| E::SubCodec(format!("{e:?}")))?;
            if v.iter().any(|&i| i as usize >= palettes.biomes.len()) {
                return Err(E::Invalid("biome palette index"));
            }
            if v.iter().all(|&i| i == v[0]) {
                mp.push(ChunkBiomeSectionInput::Uniform(v[0] as usize));
            } else {
                budget.biome_dense_boxes(1)?;
                mp.push(ChunkBiomeSectionInput::Dense(Box::new(
                    v.map(|x| x as usize),
                )));
            }
        }
        let mr = read_refs(&mut r, n, mp.len(), budget)?;
        r.finish()?;
        drop(raw);
        // Charge all expanded descriptors/arrays, even references to one unique dense section.
        budget.items::<DecodedTerrainChunk>(coords.len())?;
        budget.items::<ChunkBlockSectionInput>(n)?;
        budget.biome_descriptors(n)?;
        let dense = br
            .iter()
            .filter(|&&i| matches!(&bp[i], ChunkBlockSectionInput::Dense(_)))
            .count();
        budget.items::<usize>(checked_mul(dense, 4096)?)?;
        let dense_biomes = mr
            .iter()
            .filter(|&&i| matches!(&mp[i], ChunkBiomeSectionInput::Dense(_)))
            .count();
        budget.biome_dense_boxes(dense_biomes)?;
        let mut chunks = capacity(coords.len())?;
        let count = usize::from(self.header.section_count);
        for (ci, (cx, cz)) in coords.into_iter().enumerate() {
            let mut block_sections = capacity(count)?;
            let mut biome_sections = capacity(count)?;
            let start = ci * count;
            for j in start..start + count {
                block_sections.push(bp[br[j]].clone());
                biome_sections.push(mp[mr[j]].clone());
            }
            chunks.push(DecodedTerrainChunk {
                cx,
                cz,
                block_sections,
                biome_sections,
            });
        }
        Ok(DecodedTerrainArchive {
            header: self.header.clone(),
            palettes,
            chunks,
        })
    }
    pub fn read_terrain_only(&self) -> Result<DecodedTerrainArchive> {
        self.terrain_budget(&mut Budget::new())
    }
    fn read_entities(
        &self,
        terrain: &DecodedTerrainArchive,
        budget: &mut Budget,
    ) -> Result<Vec<Vec<InternedBlockEntity>>> {
        let raw = self.required(StreamId::InternedNbtEntities)?;
        let mut r = Reader::new(&raw);
        let pool = read_pool(&mut r, MAX_ENTITIES, MAX_BLOB, false, budget)?;
        budget.charge(pool.len())?;
        let mut used = vec![false; pool.len()];
        let n = r.count(terrain.chunks.len(), 4)?;
        if n != terrain.chunks.len() {
            return Err(E::Invalid("entity chunk count"));
        }
        budget.items::<Vec<InternedBlockEntity>>(n)?;
        let mut all = capacity(n)?;
        let mut total = 0usize;
        for chunk in &terrain.chunks {
            let count = r.count(MAX_ENTITIES - total, 21)?;
            total += count;
            budget.items::<InternedBlockEntity>(count)?;
            let mut entities = capacity(count)?;
            let mut seen = BTreeSet::new();
            for _ in 0..count {
                let (x, y, z) = (r.i32()?, r.i32()?, r.i32()?);
                check_be(
                    chunk.cx,
                    chunk.cz,
                    self.header.section_min_y,
                    self.header.section_count,
                    x,
                    y,
                    z,
                )?;
                if !seen.insert((x, y, z)) {
                    return Err(E::Invalid("duplicate block entity"));
                }
                let id = r.name()?;
                let pi = r.u32()? as usize;
                let entry = pool.get(pi).ok_or(E::Invalid("NBT index"))?;
                used[pi] = true;
                budget.charge(checked_add(id.len(), entry.len())?)?;
                entities.push(InternedBlockEntity {
                    x,
                    y,
                    z,
                    id: id.to_owned(),
                    nbt_payload: copy_bytes(entry, MAX_BLOB)?,
                });
            }
            all.push(entities);
        }
        r.finish()?;
        if used.iter().any(|&x| !x) {
            return Err(E::Invalid("unused NBT pool"));
        }
        Ok(all)
    }
    fn optional(
        &self,
        id: StreamId,
        n: usize,
        budget: &mut Budget,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        budget.items::<Option<Vec<u8>>>(n)?;
        let mut out = capacity(n)?;
        if let Some(raw) = self.read_stream(id)? {
            let mut r = Reader::new(&raw);
            if r.count(n, 1)? != n {
                return Err(E::Invalid("optional chunk count"));
            }
            let mut some = false;
            for _ in 0..n {
                match r.u8()? {
                    0 => out.push(None),
                    1 => {
                        let b = r.blob(MAX_BLOB)?;
                        budget.charge(b.len())?;
                        out.push(Some(copy_bytes(b, MAX_BLOB)?));
                        some = true;
                    }
                    _ => return Err(E::Invalid("optional presence")),
                }
            }
            if !some {
                return Err(E::Invalid("empty optional stream"));
            }
            r.finish()?;
        } else {
            out.resize_with(n, || None);
        }
        Ok(out)
    }
    pub fn read_full_archive(&self) -> Result<DecodedArwArchive> {
        let mut budget = Budget::new();
        let terrain = self.terrain_budget(&mut budget)?;
        let block_entities = self.read_entities(&terrain, &mut budget)?;
        let light_payloads = self.optional(
            StreamId::OptionalLightCache,
            terrain.chunks.len(),
            &mut budget,
        )?;
        let wire_payloads = self.optional(
            StreamId::OptionalWireCache,
            terrain.chunks.len(),
            &mut budget,
        )?;
        if let Some(e) = self.header.stream(StreamId::DisplayScene) {
            budget.charge(e.raw_len as usize)?;
        }
        let display_scene_bytes = self.read_display_scene_bytes()?;
        Ok(DecodedArwArchive {
            terrain,
            block_entities,
            light_payloads,
            wire_payloads,
            display_scene_bytes,
        })
    }
}

fn remap_global(
    idx: &mut usize,
    global: &[String],
    map: &mut BTreeMap<usize, usize>,
    local: &mut Vec<String>,
    budget: &mut Budget,
) -> Result<()> {
    let i = *idx;
    if let Some(&j) = map.get(&i) {
        *idx = j;
        return Ok(());
    }
    let s = global.get(i).ok_or(E::Invalid("global palette index"))?;
    budget.charge(checked_add(s.len(), size_of::<String>())?)?;
    let j = local.len();
    local.push(s.clone());
    map.insert(i, j);
    *idx = j;
    Ok(())
}
impl DecodedArwArchive {
    // Normalized re-encoding only, NOT a general lossless inverse of Anvil.
    // Avoid multiplying the whole global dictionary by every chunk.
    pub fn into_input(self) -> Result<ArwArchiveInput> {
        let Self {
            terrain,
            block_entities,
            light_payloads,
            wire_payloads,
            display_scene_bytes,
        } = self;
        let DecodedTerrainArchive {
            header,
            palettes,
            chunks,
        } = terrain;
        let n = chunks.len();
        if block_entities.len() != n || light_payloads.len() != n || wire_payloads.len() != n {
            return Err(E::Invalid("parallel chunk vectors"));
        }
        let mut budget = Budget::new();
        budget.items::<ArwChunkInput>(n)?;
        let mut out = capacity(n)?;
        for (((mut chunk, block_entities), light_payload), wire_payload) in chunks
            .into_iter()
            .zip(block_entities)
            .zip(light_payloads)
            .zip(wire_payloads)
        {
            let mut block_palette = Vec::new();
            let mut biome_palette = Vec::new();
            let (mut bmap, mut mmap) = (BTreeMap::new(), BTreeMap::new());
            for s in &mut chunk.block_sections {
                match s {
                    ChunkBlockSectionInput::Uniform(i) => remap_global(
                        i,
                        &palettes.blocks,
                        &mut bmap,
                        &mut block_palette,
                        &mut budget,
                    )?,
                    ChunkBlockSectionInput::Dense(v) => {
                        for i in v.iter_mut() {
                            remap_global(
                                i,
                                &palettes.blocks,
                                &mut bmap,
                                &mut block_palette,
                                &mut budget,
                            )?;
                        }
                    }
                }
            }
            for s in &mut chunk.biome_sections {
                match s {
                    ChunkBiomeSectionInput::Uniform(i) => remap_global(
                        i,
                        &palettes.biomes,
                        &mut mmap,
                        &mut biome_palette,
                        &mut budget,
                    )?,
                    ChunkBiomeSectionInput::Dense(v) => {
                        for i in v.iter_mut() {
                            remap_global(
                                i,
                                &palettes.biomes,
                                &mut mmap,
                                &mut biome_palette,
                                &mut budget,
                            )?;
                        }
                    }
                }
            }
            out.push(ArwChunkInput {
                cx: chunk.cx,
                cz: chunk.cz,
                block_palette,
                block_sections: chunk.block_sections,
                biome_palette,
                biome_sections: chunk.biome_sections,
                block_entities,
                light_payload,
                wire_payload,
            });
        }
        Ok(ArwArchiveInput {
            flags: header.flags,
            data_version: header.data_version,
            section_min_y: header.section_min_y,
            section_count: header.section_count,
            source_fingerprint: header.source_fingerprint,
            chunks: out,
            display_scene_bytes,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn arena() -> ArwArchiveInput {
        let chunks = (0..16)
            .map(|cx| {
                let mut blocks = vec![ChunkBlockSectionInput::Uniform(1); 24];
                let mut floor = Box::new([1usize; 4096]);
                floor[0] = 2;
                blocks[0] = ChunkBlockSectionInput::Dense(floor);
                blocks[23] = ChunkBlockSectionInput::Uniform(0);
                ArwChunkInput {
                    cx,
                    cz: 0,
                    block_palette: vec![
                        "minecraft:air".into(),
                        "minecraft:stone".into(),
                        "minecraft:dirt".into(),
                    ],
                    block_sections: blocks,
                    biome_palette: vec!["minecraft:plains".into()],
                    biome_sections: vec![ChunkBiomeSectionInput::Uniform(0); 24],
                    block_entities: vec![InternedBlockEntity {
                        x: cx * 16,
                        y: 0,
                        z: 0,
                        id: "minecraft:chest".into(),
                        nbt_payload: vec![10, 0, 0, 0],
                    }],
                    light_payload: (cx == 0).then(|| vec![7, 6, 5]),
                    wire_payload: (cx == 1).then(Vec::new),
                }
            })
            .collect();
        ArwArchiveInput {
            flags: ArwFlags::SHARDED_REGION | ArwFlags::HAS_SOURCE_FINGERPRINT,
            data_version: 5023,
            section_min_y: -4,
            section_count: 24,
            source_fingerprint: [42; 32],
            chunks,
            // Container treats stream 5 as opaque. This fixture is NOT a valid DisplayScene.
            display_scene_bytes: Some(b"opaque-scene-fixture".to_vec()),
        }
    }
    fn fixture() -> Vec<u8> {
        build_archive(&arena(), &NoneCompressor).unwrap().0
    }
    fn fix_header_crc(b: &mut [u8]) {
        let n = u16::from_le_bytes([b[58], b[59]]) as usize;
        let crc = header_crc(b, HEADER_LEN + n * STREAM_ENTRY_LEN);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
    }
    fn rewrite_stream_crc(b: &mut [u8], id: StreamId) {
        let n = u16::from_le_bytes([b[58], b[59]]) as usize;
        for j in 0..n {
            let p = HEADER_LEN + j * STREAM_ENTRY_LEN;
            if b[p] == id as u8 {
                let off = u64::from_le_bytes(b[p + 4..p + 12].try_into().unwrap()) as usize;
                let len = u32::from_le_bytes(b[p + 12..p + 16].try_into().unwrap()) as usize;
                let crc = crc32_ieee(&b[off..off + len]);
                b[p + 20..p + 24].copy_from_slice(&crc.to_le_bytes());
                fix_header_crc(b);
                return;
            }
        }
        panic!("test stream not present");
    }
    #[test]
    fn crc_ieee_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf43926);
        assert_eq!(crc32_ieee(b""), 0);
    }
    #[test]
    fn arena_pool_roundtrip_and_stats() {
        let src = arena();
        let (bytes, stats) = build_archive(&src, &ZlibCompressor::default()).unwrap();
        assert_eq!(stats.chunk_count, 16);
        assert_eq!(stats.total_sections, 384);
        assert!(stats.unique_sections <= 24);
        assert_eq!(stats.unique_sections, 3);
        assert_eq!(stats.unique_biome_sections, 1);
        let c = ZlibCompressor::default();
        let reader = ArwReader::new(&bytes, &c).unwrap();
        let full = reader.read_full_archive().unwrap();
        assert_eq!(full.terrain.chunks.len(), 16);
        assert_eq!(full.block_entities[4], src.chunks[4].block_entities);
        assert_eq!(full.light_payloads[0], Some(vec![7, 6, 5]));
        assert_eq!(full.wire_payloads[1], Some(Vec::new()));
        let rebuilt = build_archive(&full.into_input().unwrap(), &c).unwrap().0;
        assert_eq!(rebuilt, bytes); // same compressor implementation/level, normalized input
        assert_eq!(
            stats.total_compressed_bytes as usize
                + HEADER_LEN
                + reader.header().streams.len() * STREAM_ENTRY_LEN,
            bytes.len()
        );
    }
    #[test]
    fn air_pin_and_weighted_dictionary() {
        let b = fixture();
        let r = ArwReader::new(&b, &NoneCompressor).unwrap();
        let p = r.read_palettes().unwrap();
        assert_eq!(
            p.blocks,
            vec!["minecraft:air", "minecraft:stone", "minecraft:dirt"]
        );
        assert_eq!(p.biomes, vec!["minecraft:plains"]);
    }
    #[test]
    fn frequency_ties_lexical_and_unused_not_global() {
        let mut a = arena();
        a.chunks.truncate(1);
        a.section_count = 1;
        let c = &mut a.chunks[0];
        c.block_sections = vec![ChunkBlockSectionInput::Dense(Box::new(
            std::array::from_fn(|i| 1 + i % 2),
        ))];
        c.biome_sections.truncate(1);
        c.block_entities.clear();
        c.block_palette.push("minecraft:unused".into());
        let (b, _) = build_archive(&a, &NoneCompressor).unwrap();
        assert_eq!(
            ArwReader::new(&b, &NoneCompressor)
                .unwrap()
                .read_palettes()
                .unwrap()
                .blocks,
            vec!["minecraft:air", "minecraft:dirt", "minecraft:stone"]
        );
    }
    #[test]
    fn deterministic_chunk_order() {
        let mut a = arena();
        a.chunks.reverse();
        assert_eq!(build_archive(&a, &NoneCompressor).unwrap().0, fixture());
    }
    #[test]
    fn synthetic_hash_collision_requires_exact_bytes() {
        let mut p = Pool::default();
        let h = [9; 32];
        assert_eq!(p.intern_hashed(h, vec![1, 2], 8, 10).unwrap(), 0);
        assert_eq!(p.intern_hashed(h, vec![1, 3], 8, 10).unwrap(), 1);
        assert_eq!(p.intern_hashed(h, vec![1, 2], 8, 10).unwrap(), 0);
        assert_eq!(p.entries.len(), 2);
    }
    struct CountCodec(AtomicUsize);
    impl StreamCompressor for CountCodec {
        fn codec_id(&self) -> CodecId {
            CodecId::None
        }
        fn compress(&self, b: &[u8]) -> Result<Vec<u8>> {
            NoneCompressor.compress(b)
        }
        fn decompress(&self, b: &[u8], n: usize) -> Result<Vec<u8>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            NoneCompressor.decompress(b, n)
        }
    }
    #[test]
    fn actual_lazy_stream_calls() {
        let b = fixture();
        let c = CountCodec(AtomicUsize::new(0));
        let r = ArwReader::new(&b, &c).unwrap();
        assert_eq!(c.0.load(Ordering::SeqCst), 0);
        assert_eq!(
            r.read_display_scene_bytes().unwrap(),
            arena().display_scene_bytes
        );
        assert_eq!(c.0.swap(0, Ordering::SeqCst), 1);
        r.read_terrain_only().unwrap();
        assert_eq!(c.0.swap(0, Ordering::SeqCst), 5);
        r.read_chunk_index().unwrap();
        assert_eq!(c.0.load(Ordering::SeqCst), 1);
    }
    #[test]
    fn bad_scene_does_not_force_terrain_decode_failure() {
        let mut b = fixture();
        let off = ArwArchiveHeader::parse(&b)
            .unwrap()
            .stream(StreamId::DisplayScene)
            .unwrap()
            .offset as usize;
        b[off] ^= 1;
        let r = ArwReader::new(&b, &NoneCompressor).unwrap();
        assert!(r.read_terrain_only().is_ok());
        assert!(matches!(r.read_display_scene_bytes(), Err(E::Crc)));
        assert!(r.read_full_archive().is_err());
    }
    #[test]
    fn header_crc_tamper() {
        let mut b = fixture();
        b[12] ^= 1;
        assert!(matches!(ArwArchiveHeader::parse(&b), Err(E::Crc)));
    }
    #[test]
    fn zlib_compressed_stream_tamper() {
        let c = ZlibCompressor::default();
        let mut b = build_archive(&arena(), &c).unwrap().0;
        let h = ArwArchiveHeader::parse(&b).unwrap();
        let e = h.stream(StreamId::GlobalPalettes).unwrap();
        b[(e.offset + u64::from(e.compressed_len) - 1) as usize] ^= 1;
        assert!(ArwReader::new(&b, &c).unwrap().read_palettes().is_err());
    }
    #[test]
    fn truncated_and_bad_magic() {
        let b = fixture();
        for n in 0..HEADER_LEN {
            assert!(ArwArchiveHeader::parse(&b[..n]).is_err());
        }
        assert!(ArwArchiveHeader::parse(&b[..b.len() - 1]).is_err());
        let mut not = b;
        not[0] = 0;
        assert!(ArwArchiveHeader::parse(&not).is_err());
    }
    #[test]
    fn invalid_offset_even_with_valid_header_crc() {
        let mut b = fixture();
        b[HEADER_LEN + 4..HEADER_LEN + 12].copy_from_slice(&u64::MAX.to_le_bytes());
        fix_header_crc(&mut b);
        assert!(ArwArchiveHeader::parse(&b).is_err());
    }
    #[test]
    fn directory_duplicate_reserved_and_trailing() {
        let src = fixture();
        let mut b = src.clone();
        b[HEADER_LEN + STREAM_ENTRY_LEN] = b[HEADER_LEN];
        fix_header_crc(&mut b);
        assert!(ArwArchiveHeader::parse(&b).is_err());
        let mut b = src.clone();
        b[HEADER_LEN + 1] = 1;
        fix_header_crc(&mut b);
        assert!(ArwArchiveHeader::parse(&b).is_err());
        let mut b = src;
        b.push(1);
        assert!(ArwArchiveHeader::parse(&b).is_err());
    }
    #[test]
    fn bounded_zlib_and_complete_members() {
        let c = ZlibCompressor::default();
        let raw = vec![0; 65536];
        let b = c.compress(&raw).unwrap();
        assert!(c.decompress(&b, 8).is_err()); // actual expansion exceeds declaration
        assert!(c.decompress(&b, MAX_STREAM_BYTES + 1).is_err()); // before allocation
        assert_eq!(c.decompress(&b, raw.len()).unwrap(), raw);
        assert!(c.decompress(&b[..b.len() - 1], raw.len()).is_err());
        let mut bad = b.clone();
        bad.push(0);
        assert!(c.decompress(&bad, raw.len()).is_err());
        let mut concat = b.clone();
        concat.extend_from_slice(&b);
        assert!(c.decompress(&concat, raw.len()).is_err());
    }
    #[test]
    fn pool_ref_out_of_range_with_valid_crcs() {
        let mut b = fixture();
        let h = ArwArchiveHeader::parse(&b).unwrap();
        let off = h.stream(StreamId::ChunkSectionRefs).unwrap().offset as usize;
        b[off + 4..off + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        rewrite_stream_crc(&mut b, StreamId::ChunkSectionRefs);
        let r = ArwReader::new(&b, &NoneCompressor).unwrap();
        assert!(r.read_terrain_only().is_err());
    }
    #[test]
    fn duplicate_chunks_bad_local_index_and_mixed_shard() {
        let mut a = arena();
        a.chunks[0].block_sections[0] = ChunkBlockSectionInput::Uniform(999);
        assert!(build_archive(&a, &NoneCompressor).is_err());
        let mut a = arena();
        a.chunks[0].cx = a.chunks[1].cx;
        assert!(build_archive(&a, &NoneCompressor).is_err());
        let mut a = arena();
        let c = &mut a.chunks[0];
        c.cx = -1;
        c.block_entities[0].x = -16;
        assert!(build_archive(&a, &NoneCompressor).is_err());
    }
    #[test]
    fn scene_only_archive_empty_terrain() {
        let mut a = arena();
        a.chunks.clear();
        let b = build_archive(&a, &NoneCompressor).unwrap().0;
        let r = ArwReader::new(&b, &NoneCompressor).unwrap();
        let v = r.read_full_archive().unwrap();
        assert!(v.terrain.chunks.is_empty());
        assert_eq!(v.terrain.palettes.blocks, vec!["minecraft:air"]);
        assert!(v.terrain.palettes.biomes.is_empty());
        assert_eq!(v.display_scene_bytes, a.display_scene_bytes);
    }
    #[test]
    fn nbt_intern_exact_and_optional_payloads() {
        let b = fixture();
        let r = ArwReader::new(&b, &NoneCompressor).unwrap();
        let raw = r
            .read_stream(StreamId::InternedNbtEntities)
            .unwrap()
            .unwrap();
        assert_eq!(u32::from_le_bytes(raw[..4].try_into().unwrap()), 1);
        let full = r.read_full_archive().unwrap();
        assert_eq!(
            full.block_entities[0][0].nbt_payload,
            full.block_entities[15][0].nbt_payload
        );
        assert_eq!(full.light_payloads[1], None);
        assert_eq!(full.wire_payloads[1], Some(vec![]));
        assert_eq!(full.wire_payloads[0], None);
    }
    #[test]
    fn wrong_codec_rejected_without_decode() {
        let b = fixture();
        assert!(matches!(
            ArwReader::new(&b, &ZlibCompressor::default()),
            Err(E::Codec)
        ));
    }
    #[test]
    fn huge_raw_declaration_and_flags_rejected() {
        let mut b = fixture();
        let i = HEADER_LEN;
        b[i + 16..i + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        fix_header_crc(&mut b);
        assert!(ArwArchiveHeader::parse(&b).is_err());
        let mut a = arena();
        a.flags |= ArwFlags::MONOLITHIC;
        assert!(build_archive(&a, &NoneCompressor).is_err());
        let mut a = arena();
        a.source_fingerprint = [0; 32];
        assert!(build_archive(&a, &NoneCompressor).is_err());
    }
}
