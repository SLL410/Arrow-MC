#![forbid(unsafe_code)]
//! Canonical bucket writer. Only real compressor output is stored.

use super::{
    ArwContainerError as E, ArwV2ArchiveInput, ArwV2ChunkInput, ArwV2Header, ArwV2Result as Result,
    BlockEntityKindTable, BucketDirectory, BucketDirectoryEntry, ChunkDurability, ChunkWireCache,
    CompactSection, DecodedChunk, DictionaryStreamCompressor, DurableBePayload,
    InternedBlockEntityV2, RegionDurability, StreamCompressor, V2CodecId,
    format::{
        ARW_V2_VERSION, BUCKET_ENTRY_LEN, Budget, DURABILITY_MAGIC, Extent, HEADER_LEN,
        MAX_BIOME_ENTRY, MAX_BLOB, MAX_CODEC_ENTRY, MAX_DURABLE_BE_PER_CHUNK, MAX_ENTITIES,
        MAX_KINDS, TERRAIN_PRESENT, WIRE_PRESENT, Writer, as_u32, capacity, check_y, checked_add,
        checked_mul, encode_metadata, validate_durability_meta, validate_durable_be,
        validate_profile, write_refs,
    },
};
use crate::arw::{
    container::{CodecId, MAX_ARCHIVE_BYTES, MAX_STREAM_BYTES, MAX_TOTAL_RAW_BYTES},
    crc::crc32,
    section_codec::{SectionMode, encode_biomes_best, encode_section_best, write_var_u32},
};
use crate::{
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, SECTION_VOLUME},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Encode one 32x32 region with the caller's actual None/Zlib/Zstd provider.
pub fn encode_archive(
    input: &ArwV2ArchiveInput,
    compressor: &dyn StreamCompressor,
) -> Result<Vec<u8>> {
    encode_archive_with_durability(input, compressor, &RegionDurability::new())
}

/// Dictionary-aware path: the provider must actually use the bound dictionary.
/// Ordinary v1 compressors cannot masquerade as codec 3.
pub fn encode_archive_with_dictionary(
    input: &ArwV2ArchiveInput,
    compressor: &dyn DictionaryStreamCompressor,
) -> Result<Vec<u8>> {
    encode_archive_with_dictionary_and_durability(input, compressor, &RegionDurability::new())
}

/// Additive encoder: old input literals and the old encoder's exact bytes
/// remain unchanged. Extension entries may refer only to actual chunks.
pub fn encode_archive_with_durability(
    input: &ArwV2ArchiveInput,
    compressor: &dyn StreamCompressor,
    durability: &RegionDurability,
) -> Result<Vec<u8>> {
    encode_inner(
        input,
        compressor,
        V2CodecId::ordinary(compressor.codec_id()),
        [0; 32],
        durability,
    )
}

pub fn encode_archive_with_dictionary_and_durability(
    input: &ArwV2ArchiveInput,
    compressor: &dyn DictionaryStreamCompressor,
    durability: &RegionDurability,
) -> Result<Vec<u8>> {
    let hash = compressor.dictionary_hash();
    if compressor.codec_id() != CodecId::Zstd || hash == [0; 32] {
        return Err(E::Codec);
    }
    encode_inner(input, compressor, V2CodecId::ZstdDict, hash, durability)
}

fn encode_inner(
    input: &ArwV2ArchiveInput,
    compressor: &dyn StreamCompressor,
    codec: V2CodecId,
    dictionary_hash: [u8; 32],
    durability: &RegionDurability,
) -> Result<Vec<u8>> {
    validate_profile(
        input.region,
        input.data_version,
        input.section_min_y,
        input.section_count,
        input.chunks.len(),
    )?;
    let mut buckets = vec![Vec::new(); input.grid.bucket_count()];
    let mut coordinates = BTreeSet::new();
    let mut kind_names = BTreeSet::new();
    let mut entity_count = 0usize;
    for chunk in &input.chunks {
        let (bx, bz) = input
            .grid
            .bucket_for(input.region, chunk.cx, chunk.cz)
            .ok_or(E::Invalid("chunk outside v2 region"))?;
        let bucket = input
            .grid
            .bucket_index(bx, bz)
            .ok_or(E::Invalid("v2 bucket index"))?;
        if !coordinates.insert((chunk.cx, chunk.cz)) {
            return Err(E::Invalid("duplicate v2 chunk"));
        }
        if chunk.block_sections.len() != usize::from(input.section_count)
            || chunk.biome_sections.len() != usize::from(input.section_count)
        {
            return Err(E::Invalid("v2 section count"));
        }
        entity_count = checked_add(entity_count, chunk.block_entities.len())?;
        if entity_count > MAX_ENTITIES {
            return Err(E::Limit("v2 block entities"));
        }
        for be in &chunk.block_entities {
            if be.x >= 16 || be.z >= 16 {
                return Err(E::Invalid("v2 local block entity position"));
            }
            check_y(input.section_min_y, input.section_count, be.y)?;
            kind_names.insert(be.kind.as_str());
            if kind_names.len() > MAX_KINDS {
                return Err(E::Limit("v2 block entity kinds"));
            }
        }
        buckets[bucket].push(chunk);
    }
    let mut durable_count = 0usize;
    for (coord, data) in durability {
        if !coordinates.contains(coord) {
            return Err(E::Invalid("v2 durability chunk absent"));
        }
        if data.block_entities.len() > MAX_DURABLE_BE_PER_CHUNK {
            return Err(E::Limit("v2 durable BE chunk count"));
        }
        durable_count = checked_add(durable_count, data.block_entities.len())?;
        if durable_count > MAX_ENTITIES {
            return Err(E::Limit("v2 durable block entities"));
        }
    }
    let kinds = BlockEntityKindTable {
        kinds: kind_names.into_iter().map(str::to_owned).collect(),
    };
    let metadata = encode_metadata(&input.palettes, &kinds, input.chunks.len())?;
    let metadata_len = as_u32(metadata.len())?;
    let metadata_crc32 = crc32(&metadata);
    let kind_ids: BTreeMap<&str, u16> = kinds
        .kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            u16::try_from(i)
                .map(|id| (kind.as_str(), id))
                .map_err(|_| E::Limit("v2 kind id"))
        })
        .collect::<Result<_>>()?;

    let directory_len = checked_mul(input.grid.bucket_count(), BUCKET_ENTRY_LEN)?;
    let prefix = checked_add(checked_add(HEADER_LEN, metadata.len())?, directory_len)?;
    if prefix > MAX_ARCHIVE_BYTES {
        return Err(E::Limit("v2 prefix"));
    }
    let mut archive = capacity(prefix)?;
    archive.resize(HEADER_LEN, 0);
    archive.extend_from_slice(&metadata);
    archive.resize(prefix, 0);
    let mut total_raw = metadata.len();
    drop(metadata);
    let mut directory = BucketDirectory {
        entries: vec![BucketDirectoryEntry::default(); buckets.len()],
    };
    for (entry, mut chunks) in directory.entries.iter_mut().zip(buckets) {
        if chunks.is_empty() {
            continue;
        }
        chunks.sort_unstable_by_key(|c| (c.cx, c.cz));
        if chunks.len() > input.grid.chunks_per_bucket() {
            return Err(E::Limit("v2 bucket chunks"));
        }
        let terrain = encode_terrain(&chunks, input, &kind_ids, durability)?;
        let t = append_stream(&mut archive, &mut total_raw, &terrain, compressor)?;
        drop(terrain);
        entry.terrain_offset = t.offset;
        entry.terrain_compressed_len = t.compressed_len;
        entry.terrain_raw_len = t.raw_len;
        entry.terrain_raw_crc32 = t.raw_crc32;
        entry.flags = TERRAIN_PRESENT;
        if let Some(wire) = encode_wire(&chunks)? {
            let w = append_stream(&mut archive, &mut total_raw, &wire, compressor)?;
            entry.wire_offset = w.offset;
            entry.wire_compressed_len = w.compressed_len;
            entry.wire_raw_len = w.raw_len;
            entry.wire_raw_crc32 = w.raw_crc32;
            entry.flags |= WIRE_PRESENT;
        }
    }
    let directory_bytes = directory.encode()?;
    let header = ArwV2Header {
        version: ARW_V2_VERSION,
        grid: input.grid,
        codec_id: codec,
        data_version: input.data_version,
        region: input.region,
        section_min_y: input.section_min_y,
        section_count: input.section_count,
        chunk_count: as_u32(input.chunks.len())?,
        metadata_len,
        metadata_crc32,
        bucket_count: input.grid.bucket_count() as u16,
        directory_crc32: crc32(&directory_bytes),
        file_len: archive.len() as u64,
        dictionary_hash,
        header_crc32: 0,
    };
    directory.validate(&header)?;
    let header_bytes = header.encode()?;
    archive[..HEADER_LEN].copy_from_slice(&header_bytes);
    archive[HEADER_LEN + metadata_len as usize..prefix].copy_from_slice(&directory_bytes);
    Ok(archive)
}

fn append_stream(
    archive: &mut Vec<u8>,
    total_raw: &mut usize,
    raw: &[u8],
    compressor: &dyn StreamCompressor,
) -> Result<Extent> {
    *total_raw = checked_add(*total_raw, raw.len())?;
    if raw.is_empty() || raw.len() > MAX_STREAM_BYTES || *total_raw > MAX_TOTAL_RAW_BYTES {
        return Err(E::Limit("v2 raw stream"));
    }
    let compressed = compressor.compress(raw)?;
    if compressed.is_empty()
        || compressed.len() > MAX_STREAM_BYTES
        || checked_add(archive.len(), compressed.len())? > MAX_ARCHIVE_BYTES
    {
        return Err(E::Limit("v2 compressed stream"));
    }
    if compressor.codec_id() == CodecId::None && compressed.as_slice() != raw {
        return Err(E::Codec);
    }
    let result = Extent {
        offset: archive.len() as u64,
        compressed_len: as_u32(compressed.len())?,
        raw_len: as_u32(raw.len())?,
        raw_crc32: crc32(raw),
    };
    archive
        .try_reserve(compressed.len())
        .map_err(|_| E::Limit("v2 archive allocation"))?;
    archive.extend_from_slice(&compressed);
    Ok(result)
}

/// Hash is only an in-memory lookup key. A collision is resolved by checking
/// exact encoded bytes, so it never aliases different sections or NBT values.
#[derive(Default)]
struct Pool {
    entries: Vec<Vec<u8>>,
    by_hash: BTreeMap<[u8; 32], Vec<u32>>,
    encoded_bytes: usize,
}
impl Pool {
    fn intern(&mut self, bytes: Vec<u8>, max_entry: usize, max_count: usize) -> Result<u32> {
        if bytes.is_empty() || bytes.len() > max_entry {
            return Err(E::Limit("v2 pool entry"));
        }
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        if let Some(candidates) = self.by_hash.get(&hash) {
            for &id in candidates {
                if self.entries.get(id as usize).is_some_and(|b| b == &bytes) {
                    return Ok(id);
                }
            }
        }
        if self.entries.len() >= max_count {
            return Err(E::Limit("v2 pool count"));
        }
        self.encoded_bytes = checked_add(self.encoded_bytes, checked_add(4, bytes.len())?)?;
        if checked_add(4, self.encoded_bytes)? > MAX_STREAM_BYTES {
            return Err(E::Limit("v2 pool bytes"));
        }
        let id = as_u32(self.entries.len())?;
        self.entries
            .try_reserve(1)
            .map_err(|_| E::Limit("v2 pool allocation"))?;
        self.entries.push(bytes);
        self.by_hash.entry(hash).or_default().push(id);
        Ok(id)
    }
    fn write(&self, w: &mut Writer, max_entry: usize) -> Result<()> {
        w.count(self.entries.len())?;
        for bytes in &self.entries {
            w.blob(bytes, max_entry)?;
        }
        Ok(())
    }
}

fn encode_blocks(section: &CompactSection, palette_len: usize) -> Result<Vec<u8>> {
    match section {
        CompactSection::Uniform(id) => {
            if *id as usize >= palette_len {
                return Err(E::Invalid("v2 block palette index"));
            }
            // Exact sibling codec tag 0 and canonical LEB128, without
            // materializing a dense 4096-cell uniform array on write.
            let mut bytes = vec![SectionMode::Uniform as u8];
            write_var_u32(&mut bytes, *id);
            Ok(bytes)
        }
        CompactSection::Dense(blocks) => {
            if blocks.iter().any(|&id| id as usize >= palette_len) {
                return Err(E::Invalid("v2 block palette index"));
            }
            Ok(encode_section_best(blocks))
        }
    }
}

fn encode_terrain(
    chunks: &[&ArwV2ChunkInput],
    input: &ArwV2ArchiveInput,
    kind_ids: &BTreeMap<&str, u16>,
    durability: &RegionDurability,
) -> Result<Vec<u8>> {
    let expected_refs = checked_mul(chunks.len(), usize::from(input.section_count))?;
    // Admit the same conservative decoded allocation budget as the reader.
    let mut budget = Budget::new();
    budget.items::<(i32, i32)>(chunks.len())?;
    budget.items::<DecodedChunk>(chunks.len())?;
    budget.items::<Arc<CompactSection>>(expected_refs)?;
    budget.items::<[u32; BIOME_SECTION_VOLUME]>(expected_refs)?;
    budget.items::<u32>(expected_refs)?;
    let mut w = Writer::default();
    w.count(chunks.len())?;
    for chunk in chunks {
        w.i32(chunk.cx)?;
        w.i32(chunk.cz)?;
    }

    let mut sections = Pool::default();
    let mut refs = capacity(expected_refs)?;
    // Sharing an input allocation avoids redundant codec work. Address is
    // never serialized or used for ordering: chunk/section traversal is canonical.
    let mut already_encoded = BTreeMap::new();
    for chunk in chunks {
        for section in &chunk.block_sections {
            let pointer = Arc::as_ptr(section);
            let id = if let Some(id) = already_encoded.get(&pointer) {
                *id
            } else {
                let bytes = encode_blocks(section, input.palettes.blocks.len())?;
                let id = sections.intern(bytes, MAX_CODEC_ENTRY, expected_refs)?;
                already_encoded.insert(pointer, id);
                id
            };
            refs.push(id);
        }
    }
    budget.items::<&[u8]>(checked_mul(sections.entries.len(), 2)?)?;
    budget.items::<Arc<CompactSection>>(sections.entries.len())?;
    budget.items::<CompactSection>(sections.entries.len())?;
    budget.charge(sections.entries.len())?;
    for bytes in &sections.entries {
        if bytes.first() != Some(&(SectionMode::Uniform as u8)) {
            budget.items::<[u32; SECTION_VOLUME]>(1)?;
        }
    }
    sections.write(&mut w, MAX_CODEC_ENTRY)?;
    write_refs(&mut w, &refs, sections.entries.len())?;
    drop(sections);
    drop(refs);

    w.count(expected_refs)?;
    for chunk in chunks {
        for biomes in &chunk.biome_sections {
            if biomes
                .iter()
                .any(|&id| id as usize >= input.palettes.biomes.len())
            {
                return Err(E::Invalid("v2 biome palette index"));
            }
            w.blob(&encode_biomes_best(biomes), MAX_BIOME_ENTRY)?;
        }
    }

    let mut nbt = Pool::default();
    let mut entities = capacity(chunks.len())?;
    for chunk in chunks {
        let mut records: Vec<_> = chunk.block_entities.iter().collect();
        records.sort_unstable_by_key(|e| (e.x, e.z, e.y));
        let mut last = None;
        budget.items::<InternedBlockEntityV2>(records.len())?;
        let mut packed = capacity(records.len())?;
        for be in records {
            let xz = (be.x << 4) | be.z;
            if last == Some((xz, be.y)) {
                return Err(E::Invalid("duplicate v2 block entity"));
            }
            last = Some((xz, be.y));
            let kind_id = *kind_ids
                .get(be.kind.as_str())
                .ok_or(E::Invalid("v2 block entity kind"))?;
            let payload = be
                .nbt
                .encode_named("")
                .map_err(|e| E::SubCodec(e.to_string()))?;
            let nbt_index = nbt.intern(payload, MAX_BLOB, MAX_ENTITIES)?;
            packed.push(InternedBlockEntityV2 {
                xz,
                y: be.y,
                kind_id,
                nbt_index,
            });
        }
        entities.push(packed);
    }
    budget.items::<&[u8]>(checked_mul(nbt.entries.len(), 2)?)?;
    budget.items::<Arc<TypedNbtCompound>>(nbt.entries.len())?;
    budget.charge(nbt.entries.len())?;
    for bytes in &nbt.entries {
        budget.charge(checked_mul(bytes.len(), 64)?)?;
    }
    nbt.write(&mut w, MAX_BLOB)?;
    drop(nbt);
    for records in entities {
        w.count(records.len())?;
        for be in records {
            w.u8(be.xz)?;
            w.i16(be.y)?;
            w.u16(be.kind_id)?;
            w.u32(be.nbt_index)?;
        }
    }
    encode_durability(&mut w, &mut budget, chunks, input, durability)?;
    budget.charge(w.0.len())?;
    Ok(w.0)
}

fn encode_durability(
    w: &mut Writer,
    budget: &mut Budget,
    chunks: &[&ArwV2ChunkInput],
    input: &ArwV2ArchiveInput,
    durability: &RegionDurability,
) -> Result<()> {
    if durability.is_empty() {
        return Ok(());
    }
    let entries: Vec<_> = chunks
        .iter()
        .filter_map(|chunk| {
            durability
                .get(&(chunk.cx, chunk.cz))
                .map(|data| (*chunk, data))
        })
        .collect();
    if entries.is_empty() {
        return Ok(());
    }
    w.put(DURABILITY_MAGIC)?;
    w.count(entries.len())?;
    let mut entity_count = 0usize;
    for (chunk, data) in entries {
        validate_durability_meta(&data.meta)?;
        entity_count = checked_add(entity_count, data.block_entities.len())?;
        if entity_count > MAX_ENTITIES {
            return Err(E::Limit("v2 durable block entities"));
        }
        budget.items::<ChunkDurability>(1)?;
        budget.items::<DurableBePayload>(data.block_entities.len())?;
        w.i32(chunk.cx)?;
        w.i32(chunk.cz)?;
        w.u64(data.meta.save_gen)?;
        w.put(&data.meta.last_input_sha256)?;
        w.u64(data.meta.be_gen_high_water)?;
        w.count(data.block_entities.len())?;
        let mut records: Vec<_> = data.block_entities.iter().collect();
        records.sort_unstable_by_key(|be| (be.x, be.z, be.y));
        let mut last = None;
        for be in records {
            validate_durable_be(be, &data.meta, input.section_min_y, input.section_count)?;
            let xz = (be.x << 4) | be.z;
            if last == Some((xz, be.y)) {
                return Err(E::Invalid("duplicate v2 durable BE"));
            }
            last = Some((xz, be.y));
            budget.charge(checked_add(be.kind.len(), be.payload_bytes.len())?)?;
            w.u8(xz)?;
            w.i16(be.y)?;
            w.u64(be.generation)?;
            w.u16(be.payload_version)?;
            w.blob(be.kind.as_bytes(), 256)?;
            w.blob(&be.payload_bytes, MAX_BLOB)?;
        }
    }
    Ok(())
}

/// Cache coordinates are independent of terrain so optional wire frames can
/// be read without loading any section data. An absent stream means no cache.
fn encode_wire(chunks: &[&ArwV2ChunkInput]) -> Result<Option<Vec<u8>>> {
    if chunks.iter().all(|c| c.wire_cache.is_none()) {
        return Ok(None);
    }
    let mut w = Writer::default();
    let mut budget = Budget::new();
    budget.items::<ChunkWireCache>(chunks.len())?;
    w.count(chunks.len())?;
    for chunk in chunks {
        w.i32(chunk.cx)?;
        w.i32(chunk.cz)?;
        match &chunk.wire_cache {
            Some(frame) => {
                budget.charge(frame.len())?;
                w.u8(1)?;
                w.blob(frame, MAX_BLOB)?;
            }
            None => w.u8(0)?,
        }
    }
    budget.charge(w.0.len())?;
    Ok(Some(w.0))
}
