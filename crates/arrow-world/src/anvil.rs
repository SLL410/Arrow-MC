//! Anvil `.mca` region and entity-region loader for Minecraft Java Edition 26.3.
//!
//! Supports:
//! - Standard Anvil `.mca` layout (4096-byte location table + 4096-byte timestamp table
//!   + Gzip / Zlib / Uncompressed chunk NBT payloads).
//! - **Dual block-palette format**:
//!   - Bare NBT String entries (e.g. `"minecraft:stone"` or `"minecraft:oak_stairs[facing=north]"`)
//!   - NBT Compound entries supporting BOTH `{ "Name": ..., "Properties": { ... } }`
//!     AND `{ "id": ..., "properties": { ... } }`.
//! - Non-spanning `LongArray` unpacking for block states (`>= 4` bits) and biomes (`>= 1` bit),
//!   preserving custom biome identifiers verbatim.
//! - Display Entity extraction (`minecraft:item_display`, `minecraft:text_display`,
//!   `minecraft:block_display`) from `entities/r.<rx>.<rz>.mca` (and inline chunk entities),
//!   including 4x4 row-major matrix SVD decomposition into `(translation, left_rotation, scale, right_rotation)`.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use arrow_protocol::nbt::{NbtCompound, NbtTag, decode_named_compound, encode_named_compound};
use arrow_protocol::packets::chunk::BlockEntityData;
use arrow_protocol::types::PacketReader;
use bytes::BytesMut;
use flate2::Compression;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use glam::{DVec3, Mat3, Quat, Vec3};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::block_props::{block_meta, resolve_block_state_id};
use crate::types::{
    BIOME_SECTION_VOLUME, MIN_SECTION_Y, MIN_Y, SECTION_COUNT, SECTION_VOLUME, WorldError,
    WorldResult, section_biome_index, section_block_index,
};

const SECTOR_BYTES: usize = 4096;
const HEADER_BYTES: usize = SECTOR_BYTES * 2;

// ============================================================================
// Decoded Chunk Structures
// ============================================================================

/// Compact storage for one 16x16x16 block-state section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedBlockSection {
    /// Entire 4096-block section has a single state ID (e.g. `0` for all-air).
    Uniform(u32),
    /// Dense 4096-entry section indexed by `(y << 8) | (z << 4) | x`.
    Dense(Box<[u32; SECTION_VOLUME]>),
}

impl Default for DecodedBlockSection {
    fn default() -> Self {
        Self::Uniform(0)
    }
}

impl DecodedBlockSection {
    #[inline]
    #[must_use]
    pub const fn is_all_air(&self) -> bool {
        matches!(self, Self::Uniform(0))
    }

    #[inline]
    #[must_use]
    pub fn get_block(&self, x: usize, y: usize, z: usize) -> u32 {
        self.get_block_by_index(section_block_index(x, y, z))
    }

    #[inline]
    #[must_use]
    pub fn get_block_by_index(&self, idx: usize) -> u32 {
        match self {
            Self::Uniform(id) => *id,
            Self::Dense(arr) => arr[idx],
        }
    }

    pub fn set_block(&mut self, x: usize, y: usize, z: usize, state_id: u32) {
        let idx = section_block_index(x, y, z);
        match self {
            Self::Uniform(existing) if *existing == state_id => {}
            Self::Uniform(existing) => {
                let mut arr = Box::new([*existing; SECTION_VOLUME]);
                arr[idx] = state_id;
                *self = Self::Dense(arr);
            }
            Self::Dense(arr) => {
                arr[idx] = state_id;
            }
        }
    }

    /// Collapses a dense section back into `Uniform` if every entry is identical.
    pub fn compact(&mut self) {
        if let Self::Dense(arr) = self {
            let first = arr[0];
            if arr.iter().all(|&v| v == first) {
                *self = Self::Uniform(first);
            }
        }
    }

    /// Computes `(non_empty_block_count, fluid_count)` required by Minecraft 26.3 `LevelChunkSection`.
    #[must_use]
    pub fn non_empty_and_fluid_counts(&self) -> (i16, i16) {
        match self {
            Self::Uniform(id) => {
                let meta = block_meta(*id);
                let blocks = if meta.is_air() {
                    0
                } else {
                    SECTION_VOLUME as i16
                };
                let fluids = if meta.has_fluid() {
                    SECTION_VOLUME as i16
                } else {
                    0
                };
                (blocks, fluids)
            }
            Self::Dense(arr) => {
                let mut blocks = 0i16;
                let mut fluids = 0i16;
                for &id in arr.iter() {
                    if id == 0 {
                        continue;
                    }
                    let meta = block_meta(id);
                    if !meta.is_air() {
                        blocks += 1;
                    }
                    if meta.has_fluid() {
                        fluids += 1;
                    }
                }
                (blocks, fluids)
            }
        }
    }
}

/// Compact 4x4x4 biome storage preserving custom biome identifiers verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedBiomeSection {
    Uniform(String),
    Paletted {
        palette: Vec<String>,
        indices: [u8; BIOME_SECTION_VOLUME],
    },
}

impl Default for DecodedBiomeSection {
    fn default() -> Self {
        Self::Uniform("minecraft:plains".to_owned())
    }
}

impl DecodedBiomeSection {
    #[must_use]
    pub fn get_biome(&self, bx: usize, by: usize, bz: usize) -> &str {
        match self {
            Self::Uniform(name) => name.as_str(),
            Self::Paletted { palette, indices } => {
                let pidx = usize::from(indices[section_biome_index(bx, by, bz)]);
                palette.get(pidx).map_or("minecraft:plains", String::as_str)
            }
        }
    }
}

/// One decoded 16x16x16 chunk section (blocks + biomes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecodedChunkSection {
    pub blocks: DecodedBlockSection,
    pub biomes: DecodedBiomeSection,
}

impl DecodedChunkSection {
    #[inline]
    #[must_use]
    pub const fn is_all_air(&self) -> bool {
        self.blocks.is_all_air()
    }

    #[inline]
    #[must_use]
    pub fn get_block_by_index(&self, idx: usize) -> u32 {
        self.blocks.get_block_by_index(idx)
    }
}

/// One fully decoded chunk column covering `y = -64..=319` (24 sections).
#[derive(Debug, Clone)]
pub struct DecodedChunk {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub sections: [DecodedChunkSection; SECTION_COUNT],
    /// Any Display entities embedded directly inside the region chunk NBT (if present).
    pub inline_displays: Vec<ExtractedDisplayProp>,
    /// Block entities extracted from `block_entities` (or legacy `Level.TileEntities`).
    pub block_entities: Vec<BlockEntityData>,
}

impl DecodedChunk {
    /// Creates an empty all-air chunk column filled with `minecraft:plains`.
    #[must_use]
    pub fn empty(chunk_x: i32, chunk_z: i32) -> Self {
        Self {
            chunk_x,
            chunk_z,
            sections: std::array::from_fn(|_| DecodedChunkSection::default()),
            inline_displays: Vec::new(),
            block_entities: Vec::new(),
        }
    }

    /// Reads block state ID at chunk-local `x in 0..16`, world `y in -64..=319`, `z in 0..16`.
    #[inline]
    #[must_use]
    pub fn get_block(&self, x: usize, world_y: i32, z: usize) -> u32 {
        let sec_offset = (world_y >> 4) - MIN_SECTION_Y;
        if sec_offset < 0 || (sec_offset as usize) >= SECTION_COUNT {
            return 0;
        }
        let ly = (world_y & 0xF) as usize;
        self.sections[sec_offset as usize]
            .blocks
            .get_block(x & 0xF, ly, z & 0xF)
    }

    /// Sets block state ID at chunk-local `x in 0..16`, world `y in -64..=319`, `z in 0..16`.
    pub fn set_block(&mut self, x: usize, world_y: i32, z: usize, state_id: u32) {
        let sec_offset = (world_y >> 4) - MIN_SECTION_Y;
        if sec_offset < 0 || (sec_offset as usize) >= SECTION_COUNT {
            return;
        }
        let ly = (world_y & 0xF) as usize;
        self.sections[sec_offset as usize]
            .blocks
            .set_block(x & 0xF, ly, z & 0xF, state_id);
    }

    /// Sets the uniform biome identifier across all 24 sections of this chunk.
    pub fn fill_biome(&mut self, biome_id: impl Into<String>) {
        let name = biome_id.into();
        for sec in &mut self.sections {
            sec.biomes = DecodedBiomeSection::Uniform(name.clone());
        }
    }

    /// Compacts all dense sections that became uniform.
    pub fn compact_sections(&mut self) {
        for sec in &mut self.sections {
            sec.blocks.compact();
        }
    }
}

// ============================================================================
// Extracted Display Entities (`entities/*.mca`)
// ============================================================================

/// Billboard constraint for an extracted Display Entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DisplayPropBillboard {
    #[default]
    Fixed,
    Vertical,
    Horizontal,
    Center,
}

impl DisplayPropBillboard {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "vertical" => Self::Vertical,
            "horizontal" => Self::Horizontal,
            "center" => Self::Center,
            _ => Self::Fixed,
        }
    }
}

/// Extracted `minecraft:custom_model_data` component payload.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ExtractedCustomModelData {
    pub floats: Vec<f32>,
    pub flags: Vec<bool>,
    pub strings: Vec<String>,
    pub colors: Vec<i32>,
}

/// Item-specific fields for an extracted `minecraft:item_display`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedItemDisplay {
    pub item_id: String,
    pub count: i32,
    pub item_model: Option<String>,
    pub custom_model_data: Option<ExtractedCustomModelData>,
    pub dyed_color: Option<i32>,
    pub display_transform: String,
}

/// Text-specific fields for an extracted `minecraft:text_display`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedTextDisplay {
    /// Extracted text component serialized as JSON or plain string.
    pub text: String,
    pub line_width: i32,
    pub background: i32,
    pub text_opacity: i8,
    pub shadow: bool,
    pub see_through: bool,
    pub default_background: bool,
    pub alignment: String,
}

/// Block-specific fields for an extracted `minecraft:block_display`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedBlockDisplay {
    pub block_name: String,
    pub properties: Vec<(String, String)>,
    pub block_state_id: u32,
}

/// Display entity subtype payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DisplayPropKind {
    Item(ExtractedItemDisplay),
    Text(ExtractedTextDisplay),
    Block(ExtractedBlockDisplay),
}

/// A static Display Entity prop extracted from Anvil `entities/*.mca` files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedDisplayProp {
    pub kind: DisplayPropKind,
    #[serde(with = "serde_dvec3")]
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    #[serde(with = "serde_vec3")]
    pub translation: Vec3,
    #[serde(with = "serde_quat")]
    pub left_rotation: Quat,
    #[serde(with = "serde_quat")]
    pub right_rotation: Quat,
    #[serde(with = "serde_vec3")]
    pub scale: Vec3,
    pub view_range: f32,
    pub width: f32,
    pub height: f32,
    pub shadow_radius: f32,
    pub shadow_strength: f32,
    pub glow_color_override: Option<i32>,
    /// Optional `(block_light, sky_light)` brightness override (`0..=15`).
    pub brightness: Option<(u8, u8)>,
    pub billboard: DisplayPropBillboard,
    pub interpolation_duration: i32,
    pub teleport_duration: i32,
}

mod serde_dvec3 {
    use glam::DVec3;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &DVec3, s: S) -> Result<S::Ok, S::Error> {
        [v.x, v.y, v.z].serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DVec3, D::Error> {
        let [x, y, z] = <[f64; 3]>::deserialize(d)?;
        Ok(DVec3::new(x, y, z))
    }
}

mod serde_vec3 {
    use glam::Vec3;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Vec3, s: S) -> Result<S::Ok, S::Error> {
        [v.x, v.y, v.z].serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec3, D::Error> {
        let [x, y, z] = <[f32; 3]>::deserialize(d)?;
        Ok(Vec3::new(x, y, z))
    }
}

mod serde_quat {
    use glam::Quat;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(q: &Quat, s: S) -> Result<S::Ok, S::Error> {
        [q.x, q.y, q.z, q.w].serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Quat, D::Error> {
        let [x, y, z, w] = <[f32; 4]>::deserialize(d)?;
        Ok(Quat::from_xyzw(x, y, z, w))
    }
}

// ============================================================================
// Low-Level `.mca` Region Reader & Writer
// ============================================================================

/// Scans the 8 KiB Anvil `.mca` header and returns `(compression_type, compressed_payload)` slices
/// for every populated chunk slot, validating all sector offsets and byte bounds up front.
fn collect_region_slot_payloads(bytes: &[u8]) -> WorldResult<Vec<(u8, &[u8])>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() < HEADER_BYTES {
        return Err(WorldError::InvalidRegion(format!(
            "region buffer length {} is smaller than 8192-byte header",
            bytes.len()
        )));
    }

    let mut slots = Vec::with_capacity(256);
    for slot in 0..1024 {
        let loc_off = slot * 4;
        let loc = u32::from_be_bytes([
            bytes[loc_off],
            bytes[loc_off + 1],
            bytes[loc_off + 2],
            bytes[loc_off + 3],
        ]);
        let sector_offset = (loc >> 8) as usize;
        let sector_count = (loc & 0xFF) as usize;
        if sector_offset == 0 || sector_count == 0 {
            continue;
        }
        if sector_offset < 2 {
            return Err(WorldError::InvalidRegion(format!(
                "slot {slot} has invalid sector offset {sector_offset}"
            )));
        }

        let byte_offset = sector_offset * SECTOR_BYTES;
        if byte_offset + 5 > bytes.len() {
            return Err(WorldError::InvalidRegion(format!(
                "slot {slot} points past end of file (offset {byte_offset}, len {})",
                bytes.len()
            )));
        }

        let raw_len = u32::from_be_bytes([
            bytes[byte_offset],
            bytes[byte_offset + 1],
            bytes[byte_offset + 2],
            bytes[byte_offset + 3],
        ]) as usize;
        if raw_len == 0 {
            continue;
        }

        let compression_type = bytes[byte_offset + 4];
        let payload_len = raw_len - 1;
        let payload_start = byte_offset + 5;
        let payload_end = payload_start + payload_len;
        if payload_end > bytes.len() {
            return Err(WorldError::InvalidRegion(format!(
                "slot {slot} chunk payload [{payload_start}..{payload_end}] exceeds file size {}",
                bytes.len()
            )));
        }
        slots.push((compression_type, &bytes[payload_start..payload_end]));
    }

    Ok(slots)
}

/// Decompresses a single `.mca` chunk payload into a reusable scratch buffer and decodes its
/// named root NBT compound.
fn decode_slot_compound(
    compression_type: u8,
    compressed: &[u8],
    scratch: &mut Vec<u8>,
) -> WorldResult<NbtCompound> {
    scratch.clear();
    let nbt_slice: &[u8] = match compression_type {
        1 => {
            let mut dec = GzDecoder::new(compressed);
            dec.read_to_end(scratch)?;
            scratch.as_slice()
        }
        2 => {
            let mut dec = ZlibDecoder::new(compressed);
            dec.read_to_end(scratch)?;
            scratch.as_slice()
        }
        3 => compressed,
        other => return Err(WorldError::UnsupportedCompression(other)),
    };
    let mut reader = PacketReader::new(nbt_slice);
    let (_root_name, compound) = decode_named_compound(&mut reader)?;
    Ok(compound)
}

/// Decompresses and decodes every present chunk compound in a raw `.mca` region buffer in parallel.
pub fn parse_region_compounds(bytes: &[u8]) -> WorldResult<Vec<NbtCompound>> {
    let slots = collect_region_slot_payloads(bytes)?;
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    slots
        .par_iter()
        .map_init(
            || Vec::with_capacity(64 * 1024),
            |scratch, &(compression_type, compressed)| {
                decode_slot_compound(compression_type, compressed, scratch)
            },
        )
        .collect()
}

/// Encodes a slice of `(local_x, local_z, root_compound)` entries into a valid Zlib-compressed
/// Anvil `.mca` region buffer (useful for testing and synthetic world generation).
pub fn write_region_bytes(chunks: &[(usize, usize, NbtCompound)]) -> WorldResult<Vec<u8>> {
    let mut header = vec![0u8; HEADER_BYTES];
    let mut body = Vec::new();
    let mut next_sector: usize = 2;

    for (lx, lz, compound) in chunks {
        let slot = ((lz & 31) * 32) + (lx & 31);
        let mut nbt_buf = BytesMut::new();
        encode_named_compound("", compound, &mut nbt_buf)?;

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&nbt_buf)?;
        let compressed = enc.finish()?;

        let chunk_len = (compressed.len() + 1) as u32;
        let total_bytes = 4 + 1 + compressed.len();
        let sectors = total_bytes.div_ceil(SECTOR_BYTES);
        if sectors > 255 {
            return Err(WorldError::InvalidRegion(format!(
                "chunk at local ({lx}, {lz}) exceeds 255 sectors ({sectors})"
            )));
        }

        let loc: u32 = ((next_sector as u32) << 8) | (sectors as u32);
        let loc_off = slot * 4;
        header[loc_off..loc_off + 4].copy_from_slice(&loc.to_be_bytes());
        // Write non-zero timestamp in the second 4096-byte table.
        let ts_off = SECTOR_BYTES + loc_off;
        header[ts_off..ts_off + 4].copy_from_slice(&1u32.to_be_bytes());

        body.extend_from_slice(&chunk_len.to_be_bytes());
        body.push(2u8); // Zlib compression
        body.extend_from_slice(&compressed);
        let pad = sectors * SECTOR_BYTES - total_bytes;
        body.resize(body.len() + pad, 0);

        next_sector += sectors;
    }

    header.extend_from_slice(&body);
    Ok(header)
}

// ============================================================================
// Region Chunk Decoding (Dual Palette + Biomes)
// ============================================================================

/// Parses all chunk columns from a raw `region/r.<rx>.<rz>.mca` buffer in parallel at
/// chunk granularity, reusing per-worker decompression scratch buffers and dropping each
/// temporary NBT compound immediately after chunk extraction.
pub fn parse_region_bytes(bytes: &[u8]) -> WorldResult<Vec<DecodedChunk>> {
    let slots = collect_region_slot_payloads(bytes)?;
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: WorldResult<Vec<Option<DecodedChunk>>> = slots
        .par_iter()
        .map_init(
            || Vec::with_capacity(64 * 1024),
            |scratch, &(compression_type, compressed)| {
                let root = decode_slot_compound(compression_type, compressed, scratch)?;
                parse_chunk_nbt(&root)
            },
        )
        .collect();
    Ok(parsed?.into_iter().flatten().collect())
}

/// Loads and parses a single `region/r.<rx>.<rz>.mca` file.
pub fn load_region_file(path: &Path) -> WorldResult<Vec<DecodedChunk>> {
    let bytes = fs::read(path)?;
    parse_region_bytes(&bytes)
}

/// Loads all `r.*.*.mca` files in `region_dir` in parallel via Rayon.
pub fn load_region_dir(region_dir: &Path) -> WorldResult<HashMap<(i32, i32), DecodedChunk>> {
    let files = collect_mca_files(region_dir)?;
    let results: Vec<WorldResult<Vec<DecodedChunk>>> =
        files.par_iter().map(|p| load_region_file(p)).collect();

    let mut chunks = HashMap::new();
    for res in results {
        for chunk in res? {
            chunks.insert((chunk.chunk_x, chunk.chunk_z), chunk);
        }
    }
    debug!(
        dir = %region_dir.display(),
        region_files = files.len(),
        chunks = chunks.len(),
        "Loaded Anvil region directory"
    );
    Ok(chunks)
}

/// Parses a single Anvil chunk root NBT compound into a [`DecodedChunk`].
///
/// Explicitly ignores Paper `starlight.*` metadata, `isLightOn`, and pre-existing
/// `BlockLight`/`SkyLight` arrays so lighting is baked cleanly from block states.
pub fn parse_chunk_nbt(root: &NbtCompound) -> WorldResult<Option<DecodedChunk>> {
    let chunk_x = root
        .get_int("xPos")
        .ok_or_else(|| WorldError::InvalidChunkNbt {
            cx: 0,
            cz: 0,
            reason: "missing xPos".into(),
        })?;
    let chunk_z = root
        .get_int("zPos")
        .ok_or_else(|| WorldError::InvalidChunkNbt {
            cx: chunk_x,
            cz: 0,
            reason: "missing zPos".into(),
        })?;

    let mut chunk = DecodedChunk::empty(chunk_x, chunk_z);

    if let Some(NbtTag::List(sections)) = root.get("sections") {
        for sec_tag in sections {
            let NbtTag::Compound(sec_cmp) = sec_tag else {
                continue;
            };
            let sec_y = match sec_cmp.get("Y") {
                Some(NbtTag::Byte(b)) => i32::from(*b),
                Some(NbtTag::Int(i)) => *i,
                Some(NbtTag::Short(s)) => i32::from(*s),
                _ => continue,
            };
            let idx = sec_y - MIN_SECTION_Y;
            if idx < 0 || (idx as usize) >= SECTION_COUNT {
                continue;
            }
            let target = &mut chunk.sections[idx as usize];

            if let Some(bs) = sec_cmp.get_compound("block_states") {
                target.blocks = parse_block_states_container(bs, chunk_x, chunk_z)?;
            }
            if let Some(biomes) = sec_cmp.get_compound("biomes") {
                target.biomes = parse_biomes_container(biomes);
            }
        }
    }

    // Also inspect inline Entities if an exporter stored them inside region/*.mca.
    if let Some(NbtTag::List(entities)) = root.get("Entities").or_else(|| root.get("entities")) {
        for ent_tag in entities {
            if let NbtTag::Compound(ent) = ent_tag
                && let Some(prop) = extract_display_entity(ent)
            {
                chunk.inline_displays.push(prop);
            }
        }
    }

    // Extract real Anvil block entities (`block_entities` in 1.18+/26.3, or legacy `Level.TileEntities`).
    chunk.block_entities = crate::mutable::extract_block_entities_from_nbt(root);

    Ok(Some(chunk))
}

/// Parses a `block_states` paletted container with full **dual palette** support:
/// - Bare NBT String entries (`"minecraft:stone"` or `"minecraft:oak_stairs[facing=north]"`)
/// - NBT Compound entries with `{ Name, Properties }` OR `{ id, properties }`.
fn parse_block_states_container(
    container: &NbtCompound,
    cx: i32,
    cz: i32,
) -> WorldResult<DecodedBlockSection> {
    let Some(NbtTag::List(palette_tags)) = container.get("palette") else {
        return Ok(DecodedBlockSection::Uniform(0));
    };
    if palette_tags.is_empty() {
        return Ok(DecodedBlockSection::Uniform(0));
    }

    let mut palette_ids: Vec<u32> = Vec::with_capacity(palette_tags.len());
    for entry in palette_tags {
        let state_id = resolve_palette_entry_to_state_id(entry);
        palette_ids.push(state_id);
    }

    if palette_ids.len() == 1 {
        return Ok(DecodedBlockSection::Uniform(palette_ids[0]));
    }

    let Some(NbtTag::LongArray(data)) = container.get("data") else {
        // Multi-entry palette without data array falls back to first palette entry.
        return Ok(DecodedBlockSection::Uniform(palette_ids[0]));
    };

    let bits_per_entry = (((palette_ids.len() - 1).ilog2() as usize) + 1).max(4);
    let entries_per_long = 64 / bits_per_entry;
    let expected_longs = SECTION_VOLUME.div_ceil(entries_per_long);
    if data.len() < expected_longs {
        return Err(WorldError::InvalidChunkNbt {
            cx,
            cz,
            reason: format!(
                "block_states.data has {} longs, expected at least {expected_longs} for {bits_per_entry} bpe",
                data.len()
            ),
        });
    }

    let mask = (1u64 << bits_per_entry) - 1;
    let mut blocks = Box::new([0u32; SECTION_VOLUME]);
    let mut all_same = true;
    let mut first_val = 0u32;

    for i in 0..SECTION_VOLUME {
        let word_idx = i / entries_per_long;
        let bit_offset = (i % entries_per_long) * bits_per_entry;
        let pal_idx = ((data[word_idx] as u64 >> bit_offset) & mask) as usize;
        let state_id = palette_ids.get(pal_idx).copied().unwrap_or(0);
        blocks[i] = state_id;
        if i == 0 {
            first_val = state_id;
        } else if state_id != first_val {
            all_same = false;
        }
    }

    if all_same {
        Ok(DecodedBlockSection::Uniform(first_val))
    } else {
        Ok(DecodedBlockSection::Dense(blocks))
    }
}

/// Parses a single block palette entry (String or Compound with `{Name, Properties}` / `{id, properties}`)
/// and returns `(block_name, properties)`.
#[must_use]
pub fn parse_palette_entry(entry: &NbtTag) -> Option<(String, Vec<(String, String)>)> {
    match entry {
        NbtTag::String(raw) => {
            if let Some((name_part, rest)) = raw.split_once('[') {
                let props_str = rest.strip_suffix(']').unwrap_or(rest);
                let mut props = Vec::new();
                for pair in props_str.split(',') {
                    if let Some((k, v)) = pair.split_once('=') {
                        let k = k.trim();
                        let v = v.trim();
                        if !k.is_empty() {
                            props.push((k.to_owned(), v.to_owned()));
                        }
                    }
                }
                Some((name_part.trim().to_owned(), props))
            } else {
                Some((raw.trim().to_owned(), Vec::new()))
            }
        }
        NbtTag::Compound(cmp) => {
            // Minecraft 1.21.5+/26.3 wraps heterogeneous NBT list elements as `{ "": <tag> }`.
            if let Some(wrapped) = cmp.get("") {
                return parse_palette_entry(wrapped);
            }
            let name = cmp.get_str("Name").or_else(|| cmp.get_str("id"))?;
            let mut props = Vec::new();
            if let Some(prop_cmp) = cmp
                .get_compound("Properties")
                .or_else(|| cmp.get_compound("properties"))
            {
                for (k, v) in prop_cmp.entries() {
                    if let Some(val_str) = nbt_scalar_to_string(v) {
                        props.push((k.clone(), val_str));
                    }
                }
            }
            Some((name.to_owned(), props))
        }
        _ => None,
    }
}

fn resolve_palette_entry_to_state_id(entry: &NbtTag) -> u32 {
    let Some((name, props)) = parse_palette_entry(entry) else {
        return 0;
    };
    let prop_refs: Vec<(&str, &str)> = props
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match resolve_block_state_id(&name, &prop_refs) {
        Some(id) => id,
        None => {
            warn!(block = %name, ?props, "Unknown block in Anvil palette; falling back to air");
            0
        }
    }
}

fn parse_biomes_container(container: &NbtCompound) -> DecodedBiomeSection {
    let Some(NbtTag::List(palette_tags)) = container.get("palette") else {
        return DecodedBiomeSection::default();
    };
    if palette_tags.is_empty() {
        return DecodedBiomeSection::default();
    }

    let mut palette: Vec<String> = Vec::with_capacity(palette_tags.len());
    for tag in palette_tags {
        let name = match tag {
            NbtTag::String(s) => s.clone(),
            NbtTag::Compound(c) => c
                .get_str("Name")
                .or_else(|| c.get_str("id"))
                .unwrap_or("minecraft:plains")
                .to_owned(),
            _ => "minecraft:plains".to_owned(),
        };
        palette.push(name);
    }

    if palette.len() == 1 {
        return DecodedBiomeSection::Uniform(palette.swap_remove(0));
    }

    let Some(NbtTag::LongArray(data)) = container.get("data") else {
        return DecodedBiomeSection::Uniform(palette.swap_remove(0));
    };

    let bits_per_entry = (((palette.len() - 1).ilog2() as usize) + 1).max(1);
    let entries_per_long = 64 / bits_per_entry;
    let mask = (1u64 << bits_per_entry) - 1;
    let mut indices = [0u8; BIOME_SECTION_VOLUME];

    for (i, slot) in indices.iter_mut().enumerate() {
        let word_idx = i / entries_per_long;
        let bit_offset = (i % entries_per_long) * bits_per_entry;
        let pal_idx = data
            .get(word_idx)
            .map_or(0, |&w| ((w as u64 >> bit_offset) & mask) as usize);
        *slot = pal_idx.min(palette.len().saturating_sub(1)).min(255) as u8;
    }

    DecodedBiomeSection::Paletted { palette, indices }
}

fn nbt_scalar_to_string(tag: &NbtTag) -> Option<String> {
    match tag {
        NbtTag::String(s) => Some(s.clone()),
        NbtTag::Byte(v) => Some(v.to_string()),
        NbtTag::Short(v) => Some(v.to_string()),
        NbtTag::Int(v) => Some(v.to_string()),
        NbtTag::Long(v) => Some(v.to_string()),
        NbtTag::Float(v) => Some(v.to_string()),
        NbtTag::Double(v) => Some(v.to_string()),
        _ => None,
    }
}

// ============================================================================
// Entities `.mca` Display Entity Extraction
// ============================================================================

/// Parses Display Entities from a raw `entities/r.<rx>.<rz>.mca` buffer in parallel at
/// chunk granularity with per-worker scratch buffers.
pub fn parse_entities_region_bytes(bytes: &[u8]) -> WorldResult<Vec<ExtractedDisplayProp>> {
    let slots = collect_region_slot_payloads(bytes)?;
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    let batches: WorldResult<Vec<Vec<ExtractedDisplayProp>>> = slots
        .par_iter()
        .map_init(
            || Vec::with_capacity(64 * 1024),
            |scratch, &(compression_type, compressed)| {
                let root = decode_slot_compound(compression_type, compressed, scratch)?;
                let mut local = Vec::new();
                parse_entities_chunk_nbt(&root, &mut local);
                Ok(local)
            },
        )
        .collect();
    let mut displays = Vec::new();
    for batch in batches? {
        displays.extend(batch);
    }
    Ok(displays)
}

/// Loads and extracts Display Entities from a single `entities/r.<rx>.<rz>.mca` file.
pub fn load_entities_region_file(path: &Path) -> WorldResult<Vec<ExtractedDisplayProp>> {
    let bytes = fs::read(path)?;
    parse_entities_region_bytes(&bytes)
}

/// Loads and extracts all Display Entities from `entities_dir` in parallel via Rayon.
pub fn load_entities_dir(entities_dir: &Path) -> WorldResult<Vec<ExtractedDisplayProp>> {
    if !entities_dir.is_dir() {
        return Ok(Vec::new());
    }
    let files = collect_mca_files(entities_dir)?;
    let results: Vec<WorldResult<Vec<ExtractedDisplayProp>>> = files
        .par_iter()
        .map(|p| load_entities_region_file(p))
        .collect();

    let mut all = Vec::new();
    for res in results {
        all.extend(res?);
    }
    debug!(
        dir = %entities_dir.display(),
        entity_files = files.len(),
        displays = all.len(),
        "Loaded Anvil Display Entities"
    );
    Ok(all)
}

/// Extracts all Display Entities (`item_display`, `text_display`, `block_display`) from an
/// entities chunk root NBT compound (`{ "Position": [x, z], "Entities": [ ... ] }`).
pub fn parse_entities_chunk_nbt(root: &NbtCompound, out: &mut Vec<ExtractedDisplayProp>) {
    let Some(NbtTag::List(entities)) = root.get("Entities").or_else(|| root.get("entities")) else {
        return;
    };
    for ent_tag in entities {
        if let NbtTag::Compound(ent) = ent_tag
            && let Some(prop) = extract_display_entity(ent)
        {
            out.push(prop);
        }
    }
}

/// Extracts a single Display Entity compound if its `id` is `item_display`, `text_display`, or `block_display`.
#[must_use]
pub fn extract_display_entity(ent: &NbtCompound) -> Option<ExtractedDisplayProp> {
    let raw_id = ent.get_str("id")?;
    let entity_id = raw_id.strip_prefix("minecraft:").unwrap_or(raw_id);

    let kind = match entity_id {
        "item_display" => DisplayPropKind::Item(extract_item_display(ent)),
        "text_display" => DisplayPropKind::Text(extract_text_display(ent)),
        "block_display" => DisplayPropKind::Block(extract_block_display(ent)),
        _ => return None,
    };

    let pos = read_dvec3_list(ent.get("Pos")).unwrap_or(DVec3::ZERO);
    let (yaw, pitch) = read_rotation(ent.get("Rotation")).unwrap_or((0.0, 0.0));
    let (translation, left_rotation, scale, right_rotation) =
        parse_transformation(ent.get("transformation"));

    let view_range = get_f32(ent, "view_range").unwrap_or(1.0);
    let width = get_f32(ent, "width").unwrap_or(0.0);
    let height = get_f32(ent, "height").unwrap_or(0.0);
    let shadow_radius = get_f32(ent, "shadow_radius").unwrap_or(0.0);
    let shadow_strength = get_f32(ent, "shadow_strength").unwrap_or(1.0);
    let glow_color_override = ent.get_int("glow_color_override").filter(|&c| c != -1);

    let brightness = ent.get_compound("brightness").map(|b| {
        let block = b.get_int("block").unwrap_or(0).clamp(0, 15) as u8;
        let sky = b.get_int("sky").unwrap_or(0).clamp(0, 15) as u8;
        (block, sky)
    });

    let billboard = ent
        .get_str("billboard")
        .map_or(DisplayPropBillboard::Fixed, DisplayPropBillboard::parse);
    let interpolation_duration = ent.get_int("interpolation_duration").unwrap_or(0);
    let teleport_duration = ent.get_int("teleport_duration").unwrap_or(0);

    Some(ExtractedDisplayProp {
        kind,
        pos,
        yaw,
        pitch,
        translation,
        left_rotation,
        right_rotation,
        scale,
        view_range,
        width,
        height,
        shadow_radius,
        shadow_strength,
        glow_color_override,
        brightness,
        billboard,
        interpolation_duration,
        teleport_duration,
    })
}

fn extract_item_display(ent: &NbtCompound) -> ExtractedItemDisplay {
    let display_transform = ent.get_str("item_display").unwrap_or("none").to_owned();

    let Some(item) = ent.get_compound("item") else {
        return ExtractedItemDisplay {
            item_id: "minecraft:air".to_owned(),
            count: 0,
            item_model: None,
            custom_model_data: None,
            dyed_color: None,
            display_transform,
        };
    };

    let item_id = item.get_str("id").unwrap_or("minecraft:air").to_owned();
    let count = item
        .get_int("count")
        .or_else(|| item.get_byte("Count").map(i32::from))
        .unwrap_or(1);

    let mut item_model = None;
    let mut custom_model_data = None;
    let mut dyed_color = None;

    if let Some(comps) = item.get_compound("components") {
        item_model = comps
            .get_str("minecraft:item_model")
            .or_else(|| comps.get_str("item_model"))
            .map(str::to_owned);

        if let Some(cmd_tag) = comps
            .get("minecraft:custom_model_data")
            .or_else(|| comps.get("custom_model_data"))
        {
            custom_model_data = parse_custom_model_data(cmd_tag);
        }

        if let Some(dye_tag) = comps
            .get("minecraft:dyed_color")
            .or_else(|| comps.get("dyed_color"))
        {
            dyed_color = match dye_tag {
                NbtTag::Int(rgb) => Some(*rgb),
                NbtTag::Compound(c) => c.get_int("rgb"),
                _ => None,
            };
        }
    }

    ExtractedItemDisplay {
        item_id,
        count,
        item_model,
        custom_model_data,
        dyed_color,
        display_transform,
    }
}

fn parse_custom_model_data(tag: &NbtTag) -> Option<ExtractedCustomModelData> {
    match tag {
        NbtTag::Int(legacy) => Some(ExtractedCustomModelData {
            floats: vec![*legacy as f32],
            ..ExtractedCustomModelData::default()
        }),
        NbtTag::Float(v) => Some(ExtractedCustomModelData {
            floats: vec![*v],
            ..ExtractedCustomModelData::default()
        }),
        NbtTag::Compound(c) => {
            let floats = match c.get("floats") {
                Some(NbtTag::List(items)) => items.iter().filter_map(nbt_as_f32).collect(),
                _ => Vec::new(),
            };
            let flags = match c.get("flags") {
                Some(NbtTag::List(items)) => items
                    .iter()
                    .filter_map(|t| match t {
                        NbtTag::Byte(b) => Some(*b != 0),
                        NbtTag::Int(i) => Some(*i != 0),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let strings = match c.get("strings") {
                Some(NbtTag::List(items)) => items
                    .iter()
                    .filter_map(|t| match t {
                        NbtTag::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let colors = match c.get("colors") {
                Some(NbtTag::List(items)) => items
                    .iter()
                    .filter_map(|t| match t {
                        NbtTag::Int(i) => Some(*i),
                        _ => None,
                    })
                    .collect(),
                Some(NbtTag::IntArray(arr)) => arr.clone(),
                _ => Vec::new(),
            };
            Some(ExtractedCustomModelData {
                floats,
                flags,
                strings,
                colors,
            })
        }
        _ => None,
    }
}

fn extract_text_display(ent: &NbtCompound) -> ExtractedTextDisplay {
    let text = match ent.get("text") {
        Some(NbtTag::String(s)) => s.clone(),
        Some(tag) => nbt_to_json_value(tag).to_string(),
        None => String::new(),
    };
    let line_width = ent.get_int("line_width").unwrap_or(200);
    let background = ent.get_int("background").unwrap_or(0x4000_0000);
    let text_opacity = ent.get_byte("text_opacity").unwrap_or(-1);
    let shadow = ent.get_bool("shadow").unwrap_or(false);
    let see_through = ent.get_bool("see_through").unwrap_or(false);
    let default_background = ent.get_bool("default_background").unwrap_or(false);
    let alignment = ent.get_str("alignment").unwrap_or("center").to_owned();

    ExtractedTextDisplay {
        text,
        line_width,
        background,
        text_opacity,
        shadow,
        see_through,
        default_background,
        alignment,
    }
}

fn extract_block_display(ent: &NbtCompound) -> ExtractedBlockDisplay {
    if let Some(bs_tag) = ent.get("block_state")
        && let Some((name, props)) = parse_palette_entry(bs_tag)
    {
        let prop_refs: Vec<(&str, &str)> = props
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let state_id = match resolve_block_state_id(&name, &prop_refs) {
            Some(id) => id,
            None => {
                warn!(block = %name, ?props, "Unknown block in BlockDisplay; falling back to air");
                0
            }
        };
        return ExtractedBlockDisplay {
            block_name: name,
            properties: props,
            block_state_id: state_id,
        };
    }

    ExtractedBlockDisplay {
        block_name: "minecraft:air".to_owned(),
        properties: Vec::new(),
        block_state_id: 0,
    }
}

fn nbt_to_json_value(tag: &NbtTag) -> serde_json::Value {
    match tag {
        NbtTag::Byte(v) => serde_json::Value::from(*v),
        NbtTag::Short(v) => serde_json::Value::from(*v),
        NbtTag::Int(v) => serde_json::Value::from(*v),
        NbtTag::Long(v) => serde_json::Value::from(*v),
        NbtTag::Float(v) => serde_json::json!(*v),
        NbtTag::Double(v) => serde_json::json!(*v),
        NbtTag::String(s) => serde_json::Value::String(s.clone()),
        NbtTag::ByteArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|&v| serde_json::Value::from(v)).collect())
        }
        NbtTag::IntArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|&v| serde_json::Value::from(v)).collect())
        }
        NbtTag::LongArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|&v| serde_json::Value::from(v)).collect())
        }
        NbtTag::List(items) => {
            serde_json::Value::Array(items.iter().map(nbt_to_json_value).collect())
        }
        NbtTag::Compound(c) => {
            let mut map = serde_json::Map::with_capacity(c.len());
            for (k, v) in c.entries() {
                map.insert(k.clone(), nbt_to_json_value(v));
            }
            serde_json::Value::Object(map)
        }
    }
}

// ============================================================================
// Display Transformation Parsing & 4x4 Matrix SVD Decomposition
// ============================================================================

fn parse_transformation(tag: Option<&NbtTag>) -> (Vec3, Quat, Vec3, Quat) {
    match tag {
        Some(NbtTag::Compound(c)) => {
            let translation = read_vec3_list(c.get("translation")).unwrap_or(Vec3::ZERO);
            let left_rotation = read_quat_tag(c.get("left_rotation")).unwrap_or(Quat::IDENTITY);
            let scale = read_vec3_list(c.get("scale")).unwrap_or(Vec3::ONE);
            let right_rotation = read_quat_tag(c.get("right_rotation")).unwrap_or(Quat::IDENTITY);
            (translation, left_rotation, scale, right_rotation)
        }
        Some(NbtTag::List(items)) if items.len() == 16 => {
            let mut m = [0.0f32; 16];
            for (dst, src) in m.iter_mut().zip(items.iter()) {
                *dst = nbt_as_f32(src).unwrap_or(0.0);
            }
            decompose_transformation_matrix(m)
        }
        _ => (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE, Quat::IDENTITY),
    }
}

/// Decomposes a row-major 4x4 affine transformation matrix (Mojang `Transformation` NBT list format)
/// into `(translation, left_rotation, scale, right_rotation)` such that `M ≈ T * L * diag(S) * R`.
#[must_use]
pub fn decompose_transformation_matrix(m: [f32; 16]) -> (Vec3, Quat, Vec3, Quat) {
    // Row-major layout:
    // [ m0  m1  m2  m3  ]
    // [ m4  m5  m6  m7  ]
    // [ m8  m9  m10 m11 ]
    // [ m12 m13 m14 m15 ]
    let inv_w = if m[15].abs() > 1e-6 { 1.0 / m[15] } else { 1.0 };
    let translation = Vec3::new(m[3] * inv_w, m[7] * inv_w, m[11] * inv_w);

    // Upper-left 3x3 matrix in column-major Mat3 representation:
    let a = Mat3::from_cols(
        Vec3::new(m[0] * inv_w, m[4] * inv_w, m[8] * inv_w),
        Vec3::new(m[1] * inv_w, m[5] * inv_w, m[9] * inv_w),
        Vec3::new(m[2] * inv_w, m[6] * inv_w, m[10] * inv_w),
    );

    let (u, s, v_t) = svd_3x3(a);
    let left_rot = Quat::from_mat3(&u).normalize();
    let right_rot = Quat::from_mat3(&v_t).normalize();
    (translation, left_rot, s, right_rot)
}

/// Computes signed 3x3 SVD `A = U * diag(S) * V^T` where `det(U) = +1`, `det(V^T) = +1`,
/// and any reflection sign is folded into `S` (matching Mojang `MatrixUtil.svdDecompose`).
fn svd_3x3(a: Mat3) -> (Mat3, Vec3, Mat3) {
    // Symmetric matrix G = A^T * A.
    let g = a.transpose() * a;
    let mut g_arr = [
        [g.x_axis.x, g.y_axis.x, g.z_axis.x],
        [g.x_axis.y, g.y_axis.y, g.z_axis.y],
        [g.x_axis.z, g.y_axis.z, g.z_axis.z],
    ];
    let mut v_arr = [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    // Cyclic Jacobi diagonalization of 3x3 symmetric G (10 sweeps converges to f32 precision).
    for _ in 0..10 {
        for &(p, q) in &[(0usize, 1usize), (0, 2), (1, 2)] {
            let apq = g_arr[p][q];
            if apq.abs() < 1e-10 {
                continue;
            }
            let app = g_arr[p][p];
            let aqq = g_arr[q][q];
            let tau = (aqq - app) / (2.0 * apq);
            let t = if tau >= 0.0 {
                1.0 / (tau + (1.0 + tau * tau).sqrt())
            } else {
                -1.0 / (-tau + (1.0 + tau * tau).sqrt())
            };
            let c = 1.0 / (1.0 + t * t).sqrt();
            let s = t * c;

            // Update G = J^T * G * J
            g_arr[p][p] = app - t * apq;
            g_arr[q][q] = aqq + t * apq;
            g_arr[p][q] = 0.0;
            g_arr[q][p] = 0.0;

            let r = 3 - p - q;
            let arp = g_arr[r][p];
            let arq = g_arr[r][q];
            g_arr[r][p] = c * arp - s * arq;
            g_arr[p][r] = g_arr[r][p];
            g_arr[r][q] = s * arp + c * arq;
            g_arr[q][r] = g_arr[r][q];

            // Accumulate V = V * J
            for row in &mut v_arr {
                let vp = row[p];
                let vq = row[q];
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }
    }

    let mut v = Mat3::from_cols(
        Vec3::new(v_arr[0][0], v_arr[1][0], v_arr[2][0]),
        Vec3::new(v_arr[0][1], v_arr[1][1], v_arr[2][1]),
        Vec3::new(v_arr[0][2], v_arr[1][2], v_arr[2][2]),
    );
    if v.determinant() < 0.0 {
        v.z_axis = -v.z_axis;
    }

    // B = A * V = U * diag(S). Columns of B are scaled orthonormal columns of U.
    let b = a * v;
    let mut s = Vec3::new(b.x_axis.length(), b.y_axis.length(), b.z_axis.length());

    let mut u0 = if s.x > 1e-6 { b.x_axis / s.x } else { Vec3::X };
    let mut u1 = if s.y > 1e-6 {
        let proj = b.y_axis - u0 * b.y_axis.dot(u0);
        if proj.length_squared() > 1e-12 {
            proj.normalize()
        } else {
            any_perpendicular(u0)
        }
    } else {
        any_perpendicular(u0)
    };
    u0 = u0.normalize_or(Vec3::X);
    u1 = (u1 - u0 * u1.dot(u0)).normalize_or(any_perpendicular(u0));
    let mut u2 = u0.cross(u1).normalize_or(Vec3::Z);

    // Ensure signs match B columns (handling reflections cleanly via signed scale).
    if b.x_axis.dot(u0) < 0.0 {
        s.x = -s.x;
    }
    if b.y_axis.dot(u1) < 0.0 {
        s.y = -s.y;
    }
    if b.z_axis.dot(u2) < 0.0 {
        s.z = -s.z;
    }

    let mut u = Mat3::from_cols(u0, u1, u2);
    if u.determinant() < 0.0 {
        u2 = -u2;
        u.z_axis = u2;
        s.z = -s.z;
    }

    (u, s, v.transpose())
}

fn any_perpendicular(v: Vec3) -> Vec3 {
    let ref_axis = if v.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    v.cross(ref_axis).normalize_or(Vec3::Y)
}

fn read_dvec3_list(tag: Option<&NbtTag>) -> Option<DVec3> {
    let NbtTag::List(items) = tag? else {
        return None;
    };
    if items.len() < 3 {
        return None;
    }
    Some(DVec3::new(
        nbt_as_f64(&items[0])?,
        nbt_as_f64(&items[1])?,
        nbt_as_f64(&items[2])?,
    ))
}

fn read_vec3_list(tag: Option<&NbtTag>) -> Option<Vec3> {
    let NbtTag::List(items) = tag? else {
        return None;
    };
    if items.len() < 3 {
        return None;
    }
    Some(Vec3::new(
        nbt_as_f32(&items[0])?,
        nbt_as_f32(&items[1])?,
        nbt_as_f32(&items[2])?,
    ))
}

fn read_quat_tag(tag: Option<&NbtTag>) -> Option<Quat> {
    match tag? {
        NbtTag::List(items) if items.len() >= 4 => {
            let x = nbt_as_f32(&items[0])?;
            let y = nbt_as_f32(&items[1])?;
            let z = nbt_as_f32(&items[2])?;
            let w = nbt_as_f32(&items[3])?;
            let q = Quat::from_xyzw(x, y, z, w);
            Some(if q.length_squared() > 1e-12 {
                q.normalize()
            } else {
                Quat::IDENTITY
            })
        }
        NbtTag::Compound(c) => {
            let angle = get_f32(c, "angle")?;
            let axis = read_vec3_list(c.get("axis"))?.normalize_or(Vec3::Y);
            Some(Quat::from_axis_angle(axis, angle))
        }
        _ => None,
    }
}

fn read_rotation(tag: Option<&NbtTag>) -> Option<(f32, f32)> {
    let NbtTag::List(items) = tag? else {
        return None;
    };
    if items.len() < 2 {
        return None;
    }
    Some((nbt_as_f32(&items[0])?, nbt_as_f32(&items[1])?))
}

fn get_f32(c: &NbtCompound, key: &str) -> Option<f32> {
    c.get(key).and_then(nbt_as_f32)
}

fn nbt_as_f32(tag: &NbtTag) -> Option<f32> {
    match tag {
        NbtTag::Float(v) => Some(*v),
        NbtTag::Double(v) => Some(*v as f32),
        NbtTag::Int(v) => Some(*v as f32),
        NbtTag::Short(v) => Some(f32::from(*v)),
        NbtTag::Byte(v) => Some(f32::from(*v)),
        NbtTag::Long(v) => Some(*v as f32),
        _ => None,
    }
}

fn nbt_as_f64(tag: &NbtTag) -> Option<f64> {
    match tag {
        NbtTag::Double(v) => Some(*v),
        NbtTag::Float(v) => Some(f64::from(*v)),
        NbtTag::Int(v) => Some(f64::from(*v)),
        NbtTag::Short(v) => Some(f64::from(*v)),
        NbtTag::Byte(v) => Some(f64::from(*v)),
        NbtTag::Long(v) => Some(*v as f64),
        _ => None,
    }
}

fn collect_mca_files(dir: &Path) -> WorldResult<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mca"))
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Helper to build a chunk NBT compound with arbitrary sections for testing.
#[must_use]
pub fn world_y_to_section_index(world_y: i32) -> Option<usize> {
    let idx = ((world_y - MIN_Y) >> 4) as isize;
    if idx >= 0 && (idx as usize) < SECTION_COUNT {
        Some(idx as usize)
    } else {
        None
    }
}
