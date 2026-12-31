use std::collections::BTreeMap;
use std::sync::Arc;

use arrow_game::types::{BlockEntityGen, BlockStateId, ChunkPos, ChunkRev, LocalPos};

use super::WorldError;

pub const SECTION_VOLUME: usize = 4096;
pub const SECTION_COUNT: usize = 24;
const LIGHT_BYTES: usize = SECTION_VOLUME / 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkSection {
    blocks: Box<[BlockStateId; SECTION_VOLUME]>,
}

impl ChunkSection {
    pub fn filled(state: BlockStateId) -> Self {
        Self { blocks: Box::new([state; SECTION_VOLUME]) }
    }

    pub fn from_blocks(blocks: Box<[BlockStateId; SECTION_VOLUME]>) -> Self {
        Self { blocks }
    }

    pub fn blocks(&self) -> &[BlockStateId; SECTION_VOLUME] {
        &self.blocks
    }

    pub(super) fn set(&mut self, index: usize, state: BlockStateId) {
        self.blocks[index] = state;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntityData {
    pub kind: String,
    pub r#gen: BlockEntityGen,
    pub nbt: BTreeMap<String, serde_json::Value>,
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
        // Each section has its own allocation, so obsolete snapshot telemetry
        // cannot mistake another current section for an old retained version.
        Self {
            sections: (0..SECTION_COUNT).map(|_| Arc::new(ChunkSection::filled(state))).collect(),
            block_entities: BTreeMap::new(),
            revision: ChunkRev(0),
            sky_light: Vec::new(),
            block_light: Vec::new(),
            light_stamp: None,
            uniform_biome_registry_id: None,
        }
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
        self.sections.get(section).map(|s| s.blocks()[index])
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
