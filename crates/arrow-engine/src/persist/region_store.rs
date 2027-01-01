//! ARWWLD02 persistence adapter. The region WAL writer alone publishes
//! immutable generations; this module only validates and builds candidates.
use crate::official::OfficialData;
use arrow_game::types::{BlockStateId, ChunkPos, ItemRead, LocalPos};
use arrow_world::arw::v2::{ChunkDurability, RegionDurability};
use arrow_world::{
    arw::{
        container::{MAX_ARCHIVE_BYTES, MAX_DECODED_BYTES},
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, ArwV2FileReader, BlockEntityInput, CompactSection,
            DictionaryStreamCompressor, StreamCompressor, encode_archive,
            encode_archive_with_dictionary,
        },
        wal::{
            CompactionPlan, DirectorySync, RegionCoord, RegionWalOverlay, RegionWalWriter,
            WalError, WalOp, WalResult, WalSchemaBinding, WalValidation,
        },
    },
    nbt::TypedNbtValue,
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3, SECTION_VOLUME, section_block_index},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
#[path = "arw_delta.rs"]
mod arw_delta;
pub use arw_delta::ArwRestoredChunk;
use arw_delta::DurableChunkBase;

#[derive(Clone)]
enum Codec {
    Ordinary(Arc<dyn StreamCompressor>),
    Dictionary(Arc<dyn DictionaryStreamCompressor>),
}

pub struct ArwV2RegionStore {
    official: Arc<OfficialData>,
    schema: WalSchemaBinding,
    codec: Codec,
}

/// Startup-only block image in official global state IDs, not archive-local
/// palette ordinals. The current courtyard owner accepts only uniform biome
/// and no block entities; unsupported data is never silently discarded.
pub struct RestoredRegionChunk {
    pub chunk: ChunkPos,
    pub block_sections: Vec<Arc<CompactSection>>,
    pub biome_registry_id: u32,
}

impl RestoredRegionChunk {
    pub fn block_state(&self, pos: LocalPos) -> Option<BlockStateId> {
        let section = self.block_sections.get(pos.section_index()?)?;
        Some(BlockStateId(section_value(
            section,
            pos.section_block_index()?,
        )))
    }
}

struct PaletteIds {
    states: Vec<u32>,
    indices: BTreeMap<u32, u32>,
}

fn corrupt(_: arrow_world::arw::v2::ArwContainerError) -> WalError {
    WalError::Corrupt("ARWWLD02 archive")
}
fn invalid(message: &'static str) -> WalError {
    WalError::Invalid(message)
}
fn charge(budget: &mut usize, bytes: usize) -> WalResult<()> {
    *budget = budget
        .checked_add(bytes)
        .filter(|&n| n <= MAX_DECODED_BYTES)
        .ok_or(WalError::Limit("whole-region decoded budget"))?;
    Ok(())
}
fn block_indices(x: u8, y: i16, z: u8) -> (usize, usize) {
    (
        (i32::from(y).div_euclid(16) + 4) as usize,
        section_block_index(
            usize::from(x),
            i32::from(y).rem_euclid(16) as usize,
            usize::from(z),
        ),
    )
}
fn section_value(section: &CompactSection, index: usize) -> u32 {
    match section {
        CompactSection::Uniform(id) => *id,
        CompactSection::Dense(cells) => cells[index],
    }
}
fn normalize(input: &mut ArwV2ArchiveInput) {
    input
        .chunks
        .sort_unstable_by_key(|chunk| (chunk.cx, chunk.cz));
    for chunk in &mut input.chunks {
        chunk
            .block_entities
            .sort_unstable_by_key(|be| (be.x, be.z, be.y));
        for section in &mut chunk.block_sections {
            if let CompactSection::Dense(cells) = section.as_ref()
                && cells.iter().all(|&id| id == cells[0])
            {
                *section = Arc::new(CompactSection::Uniform(cells[0]));
            }
        }
    }
}
fn open_regular(path: &Path) -> WalResult<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(invalid("ARWWLD02 regular bounded archive required"));
    }
    Ok(File::open(path)?)
}
fn read_bytes(path: &Path) -> WalResult<Vec<u8>> {
    let file = open_regular(path)?;
    let len = file.metadata()?.len();
    if len == 0 || len > MAX_ARCHIVE_BYTES as u64 {
        return Err(invalid("ARWWLD02 archive length"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len as usize)
        .map_err(|_| WalError::Limit("archive allocation"))?;
    file.take(len + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(WalError::Corrupt("archive file changed"));
    }
    Ok(bytes)
}

impl ArwV2RegionStore {
    pub fn new(
        official: Arc<OfficialData>,
        schema: WalSchemaBinding,
        compressor: Arc<dyn StreamCompressor>,
    ) -> WalResult<Self> {
        Self::with_codec(official, schema, Codec::Ordinary(compressor))
    }
    pub fn new_with_dictionary(
        official: Arc<OfficialData>,
        schema: WalSchemaBinding,
        compressor: Arc<dyn DictionaryStreamCompressor>,
    ) -> WalResult<Self> {
        if compressor.dictionary_hash() == [0; 32]
            || compressor.codec_id() != arrow_world::arw::container::CodecId::Zstd
        {
            return Err(invalid("actual nonempty Zstd dictionary provider required"));
        }
        Self::with_codec(official, schema, Codec::Dictionary(compressor))
    }
    fn with_codec(
        official: Arc<OfficialData>,
        schema: WalSchemaBinding,
        codec: Codec,
    ) -> WalResult<Self> {
        // Bind to the exact blocks.json bytes verified by OfficialData::load,
        // not the mutable archive-local palette or dictionary header.
        if schema.data_version != DATA_VERSION_26_3 as u32
            || schema.palette_hash != official.blocks_report_sha256()
        {
            return Err(invalid("ARWWAL02 official schema lineage mismatch"));
        }
        Ok(Self {
            official,
            schema,
            codec,
        })
    }
    pub fn schema_binding(&self) -> WalSchemaBinding {
        self.schema
    }
    pub(crate) fn state_name(&self, id: u32) -> WalResult<String> {
        let state = BlockStateId(id);
        let block = self
            .official
            .block_id(state)
            .ok_or(invalid("unregistered block state"))?;
        let mut name = self
            .official
            .block_name(block)
            .ok_or(invalid("unregistered block"))?
            .to_owned();
        let props = self
            .official
            .block_state_properties(state)
            .ok_or(invalid("unregistered state properties"))?;
        if !props.is_empty() {
            name.push('[');
            for (index, (key, value)) in props.iter().enumerate() {
                if index != 0 {
                    name.push(',');
                }
                name.push_str(key);
                name.push('=');
                name.push_str(value);
            }
            name.push(']');
        }
        Ok(name)
    }
    fn palette(&self, input: &ArwV2ArchiveInput) -> WalResult<PaletteIds> {
        let mut states = Vec::new();
        let mut indices = BTreeMap::new();
        for name in &input.palettes.blocks {
            let state = self
                .official
                .block_state_by_name(name)
                .ok_or(invalid("unknown archive state"))?
                .0;
            // Defaults and aliases cannot silently substitute for a full
            // canonical state name when converting a persisted integer ID.
            if self.state_name(state)? != *name {
                return Err(invalid("noncanonical archive state name"));
            }
            let local =
                u32::try_from(states.len()).map_err(|_| WalError::Limit("archive palette"))?;
            if indices.insert(state, local).is_some() {
                return Err(invalid("duplicate archive state"));
            }
            states.push(state);
        }
        if states.first() != Some(&BlockStateId::AIR.0)
            || input
                .palettes
                .biomes
                .iter()
                .any(|name| !name.contains(':') || self.official.biome_by_name(name).is_none())
        {
            return Err(invalid("archive palette registry"));
        }
        Ok(PaletteIds { states, indices })
    }
    fn validate_be(
        &self,
        chunk: &ArwV2ChunkInput,
        be: &BlockEntityInput,
        palette: &PaletteIds,
    ) -> WalResult<()> {
        let (section, index) = block_indices(be.x, be.y, be.z);
        let local = section_value(
            chunk
                .block_sections
                .get(section)
                .ok_or(invalid("BE section missing"))?,
            index,
        );
        let state = BlockStateId(
            *palette
                .states
                .get(local as usize)
                .ok_or(invalid("BE palette index"))?,
        );
        let kind = self
            .official
            .block_entity_type_id(&be.kind)
            .ok_or(invalid("unknown BE type"))?;
        if self.official.block_entity_type_name(kind) != Some(be.kind.as_str())
            || self.official.block_entity_type_for_state(state) != Some(kind)
        {
            return Err(invalid("block entity/state mismatch"));
        }
        if be
            .nbt
            .get("id")
            .is_some_and(|value| !matches!(value, TypedNbtValue::String(id) if id == &be.kind))
        {
            return Err(invalid("block entity NBT id mismatch"));
        }
        let x = chunk
            .cx
            .checked_mul(16)
            .and_then(|v| v.checked_add(i32::from(be.x)))
            .ok_or(invalid("BE x overflow"))?;
        let z = chunk
            .cz
            .checked_mul(16)
            .and_then(|v| v.checked_add(i32::from(be.z)))
            .ok_or(invalid("BE z overflow"))?;
        for (key, coordinate) in [("x", x), ("y", i32::from(be.y)), ("z", z)] {
            if be
                .nbt
                .get(key)
                .is_some_and(|value| value != &TypedNbtValue::Int(coordinate))
            {
                return Err(invalid("block entity NBT coordinate mismatch"));
            }
        }
        Ok(())
    }
    fn decode<R: Read + Seek>(
        &self,
        region: RegionCoord,
        source: R,
    ) -> WalResult<ArwV2ArchiveInput> {
        let (input, durable) = self.decode_image(region, source)?;
        if !durable.is_empty() {
            return Err(invalid("durable archive requires explicit ARW-only mode"));
        }
        Ok(input)
    }
    #[expect(
        clippy::too_many_lines,
        reason = "existing exhaustive operation path, split at the next owner change"
    )]
    fn decode_image<R: Read + Seek>(
        &self,
        region: RegionCoord,
        source: R,
    ) -> WalResult<(ArwV2ArchiveInput, RegionDurability)> {
        let mut reader = match &self.codec {
            Codec::Ordinary(codec) => ArwV2FileReader::open(source, codec.as_ref()),
            Codec::Dictionary(codec) => {
                ArwV2FileReader::open_with_dictionary(source, codec.as_ref())
            }
        }
        .map_err(corrupt)?;
        let header = reader.header().clone();
        if header.region != region
            || header.data_version != self.schema.data_version
            || header.section_min_y != -4
            || header.section_count != 24
        {
            return Err(invalid("ARWWLD02 region/schema/height mismatch"));
        }
        let mut input = ArwV2ArchiveInput {
            region,
            grid: header.grid,
            data_version: header.data_version,
            section_min_y: header.section_min_y,
            section_count: header.section_count,
            palettes: reader.palettes().clone(),
            chunks: Vec::new(),
        };
        let palette = self.palette(&input)?;
        for kind in &reader.block_entity_kinds().kinds {
            if self
                .official
                .block_entity_type_id(kind)
                .and_then(|id| self.official.block_entity_type_name(id))
                != Some(kind.as_str())
            {
                return Err(invalid("unknown/noncanonical archive BE kind"));
            }
        }
        let mut budget = header.metadata_len as usize;
        let mut durability = RegionDurability::new();
        for bz in 0..header.grid.side() {
            for bx in 0..header.grid.side() {
                let Some(bucket) = reader.read_bucket(bx, bz).map_err(corrupt)? else {
                    continue;
                };
                let wire = reader.read_bucket_wire_cache(bx, bz).map_err(corrupt)?;
                if wire.as_ref().is_some_and(|wire| {
                    wire.iter()
                        .map(|c| (c.cx, c.cz))
                        .ne(bucket.chunks.iter().map(|c| (c.cx, c.cz)))
                }) {
                    return Err(WalError::Corrupt("wire/terrain chunk mismatch"));
                }
                let mut frames = wire.unwrap_or_default().into_iter();
                // Charge a worst-case dense image per section (also covers
                // later COW expansion) and conservative cloned typed NBT per
                // record, not just the independently bounded bucket pools.
                let nbt_cost = bucket
                    .nbt_pool
                    .iter()
                    .map(|nbt| {
                        nbt.encode_named("")
                            .map_err(|_| invalid("invalid typed NBT"))
                            .and_then(|bytes| {
                                bytes
                                    .len()
                                    .checked_mul(64)
                                    .ok_or(WalError::Limit("NBT clone budget"))
                            })
                    })
                    .collect::<WalResult<Vec<_>>>()?;
                for chunk in bucket.chunks {
                    charge(
                        &mut budget,
                        chunk.block_sections.len() * std::mem::size_of::<[u32; SECTION_VOLUME]>()
                            + chunk.biome_sections.len()
                                * std::mem::size_of::<[u32; BIOME_SECTION_VOLUME]>(),
                    )?;
                    if chunk
                        .cx
                        .checked_mul(16)
                        .and_then(|x| x.checked_add(15))
                        .is_none()
                        || chunk
                            .cz
                            .checked_mul(16)
                            .and_then(|z| z.checked_add(15))
                            .is_none()
                    {
                        return Err(invalid("engine chunk coordinate overflow"));
                    }
                    if let Some(meta) = chunk.durability_meta() {
                        let records = chunk.durable_block_entities();
                        for be in records {
                            let expanded = be
                                .payload_bytes
                                .len()
                                .checked_mul(64)
                                .ok_or(WalError::Limit("durable BE expansion budget"))?;
                            charge(
                                &mut budget,
                                be.kind
                                    .len()
                                    .saturating_add(expanded)
                                    .saturating_add(std::mem::size_of_val(be)),
                            )?;
                        }
                        durability.insert(
                            (chunk.cx, chunk.cz),
                            ChunkDurability {
                                meta: *meta,
                                block_entities: records.to_vec(),
                            },
                        );
                    }
                    let mut value = ArwV2ChunkInput {
                        cx: chunk.cx,
                        cz: chunk.cz,
                        block_sections: chunk.block_sections,
                        biome_sections: chunk.biome_sections,
                        wire_cache: frames.next().and_then(|f| f.frame),
                        block_entities: Vec::new(),
                    };
                    if let Some(frame) = &value.wire_cache {
                        charge(&mut budget, frame.len())?;
                    }
                    for record in chunk.block_entities {
                        let kind = reader
                            .block_entity_kinds()
                            .kinds
                            .get(usize::from(record.kind_id))
                            .ok_or(invalid("BE kind index"))?;
                        let nbt = record.nbt_index as usize;
                        let cost = *nbt_cost.get(nbt).ok_or(invalid("BE NBT index"))?;
                        charge(
                            &mut budget,
                            cost.saturating_add(kind.len())
                                .saturating_add(std::mem::size_of::<BlockEntityInput>()),
                        )?;
                        let be = BlockEntityInput {
                            x: record.x(),
                            y: record.y,
                            z: record.z(),
                            kind: kind.clone(),
                            nbt: bucket.nbt_pool[nbt].as_ref().clone(),
                        };
                        self.validate_be(&value, &be, &palette)?;
                        value.block_entities.push(be);
                    }
                    input.chunks.push(value);
                }
            }
        }
        if input.chunks.len() != header.chunk_count as usize {
            return Err(WalError::Corrupt("region chunk count"));
        }
        normalize(&mut input);
        Ok((input, durability))
    }
    fn edit_allowed(&self, prior: u32, state: u32, has_be: bool) -> WalResult<bool> {
        if prior == state {
            return Ok(false);
        }
        if self
            .official
            .block_requires_block_entity(BlockStateId(prior))
            || self
                .official
                .block_requires_block_entity(BlockStateId(state))
            || has_be
        {
            return Err(invalid("block edit requires BE lifecycle"));
        }
        Ok(true)
    }
    fn edit(
        &self,
        input: &mut ArwV2ArchiveInput,
        palette: &mut PaletteIds,
        coord: (i32, i32),
        cell: (u8, i16, u8),
        state: u32,
    ) -> WalResult<bool> {
        let chunk_index = input
            .chunks
            .binary_search_by_key(&coord, |c| (c.cx, c.cz))
            .map_err(|_| invalid("edit absent chunk"))?;
        let (section, index) = block_indices(cell.0, cell.1, cell.2);
        let chunk = &mut input.chunks[chunk_index];
        let target = chunk
            .block_sections
            .get_mut(section)
            .ok_or(invalid("edit absent section"))?;
        let prior = section_value(target, index);
        let prior_state = *palette
            .states
            .get(prior as usize)
            .ok_or(invalid("edit palette index"))?;
        if !self.edit_allowed(
            prior_state,
            state,
            chunk
                .block_entities
                .iter()
                .any(|be| (be.x, be.y, be.z) == cell),
        )? {
            return Ok(false);
        }
        let local = match palette.indices.entry(state) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let local = u32::try_from(palette.states.len())
                    .map_err(|_| WalError::Limit("archive palette"))?;
                input.palettes.blocks.push(self.state_name(state)?);
                palette.states.push(state);
                entry.insert(local);
                local
            }
        };
        if let CompactSection::Uniform(id) = target.as_ref() {
            let mut cells = Box::new([*id; SECTION_VOLUME]);
            cells[index] = local;
            *target = Arc::new(CompactSection::Dense(cells));
        } else if let CompactSection::Dense(cells) = Arc::make_mut(target) {
            cells[index] = local;
        }
        Ok(true)
    }
    fn apply(
        &self,
        input: &mut ArwV2ArchiveInput,
        palette: &mut PaletteIds,
        op: &WalOp,
    ) -> WalResult<bool> {
        op.validate(input.region)?;
        match op {
            WalOp::SetBlockId {
                cx,
                cz,
                lx,
                y,
                lz,
                state_id,
            } => {
                self.validate_block_state_id(self.schema, *state_id)?;
                self.edit(input, palette, (*cx, *cz), (*lx, *y, *lz), *state_id)
            }
            WalOp::SetBlockIdBatch {
                cx,
                cz,
                palette: ids,
                edits,
            } => {
                for &id in ids {
                    self.validate_block_state_id(self.schema, id)?;
                }
                let mut changed = false;
                let mut seen = BTreeSet::new();
                for &(x, y, z, index) in edits {
                    if !seen.insert((x, y, z)) {
                        return Err(invalid("duplicate WAL batch cell"));
                    }
                    changed |= self.edit(
                        input,
                        palette,
                        (*cx, *cz),
                        (x, y, z),
                        ids[usize::from(index)],
                    )?;
                }
                Ok(changed)
            }
            _ => Err(invalid("unsupported ARWWLD02 WAL mutation")),
        }
    }
    fn replay(
        &self,
        region: RegionCoord,
        bytes: &[u8],
        overlay: &RegionWalOverlay,
    ) -> WalResult<ArwV2ArchiveInput> {
        let mut input = self.decode(region, Cursor::new(bytes))?;
        let mut palette = self.palette(&input)?;
        let mut seq = overlay.compacted_through_seq;
        let mut invalid_wire = BTreeSet::new();
        for record in &overlay.ordered_records {
            if seq.checked_add(1) != Some(record.seq) {
                return Err(WalError::Corrupt("WAL ordered replay"));
            }
            if self.apply(&mut input, &mut palette, &record.op)? {
                let coord = match &record.op {
                    WalOp::SetBlockId { cx, cz, .. } | WalOp::SetBlockIdBatch { cx, cz, .. } => {
                        (*cx, *cz)
                    }
                    _ => return Err(invalid("unsupported wire invalidation op")),
                };
                arw_delta::mark_wire_neighbors(&mut invalid_wire, coord);
            }
            seq = record.seq;
        }
        if seq != overlay.last_seq {
            return Err(WalError::Corrupt("WAL replay head"));
        }
        for chunk in &mut input.chunks {
            if invalid_wire.contains(&(chunk.cx, chunk.cz)) {
                chunk.wire_cache = None;
            }
        }
        normalize(&mut input);
        Ok(input)
    }
    fn project_region(&self, input: ArwV2ArchiveInput) -> WalResult<Vec<RestoredRegionChunk>> {
        let palette = self.palette(&input)?;
        type MappedSection = (Arc<CompactSection>, Arc<CompactSection>);
        let mut mapped: BTreeMap<*const CompactSection, MappedSection> = BTreeMap::new();
        let mut result = Vec::with_capacity(input.chunks.len());
        for chunk in input.chunks {
            if !chunk.block_entities.is_empty() {
                return Err(invalid("live ARW restore requires block entity owner"));
            }
            let biome = *chunk
                .biome_sections
                .first()
                .and_then(|section| section.first())
                .ok_or(invalid("missing persisted biome"))?;
            if chunk.biome_sections.iter().flatten().any(|&id| id != biome) {
                return Err(invalid("live ARW restore requires uniform biome"));
            }
            let biome_name = input
                .palettes
                .biomes
                .get(biome as usize)
                .ok_or(invalid("biome palette index"))?;
            let biome_registry_id = self
                .official
                .biome_id(biome_name)
                .ok_or(invalid("unknown official biome"))?;
            let mut block_sections = Vec::with_capacity(chunk.block_sections.len());
            for section in chunk.block_sections {
                // Pointer equality is only an in-memory lookup key. The
                // immutable decoded allocation remains held by the map.
                let id = Arc::as_ptr(&section);
                let resolved = match mapped.entry(id) {
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        Arc::clone(&entry.get().1)
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let resolve = |local: u32| -> WalResult<u32> {
                            let state = *palette
                                .states
                                .get(local as usize)
                                .ok_or(invalid("restore palette index"))?;
                            if self
                                .official
                                .block_requires_block_entity(BlockStateId(state))
                            {
                                return Err(invalid(
                                    "live ARW restore requires block entity owner",
                                ));
                            }
                            Ok(state)
                        };
                        let compact = match section.as_ref() {
                            CompactSection::Uniform(local) => {
                                CompactSection::Uniform(resolve(*local)?)
                            }
                            CompactSection::Dense(cells) => {
                                let mut values = Box::new([0; SECTION_VOLUME]);
                                for (out, &local) in values.iter_mut().zip(cells.iter()) {
                                    *out = resolve(local)?;
                                }
                                CompactSection::Dense(values)
                            }
                        };
                        let resolved = Arc::new(compact);
                        entry.insert((section, Arc::clone(&resolved)));
                        resolved
                    }
                };
                block_sections.push(resolved);
            }
            result.push(RestoredRegionChunk {
                chunk: ChunkPos::new(chunk.cx, chunk.cz),
                block_sections,
                biome_registry_id,
            });
        }
        Ok(result)
    }

    /// Read the exact active immutable archive plus ordered WAL replay while
    /// the sole persistence worker still owns the recovered writer lease.
    pub fn read_region_sections(
        &self,
        region: RegionCoord,
        writer: &RegionWalWriter,
    ) -> WalResult<Vec<RestoredRegionChunk>> {
        if writer.is_poisoned() || writer.schema_binding() != Some(self.schema) {
            return Err(invalid("unhealthy or mismatched region writer"));
        }
        let input = self.replay(
            region,
            &read_bytes(writer.active_base_path())?,
            writer.overlay(),
        )?;
        self.project_region(input)
    }

    pub(super) fn baseline_sections(
        &self,
        mut input: ArwV2ArchiveInput,
    ) -> WalResult<Vec<RestoredRegionChunk>> {
        normalize(&mut input);
        drop(self.encode_verified(&input)?);
        self.project_region(input)
    }

    fn expected(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<ArwV2ArchiveInput> {
        if plan.snapshot_through_seq != plan.overlay.last_seq {
            return Err(invalid("compaction cut"));
        }
        let bytes = read_bytes(base)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != plan.base_sha256 {
            return Err(WalError::Corrupt("compaction pinned base SHA"));
        }
        self.replay(region, &bytes, &plan.overlay)
    }
    fn encode_verified(&self, input: &ArwV2ArchiveInput) -> WalResult<Vec<u8>> {
        let bytes = match &self.codec {
            Codec::Ordinary(codec) => encode_archive(input, codec.as_ref()),
            Codec::Dictionary(codec) => encode_archive_with_dictionary(input, codec.as_ref()),
        }
        .map_err(corrupt)?;
        if self.decode(input.region, Cursor::new(&bytes))? != *input {
            return Err(WalError::Corrupt("archive postimage mismatch"));
        }
        Ok(bytes)
    }
    pub fn build_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<Vec<u8>> {
        self.encode_verified(&self.expected(region, base, plan)?)
    }

    /// Materialize a new initial archive or caller-owned staging file. Never
    /// replace an existing path; RegionWalWriter owns the manifest commit.
    pub fn write_region_snapshot(
        &self,
        path: &Path,
        mut input: ArwV2ArchiveInput,
        durability: &dyn DirectorySync,
    ) -> WalResult<()> {
        normalize(&mut input);
        let bytes = self.encode_verified(&input)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        durability.sync_dir(parent)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if self.decode(input.region, open_regular(path)?)? != input {
            return Err(WalError::Corrupt("staged archive postimage"));
        }
        durability.sync_dir(parent)
    }
}

impl WalValidation for ArwV2RegionStore {
    fn validate_block_state_id(&self, schema: WalSchemaBinding, state_id: u32) -> WalResult<()> {
        if schema != self.schema {
            return Err(invalid("ARWWAL02 schema mismatch"));
        }
        self.official
            .block_id(BlockStateId(state_id))
            .ok_or(invalid("unregistered block state"))
            .map(|_| ())
    }
    fn validate_base_bytes(&self, region: RegionCoord, bytes: &[u8]) -> WalResult<()> {
        self.decode(region, Cursor::new(bytes)).map(|_| ())
    }
    fn validate_base_file(&self, region: RegionCoord, path: &Path) -> WalResult<()> {
        self.decode(region, open_regular(path)?).map(|_| ())
    }
    fn validate_op(
        &self,
        region: RegionCoord,
        base: &Path,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> WalResult<()> {
        let mut input = self.replay(region, &read_bytes(base)?, overlay)?;
        let mut palette = self.palette(&input)?;
        self.apply(&mut input, &mut palette, op).map(|_| ())
    }
    fn validate_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
        new_bytes: &[u8],
    ) -> WalResult<()> {
        let expected = self.expected(region, base, plan)?;
        if self.decode(region, Cursor::new(new_bytes))? != expected {
            return Err(WalError::Corrupt("compaction semantic mismatch"));
        }
        Ok(())
    }
}

// Keep only the validated immutable generation image needed for block
// transition checks. All current edits belong to RegionWalWriter's overlay;
// this adapter never stages or applies a speculative WAL record.
type CellPos = (u8, i16, u8);
struct ValidatedChunk {
    sections: Vec<Arc<CompactSection>>,
    be_positions: BTreeSet<CellPos>,
}
struct ValidatedBase {
    path: PathBuf,
    region: RegionCoord,
    palette: PaletteIds,
    chunks: BTreeMap<(i32, i32), ValidatedChunk>,
    durable: BTreeMap<(i32, i32), DurableChunkBase>,
}
impl ValidatedBase {
    fn validate_cells(
        &self,
        store: &ArwV2RegionStore,
        overlay: &RegionWalOverlay,
        coord: (i32, i32),
        cells: impl Iterator<Item = (CellPos, u32)>,
    ) -> WalResult<()> {
        let chunk = self
            .chunks
            .get(&coord)
            .ok_or(invalid("edit absent chunk"))?;
        let pending = overlay.block_id_edits.get(&coord);
        let mut seen = BTreeSet::new();
        let mut checked_states = BTreeSet::new();
        for (cell, state) in cells {
            if !seen.insert(cell) {
                return Err(invalid("duplicate WAL batch cell"));
            }
            let (section, index) = block_indices(cell.0, cell.1, cell.2);
            let section = chunk
                .sections
                .get(section)
                .ok_or(invalid("edit absent section"))?;
            let local = section_value(section, index);
            let base = *self
                .palette
                .states
                .get(local as usize)
                .ok_or(invalid("edit palette index"))?;
            let prior = pending
                .and_then(|edits| edits.get(&cell))
                .copied()
                .unwrap_or(base);
            if store.edit_allowed(prior, state, chunk.be_positions.contains(&cell))?
                && !self.palette.indices.contains_key(&state)
                && checked_states.insert(state)
            {
                // A new archive palette member must have the same real
                // canonical registry identity checked by ordinary replay.
                drop(store.state_name(state)?);
            }
        }
        Ok(())
    }
    fn validate(
        &self,
        store: &ArwV2RegionStore,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> WalResult<()> {
        op.validate(self.region)?;
        match op {
            WalOp::SetBlockId {
                cx,
                cz,
                lx,
                y,
                lz,
                state_id,
            } => {
                store.validate_block_state_id(store.schema, *state_id)?;
                self.validate_cells(
                    store,
                    overlay,
                    (*cx, *cz),
                    std::iter::once(((*lx, *y, *lz), *state_id)),
                )
            }
            WalOp::SetBlockIdBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                for &id in palette {
                    store.validate_block_state_id(store.schema, id)?;
                }
                self.validate_cells(
                    store,
                    overlay,
                    (*cx, *cz),
                    edits
                        .iter()
                        .map(|&(x, y, z, index)| ((x, y, z), palette[usize::from(index)])),
                )
            }
            _ => Err(invalid("unsupported ARWWLD02 WAL mutation")),
        }
    }
}

pub(super) struct WriterValidator {
    store: ArwV2RegionStore,
    durable: bool,
    // WalValidation is Send + Sync and takes &self. This lock only
    // publishes/reads an immutable base, never a mutable WAL overlay.
    // R2 boundary: scoped to one leased IO worker's immutable generation.
    #[allow(clippy::disallowed_types)]
    base: std::sync::Mutex<Option<ValidatedBase>>,
}
impl WalValidation for WriterValidator {
    fn validate_block_state_id(&self, schema: WalSchemaBinding, state_id: u32) -> WalResult<()> {
        self.store.validate_block_state_id(schema, state_id)
    }
    fn validate_base_bytes(&self, region: RegionCoord, bytes: &[u8]) -> WalResult<()> {
        if self.durable {
            self.store
                .decode_durable(region, Cursor::new(bytes))
                .map(|_| ())
        } else {
            self.store.validate_base_bytes(region, bytes)
        }
    }
    fn validate_base_file(&self, region: RegionCoord, path: &Path) -> WalResult<()> {
        // Writer verifies manifest lineage/digest and passes its canonical
        // immutable generation path here on open, creation or cutover.
        let (input, durable) = if self.durable {
            let archive = self.store.decode_durable(region, open_regular(path)?)?;
            let durable = arw_delta::base_metadata(archive.durability)?;
            (archive.terrain, durable)
        } else {
            (
                self.store.decode(region, open_regular(path)?)?,
                BTreeMap::new(),
            )
        };
        let palette = self.store.palette(&input)?;
        let chunks = input
            .chunks
            .into_iter()
            .map(|chunk| {
                (
                    (chunk.cx, chunk.cz),
                    ValidatedChunk {
                        sections: chunk.block_sections,
                        be_positions: chunk
                            .block_entities
                            .into_iter()
                            .map(|be| (be.x, be.y, be.z))
                            .collect(),
                    },
                )
            })
            .collect();
        *self.base.lock().map_err(|_| WalError::Poisoned)? = Some(ValidatedBase {
            path: path.to_owned(),
            region,
            palette,
            chunks,
            durable,
        });
        Ok(())
    }
    fn validate_op(
        &self,
        region: RegionCoord,
        base: &Path,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> WalResult<()> {
        let generation = self.base.lock().map_err(|_| WalError::Poisoned)?;
        let image = generation
            .as_ref()
            .filter(|image| image.region == region && image.path.as_path() == base)
            .ok_or(WalError::Corrupt("validated ARW generation mismatch"))?;
        // Only this writer can supply the ordered overlay: recovery advances
        // it after each verified ACK, append only after both fsyncs. No
        // fallback reread or state update on ordinary preflight/append.
        if self.durable {
            image.validate_durable(&self.store, overlay, op)
        } else {
            image.validate(&self.store, overlay, op)
        }
    }
    fn validate_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
        new_bytes: &[u8],
    ) -> WalResult<()> {
        // Independent full semantic compaction validation is unchanged.
        // Candidate base hydration occurs via validate_base_file; a failed
        // cutover poisons the owning journal, and reopen constructs anew.
        if self.durable {
            self.store
                .validate_durable_compaction(region, base, plan, new_bytes)
        } else {
            self.store
                .validate_compaction(region, base, plan, new_bytes)
        }
    }
}

impl super::RegionArchiveCodec for ArwV2RegionStore {
    fn writer_validator(&self) -> Option<Arc<dyn WalValidation>> {
        Some(Arc::new(WriterValidator {
            store: Self {
                official: Arc::clone(&self.official),
                schema: self.schema,
                codec: self.codec.clone(),
            },
            durable: false,
            base: Default::default(),
        }))
    }
    fn build_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<Vec<u8>> {
        ArwV2RegionStore::build_compaction(self, region, base, plan)
    }
}
