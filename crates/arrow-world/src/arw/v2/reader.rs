#![forbid(unsafe_code)]
//! Seek-only partial region reader. Opening reads the prefix, never the
//! bucket payloads. Each requested stream is independently bounded and CRC'd.

use super::{
    ArwContainerError as E, ArwV2Header, ArwV2Result as Result, BlockEntityKindTable,
    BucketDirectory, ChunkDurability, ChunkDurabilityMeta, ChunkWireCache, CompactSection,
    DecodedBucket, DecodedChunk, DictionaryStreamCompressor, DurableBePayload, GlobalPalettes,
    InternedBlockEntityV2, StreamCompressor, V2CodecId,
    format::{
        BUCKET_ENTRY_LEN, Budget, DURABILITY_MAGIC, Extent, HEADER_LEN, MAX_BIOME_ENTRY, MAX_BLOB,
        MAX_CODEC_ENTRY, MAX_DURABLE_BE_PER_CHUNK, MAX_ENTITIES, Reader, capacity, check_y,
        checked_add, checked_mul, decode_metadata, read_refs, subcodec, validate_durability_meta,
        validate_durable_be,
    },
};
use crate::{
    arw::{
        container::{CodecId, MAX_ARCHIVE_BYTES, MAX_STREAM_BYTES},
        crc::crc32,
        section_codec::{
            DecodedSectionCompact, SectionMode, decode_biomes, decode_section_checked,
            decode_section_compact,
        },
    },
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, SECTION_VOLUME},
};
use std::{
    collections::BTreeSet,
    io::{Read, Seek, SeekFrom},
    sync::Arc,
};

pub struct ArwV2FileReader<'a, R: Read + Seek> {
    reader: R,
    compressor: &'a dyn StreamCompressor,
    header: ArwV2Header,
    palettes: GlobalPalettes,
    kinds: BlockEntityKindTable,
    directory: BucketDirectory,
}

impl<'a, R: Read + Seek> ArwV2FileReader<'a, R> {
    /// Ordinary provider accepts only exactly matching codec 0/1/2.
    pub fn open(reader: R, compressor: &'a dyn StreamCompressor) -> Result<Self> {
        Self::open_inner(
            reader,
            compressor,
            V2CodecId::ordinary(compressor.codec_id()),
            [0; 32],
        )
    }

    /// Codec 3 requires the actual provider and matching immutable dictionary
    /// hash. No dictionary-less fallback or v1 codec alias.
    pub fn open_with_dictionary(
        reader: R,
        compressor: &'a dyn DictionaryStreamCompressor,
    ) -> Result<Self> {
        let hash = compressor.dictionary_hash();
        if compressor.codec_id() != CodecId::Zstd || hash == [0; 32] {
            return Err(E::Codec);
        }
        Self::open_inner(reader, compressor, V2CodecId::ZstdDict, hash)
    }

    fn open_inner(
        mut reader: R,
        compressor: &'a dyn StreamCompressor,
        codec: V2CodecId,
        dictionary_hash: [u8; 32],
    ) -> Result<Self> {
        let file_len = reader.seek(SeekFrom::End(0))?;
        if file_len < HEADER_LEN as u64 || file_len > MAX_ARCHIVE_BYTES as u64 {
            return Err(E::Limit("v2 file size"));
        }
        seek_exact(&mut reader, 0)?;
        let mut fixed = [0; HEADER_LEN];
        reader.read_exact(&mut fixed)?;
        let header = ArwV2Header::parse(&fixed)?;
        if header.codec_id != codec || header.dictionary_hash != dictionary_hash {
            return Err(E::Codec);
        }
        if header.file_len != file_len || header.payload_offset() > file_len {
            return Err(E::Invalid("v2 file/prefix length"));
        }
        let metadata = read_bytes(&mut reader, header.metadata_len as usize)?;
        if crc32(&metadata) != header.metadata_crc32 {
            return Err(E::Crc);
        }
        let (palettes, kinds) = decode_metadata(&metadata, header.chunk_count as usize)?;
        drop(metadata);
        let directory_len = checked_mul(usize::from(header.bucket_count), BUCKET_ENTRY_LEN)?;
        let bytes = read_bytes(&mut reader, directory_len)?;
        let directory = BucketDirectory::parse(&bytes, &header)?;
        Ok(Self {
            reader,
            compressor,
            header,
            palettes,
            kinds,
            directory,
        })
    }

    pub fn header(&self) -> &ArwV2Header {
        &self.header
    }
    pub fn palettes(&self) -> &GlobalPalettes {
        &self.palettes
    }
    pub fn block_entity_kinds(&self) -> &BlockEntityKindTable {
        &self.kinds
    }
    pub fn directory(&self) -> &BucketDirectory {
        &self.directory
    }
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// None denotes an empty bucket. No other terrain or wire extent is read.
    pub fn read_bucket(&mut self, bx: u8, bz: u8) -> Result<Option<DecodedBucket>> {
        let entry = *self
            .directory
            .get(self.header.grid, bx, bz)
            .ok_or(E::Invalid("v2 bucket coordinates"))?;
        if !entry.has_terrain() {
            return Ok(None);
        }
        let raw = self.read_extent(entry.terrain_extent())?;
        let decoded = decode_terrain(&raw, bx, bz, &self.header, &self.palettes, &self.kinds)?;
        Ok(Some(decoded))
    }

    /// None denotes no wire stream. When present, the independent wire index
    /// contains every chunk in that stream, with its optional frame; this
    /// method performs no terrain read or section decode.
    pub fn read_bucket_wire_cache(
        &mut self,
        bx: u8,
        bz: u8,
    ) -> Result<Option<Vec<ChunkWireCache>>> {
        let entry = *self
            .directory
            .get(self.header.grid, bx, bz)
            .ok_or(E::Invalid("v2 bucket coordinates"))?;
        if !entry.has_wire_cache() {
            return Ok(None);
        }
        let raw = self.read_extent(entry.wire_extent())?;
        decode_wire(&raw, bx, bz, &self.header).map(Some)
    }

    fn read_extent(&mut self, extent: Extent) -> Result<Vec<u8>> {
        seek_exact(&mut self.reader, extent.offset)?;
        let bytes = read_bytes(&mut self.reader, extent.compressed_len as usize)?;
        let raw = self
            .compressor
            .decompress(&bytes, extent.raw_len as usize)?;
        if raw.len() != extent.raw_len as usize {
            return Err(E::Invalid("v2 raw length"));
        }
        if crc32(&raw) != extent.raw_crc32 {
            return Err(E::Crc);
        }
        Ok(raw)
    }
}

fn seek_exact(reader: &mut impl Seek, offset: u64) -> Result<()> {
    if reader.seek(SeekFrom::Start(offset))? != offset {
        return Err(E::Invalid("v2 seek position"));
    }
    Ok(())
}
fn read_bytes(reader: &mut impl Read, len: usize) -> Result<Vec<u8>> {
    if len > MAX_STREAM_BYTES {
        return Err(E::Limit("v2 read length"));
    }
    let mut bytes = capacity(len)?;
    bytes.resize(len, 0);
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn chunk_count(r: &mut Reader<'_>, header: &ArwV2Header, minimum: usize) -> Result<usize> {
    let n = r.count(
        header
            .grid
            .chunks_per_bucket()
            .min(header.chunk_count as usize),
        minimum,
    )?;
    if n == 0 {
        return Err(E::Invalid("empty present bucket"));
    }
    Ok(n)
}
fn read_coord(
    r: &mut Reader<'_>,
    header: &ArwV2Header,
    bx: u8,
    bz: u8,
    last: &mut Option<(i32, i32)>,
) -> Result<(i32, i32)> {
    let coord = (r.i32()?, r.i32()?);
    if last.is_some_and(|previous| previous >= coord)
        || header.grid.bucket_for(header.region, coord.0, coord.1) != Some((bx, bz))
    {
        return Err(E::Invalid("v2 chunk order/region/bucket"));
    }
    *last = Some(coord);
    Ok(coord)
}

fn read_pool<'a>(
    r: &mut Reader<'a>,
    max_count: usize,
    max_entry: usize,
    budget: &mut Budget,
) -> Result<Vec<&'a [u8]>> {
    let n = r.count(max_count, 4)?;
    budget.items::<&[u8]>(n)?;
    budget.items::<&[u8]>(n)?; // duplicate-check index, no byte payload clones
    let mut seen = BTreeSet::new();
    let mut entries = capacity(n)?;
    for _ in 0..n {
        let bytes = r.blob(max_entry)?;
        if bytes.is_empty() || !seen.insert(bytes) {
            return Err(E::Invalid("empty/duplicate v2 pool entry"));
        }
        entries.push(bytes);
    }
    Ok(entries)
}

fn decode_section_pool(
    r: &mut Reader<'_>,
    expected_refs: usize,
    palette_len: usize,
    budget: &mut Budget,
) -> Result<Vec<Arc<CompactSection>>> {
    let encoded = read_pool(r, expected_refs, MAX_CODEC_ENTRY, budget)?;
    if encoded.is_empty() {
        return Err(E::Invalid("empty v2 section pool"));
    }
    budget.items::<Arc<CompactSection>>(encoded.len())?;
    budget.items::<CompactSection>(encoded.len())?;
    let mut pool = capacity(encoded.len())?;
    let max_id = u32::try_from(palette_len).map_err(|_| E::Limit("v2 block palette"))?;
    for bytes in encoded {
        let decoded = if bytes.first() == Some(&(SectionMode::Uniform as u8)) {
            // The sibling's compact uniform fast path materializes no cells.
            decode_section_compact(bytes).map_err(subcodec)?
        } else {
            budget.items::<[u32; SECTION_VOLUME]>(1)?;
            // Validate global IDs during the sole dense decode.
            decode_section_checked(bytes, max_id).map_err(subcodec)?
        };
        let section = match decoded {
            DecodedSectionCompact::Uniform(id) => {
                if id >= max_id {
                    return Err(E::Invalid("v2 uniform palette index"));
                }
                CompactSection::Uniform(id)
            }
            DecodedSectionCompact::Dense(blocks) => CompactSection::Dense(blocks),
        };
        pool.push(Arc::new(section));
    }
    Ok(pool)
}

fn decode_nbt_pool(r: &mut Reader<'_>, budget: &mut Budget) -> Result<Vec<Arc<TypedNbtCompound>>> {
    let encoded = read_pool(r, MAX_ENTITIES, MAX_BLOB, budget)?;
    budget.items::<Arc<TypedNbtCompound>>(encoded.len())?;
    let mut pool = capacity(encoded.len())?;
    for bytes in encoded {
        // Conservative logical growth admission, before parsing a possibly
        // adversarial tree. This is not a claim about allocator RSS.
        budget.charge(checked_mul(bytes.len(), 64)?)?;
        let (name, nbt) =
            TypedNbtCompound::decode_named(bytes).map_err(|e| E::SubCodec(e.to_string()))?;
        if !name.is_empty() {
            return Err(E::Invalid("v2 NBT root name"));
        }
        // Canonical named bytes are the dedup identity; reject reordered
        // noncanonical compound encodings rather than duplicate them.
        if nbt
            .encode_named("")
            .map_err(|e| E::SubCodec(e.to_string()))?
            .as_slice()
            != bytes
        {
            return Err(E::Invalid("noncanonical v2 NBT payload"));
        }
        pool.push(Arc::new(nbt));
    }
    Ok(pool)
}

fn decode_terrain(
    raw: &[u8],
    bx: u8,
    bz: u8,
    header: &ArwV2Header,
    palettes: &GlobalPalettes,
    kinds: &BlockEntityKindTable,
) -> Result<DecodedBucket> {
    let mut budget = Budget::new();
    budget.charge(raw.len())?;
    let mut r = Reader::new(raw);
    let n = chunk_count(&mut r, header, 8)?;
    let section_count = usize::from(header.section_count);
    let expected_refs = checked_mul(n, section_count)?;
    budget.items::<(i32, i32)>(n)?;
    let mut coordinates = capacity(n)?;
    let mut last = None;
    for _ in 0..n {
        coordinates.push(read_coord(&mut r, header, bx, bz, &mut last)?);
    }

    let section_pool =
        decode_section_pool(&mut r, expected_refs, palettes.blocks.len(), &mut budget)?;
    let refs = read_refs(&mut r, expected_refs, section_pool.len(), &mut budget)?;
    if r.count(expected_refs, 4)? != expected_refs {
        return Err(E::Invalid("v2 biome section count"));
    }
    budget.items::<DecodedChunk>(n)?;
    budget.items::<Arc<CompactSection>>(expected_refs)?;
    budget.items::<[u32; BIOME_SECTION_VOLUME]>(expected_refs)?;
    let mut chunks = capacity(n)?;
    for ((cx, cz), indices) in coordinates.into_iter().zip(refs.chunks(section_count)) {
        let mut block_sections = capacity(section_count)?;
        for &id in indices {
            block_sections.push(Arc::clone(
                section_pool
                    .get(id as usize)
                    .ok_or(E::Invalid("v2 section ref"))?,
            ));
        }
        let mut biome_sections = capacity(section_count)?;
        for _ in 0..section_count {
            let biomes = decode_biomes(r.blob(MAX_BIOME_ENTRY)?).map_err(subcodec)?;
            if biomes
                .iter()
                .any(|&id| id as usize >= palettes.biomes.len())
            {
                return Err(E::Invalid("v2 biome palette index"));
            }
            biome_sections.push(biomes);
        }
        chunks.push(DecodedChunk {
            cx,
            cz,
            block_sections,
            biome_sections,
            block_entities: Vec::new(),
            durability: None,
        });
    }

    let nbt_pool = decode_nbt_pool(&mut r, &mut budget)?;
    budget.charge(nbt_pool.len())?;
    let mut used = vec![false; nbt_pool.len()];
    let mut entity_count = 0usize;
    for chunk in &mut chunks {
        let count = r.count(MAX_ENTITIES, 9)?;
        entity_count = checked_add(entity_count, count)?;
        if entity_count > MAX_ENTITIES {
            return Err(E::Limit("v2 block entities"));
        }
        budget.items::<InternedBlockEntityV2>(count)?;
        let mut records = capacity(count)?;
        let mut previous = None;
        for _ in 0..count {
            let xz = r.u8()?;
            let y = r.i16()?;
            let kind_id = r.u16()?;
            let nbt_index = r.u32()?;
            check_y(header.section_min_y, header.section_count, y)?;
            if previous.is_some_and(|p| p >= (xz, y)) || usize::from(kind_id) >= kinds.kinds.len() {
                return Err(E::Invalid("v2 block entity order/kind"));
            }
            previous = Some((xz, y));
            *used
                .get_mut(nbt_index as usize)
                .ok_or(E::Invalid("v2 NBT pool index"))? = true;
            records.push(InternedBlockEntityV2 {
                xz,
                y,
                kind_id,
                nbt_index,
            });
        }
        chunk.block_entities = records;
    }
    if !r.is_empty() {
        decode_durability(&mut r, &mut chunks, header, &mut budget)?;
    }
    r.finish()?;
    if used.iter().any(|&v| !v) {
        return Err(E::Invalid("unreferenced v2 NBT pool"));
    }
    Ok(DecodedBucket {
        bx,
        bz,
        chunks,
        section_pool,
        nbt_pool,
    })
}

fn decode_durability(
    r: &mut Reader<'_>,
    chunks: &mut [DecodedChunk],
    header: &ArwV2Header,
    budget: &mut Budget,
) -> Result<()> {
    if r.take(DURABILITY_MAGIC.len())? != DURABILITY_MAGIC {
        return Err(E::Invalid("unknown v2 terrain extension"));
    }
    let n = r.count(chunks.len(), 60)?;
    if n == 0 {
        return Err(E::Invalid("empty v2 durability extension"));
    }
    let mut previous = None;
    let mut entity_count = 0usize;
    for _ in 0..n {
        let coord = (r.i32()?, r.i32()?);
        if previous.is_some_and(|p| p >= coord) {
            return Err(E::Invalid("v2 durability chunk order"));
        }
        previous = Some(coord);
        let index = chunks
            .binary_search_by_key(&coord, |c| (c.cx, c.cz))
            .map_err(|_| E::Invalid("v2 durability chunk absent"))?;
        let meta = ChunkDurabilityMeta {
            save_gen: r.u64()?,
            last_input_sha256: r.array()?,
            be_gen_high_water: r.u64()?,
        };
        validate_durability_meta(&meta)?;
        let count = r.count(MAX_DURABLE_BE_PER_CHUNK, 22)?;
        entity_count = checked_add(entity_count, count)?;
        if entity_count > MAX_ENTITIES {
            return Err(E::Limit("v2 durable block entities"));
        }
        budget.items::<ChunkDurability>(1)?;
        budget.items::<DurableBePayload>(count)?;
        let mut block_entities = capacity(count)?;
        let mut last = None;
        for _ in 0..count {
            let xz = r.u8()?;
            let y = r.i16()?;
            if last.is_some_and(|p| p >= (xz, y)) {
                return Err(E::Invalid("v2 durable BE order"));
            }
            last = Some((xz, y));
            let generation = r.u64()?;
            let payload_version = r.u16()?;
            let name = r.blob(256)?;
            let kind =
                std::str::from_utf8(name).map_err(|_| E::Invalid("v2 durable BE kind UTF-8"))?;
            let payload = r.blob(MAX_BLOB)?;
            budget.charge(checked_add(name.len(), payload.len())?)?;
            let mut payload_bytes = capacity(payload.len())?;
            payload_bytes.extend_from_slice(payload);
            let be = DurableBePayload {
                x: xz >> 4,
                y,
                z: xz & 15,
                kind: kind.to_owned(),
                generation,
                payload_version,
                payload_bytes,
            };
            validate_durable_be(&be, &meta, header.section_min_y, header.section_count)?;
            block_entities.push(be);
        }
        chunks[index].durability = Some(Box::new(ChunkDurability {
            meta,
            block_entities,
        }));
    }
    Ok(())
}

fn decode_wire(raw: &[u8], bx: u8, bz: u8, header: &ArwV2Header) -> Result<Vec<ChunkWireCache>> {
    let mut r = Reader::new(raw);
    let n = chunk_count(&mut r, header, 9)?;
    let mut budget = Budget::new();
    budget.charge(raw.len())?;
    budget.items::<ChunkWireCache>(n)?;
    let mut output = capacity(n)?;
    let mut last = None;
    let mut any = false;
    for _ in 0..n {
        let (cx, cz) = read_coord(&mut r, header, bx, bz, &mut last)?;
        let frame = match r.u8()? {
            0 => None,
            1 => {
                any = true;
                let bytes = r.blob(MAX_BLOB)?;
                budget.charge(bytes.len())?;
                let mut frame = capacity(bytes.len())?;
                frame.extend_from_slice(bytes);
                Some(frame)
            }
            _ => return Err(E::Invalid("v2 wire presence")),
        };
        output.push(ChunkWireCache { cx, cz, frame });
    }
    r.finish()?;
    if !any {
        return Err(E::Invalid("empty claimed v2 wire stream"));
    }
    Ok(output)
}
