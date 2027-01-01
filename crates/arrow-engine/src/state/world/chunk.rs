use std::collections::{BTreeMap, BTreeSet};
use std::mem::{size_of, size_of_val};
use std::sync::Arc;

use arrow_game::item::{ComponentPatchEntry, ItemStack, SlotBox, SlotBoxError, TextComponent};
use arrow_game::types::{BlockEntityGen, BlockStateId, ChunkPos, ChunkRev, EnchantId, LocalPos};
use arrow_world::nbt::{TypedNbtCompound, TypedNbtList, TypedNbtValue};

use super::{LightSection, WorldError};

pub const SECTION_VOLUME: usize = 4096;
pub const SECTION_COUNT: usize = 24;
pub(super) const LIGHT_BYTES: usize = SECTION_VOLUME / 2;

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

// MC 1.16+ word padding: an entry never spans two u64 words.
fn packed_word_count(bits: u8) -> usize {
    SECTION_VOLUME.div_ceil(64 / usize::from(bits))
}

fn packed_get(words: &[u64], bits: u8, index: usize) -> usize {
    let bits = usize::from(bits);
    let per_word = 64 / bits;
    let shift = (index % per_word) * bits;
    ((words[index / per_word] >> shift) & ((1_u64 << bits) - 1)) as usize
}

fn packed_set(words: &mut [u64], bits: u8, index: usize, value: usize) {
    let bits = usize::from(bits);
    let per_word = 64 / bits;
    let shift = (index % per_word) * bits;
    let mask = (1_u64 << bits) - 1;
    let value = value as u64;
    debug_assert!(value <= mask);
    let word = &mut words[index / per_word];
    *word = (*word & !(mask << shift)) | (value << shift);
}

impl ChunkSection {
    pub fn filled(state: BlockStateId) -> Self {
        Self {
            storage: SectionStorage::Uniform(state),
        }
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
            return Self {
                storage: SectionStorage::Direct(blocks),
            };
        }
        let bits_per_entry = (usize::BITS - (palette.len() - 1).leading_zeros()) as u8;
        let mut words = vec![0; packed_word_count(bits_per_entry)].into_boxed_slice();
        for (index, state) in blocks.iter().enumerate() {
            packed_set(&mut words, bits_per_entry, index, indices[state]);
        }
        Self {
            storage: SectionStorage::Paletted {
                palette,
                bits_per_entry,
                words,
            },
        }
    }

    pub fn get(&self, index: usize) -> BlockStateId {
        assert!(index < SECTION_VOLUME, "section index out of bounds");
        match &self.storage {
            SectionStorage::Uniform(state) => *state,
            SectionStorage::Paletted {
                palette,
                bits_per_entry,
                words,
            } => palette[packed_get(words, *bits_per_entry, index)],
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
            SectionStorage::Paletted { palette, words, .. } => {
                palette.capacity() * std::mem::size_of::<BlockStateId>()
                    + std::mem::size_of_val(words.as_ref())
            }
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
                if *current == state {
                    return;
                }
                let palette = vec![*current, state];
                let mut words = vec![0; packed_word_count(1)].into_boxed_slice();
                packed_set(&mut words, 1, index, 1);
                self.storage = SectionStorage::Paletted {
                    palette,
                    bits_per_entry: 1,
                    words,
                };
            }
            SectionStorage::Paletted {
                palette,
                bits_per_entry,
                words,
            } => {
                if let Some(value) = palette.iter().position(|&entry| entry == state) {
                    packed_set(words, *bits_per_entry, index, value);
                    return;
                }
                let value = palette.len();
                let bits = *bits_per_entry;
                if value < (1_usize << bits) {
                    palette.push(state);
                    packed_set(words, bits, index, value);
                    return;
                }
                // Full bit width: count actual live indices after excluding
                // the replaced cell. A dead entry (including a last use at
                // index) can be safely reused without allocation or widening.
                let mut live = [false; 256];
                for cell in 0..SECTION_VOLUME {
                    if cell != index {
                        live[packed_get(words, bits, cell)] = true;
                    }
                }
                if let Some(dead) = live[..value].iter().position(|&used| !used) {
                    palette[dead] = state;
                    packed_set(words, bits, index, dead);
                    return;
                }
                if bits < 8 {
                    let new_bits = bits + 1;
                    let mut repacked = vec![0; packed_word_count(new_bits)].into_boxed_slice();
                    for cell in 0..SECTION_VOLUME {
                        let entry = if cell == index {
                            value
                        } else {
                            packed_get(words, bits, cell)
                        };
                        packed_set(&mut repacked, new_bits, cell, entry);
                    }
                    palette.push(state);
                    *bits_per_entry = new_bits;
                    *words = repacked;
                    return;
                }
                // All 256 existing states still occur outside this cell.
                // The new distinct state requires a genuine Direct allocation.
                self.storage = SectionStorage::Direct(Box::new(std::array::from_fn(|cell| {
                    if cell == index {
                        state
                    } else {
                        palette[packed_get(words, bits, cell)]
                    }
                })));
            }
            SectionStorage::Direct(blocks) => blocks[index] = state,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntityData {
    pub kind: String,
    pub r#gen: BlockEntityGen,
    pub nbt: TypedNbtCompound,
    container: Option<SlotBox>,
    container_rev: u64,
}

impl BlockEntityData {
    pub fn new(kind: String, r#gen: BlockEntityGen, nbt: TypedNbtCompound) -> Self {
        Self {
            kind,
            r#gen,
            nbt,
            container: None,
            container_rev: 0,
        }
    }

    pub fn with_container(
        kind: String,
        r#gen: BlockEntityGen,
        nbt: TypedNbtCompound,
        container: SlotBox,
    ) -> Self {
        Self {
            kind,
            r#gen,
            nbt,
            container: Some(container),
            container_rev: 0,
        }
    }

    /// Preserve the actual persisted generation and both container revisions.
    /// The persistence owner validates official kind, block and item identities.
    pub fn from_restored(
        kind: String,
        generation: BlockEntityGen,
        nbt: TypedNbtCompound,
        container: Option<SlotBox>,
        container_rev: u64,
    ) -> Result<Self, WorldError> {
        let data = Self {
            kind,
            r#gen: generation,
            nbt,
            container,
            container_rev,
        };
        data.validate_restored()?;
        Ok(data)
    }

    fn validate_restored(&self) -> Result<(), WorldError> {
        if self.kind.is_empty()
            || self.r#gen.0 == 0
            || (self.container.is_none() && self.container_rev != 0)
        {
            return Err(WorldError::InvalidPersistenceSchema);
        }
        Ok(())
    }

    pub fn container(&self) -> Option<&SlotBox> {
        self.container.as_ref()
    }
    pub fn container_rev(&self) -> u64 {
        self.container_rev
    }

    /// Check both revision fences before any change or live-record clone.
    /// The slot owner still validates and applies the actual mutation.
    pub(super) fn container_slot_would_change(
        &self,
        slot: usize,
        item: Option<&ItemStack>,
    ) -> Result<bool, WorldError> {
        let container = self.container.as_ref().ok_or(WorldError::NotAContainer)?;
        let current = container.get(slot).map_err(container_slot_error)?;
        if item.is_some_and(|stack| stack.count == 0) {
            return Err(WorldError::InvalidContainerSlot);
        }
        if current == item {
            return Ok(false);
        }
        if self.container_rev == u64::MAX || container.revision() == u64::MAX {
            return Err(WorldError::RevisionExhausted);
        }
        Ok(true)
    }

    pub(super) fn set_container_slot(
        &mut self,
        slot: usize,
        item: Option<ItemStack>,
    ) -> Result<bool, WorldError> {
        if !self.container_slot_would_change(slot, item.as_ref())? {
            return Ok(false);
        }
        let revision = self
            .container_rev
            .checked_add(1)
            .ok_or(WorldError::RevisionExhausted)?;
        let container = self.container.as_mut().ok_or(WorldError::NotAContainer)?;
        let changed = container
            .set_slot(slot, item)
            .map_err(container_slot_error)?;
        if changed {
            self.container_rev = revision;
        }
        Ok(changed)
    }
}

fn container_slot_error(error: SlotBoxError) -> WorldError {
    match error {
        SlotBoxError::RevisionExhausted => WorldError::RevisionExhausted,
        _ => WorldError::InvalidContainerSlot,
    }
}

// Observable retained heap payloads (R416): count owned buffer capacity and
// logical BTreeMap entry payloads, not private allocation/node headers.
fn vector_heap_payload<T>(capacity: usize) -> usize {
    capacity * size_of::<T>()
}
fn nested_vector_heap_payload<T>(
    values: &[T],
    capacity: usize,
    child: impl FnMut(&T) -> usize,
) -> usize {
    vector_heap_payload::<T>(capacity) + values.iter().map(child).sum::<usize>()
}

fn typed_nbt_compound_heap_payload(compound: &TypedNbtCompound) -> usize {
    compound
        .entries()
        .iter()
        .map(|(key, value)| {
            size_of::<String>()
                + size_of::<TypedNbtValue>()
                + key.capacity()
                + typed_nbt_heap_payload(value)
        })
        .sum()
}

fn typed_nbt_heap_payload(value: &TypedNbtValue) -> usize {
    use TypedNbtValue as N;
    match value {
        N::Byte(_) | N::Short(_) | N::Int(_) | N::Long(_) | N::FloatBits(_) | N::DoubleBits(_) => 0,
        N::String(v) => v.capacity(),
        N::ByteArray(v) => vector_heap_payload::<i8>(v.capacity()),
        N::IntArray(v) => vector_heap_payload::<i32>(v.capacity()),
        N::LongArray(v) => vector_heap_payload::<i64>(v.capacity()),
        N::Compound(v) => typed_nbt_compound_heap_payload(v),
        N::List(v) => typed_nbt_list_heap_payload(v),
    }
}

fn typed_nbt_list_heap_payload(list: &TypedNbtList) -> usize {
    use TypedNbtList as L;
    match list {
        L::Empty => 0,
        L::Byte(v) => vector_heap_payload::<i8>(v.capacity()),
        L::Short(v) => vector_heap_payload::<i16>(v.capacity()),
        L::Int(v) => vector_heap_payload::<i32>(v.capacity()),
        L::Long(v) => vector_heap_payload::<i64>(v.capacity()),
        L::FloatBits(v) => vector_heap_payload::<u32>(v.capacity()),
        L::DoubleBits(v) => vector_heap_payload::<u64>(v.capacity()),
        L::ByteArray(v) => {
            nested_vector_heap_payload(v, v.capacity(), |a| vector_heap_payload::<i8>(a.capacity()))
        }
        L::IntArray(v) => nested_vector_heap_payload(v, v.capacity(), |a| {
            vector_heap_payload::<i32>(a.capacity())
        }),
        L::LongArray(v) => nested_vector_heap_payload(v, v.capacity(), |a| {
            vector_heap_payload::<i64>(a.capacity())
        }),
        L::String(v) => nested_vector_heap_payload(v, v.capacity(), String::capacity),
        L::List(v) => nested_vector_heap_payload(v, v.capacity(), typed_nbt_list_heap_payload),
        L::Compound(v) => {
            nested_vector_heap_payload(v, v.capacity(), typed_nbt_compound_heap_payload)
        }
    }
}

// Native ItemComponents still owns legitimate raw JSON; this is accounting
// only, never a conversion of the typed block-entity NBT or item contents.
fn item_json_heap_payload(value: &serde_json::Value) -> usize {
    use serde_json::Value;
    match value {
        Value::String(value) => value.capacity(),
        Value::Array(values) => {
            nested_vector_heap_payload(values, values.capacity(), item_json_heap_payload)
        }
        Value::Object(entries) => entries
            .iter()
            .map(|(key, value)| {
                size_of::<String>()
                    + size_of::<Value>()
                    + key.capacity()
                    + item_json_heap_payload(value)
            })
            .sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

fn item_components_heap_payload(item: &ItemStack) -> usize {
    use ComponentPatchEntry::Add;
    let components = &item.components;
    let name = match &components.custom_name {
        Add(TextComponent::Plain(value)) => value.capacity(),
        Add(TextComponent::Json(value)) => item_json_heap_payload(value),
        _ => 0,
    };
    let enchantments = match &components.enchantments {
        Add(levels) => levels.0.len() * (size_of::<EnchantId>() + size_of::<u16>()),
        _ => 0,
    };
    let unknown = components
        .unknown_raw
        .iter()
        .map(|(key, value)| {
            size_of::<String>()
                + size_of::<serde_json::Value>()
                + key.capacity()
                + item_json_heap_payload(value)
        })
        .sum::<usize>();
    name + enchantments + unknown
}

fn slot_box_heap_payload(container: &SlotBox) -> usize {
    // SlotBox's private boxed slice retains one element per capacity.
    container.capacity() * size_of::<Option<ItemStack>>()
        + container
            .iter()
            .map(|(_, item)| item_components_heap_payload(item))
            .sum::<usize>()
}

fn block_entity_heap_payload(data: &BlockEntityData) -> usize {
    data.kind.capacity()
        + typed_nbt_compound_heap_payload(&data.nbt)
        + data.container().map_or(0, slot_box_heap_payload)
}

fn light_heap_payload(sections: &[LightSection], outer_capacity: usize) -> usize {
    outer_capacity * size_of::<LightSection>()
        + sections.iter().map(LightSection::heap_bytes).sum::<usize>()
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
        [&self.sky_light, &self.block_light]
            .into_iter()
            .all(|sections| {
                sections.len() == SECTION_COUNT
                    && sections.iter().all(|section| section.len() == LIGHT_BYTES)
            })
    }
}

/// Immutable background image; block entities are copied once alongside the
/// section references so serialization sees a consistent chunk generation.
#[derive(Debug)]
pub struct ChunkSnapshot {
    pub(super) revision: ChunkRev,
    light_wire_revision: ChunkRev,
    pub(super) sections: Box<[Arc<ChunkSection>]>,
    block_entities: BTreeMap<LocalPos, BlockEntityData>,
    uniform_biome_registry_id: Option<u32>,
}

impl ChunkSnapshot {
    pub fn revision(&self) -> ChunkRev {
        self.revision
    }
    /// Runtime lighting/wire stamp; the full persistence revision is unchanged.
    pub fn light_wire_revision(&self) -> ChunkRev {
        self.light_wire_revision
    }
    pub fn uniform_biome_registry_id(&self) -> Option<u32> {
        self.uniform_biome_registry_id
    }
    pub fn section_count(&self) -> usize {
        self.sections.len()
    }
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
    pub(super) light_wire_revision: ChunkRev,
    pub(super) sky_light: Vec<LightSection>,
    pub(super) block_light: Vec<LightSection>,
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
        if block_entities
            .keys()
            .any(|pos| pos.section_block_index().is_none())
        {
            return Err(WorldError::InvalidBlockPosition);
        }
        Ok(Self {
            sections,
            block_entities,
            revision: ChunkRev(0),
            light_wire_revision: ChunkRev(0),
            sky_light: Vec::new(),
            block_light: Vec::new(),
            light_stamp: None,
            uniform_biome_registry_id: None,
        })
    }

    /// Construct an exact full-chunk restore image without manufacturing
    /// biome IDs or light data. Revision zero means absence in light stamps.
    pub fn with_biome(
        sections: Box<[Arc<ChunkSection>]>,
        biome: u32,
        block_entities: BTreeMap<LocalPos, BlockEntityData>,
        rev: ChunkRev,
    ) -> Result<Self, WorldError> {
        let mut chunk = Self::new(sections, block_entities)?;
        chunk.uniform_biome_registry_id = Some(biome);
        chunk.revision = rev;
        chunk.light_wire_revision = rev;
        chunk.validate_restored()?;
        Ok(chunk)
    }

    pub(super) fn validate_restored(&self) -> Result<(), WorldError> {
        if self.sections.len() != SECTION_COUNT {
            return Err(WorldError::InvalidSectionCount);
        }
        if self
            .block_entities
            .keys()
            .any(|pos| pos.section_block_index().is_none())
        {
            return Err(WorldError::InvalidBlockPosition);
        }
        if self.revision.0 == 0 {
            return Err(WorldError::InvalidPersistenceSchema);
        }
        let biome = self
            .uniform_biome_registry_id
            .ok_or(WorldError::InvalidBiomeRegistryId)?;
        i32::try_from(biome).map_err(|_| WorldError::InvalidBiomeRegistryId)?;
        self.block_entities
            .values()
            .try_for_each(BlockEntityData::validate_restored)
    }

    pub fn filled(state: BlockStateId) -> Self {
        // Keep each section's allocation distinct for existing CoW fixtures.
        Self::filled_sections(
            (0..SECTION_COUNT)
                .map(|_| Arc::new(ChunkSection::filled(state)))
                .collect(),
        )
    }

    pub fn filled_shared(section: &Arc<ChunkSection>) -> Self {
        Self::filled_sections((0..SECTION_COUNT).map(|_| Arc::clone(section)).collect())
    }

    fn filled_sections(sections: Box<[Arc<ChunkSection>]>) -> Self {
        Self {
            sections,
            block_entities: BTreeMap::new(),
            revision: ChunkRev(0),
            light_wire_revision: ChunkRev(0),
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
        let sections = self
            .sections
            .iter()
            .filter(|section| unique.insert(Arc::as_ptr(section)))
            .map(|section| size_of::<ChunkSection>() + section.heap_bytes())
            .sum::<usize>();
        let entities = self
            .block_entities
            .values()
            .map(|data| {
                size_of::<LocalPos>()
                    + size_of::<BlockEntityData>()
                    + block_entity_heap_payload(data)
            })
            .sum::<usize>();
        size_of_val(self.sections.as_ref())
            + sections
            + entities
            + light_heap_payload(&self.sky_light, self.sky_light.capacity())
            + light_heap_payload(&self.block_light, self.block_light.capacity())
    }

    pub fn revision(&self) -> ChunkRev {
        self.revision
    }

    /// Runtime light/wire stamp revision, not a persistence CAS token.
    pub fn light_wire_revision(&self) -> ChunkRev {
        self.light_wire_revision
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
            light_wire_revision: self.light_wire_revision,
            sections: self.sections.clone(),
            block_entities: self.block_entities.clone(),
            uniform_biome_registry_id: self.uniform_biome_registry_id,
        }
    }
}
