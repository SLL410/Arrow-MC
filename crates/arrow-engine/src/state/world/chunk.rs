use std::collections::{BTreeMap, BTreeSet};
use std::mem::{size_of, size_of_val};
use std::sync::Arc;

use arrow_game::types::{BlockEntityGen, BlockStateId, ChunkPos, ChunkRev, LocalPos};

use super::WorldError;

pub const SECTION_VOLUME: usize = 4096;
pub const SECTION_COUNT: usize = 24;
const LIGHT_BYTES: usize = SECTION_VOLUME / 2;

/// The representation is sealed so callers cannot construct malformed
/// palettes or packed indices. Equality remains equality of block values.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SectionStorage {
    Uniform(BlockStateId),
    Paletted {
        palette: Vec<BlockStateId>,
        bits_per_entry: u8,
        words: Box<[u64]>,
    },
    Direct(Box<[BlockStateId; SECTION_VOLUME]>),
}

#[derive(Clone, Debug)]
pub struct ChunkSection {
    storage: SectionStorage,
}

impl PartialEq for ChunkSection {
    fn eq(&self, other: &Self) -> bool {
        self.storage == other.storage
            || (0..SECTION_VOLUME).all(|index| self.get(index) == other.get(index))
    }
}
impl Eq for ChunkSection {}

fn packed_word_count(bits: u8) -> usize {
    (SECTION_VOLUME * usize::from(bits)).div_ceil(u64::BITS as usize)
}

fn packed_get(words: &[u64], bits: u8, index: usize) -> usize {
    let bits = usize::from(bits);
    let offset = index * bits;
    let word = offset / 64;
    let shift = offset % 64;
    let mut value = words[word] >> shift;
    if shift + bits > 64 {
        value |= words[word + 1] << (64 - shift);
    }
    (value & ((1_u64 << bits) - 1)) as usize
}

fn packed_set(words: &mut [u64], bits: u8, index: usize, value: usize) {
    let bits = usize::from(bits);
    let offset = index * bits;
    let word = offset / 64;
    let shift = offset % 64;
    let mask = (1_u64 << bits) - 1;
    let value = value as u64;
    debug_assert!(value <= mask);
    words[word] = (words[word] & !(mask << shift)) | (value << shift);
    if shift + bits > 64 {
        let high_mask = (1_u64 << (shift + bits - 64)) - 1;
        words[word + 1] = (words[word + 1] & !high_mask) | (value >> (64 - shift));
    }
}

impl ChunkSection {
    pub fn filled(state: BlockStateId) -> Self {
        Self { storage: SectionStorage::Uniform(state) }
    }

    pub fn from_blocks(blocks: Box<[BlockStateId; SECTION_VOLUME]>) -> Self {
        if blocks.iter().all(|&state| state == blocks[0]) {
            return Self::filled(blocks[0]);
        }
        // Deterministic first-occurrence palette. Stop immediately when the
        // exact input requires more than eight bits; retain its dense box.
        let mut indices = BTreeMap::new();
        let mut palette = Vec::new();
        let mut overflow = false;
        for state in blocks.iter().copied() {
            if let std::collections::btree_map::Entry::Vacant(entry) = indices.entry(state) {
                if palette.len() == 256 {
                    overflow = true;
                    break;
                }
                entry.insert(palette.len());
                palette.push(state);
            }
        }
        if overflow {
            return Self { storage: SectionStorage::Direct(blocks) };
        }
        let bits_per_entry = (usize::BITS - (palette.len() - 1).leading_zeros()) as u8;
        let mut words = vec![0; packed_word_count(bits_per_entry)].into_boxed_slice();
        for (index, state) in blocks.iter().enumerate() {
            packed_set(&mut words, bits_per_entry, index, indices[state]);
        }
        Self { storage: SectionStorage::Paletted { palette, bits_per_entry, words } }
    }

    pub fn get(&self, index: usize) -> BlockStateId {
        assert!(index < SECTION_VOLUME, "section index out of bounds");
        match &self.storage {
            SectionStorage::Uniform(state) => *state,
            SectionStorage::Paletted { palette, bits_per_entry, words } =>
                palette[packed_get(words, *bits_per_entry, index)],
            SectionStorage::Direct(blocks) => blocks[index],
        }
    }

    pub fn is_uniform(&self) -> Option<BlockStateId> {
        match &self.storage {
            SectionStorage::Uniform(state) => Some(*state),
            _ => None,
        }
    }

    pub fn to_dense_u32(&self) -> [u32; SECTION_VOLUME] {
        std::array::from_fn(|index| self.get(index).0)
    }

    /// Actual retained heap buffers, including any reserved palette capacity.
    pub fn heap_bytes(&self) -> usize {
        match &self.storage {
            SectionStorage::Uniform(_) => 0,
            SectionStorage::Paletted { palette, words, .. } =>
                palette.capacity() * std::mem::size_of::<BlockStateId>() + std::mem::size_of_val(words.as_ref()),
            SectionStorage::Direct(blocks) => std::mem::size_of_val(blocks.as_ref()),
        }
    }

    pub fn palette_len(&self) -> usize {
        match &self.storage {
            SectionStorage::Uniform(_) => 1,
            SectionStorage::Paletted { palette, .. } => palette.len(),
            SectionStorage::Direct(_) => SECTION_VOLUME,
        }
    }

    pub(super) fn set(&mut self, index: usize, state: BlockStateId) {
        assert!(index < SECTION_VOLUME, "section index out of bounds");
        match &mut self.storage {
            SectionStorage::Uniform(current) => {
                if *current == state { return; }
                let palette = vec![*current, state];
                let mut words = vec![0; packed_word_count(1)].into_boxed_slice();
                packed_set(&mut words, 1, index, 1);
                self.storage = SectionStorage::Paletted { palette, bits_per_entry: 1, words };
                return;
            }
            SectionStorage::Paletted { palette, bits_per_entry, words } => {
                if let Some(value) = palette.iter().position(|&entry| entry == state) {
                    packed_set(words, *bits_per_entry, index, value);
                    return;
                }
                if palette.len() < (1_usize << *bits_per_entry) {
                    let value = palette.len();
                    palette.push(state);
                    packed_set(words, *bits_per_entry, index, value);
                    return;
                }
            }
            SectionStorage::Direct(blocks) => {
                blocks[index] = state;
                return;
            }
        }
        // At capacity, compact the *actual* resulting values. A dead
        // palette slot must not spuriously promote the bit width or Direct.
        let mut blocks = Box::new(std::array::from_fn(|index| self.get(index)));
        blocks[index] = state;
        *self = Self::from_blocks(blocks);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntityData {
    pub kind: String,
    pub r#gen: BlockEntityGen,
    pub nbt: BTreeMap<String, serde_json::Value>,
}

// Count observable heap payloads recursively, including retained capacity
// of owned buffers. Safe BTreeMap exposes neither node capacities nor its
// allocator layout, so its logical entry payloads are counted, not guessed
// internal node/header bytes.
fn json_heap_payload(value: &serde_json::Value) -> usize {
    use serde_json::Value;
    match value {
        Value::String(value) => value.capacity(),
        Value::Array(values) => values.capacity() * size_of::<Value>()
            + values.iter().map(json_heap_payload).sum::<usize>(),
        Value::Object(entries) => entries.iter().map(|(key, value)| {
            size_of::<String>() + size_of::<Value>() + key.capacity() + json_heap_payload(value)
        }).sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

fn block_entity_heap_payload(data: &BlockEntityData) -> usize {
    data.kind.capacity() + data.nbt.iter().map(|(key, value)| {
        size_of::<String>() + size_of::<serde_json::Value>()
            + key.capacity() + json_heap_payload(value)
    }).sum::<usize>()
}

fn light_heap_payload(sections: &[Vec<u8>], outer_capacity: usize) -> usize {
    outer_capacity * size_of::<Vec<u8>>()
        + sections.iter().map(Vec::capacity).sum::<usize>()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightRevisionStamp(pub [(ChunkPos, ChunkRev); 9]);

#[derive(Debug)]
pub struct LightResult {
    pub sky_light: Vec<Vec<u8>>,
    pub block_light: Vec<Vec<u8>>,
}

impl LightResult {
    pub(super) fn is_valid(&self) -> bool {
        [&self.sky_light, &self.block_light].into_iter().all(|sections| {
            sections.len() == SECTION_COUNT && sections.iter().all(|section| section.len() == LIGHT_BYTES)
        })
    }
}

/// Immutable background image; block entities are copied once alongside the
/// section references so serialization sees a consistent chunk generation.
#[derive(Debug)]
pub struct ChunkSnapshot {
    pub(super) revision: ChunkRev,
    pub(super) sections: Box<[Arc<ChunkSection>]>,
    block_entities: BTreeMap<LocalPos, BlockEntityData>,
    uniform_biome_registry_id: Option<u32>,
}

impl ChunkSnapshot {
    pub fn revision(&self) -> ChunkRev { self.revision }
    pub fn uniform_biome_registry_id(&self) -> Option<u32> { self.uniform_biome_registry_id }
    pub fn section_count(&self) -> usize { self.sections.len() }
    pub fn section(&self, index: usize) -> Option<&ChunkSection> {
        self.sections.get(index).map(Arc::as_ref)
    }
    pub fn block_entities(&self) -> &BTreeMap<LocalPos, BlockEntityData> {
        &self.block_entities
    }
}

#[derive(Debug)]
pub struct Chunk {
    pub(super) sections: Box<[Arc<ChunkSection>]>,
    pub(super) block_entities: BTreeMap<LocalPos, BlockEntityData>,
    pub(super) revision: ChunkRev,
    pub(super) sky_light: Vec<Vec<u8>>,
    pub(super) block_light: Vec<Vec<u8>>,
    pub(super) light_stamp: Option<LightRevisionStamp>,
    // Actual uniform biome from the routed official dimension, if provided.
    // Structural/explicit flat block fixtures do not invent a registry ID.
    pub(super) uniform_biome_registry_id: Option<u32>,
}

impl Chunk {
    pub fn new(
        sections: Box<[Arc<ChunkSection>]>,
        block_entities: BTreeMap<LocalPos, BlockEntityData>,
    ) -> Result<Self, WorldError> {
        if sections.len() != SECTION_COUNT {
            return Err(WorldError::InvalidSectionCount);
        }
        if block_entities.keys().any(|pos| pos.section_block_index().is_none()) {
            return Err(WorldError::InvalidBlockPosition);
        }
        Ok(Self {
            sections,
            block_entities,
            revision: ChunkRev(0),
            sky_light: Vec::new(),
            block_light: Vec::new(),
            light_stamp: None,
            uniform_biome_registry_id: None,
        })
    }

    pub fn filled(state: BlockStateId) -> Self {
        // Keep each section's allocation distinct for existing CoW fixtures.
        Self::filled_sections((0..SECTION_COUNT).map(|_| Arc::new(ChunkSection::filled(state))).collect())
    }

    pub fn filled_shared(section: &Arc<ChunkSection>) -> Self {
        Self::filled_sections((0..SECTION_COUNT).map(|_| Arc::clone(section)).collect())
    }

    fn filled_sections(sections: Box<[Arc<ChunkSection>]>) -> Self {
        Self {
            sections,
            block_entities: BTreeMap::new(),
            revision: ChunkRev(0),
            sky_light: Vec::new(),
            block_light: Vec::new(),
            light_stamp: None,
            uniform_biome_registry_id: None,
        }
    }

    /// Heap payload retained by this chunk, counting a shared section once
    /// per distinct Arc allocation in this chunk. Allocator bookkeeping and
    /// private BTreeMap node/Arc reference-count headers are excluded.
    pub fn heap_bytes(&self) -> usize {
        let mut unique = BTreeSet::new();
        let sections = self.sections.iter()
            .filter(|section| unique.insert(Arc::as_ptr(section)))
            .map(|section| size_of::<ChunkSection>() + section.heap_bytes())
            .sum::<usize>();
        let entities = self.block_entities.values().map(|data| {
            size_of::<LocalPos>() + size_of::<BlockEntityData>() + block_entity_heap_payload(data)
        }).sum::<usize>();
        size_of_val(self.sections.as_ref()) + sections + entities
            + light_heap_payload(&self.sky_light, self.sky_light.capacity())
            + light_heap_payload(&self.block_light, self.block_light.capacity())
    }

    pub fn revision(&self) -> ChunkRev {
        self.revision
    }

    pub fn uniform_biome_registry_id(&self) -> Option<u32> {
        self.uniform_biome_registry_id
    }

    pub fn block_state(&self, pos: LocalPos) -> Option<BlockStateId> {
        let section = pos.section_index()?;
        let index = pos.section_block_index()?;
        self.sections.get(section).map(|s| s.get(index))
    }

    pub fn block_entities(&self) -> &BTreeMap<LocalPos, BlockEntityData> {
        &self.block_entities
    }

    pub fn section(&self, index: usize) -> Option<&ChunkSection> {
        self.sections.get(index).map(Arc::as_ref)
    }

    pub(super) fn snapshot(&self) -> ChunkSnapshot {
        ChunkSnapshot {
            revision: self.revision,
            sections: self.sections.clone(),
            block_entities: self.block_entities.clone(),
            uniform_biome_registry_id: self.uniform_biome_registry_id,
        }
    }
}
