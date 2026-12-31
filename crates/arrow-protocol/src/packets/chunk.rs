//! Verified Minecraft 26.3 `LevelChunkWithLight` wire encoder (`ClientboundLevelChunkPacketData`,
//! `ClientboundLightUpdatePacketData`, `LevelChunkSection`, `PalettedContainer`, `Heightmap$Types`).
//!
//! All wire details are verified directly against Minecraft 26.3 (`server-26.3.jar`):
//! - `ClientboundLevelChunkPacketData`:
//!   1. `heightmaps`: `Map<Heightmap$Types (VarInt), long[] (VarInt len + BE i64s)>`
//!   2. `buffer`: `VarInt byte_len` + concatenated `LevelChunkSection`s (max 2 MiB)
//!   3. `block_entities`: `VarInt count` + `(packed_xz: u8, y: i16, type: VarInt, tag: OptionalNetworkNbt)`
//! - `LevelChunkSection`:
//!   `non_empty_block_count: i16`, `fluid_count: i16`, `states: PalettedContainer<BlockState>`,
//!   `biomes: PalettedContainer<Biome>`.
//! - `PalettedContainer$Data`:
//!   `bits_per_entry: u8`, `palette` (SingleValue: 1 VarInt; Indirect: VarInt len + VarInts;
//!   Direct/Global: empty), followed by **`writeFixedSizeLongArray`** (raw BE `u64`s with
//!   **NO** VarInt length prefix — non-spanning across 64-bit word boundaries).
//! - `ClientboundLightUpdatePacketData`:
//!   4 `ByteBufCodecs.BIT_SET` byte arrays (`VarInt byte_len` + trimmed LE bytes via
//!   `BitSet.toByteArray()`): `sky_y_mask`, `block_y_mask`, `empty_sky_y_mask`,
//!   `empty_block_y_mask`, followed by `sky_updates: List<ByteArray(2048)>` and
//!   `block_updates: List<ByteArray(2048)>`.

use bytes::{BufMut, BytesMut};
use std::collections::HashMap;

use crate::generated::blocks;
use crate::generated::packet_ids::play;
use crate::nbt::NbtTag;
use crate::packets::ClientboundPacket;
use crate::packets::play::LevelChunkWithLightRaw;
use crate::state::ProtocolState;
use crate::types::{BitSet, PacketWriter, ProtocolError, ProtocolResult, write_varint};

/// Number of block states in a single `16x16x16` chunk section.
pub const SECTION_BLOCK_COUNT: usize = 4096;

/// Number of biome cells in a single `4x4x4` chunk section.
pub const SECTION_BIOME_COUNT: usize = 64;

/// Byte length of a single 4-bit nibble light section (`4096 / 2`).
pub const LIGHT_SECTION_BYTES: usize = 2048;

/// Standard Overworld / dungeon minimum world Y in Minecraft 26.3 (`-64..=319`).
pub const DEFAULT_MIN_Y: i32 = -64;

/// Standard Overworld / dungeon world height in Minecraft 26.3 (`384` blocks = 24 sections).
pub const DEFAULT_WORLD_HEIGHT: u32 = 384;

/// Number of `16x16x16` block sections for a 384-block-tall world (`-4..=19`).
pub const DEFAULT_SECTION_COUNT: usize = 24;

/// Number of light sections for a 24-section world (`-5..=20`, 1 below + 24 + 1 above).
pub const DEFAULT_LIGHT_SECTION_COUNT: usize = 26;

/// Maximum serialized byte length of the section buffer (`ClientboundLevelChunkPacketData.TWO_MEGABYTES`).
pub const MAX_CHUNK_SECTION_BUFFER_BYTES: usize = 2_097_152;

/// Computes `ceil(log2(n))` matching Minecraft's `Mth.ceillog2(n)`.
#[inline]
#[must_use]
pub const fn ceil_log2(n: usize) -> u8 {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as u8
    }
}

/// Global direct-palette bits per entry for Minecraft 26.3 block states
/// (`ceil_log2(BLOCK_STATE_COUNT)` = 16 for 35,723 states).
#[inline]
#[must_use]
pub const fn global_block_state_bits() -> u8 {
    let bits = ceil_log2(if blocks::BLOCK_STATE_COUNT < 2 {
        2
    } else {
        blocks::BLOCK_STATE_COUNT
    });
    if bits < 9 { 9 } else { bits }
}

/// Block index inside a `16x16x16` section (`Strategy.createForBlockStates`: `(y << 8) | (z << 4) | x`).
#[inline]
#[must_use]
pub const fn block_section_index(x: usize, y: usize, z: usize) -> usize {
    ((y & 15) << 8) | ((z & 15) << 4) | (x & 15)
}

/// Biome cell index inside a `4x4x4` section (`Strategy.createForBiomes`: `(y << 4) | (z << 2) | x`).
#[inline]
#[must_use]
pub const fn biome_section_index(x: usize, y: usize, z: usize) -> usize {
    ((y & 3) << 4) | ((z & 3) << 2) | (x & 3)
}

/// Column index inside a `16x16` heightmap (`Heightmap.getIndex(x, z) = x + z * 16`).
#[inline]
#[must_use]
pub const fn heightmap_column_index(x: usize, z: usize) -> usize {
    ((z & 15) << 4) | (x & 15)
}

/// Expected number of `u64` words for `entry_count` non-spanning entries at `bits_per_entry`.
#[inline]
#[must_use]
pub const fn packed_long_count(entry_count: usize, bits_per_entry: u8) -> usize {
    if bits_per_entry == 0 {
        return 0;
    }
    let values_per_long = 64 / (bits_per_entry as usize);
    entry_count.div_ceil(values_per_long)
}

/// Packs `values` into non-spanning 64-bit longs matching Minecraft's `SimpleBitStorage`.
#[must_use]
pub fn pack_non_spanning_longs(values: &[u32], bits_per_entry: u8) -> Vec<u64> {
    if bits_per_entry == 0 || values.is_empty() {
        return Vec::new();
    }
    let bits = usize::from(bits_per_entry);
    let values_per_long = 64 / bits;
    let long_count = values.len().div_ceil(values_per_long);
    let mask: u64 = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };

    let mut out = vec![0u64; long_count];
    for (i, &val) in values.iter().enumerate() {
        let word = i / values_per_long;
        let bit_offset = (i % values_per_long) * bits;
        out[word] |= (u64::from(val) & mask) << bit_offset;
    }
    out
}

/// Unpacks `entry_count` non-spanning values from 64-bit longs (`SimpleBitStorage` inverse).
#[must_use]
pub fn unpack_non_spanning_longs(
    longs: &[u64],
    entry_count: usize,
    bits_per_entry: u8,
) -> Vec<u32> {
    if bits_per_entry == 0 {
        return vec![0; entry_count];
    }
    let bits = usize::from(bits_per_entry);
    let values_per_long = 64 / bits;
    let mask: u64 = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };

    let mut out = Vec::with_capacity(entry_count);
    for i in 0..entry_count {
        let word = i / values_per_long;
        let bit_offset = (i % values_per_long) * bits;
        let raw = longs.get(word).copied().unwrap_or(0);
        out.push(((raw >> bit_offset) & mask) as u32);
    }
    out
}

/// Minecraft 26.3 `Heightmap$Types` enum IDs sent in `ClientboundLevelChunkPacketData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum HeightmapType {
    WorldSurfaceWg = 0,
    WorldSurface = 1,
    OceanFloorWg = 2,
    OceanFloor = 3,
    MotionBlocking = 4,
    MotionBlockingNoLeaves = 5,
}

impl TryFrom<i32> for HeightmapType {
    type Error = ProtocolError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::WorldSurfaceWg),
            1 => Ok(Self::WorldSurface),
            2 => Ok(Self::OceanFloorWg),
            3 => Ok(Self::OceanFloor),
            4 => Ok(Self::MotionBlocking),
            5 => Ok(Self::MotionBlockingNoLeaves),
            other => Err(ProtocolError::InvalidDiscriminant {
                kind: "HeightmapType",
                value: other,
            }),
        }
    }
}

/// Packs 256 heightmap column values (`(highest_y + 1) - min_y`, indexed by
/// [`heightmap_column_index`]) into the exact `long[]` layout expected by Minecraft 26.3
/// (`bits = ceil_log2(world_height + 1)` — 9 bits / 37 longs for a 384-block-tall world).
#[must_use]
pub fn pack_heightmap(heights_above_min_y: &[u32; 256], world_height: u32) -> Vec<i64> {
    let bits = ceil_log2((world_height as usize).saturating_add(1)).max(1);
    pack_non_spanning_longs(heights_above_min_y, bits)
        .into_iter()
        .map(|w| w as i64)
        .collect()
}

/// Paletted block-state container (`4096` entries per `16x16x16` section).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockStatePalette {
    /// All 4096 blocks share one global block state ID (`bits = 0`, 0 longs).
    SingleValue(i32),
    /// Indirect local palette (`bits_per_entry` in `4..=8`, non-spanning packed longs).
    Indirect {
        bits_per_entry: u8,
        palette: Vec<i32>,
        data: Vec<u64>,
    },
    /// Direct global block state IDs (`bits_per_entry = global_block_state_bits()`, no palette list).
    Direct {
        bits_per_entry: u8,
        data: Vec<u64>,
    },
}

impl BlockStatePalette {
    /// Builds the most compact valid 26.3 `PalettedContainer` for 4096 global block state IDs
    /// indexed by [`block_section_index`].
    #[must_use]
    pub fn from_states(states: &[i32; SECTION_BLOCK_COUNT]) -> Self {
        let first = states[0];
        if states.iter().all(|&s| s == first) {
            return Self::SingleValue(first);
        }

        // Fast inline linear palette lookup for <= 16 distinct states (covers >95% of Minecraft
        // chunk sections without allocating or probing a SipHash HashMap 4,096 times/section).
        let mut palette: Vec<i32> = Vec::with_capacity(16);
        let mut to_local: Option<HashMap<i32, u32>> = None;
        let mut local_indices = [0u32; SECTION_BLOCK_COUNT];
        let mut overflow = false;
        let mut last_state = states[0];
        palette.push(last_state);
        let mut last_idx = 0u32;

        for (i, &state_id) in states.iter().enumerate() {
            if state_id == last_state {
                local_indices[i] = last_idx;
                continue;
            }
            let idx = if let Some(map) = to_local.as_mut() {
                if let Some(&existing) = map.get(&state_id) {
                    existing
                } else {
                    if palette.len() >= 256 {
                        overflow = true;
                        break;
                    }
                    let next = palette.len() as u32;
                    palette.push(state_id);
                    map.insert(state_id, next);
                    next
                }
            } else if let Some(pos) = palette.iter().position(|&s| s == state_id) {
                pos as u32
            } else {
                let next = palette.len() as u32;
                palette.push(state_id);
                if palette.len() > 16 {
                    let mut map = HashMap::with_capacity(32);
                    for (pidx, &ps) in palette.iter().enumerate() {
                        map.insert(ps, pidx as u32);
                    }
                    to_local = Some(map);
                }
                next
            };
            last_state = state_id;
            last_idx = idx;
            local_indices[i] = idx;
        }

        if !overflow {
            // Strategy$1 clamps indirect block-state bit counts 1..=4 -> 4 bits (LinearPalette),
            // and 5..=8 -> 5..=8 bits (HashMapPalette).
            let bits = ceil_log2(palette.len()).clamp(4, 8);
            let data = pack_non_spanning_longs(&local_indices, bits);
            Self::Indirect {
                bits_per_entry: bits,
                palette,
                data,
            }
        } else {
            let bits = global_block_state_bits();
            let raw: Vec<u32> = states.iter().map(|&s| s.max(0) as u32).collect();
            let data = pack_non_spanning_longs(&raw, bits);
            Self::Direct {
                bits_per_entry: bits,
                data,
            }
        }
    }

    /// Encodes this container matching `PalettedContainer$Data.write` (26.3 fixed-size long array).
    pub fn encode_to(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::SingleValue(state_id) => {
                buf.put_u8(0);
                write_varint(*state_id, buf);
                Ok(())
            }
            Self::Indirect {
                bits_per_entry,
                palette,
                data,
            } => {
                if !(4..=8).contains(bits_per_entry) {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "BlockStatePalette indirect bits_per_entry (must be 4..=8)",
                        value: i32::from(*bits_per_entry),
                    });
                }
                let expected = packed_long_count(SECTION_BLOCK_COUNT, *bits_per_entry);
                if data.len() != expected {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: data.len(),
                        max: expected,
                    });
                }
                buf.put_u8(*bits_per_entry);
                write_varint(palette.len() as i32, buf);
                for &id in palette {
                    write_varint(id, buf);
                }
                // Minecraft 26.3 PalettedContainer writes fixed-size long array (NO length VarInt).
                buf.reserve(data.len() * 8);
                for &word in data {
                    buf.put_u64(word);
                }
                Ok(())
            }
            Self::Direct {
                bits_per_entry,
                data,
            } => {
                if *bits_per_entry < 9 || *bits_per_entry > 32 {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "BlockStatePalette direct bits_per_entry",
                        value: i32::from(*bits_per_entry),
                    });
                }
                let expected = packed_long_count(SECTION_BLOCK_COUNT, *bits_per_entry);
                if data.len() != expected {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: data.len(),
                        max: expected,
                    });
                }
                buf.put_u8(*bits_per_entry);
                buf.reserve(data.len() * 8);
                for &word in data {
                    buf.put_u64(word);
                }
                Ok(())
            }
        }
    }
}

/// Paletted biome container (`64` entries per `4x4x4` section).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiomePalette {
    /// All 64 biome cells share a single biome registry ID (`bits = 0`, 0 longs).
    SingleValue(i32),
    /// Indirect local palette (`bits_per_entry` in `1..=3`, non-spanning packed longs).
    Indirect {
        bits_per_entry: u8,
        palette: Vec<i32>,
        data: Vec<u64>,
    },
    /// Direct global biome registry IDs (`bits_per_entry = ceil_log2(biome_registry_size)`, >= 4).
    Direct {
        bits_per_entry: u8,
        data: Vec<u64>,
    },
}

impl BiomePalette {
    /// Builds the most compact valid 26.3 biome `PalettedContainer` for 64 biome registry IDs
    /// indexed by [`biome_section_index`].
    ///
    /// `biome_registry_size` is the total number of entries sent in `minecraft:worldgen/biome`
    /// `RegistryData` (only needed if a single section has > 8 distinct biomes).
    #[must_use]
    pub fn from_biomes(biomes: &[i32; SECTION_BIOME_COUNT], biome_registry_size: usize) -> Self {
        let first = biomes[0];
        if biomes.iter().all(|&b| b == first) {
            return Self::SingleValue(first);
        }

        let mut palette: Vec<i32> = Vec::with_capacity(8);
        let mut local_indices = [0u32; SECTION_BIOME_COUNT];
        let mut overflow = false;

        for (i, &biome_id) in biomes.iter().enumerate() {
            if let Some(pos) = palette.iter().position(|&p| p == biome_id) {
                local_indices[i] = pos as u32;
            } else if palette.len() < 8 {
                let idx = palette.len() as u32;
                palette.push(biome_id);
                local_indices[i] = idx;
            } else {
                overflow = true;
                break;
            }
        }

        if !overflow {
            let bits = ceil_log2(palette.len()).clamp(1, 3);
            let data = pack_non_spanning_longs(&local_indices, bits);
            Self::Indirect {
                bits_per_entry: bits,
                palette,
                data,
            }
        } else {
            let bits = ceil_log2(biome_registry_size.max(16)).max(4);
            let raw: Vec<u32> = biomes.iter().map(|&b| b.max(0) as u32).collect();
            let data = pack_non_spanning_longs(&raw, bits);
            Self::Direct {
                bits_per_entry: bits,
                data,
            }
        }
    }

    /// Encodes this container matching `PalettedContainer$Data.write` (26.3 fixed-size long array).
    pub fn encode_to(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::SingleValue(biome_id) => {
                buf.put_u8(0);
                write_varint(*biome_id, buf);
                Ok(())
            }
            Self::Indirect {
                bits_per_entry,
                palette,
                data,
            } => {
                if !(1..=3).contains(bits_per_entry) {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "BiomePalette indirect bits_per_entry (must be 1..=3)",
                        value: i32::from(*bits_per_entry),
                    });
                }
                let expected = packed_long_count(SECTION_BIOME_COUNT, *bits_per_entry);
                if data.len() != expected {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: data.len(),
                        max: expected,
                    });
                }
                buf.put_u8(*bits_per_entry);
                write_varint(palette.len() as i32, buf);
                for &id in palette {
                    write_varint(id, buf);
                }
                buf.reserve(data.len() * 8);
                for &word in data {
                    buf.put_u64(word);
                }
                Ok(())
            }
            Self::Direct {
                bits_per_entry,
                data,
            } => {
                if *bits_per_entry < 4 || *bits_per_entry > 32 {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "BiomePalette direct bits_per_entry",
                        value: i32::from(*bits_per_entry),
                    });
                }
                let expected = packed_long_count(SECTION_BIOME_COUNT, *bits_per_entry);
                if data.len() != expected {
                    return Err(ProtocolError::LengthExceedsLimit {
                        len: data.len(),
                        max: expected,
                    });
                }
                buf.put_u8(*bits_per_entry);
                buf.reserve(data.len() * 8);
                for &word in data {
                    buf.put_u64(word);
                }
                Ok(())
            }
        }
    }
}

/// A single `16x16x16` Minecraft 26.3 `LevelChunkSection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkSectionData {
    /// Count of non-air block states (`0..=4096`).
    pub non_empty_block_count: i16,
    /// Count of non-empty fluid states (`0..=4096`, required in 26.3 `LevelChunkSection`).
    pub fluid_count: i16,
    pub block_states: BlockStatePalette,
    pub biomes: BiomePalette,
}

impl ChunkSectionData {
    /// Constructs an all-air section filled with a single biome registry ID.
    #[must_use]
    pub const fn empty_air(biome_id: i32) -> Self {
        Self {
            non_empty_block_count: 0,
            fluid_count: 0,
            block_states: BlockStatePalette::SingleValue(blocks::AIR),
            biomes: BiomePalette::SingleValue(biome_id),
        }
    }

    /// Builds a section from raw block-state and biome arrays, automatically selecting
    /// SingleValue / Indirect / Direct palettes.
    #[must_use]
    pub fn from_arrays(
        block_states: &[i32; SECTION_BLOCK_COUNT],
        biomes: &[i32; SECTION_BIOME_COUNT],
        biome_registry_size: usize,
        non_empty_block_count: i16,
        fluid_count: i16,
    ) -> Self {
        Self {
            non_empty_block_count,
            fluid_count,
            block_states: BlockStatePalette::from_states(block_states),
            biomes: BiomePalette::from_biomes(biomes, biome_registry_size),
        }
    }

    /// Encodes this section into `buf` matching `LevelChunkSection.write`.
    pub fn encode_to(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        buf.put_i16(self.non_empty_block_count);
        buf.put_i16(self.fluid_count);
        self.block_states.encode_to(buf)?;
        self.biomes.encode_to(buf)?;
        Ok(())
    }
}

/// Block entity entry encoded in `ClientboundLevelChunkPacketData$BlockEntityInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockEntityData {
    /// Chunk-relative X (`0..16`).
    pub local_x: u8,
    /// World Y coordinate.
    pub y: i16,
    /// Chunk-relative Z (`0..16`).
    pub local_z: u8,
    /// Protocol registry ID in `minecraft:block_entity_type`.
    pub block_entity_type: i32,
    /// Optional Network NBT compound (`None` encodes as `0x00` `TAG_End`).
    pub nbt: Option<NbtTag>,
}

impl BlockEntityData {
    pub fn encode_to(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let packed_xz = ((self.local_x & 0x0F) << 4) | (self.local_z & 0x0F);
        buf.put_u8(packed_xz);
        buf.put_i16(self.y);
        write_varint(self.block_entity_type, buf);
        NbtTag::encode_optional_network(self.nbt.as_ref(), buf)
    }
}

/// Light payload matching `ClientboundLightUpdatePacketData`.
///
/// For a 24-section world (`-4..=19`), bit indices `0..26` cover light sections `-5..=20`.
/// Each `[u8; 2048]` array stores 4096 4-bit nibbles indexed by [`block_section_index`]:
/// low nibble (`byte & 0x0F`) for even indices, high nibble (`(byte >> 4) & 0x0F`) for odd indices.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LightUpdateData {
    pub sky_y_mask: BitSet,
    pub block_y_mask: BitSet,
    pub empty_sky_y_mask: BitSet,
    pub empty_block_y_mask: BitSet,
    pub sky_updates: Vec<[u8; LIGHT_SECTION_BYTES]>,
    pub block_updates: Vec<[u8; LIGHT_SECTION_BYTES]>,
}

impl LightUpdateData {
    /// Builds a `LightUpdateData` from per-light-section arrays (typically 26 entries for `-5..=20`).
    ///
    /// - `None`: section omitted (neither `*_y_mask` nor `empty_*_y_mask` bit set).
    /// - `Some(arr)` where all bytes are `0`: sets bit in `empty_*_y_mask` (omits 2048 bytes).
    /// - `Some(arr)` with any non-zero nibble: sets bit in `*_y_mask` and appends `arr`.
    #[must_use]
    pub fn from_sections(
        sky_sections: &[Option<[u8; LIGHT_SECTION_BYTES]>],
        block_sections: &[Option<[u8; LIGHT_SECTION_BYTES]>],
    ) -> Self {
        let mut out = Self::default();
        for (i, sec) in sky_sections.iter().enumerate() {
            if let Some(data) = sec {
                if data.iter().all(|&b| b == 0) {
                    out.empty_sky_y_mask.set(i, true);
                } else {
                    out.sky_y_mask.set(i, true);
                    out.sky_updates.push(*data);
                }
            }
        }
        for (i, sec) in block_sections.iter().enumerate() {
            if let Some(data) = sec {
                if data.iter().all(|&b| b == 0) {
                    out.empty_block_y_mask.set(i, true);
                } else {
                    out.block_y_mask.set(i, true);
                    out.block_updates.push(*data);
                }
            }
        }
        out
    }

    /// Convenience builder filling every sky light section with level 15 (`0xFF`) and
    /// marking every block light section empty.
    #[must_use]
    pub fn full_bright_sky(light_section_count: usize) -> Self {
        let mut out = Self::default();
        for i in 0..light_section_count {
            out.sky_y_mask.set(i, true);
            out.sky_updates.push([0xFF; LIGHT_SECTION_BYTES]);
            out.empty_block_y_mask.set(i, true);
        }
        out
    }

    pub fn encode_to(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        // Verified against 26.3 ClientboundLightUpdatePacketData.STREAM_CODEC:
        // uses ByteBufCodecs.BIT_SET (BitSet.toByteArray() + FriendlyByteBuf.writeByteArray).
        w.write_bitset_bytes(&self.sky_y_mask)?;
        w.write_bitset_bytes(&self.block_y_mask)?;
        w.write_bitset_bytes(&self.empty_sky_y_mask)?;
        w.write_bitset_bytes(&self.empty_block_y_mask)?;

        w.write_varint(self.sky_updates.len() as i32);
        for layer in &self.sky_updates {
            w.write_prefixed_bytes(layer)?;
        }

        w.write_varint(self.block_updates.len() as i32);
        for layer in &self.block_updates {
            w.write_prefixed_bytes(layer)?;
        }
        Ok(())
    }
}

/// Full structured builder for Minecraft 26.3 S2C `play/clientbound/minecraft:level_chunk_with_light`.
///
/// Use [`ChunkPacketData::to_raw_packet`] to pre-encode into an immutable
/// [`LevelChunkWithLightRaw`] once at map load time for zero-copy streaming across players.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkPacketData {
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Heightmaps sent to the client (`WORLD_SURFACE`, `MOTION_BLOCKING`, `MOTION_BLOCKING_NO_LEAVES`).
    pub heightmaps: Vec<(HeightmapType, Vec<i64>)>,
    /// Ordered chunk sections from bottom (`min_y`) to top (24 sections for `-64..=319`).
    pub sections: Vec<ChunkSectionData>,
    pub block_entities: Vec<BlockEntityData>,
    pub light: LightUpdateData,
}

impl ChunkPacketData {
    /// Creates an all-air void chunk with `section_count` empty sections and empty light masks.
    #[must_use]
    pub fn empty_void(chunk_x: i32, chunk_z: i32, section_count: usize) -> Self {
        Self {
            chunk_x,
            chunk_z,
            heightmaps: Vec::new(),
            sections: vec![ChunkSectionData::empty_air(0); section_count],
            block_entities: Vec::new(),
            light: LightUpdateData::default(),
        }
    }

    /// Encodes the chunk+light body (everything after `chunk_x` and `chunk_z`) into `buf`.
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        // 1. Heightmaps: Map<Heightmap$Types, long[]>
        write_varint(self.heightmaps.len() as i32, buf);
        for (kind, longs) in &self.heightmaps {
            write_varint(*kind as i32, buf);
            write_varint(longs.len() as i32, buf);
            buf.reserve(longs.len() * 8);
            for &word in longs {
                buf.put_i64(word);
            }
        }

        // 2. Section byte buffer (VarInt byte length + concatenated LevelChunkSections)
        let mut sections_buf = BytesMut::with_capacity(self.sections.len() * 16);
        for section in &self.sections {
            section.encode_to(&mut sections_buf)?;
        }
        if sections_buf.len() > MAX_CHUNK_SECTION_BUFFER_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: sections_buf.len(),
                max: MAX_CHUNK_SECTION_BUFFER_BYTES,
            });
        }
        write_varint(sections_buf.len() as i32, buf);
        buf.extend_from_slice(&sections_buf);

        // 3. Block entities list
        write_varint(self.block_entities.len() as i32, buf);
        for be in &self.block_entities {
            be.encode_to(buf)?;
        }

        // 4. Light update data
        self.light.encode_to(buf)?;
        Ok(())
    }

    /// Pre-encodes this chunk into an immutable [`LevelChunkWithLightRaw`] ready for zero-copy caching.
    pub fn to_raw_packet(&self) -> ProtocolResult<LevelChunkWithLightRaw> {
        let mut body = BytesMut::with_capacity(4096);
        self.encode_body(&mut body)?;
        Ok(LevelChunkWithLightRaw {
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            raw_body: body.freeze(),
        })
    }
}

impl ClientboundPacket for ChunkPacketData {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LEVEL_CHUNK_WITH_LIGHT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        buf.put_i32(self.chunk_x);
        buf.put_i32(self.chunk_z);
        self.encode_body(buf)
    }
}
