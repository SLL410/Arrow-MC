//! World coordinate constants and error types for `arrow-world`.

use thiserror::Error;

/// Minecraft Java Edition 26.3 Data Version.
pub const DATA_VERSION_26_3: i32 = 5023;

/// Minimum world Y coordinate (inclusive) for standard 26.3 Overworld/Dungeon dimensions.
pub const MIN_Y: i32 = -64;

/// Maximum world Y coordinate (inclusive).
pub const MAX_Y: i32 = 319;

/// Exclusive upper Y bound (`MAX_Y + 1`).
pub const MAX_Y_EXCLUSIVE: i32 = 320;

/// Total world vertical block span (`320 - (-64) = 384`).
pub const WORLD_HEIGHT: usize = 384;

/// Lowest block section Y index (`-64 >> 4 = -4`).
pub const MIN_SECTION_Y: i32 = -4;

/// Highest block section Y index (`319 >> 4 = 19`).
pub const MAX_SECTION_Y: i32 = 19;

/// Number of 16x16x16 block sections per chunk column (`-4..=19`).
pub const SECTION_COUNT: usize = 24;

/// Lowest light section Y index (`MIN_SECTION_Y - 1 = -5`).
pub const LIGHT_MIN_SECTION_Y: i32 = -5;

/// Highest light section Y index (`MAX_SECTION_Y + 1 = 20`).
pub const LIGHT_MAX_SECTION_Y: i32 = 20;

/// Total number of light sections per chunk column (`-5..=20` = 26).
pub const LIGHT_SECTION_COUNT: usize = 26;

/// Horizontal chunk dimension in blocks.
pub const CHUNK_WIDTH: usize = 16;

/// Number of blocks in one 16x16x16 section.
pub const SECTION_VOLUME: usize = 4096;

/// Number of 4x4x4 biome cells in one section.
pub const BIOME_SECTION_VOLUME: usize = 64;

/// Byte length of one 4-bit nibble light section (`4096 / 2 = 2048`).
pub const LIGHT_ARRAY_LEN: usize = 2048;

/// Computes the intra-section linear block index `(y << 8) | (z << 4) | x` for `x, y, z in 0..16`.
#[inline]
pub const fn section_block_index(x: usize, y: usize, z: usize) -> usize {
    (y << 8) | (z << 4) | x
}

/// Computes the intra-section linear biome cell index `(by << 4) | (bz << 2) | bx` for `0..4`.
#[inline]
pub const fn section_biome_index(bx: usize, by: usize, bz: usize) -> usize {
    (by << 4) | (bz << 2) | bx
}

/// Errors produced by `arrow-world` loading, baking, or `.arrowmap` serialization.
#[derive(Debug, Error)]
pub enum WorldError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("protocol / NBT error: {0}")]
    Protocol(#[from] arrow_protocol::ProtocolError),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid Anvil region file: {0}")]
    InvalidRegion(String),

    #[error("unsupported Anvil compression scheme: {0}")]
    UnsupportedCompression(u8),

    #[error("invalid chunk NBT at ({cx}, {cz}): {reason}")]
    InvalidChunkNbt { cx: i32, cz: i32, reason: String },

    #[error("invalid .arrowmap archive: {0}")]
    InvalidArrowMap(String),

    #[error(".arrowmap data version mismatch: expected {expected}, found {found}")]
    DataVersionMismatch { expected: i32, found: i32 },
}

pub type WorldResult<T> = Result<T, WorldError>;
