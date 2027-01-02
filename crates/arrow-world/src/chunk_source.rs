//! Where a chunk comes from when it is not on disk.
//!
//! The engine asks a [`ChunkSource`] for a [`ChunkImage`] and installs it on the
//! tick thread. Terrain generators implement only this trait; loading, saving
//! and unloading never depend on which source made a chunk.

use std::collections::BTreeMap;
use std::sync::Arc;

use thiserror::Error;

use crate::arw::v2::CompactSection;
use crate::block_props::resolve_block_state_id;
use crate::map::build_demo_courtyard_with_biome;
use crate::types::{
    BIOME_SECTION_VOLUME, MIN_Y, SECTION_COUNT, SECTION_VOLUME, section_block_index,
};

/// One complete chunk, before anyone has played in it.
///
/// Values are official registry IDs. Chunks may share section allocations, so
/// the receiver can keep one copy of a section that repeats.
#[derive(Debug, Clone)]
pub struct ChunkImage {
    /// `SECTION_COUNT` sections from the bottom up.
    pub sections: Box<[Arc<CompactSection>]>,
    pub biomes: ChunkBiomes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkBiomes {
    Uniform(u32),
    /// 4x4x4 cells per section, in `section_biome_index` order.
    PerSection(Box<[[u32; BIOME_SECTION_VOLUME]; SECTION_COUNT]>),
}

/// The chunk could not be made. The caller keeps it closed and may retry; it
/// must never stand in air or other terrain for it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("chunk source: {0}")]
pub struct ChunkSourceError(pub String);

/// Makes any chunk of one world.
///
/// The result depends only on the source and the position: not on the calling
/// thread, on the order of calls, or on which other chunks exist. Every
/// position is valid; a world with an edge returns real empty chunks there.
pub trait ChunkSource: Send + Sync {
    fn chunk(&self, x: i32, z: i32) -> Result<ChunkImage, ChunkSourceError>;
}

/// The walled start courtyard, surrounded by its plain floor in every direction.
pub struct CourtyardSource {
    courtyard: BTreeMap<(i32, i32), ChunkImage>,
    floor: ChunkImage,
}

impl CourtyardSource {
    pub fn new(biome: u32) -> Result<Self, ChunkSourceError> {
        let wire_biome = i32::try_from(biome)
            .map_err(|_| ChunkSourceError(format!("biome ID {biome} out of range")))?;
        let map = build_demo_courtyard_with_biome("minecraft:plains", wire_biome, None);
        let mut courtyard = BTreeMap::new();
        for (&(x, z), data) in map.collision.chunks() {
            if !map.chunk_block_entities(x, z).is_empty() {
                return Err(ChunkSourceError(format!(
                    "courtyard chunk ({x}, {z}) has block entities"
                )));
            }
            let sections = data
                .sections
                .iter()
                .map(|section| compact(|index| section.get(index)))
                .collect();
            let biomes = ChunkBiomes::Uniform(biome);
            courtyard.insert((x, z), ChunkImage { sections, biomes });
        }
        Ok(Self {
            courtyard,
            floor: ChunkImage {
                sections: floor_sections()?,
                biomes: ChunkBiomes::Uniform(biome),
            },
        })
    }
}

impl ChunkSource for CourtyardSource {
    fn chunk(&self, x: i32, z: i32) -> Result<ChunkImage, ChunkSourceError> {
        Ok(self.courtyard.get(&(x, z)).unwrap_or(&self.floor).clone())
    }
}

/// Continues the courtyard's foundation and checkerboard. Chunks are an even
/// number of blocks wide, so the same sections fit at every position.
fn floor_sections() -> Result<Box<[Arc<CompactSection>]>, ChunkSourceError> {
    let state = |name| {
        resolve_block_state_id(name, &[])
            .ok_or_else(|| ChunkSourceError(format!("unknown block {name}")))
    };
    let deepslate = state("minecraft:deepslate_bricks")?;
    let stone = state("minecraft:stone")?;
    let even = state("minecraft:stone_bricks")?;
    let odd = state("minecraft:polished_andesite")?;
    let mut column = vec![0; SECTION_COUNT * SECTION_VOLUME];
    for z in 0..16 {
        for x in 0..16 {
            let checker = if (x + z) % 2 == 0 { even } else { odd };
            for (y, block) in [(62, deepslate), (63, stone), (64, checker)] {
                let height = (y - MIN_Y) as usize;
                let cell = section_block_index(x, height % 16, z);
                column[height / 16 * SECTION_VOLUME + cell] = block;
            }
        }
    }
    Ok(column
        .as_chunks::<SECTION_VOLUME>()
        .0
        .iter()
        .map(|blocks| compact(|index| blocks[index]))
        .collect())
}

fn compact(block: impl Fn(usize) -> u32) -> Arc<CompactSection> {
    let first = block(0);
    if (1..SECTION_VOLUME).all(|index| block(index) == first) {
        return Arc::new(CompactSection::Uniform(first));
    }
    let mut cells = Box::new([0; SECTION_VOLUME]);
    for (index, cell) in cells.iter_mut().enumerate() {
        *cell = block(index);
    }
    Arc::new(CompactSection::Dense(cells))
}
