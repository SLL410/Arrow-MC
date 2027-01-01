#![forbid(unsafe_code)]
//! ARWWLD02 region buckets. The ARWWLD01 container remains independent.
//! Palette IDs below index the archive's shared names, not a live registry.

pub mod format;
pub mod reader;
pub mod writer;

use crate::{
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, SECTION_VOLUME},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

pub use super::container::{
    ArwContainerError, GlobalPalettes, NoneCompressor, StreamCompressor, ZlibCompressor,
};
pub use super::wal::RegionCoord;
pub use format::{
    ARW_V2_MAGIC, ARW_V2_VERSION, ArwV2Header, BUCKET_ENTRY_LEN, BucketDirectory,
    BucketDirectoryEntry, BucketGrid, HEADER_LEN, V2CodecId,
};
pub use reader::ArwV2FileReader;
pub use writer::{
    encode_archive, encode_archive_with_dictionary, encode_archive_with_dictionary_and_durability,
    encode_archive_with_durability,
};

pub type ArwV2Result<T> = std::result::Result<T, ArwContainerError>;

/// Explicit contract for an externally supplied real Zstd dictionary codec.
/// The hash identifies the actual immutable dictionary bytes used by that
/// compressor. No dictionary implementation is invented by this container.
pub trait DictionaryStreamCompressor: StreamCompressor {
    fn dictionary_hash(&self) -> [u8; 32];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactSection {
    Uniform(u32),
    Dense(Box<[u32; SECTION_VOLUME]>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEntityInput {
    pub x: u8,
    pub y: i16,
    pub z: u8,
    pub kind: String,
    pub nbt: TypedNbtCompound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwV2ChunkInput {
    pub cx: i32,
    pub cz: i32,
    pub block_sections: Vec<Arc<CompactSection>>,
    pub biome_sections: Vec<[u32; BIOME_SECTION_VOLUME]>,
    pub block_entities: Vec<BlockEntityInput>,
    pub wire_cache: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArwV2ArchiveInput {
    pub region: RegionCoord,
    pub grid: BucketGrid,
    pub data_version: u32,
    pub section_min_y: i16,
    pub section_count: u16,
    pub palettes: GlobalPalettes,
    pub chunks: Vec<ArwV2ChunkInput>,
}

/// Canonically sorted kind names, shared by the entire region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEntityKindTable {
    pub kinds: Vec<String>,
}

/// On-disk coordinates occupy exactly 3 bytes, followed by a u16 kind and
/// u32 NBT pool index. This Rust value's native layout is not the wire layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InternedBlockEntityV2 {
    pub xz: u8,
    pub y: i16,
    pub kind_id: u16,
    pub nbt_index: u32,
}

impl InternedBlockEntityV2 {
    pub fn x(&self) -> u8 {
        self.xz >> 4
    }
    pub fn z(&self) -> u8 {
        self.xz & 15
    }
}

/// Manifest-bound per-chunk save identity; BE high water includes removed
/// incarnations and must never be inferred solely from current entities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkDurabilityMeta {
    pub save_gen: u64,
    pub last_input_sha256: [u8; 32],
    pub be_gen_high_water: u64,
}

/// Versioned opaque canonical engine payload. World codec validates the
/// envelope, not engine-specific slot/NBT semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableBePayload {
    pub x: u8,
    pub y: i16,
    pub z: u8,
    pub kind: String,
    pub generation: u64,
    pub payload_version: u16,
    pub payload_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkDurability {
    pub meta: ChunkDurabilityMeta,
    pub block_entities: Vec<DurableBePayload>,
}
pub type RegionDurability = BTreeMap<(i32, i32), ChunkDurability>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedChunk {
    pub cx: i32,
    pub cz: i32,
    pub block_sections: Vec<Arc<CompactSection>>,
    pub biome_sections: Vec<[u32; BIOME_SECTION_VOLUME]>,
    pub block_entities: Vec<InternedBlockEntityV2>,
    pub(super) durability: Option<Box<ChunkDurability>>,
}
impl DecodedChunk {
    pub fn durability_meta(&self) -> Option<&ChunkDurabilityMeta> {
        self.durability.as_ref().map(|data| &data.meta)
    }
    pub fn durable_block_entities(&self) -> &[DurableBePayload] {
        self.durability
            .as_ref()
            .map_or(&[][..], |data| data.block_entities.as_slice())
    }
}

/// Sections are decoded exactly once per pool entry, then shared through
/// Arc references. NBT records likewise refer into the per-bucket NBT pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedBucket {
    pub bx: u8,
    pub bz: u8,
    pub chunks: Vec<DecodedChunk>,
    pub section_pool: Vec<Arc<CompactSection>>,
    pub nbt_pool: Vec<Arc<TypedNbtCompound>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkWireCache {
    pub cx: i32,
    pub cz: i32,
    pub frame: Option<Vec<u8>>,
}
