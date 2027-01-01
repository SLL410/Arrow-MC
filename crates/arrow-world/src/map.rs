//! Dimension loader, chunk wire pre-encoder, and walkable lit demo courtyard builder.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use arrow_protocol::framing::{Flate2Compressor, PacketFramer};
use arrow_protocol::packets::ClientboundPacket;
use arrow_protocol::packets::chunk::{
    BiomePalette, BlockEntityData, BlockStatePalette, ChunkPacketData, ChunkSectionData,
    HeightmapType, LightUpdateData,
};
use arrow_protocol::types::{BitSet, PacketReader};
use bytes::{Bytes, BytesMut};
use rayon::prelude::*;
use tracing::{info, warn};

use crate::anvil::{
    DecodedBiomeSection, DecodedBlockSection, DecodedChunk, ExtractedDisplayProp,
    load_entities_dir, load_region_dir,
};
use crate::block_props::resolve_block_state_id;
use crate::collision::{ChunkCollisionData, WorldCollisionGrid};
use crate::heightmap::ChunkHeightmaps;
use crate::light::{ChunkLightData, bake_world_lighting};
use crate::types::{BIOME_SECTION_VOLUME, SECTION_COUNT, SECTION_VOLUME, WorldError, WorldResult};

/// A fully loaded, lit, and pre-encoded immutable dimension ready for zero-copy streaming.
#[derive(Debug, Clone)]
pub struct LoadedDimension {
    /// Pre-encoded framed S2C `LevelChunkWithLight` wire packets keyed by `(chunk_x, chunk_z)`.
    pub chunks: HashMap<(i32, i32), Arc<Bytes>>,
    /// Immutable compact collision & raycast grid shared by players, mobs, and combat LOS.
    pub collision: Arc<WorldCollisionGrid>,
    /// Static Display Entities extracted from `entities/*.mca` (and inline chunk entities).
    pub displays: Vec<ExtractedDisplayProp>,
    /// Block entities extracted from Anvil chunks, keyed by `(chunk_x, chunk_z)`.
    pub block_entities: HashMap<(i32, i32), Vec<BlockEntityData>>,
    /// Compression threshold used when pre-encoding `chunks` (`None` = uncompressed).
    pub compression_threshold: Option<usize>,
}

impl LoadedDimension {
    /// Number of pre-encoded chunks in this dimension.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Retrieves a zero-copy `Arc<Bytes>` handle to a pre-encoded chunk packet.
    #[must_use]
    pub fn get_chunk(&self, chunk_x: i32, chunk_z: i32) -> Option<Arc<Bytes>> {
        self.chunks.get(&(chunk_x, chunk_z)).cloned()
    }

    /// Returns the extracted block entities for chunk `(chunk_x, chunk_z)`.
    #[must_use]
    pub fn chunk_block_entities(&self, chunk_x: i32, chunk_z: i32) -> &[BlockEntityData] {
        self.block_entities
            .get(&(chunk_x, chunk_z))
            .map_or(&[], Vec::as_slice)
    }

    /// Total number of extracted block entities across all chunks in this dimension.
    #[must_use]
    pub fn block_entity_count(&self) -> usize {
        self.block_entities.values().map(Vec::len).sum()
    }

    /// Total encoded wire bytes across all cached chunk packets.
    #[must_use]
    pub fn total_chunk_bytes(&self) -> usize {
        self.chunks.values().map(|b| b.len()).sum()
    }

    /// Re-frames every pre-encoded chunk packet for connections negotiated at `threshold`.
    ///
    /// Chunk frames are streamed verbatim, so a dimension baked at a different threshold than the
    /// listener's would be rejected by every client. Packet bodies are carried over unchanged.
    pub fn reframed(&self, threshold: Option<usize>) -> WorldResult<Self> {
        let mut source: PacketFramer<Flate2Compressor> = PacketFramer::new();
        source.set_compression_threshold(self.compression_threshold);
        let mut target: PacketFramer<Flate2Compressor> = PacketFramer::new();
        target.set_compression_threshold(threshold);
        let entries: Vec<(&(i32, i32), &Arc<Bytes>)> = self.chunks.iter().collect();
        let chunks = entries
            .par_iter()
            .map(|&(&(cx, cz), frame)| {
                let packet = source
                    .try_decode_frame(&mut BytesMut::from(frame.as_ref().as_ref()))?
                    .ok_or_else(|| WorldError::InvalidChunkNbt {
                        cx,
                        cz,
                        reason: "pre-encoded chunk frame is truncated".to_owned(),
                    })?;
                let mut out = BytesMut::with_capacity(frame.len());
                target.encode_raw(packet.id, &packet.payload, &mut out)?;
                Ok(((cx, cz), Arc::new(out.freeze())))
            })
            .collect::<WorldResult<HashMap<_, _>>>()?;
        Ok(Self {
            chunks,
            collision: Arc::clone(&self.collision),
            displays: self.displays.clone(),
            block_entities: self.block_entities.clone(),
            compression_threshold: threshold,
        })
    }
}

/// Loads an Anvil dimension directory (`dir/region/*.mca` + optional `dir/entities/*.mca`)
/// in parallel via Rayon, computes heightmaps and offline SkyLight/BlockLight, builds the
/// collision grid, and pre-encodes every chunk once via `arrow-protocol`.
pub fn load_anvil_dimension(
    dir: &Path,
    biome_registry_map: &HashMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<LoadedDimension> {
    let region_dir = {
        let sub = dir.join("region");
        if sub.is_dir() { sub } else { dir.to_path_buf() }
    };
    let entities_dir = dir.join("entities");

    let (chunks_res, entities_res) = rayon::join(
        || load_region_dir(&region_dir),
        || load_entities_dir(&entities_dir),
    );
    let chunks = chunks_res?;
    let displays = entities_res?;

    let loaded =
        bake_decoded_dimension(chunks, displays, biome_registry_map, compression_threshold)?;
    info!(
        dir = %dir.display(),
        chunks = loaded.chunk_count(),
        displays = loaded.displays.len(),
        chunk_bytes = loaded.total_chunk_bytes(),
        "Loaded and baked Anvil dimension"
    );
    Ok(loaded)
}

/// Computes heightmaps, offline Sky/Block light, collision grid, and pre-encoded wire packets
/// from an in-memory map of [`DecodedChunk`]s.
pub fn bake_decoded_dimension(
    chunks: HashMap<(i32, i32), DecodedChunk>,
    mut displays: Vec<ExtractedDisplayProp>,
    biome_registry_map: &HashMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<LoadedDimension> {
    // Merge any inline display entities and preserve extracted block entities per chunk.
    let mut block_entities: HashMap<(i32, i32), Vec<BlockEntityData>> = HashMap::new();
    for (&coord, chunk) in &chunks {
        if !chunk.inline_displays.is_empty() {
            displays.extend(chunk.inline_displays.iter().cloned());
        }
        if !chunk.block_entities.is_empty() {
            block_entities.insert(coord, chunk.block_entities.clone());
        }
    }

    // 1. Offline SkyLight & BlockLight baking (Rayon Phase 1 + cross-chunk border BFS Phase 2).
    let baked_light = bake_world_lighting(&chunks);

    // 2. Build immutable compact collision grid.
    let collision = Arc::new(WorldCollisionGrid::from_decoded_chunks(&chunks));

    // 3. Compute heightmaps and pre-encode framed LevelChunkWithLight packets in parallel,
    //    reusing per-worker PacketFramer and precomputed biome registry sizing.
    let default_biome_id = resolve_biome_id("minecraft:plains", biome_registry_map, 0);
    let biome_registry_size = biome_registry_map
        .values()
        .copied()
        .max()
        .map_or(64usize, |max_id| (max_id.max(0) as usize) + 1)
        .max(biome_registry_map.len())
        .max(1);
    let chunk_entries: Vec<(&(i32, i32), &DecodedChunk)> = chunks.iter().collect();
    let encoded_chunks: HashMap<(i32, i32), Arc<Bytes>> = chunk_entries
        .par_iter()
        .map_init(
            || {
                let mut framer: PacketFramer<Flate2Compressor> = PacketFramer::new();
                framer.set_compression_threshold(compression_threshold);
                framer
            },
            |framer, &(&(cx, cz), chunk)| {
                let heightmaps = ChunkHeightmaps::compute(chunk);
                let light = &baked_light[&(cx, cz)];
                let packet_bytes = encode_chunk_packet_with_framer(
                    chunk,
                    &heightmaps,
                    light,
                    biome_registry_map,
                    default_biome_id,
                    biome_registry_size,
                    framer,
                )?;
                Ok(((cx, cz), Arc::new(packet_bytes)))
            },
        )
        .collect::<WorldResult<HashMap<_, _>>>()?;

    Ok(LoadedDimension {
        chunks: encoded_chunks,
        collision,
        displays,
        block_entities,
        compression_threshold,
    })
}

/// Bakes a single dynamically generated [`DecodedChunk`] into its framed S2C
/// `LevelChunkWithLight` wire packet, compact [`ChunkCollisionData`], and extracted block
/// entities so on-demand worldgen shares the exact same authority as startup chunks.
pub fn bake_single_decoded_chunk(
    chunk: &DecodedChunk,
    biome_registry_map: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<(Arc<Bytes>, ChunkCollisionData, Vec<BlockEntityData>)> {
    let single = std::iter::once(((chunk.chunk_x, chunk.chunk_z), chunk.clone())).collect();
    let baked_light = bake_world_lighting(&single);
    let light = baked_light
        .get(&(chunk.chunk_x, chunk.chunk_z))
        .cloned()
        .unwrap_or_default();
    let wire_light = LightUpdateData {
        sky_y_mask: bitset_from_u64(light.sky_y_mask),
        block_y_mask: bitset_from_u64(light.block_y_mask),
        empty_sky_y_mask: bitset_from_u64(light.empty_sky_y_mask),
        empty_block_y_mask: bitset_from_u64(light.empty_block_y_mask),
        sky_updates: light.sky_update_arrays(),
        block_updates: light.block_update_arrays(),
    };
    let collision = ChunkCollisionData::from_decoded_chunk(chunk);
    let packet_bytes = encode_decoded_chunk_with_light_btree(
        chunk,
        wire_light,
        biome_registry_map,
        compression_threshold,
        None,
        0..SECTION_COUNT,
    )?;
    Ok((packet_bytes, collision, chunk.block_entities.clone()))
}

/// Dimension/profile, biome, and transport context for live chunk encoding.
pub struct MutableChunkEncodeOptions<'a> {
    pub profile: arrow_protocol::packets::play_s2c_world_blocks::LightProfile,
    /// Retained input: live encoding preserves biome palettes from the base
    /// frame, rather than substituting these optional decoded sections.
    pub biome_sections: Option<&'a [DecodedBiomeSection]>,
    pub biome_registry_map: &'a BTreeMap<String, i32>,
    pub compression_threshold: Option<usize>,
}

/// Rebuilds a framed S2C `LevelChunkWithLight` wire packet directly from a live
/// [`crate::mutable::MutableDimensionLayer`] and freshly computed protocol [`LightUpdateData`]
/// so cached chunk frames reflect post-edit block mutations and BFS lighting.
pub fn encode_mutable_chunk_with_light(
    layer: &crate::mutable::MutableDimensionLayer,
    chunk_x: i32,
    chunk_z: i32,
    light: LightUpdateData,
    options: MutableChunkEncodeOptions<'_>,
) -> WorldResult<Arc<Bytes>> {
    let MutableChunkEncodeOptions {
        profile,
        biome_sections: _,
        biome_registry_map,
        compression_threshold,
    } = options;
    let invalid = |reason: &str| WorldError::InvalidChunkNbt {
        cx: chunk_x,
        cz: chunk_z,
        reason: reason.into(),
    };
    let start = profile
        .section_min_y
        .checked_sub(crate::types::MIN_SECTION_Y)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| invalid("physical profile below storage"))?;
    let end = start
        .checked_add(usize::from(profile.section_count))
        .filter(|&n| n <= SECTION_COUNT)
        .ok_or_else(|| invalid("physical profile exceeds storage"))?;
    if start >= end {
        return Err(invalid("empty physical profile"));
    }
    let native_light = arrow_protocol::packets::play_s2c_world_blocks::LightUpdateData {
        sky_y_mask: light.sky_y_mask.clone(),
        block_y_mask: light.block_y_mask.clone(),
        empty_sky_y_mask: light.empty_sky_y_mask.clone(),
        empty_block_y_mask: light.empty_block_y_mask.clone(),
        sky_updates: light.sky_updates.clone(),
        block_updates: light.block_updates.clone(),
    };
    native_light.validate(profile)?;
    let mut chunk = DecodedChunk::empty(chunk_x, chunk_z);
    // Preserve the actual loaded biome registry IDs (including custom maps).
    let base = layer
        .chunk_packet(chunk_x, chunk_z)
        .ok_or_else(|| WorldError::InvalidChunkNbt {
            cx: chunk_x,
            cz: chunk_z,
            reason: "missing base frame".into(),
        })?;
    let original =
        original_chunk_biomes(&base, chunk_x, chunk_z, layer.base().compression_threshold)?;
    // Existing decoded Anvil storage is a padded -64..319 container.
    // A native 16-section frame is also accepted, preserving its real IDs.
    let biome_palettes = if original.len() == SECTION_COUNT {
        original[start..end].to_vec()
    } else if original.len() == end - start {
        original
    } else {
        return Err(invalid(
            "base frame sections do not match physical dimension",
        ));
    };
    let base_x = chunk_x * 16;
    let base_z = chunk_z * 16;
    for (sec_idx, section) in chunk.sections.iter_mut().enumerate() {
        let base_y = crate::types::MIN_Y + (sec_idx as i32) * 16;
        if !(start..end).contains(&sec_idx) {
            for ly in 0..16i32 {
                for lz in 0..16i32 {
                    for lx in 0..16i32 {
                        let raw = layer.get_block_state(base_x + lx, base_y + ly, base_z + lz);
                        if !crate::block_props::official_block_physics_26_3(raw)
                            .is_some_and(|p| p.is_air())
                        {
                            return Err(invalid("non-air terrain outside physical dimension"));
                        }
                    }
                }
            }
            continue;
        }
        let first = layer.get_block_state(base_x, base_y, base_z);
        let mut uniform = true;
        let mut dense = Box::new([0u32; SECTION_VOLUME]);
        for ly in 0..16usize {
            let wy = base_y + ly as i32;
            for lz in 0..16usize {
                let wz = base_z + lz as i32;
                for lx in 0..16usize {
                    let st = layer.get_block_state(base_x + lx as i32, wy, wz);
                    if st != first {
                        uniform = false;
                    }
                    dense[(ly << 8) | (lz << 4) | lx] = st;
                }
            }
        }
        section.blocks = if uniform {
            DecodedBlockSection::Uniform(first)
        } else {
            DecodedBlockSection::Dense(dense)
        };
    }
    layer
        .chunk_collision_ref(chunk_x, chunk_z)
        .ok_or_else(|| WorldError::InvalidChunkNbt {
            cx: chunk_x,
            cz: chunk_z,
            reason: "missing base collision".into(),
        })?;
    // The common wire encoder below validates every current row against
    // the reconstructed live section and real physical range.
    chunk.block_entities = layer.block_entities(chunk_x, chunk_z).to_vec();
    encode_decoded_chunk_with_light_btree(
        &chunk,
        light,
        biome_registry_map,
        compression_threshold,
        Some(&biome_palettes),
        start..end,
    )
}

/// Extract unchanged native biome paletted containers from the actual
/// 26.3 framed column. The fixed-sized non-spanning long arrays have no
/// additional VarInt length. Reject unexpected dimension heights and IDs.
fn original_chunk_biomes(
    frame: &[u8],
    cx: i32,
    cz: i32,
    compression: Option<usize>,
) -> WorldResult<Vec<BiomePalette>> {
    let invalid = |reason: &str| WorldError::InvalidChunkNbt {
        cx,
        cz,
        reason: reason.into(),
    };
    let mut framer: PacketFramer<Flate2Compressor> = PacketFramer::new();
    framer.set_compression_threshold(compression);
    let mut bytes = BytesMut::from(frame);
    let raw = framer
        .try_decode_frame(&mut bytes)?
        .ok_or_else(|| invalid("truncated base chunk frame"))?;
    if !bytes.is_empty() || raw.id != <ChunkPacketData as ClientboundPacket>::PACKET_ID {
        return Err(invalid("unexpected base frame"));
    }
    let mut r = PacketReader::new(&raw.payload);
    if r.read_i32()? != cx || r.read_i32()? != cz {
        return Err(invalid("base chunk coordinates differ"));
    }
    let heightmaps =
        usize::try_from(r.read_varint()?).map_err(|_| invalid("negative heightmap count"))?;
    if heightmaps > 16 {
        return Err(invalid("invalid heightmap count"));
    }
    for _ in 0..heightmaps {
        r.read_varint()?;
        let longs =
            usize::try_from(r.read_varint()?).map_err(|_| invalid("negative heightmap length"))?;
        if longs > 256 {
            return Err(invalid("heightmap length exceeds column"));
        }
        r.read_bytes(longs * 8)?;
    }
    let mut sections = PacketReader::new(
        r.read_prefixed_bytes(arrow_protocol::packets::chunk::MAX_CHUNK_SECTION_BUFFER_BYTES)?,
    );
    let mut result = Vec::with_capacity(SECTION_COUNT);
    while !sections.is_empty() {
        if result.len() >= SECTION_COUNT {
            return Err(invalid("base frame has too many sections"));
        }
        for _ in 0..2 {
            if !(0..=4096).contains(&sections.read_i16()?) {
                return Err(invalid("section count out of bounds"));
            }
        }
        let bits = sections.read_u8()?;
        match bits {
            0 => {
                if sections.read_varint()? < 0 {
                    return Err(invalid("negative block ID"));
                }
            }
            4..=32 => {
                if bits <= 8 {
                    let n = usize::try_from(sections.read_varint()?)
                        .map_err(|_| invalid("negative block palette length"))?;
                    if n == 0 || n > (1usize << bits) {
                        return Err(invalid("block palette size out of bounds"));
                    }
                    for _ in 0..n {
                        if sections.read_varint()? < 0 {
                            return Err(invalid("negative block palette ID"));
                        }
                    }
                }
                sections.read_bytes(SECTION_VOLUME.div_ceil(64 / usize::from(bits)) * 8)?;
            }
            _ => return Err(invalid("invalid block container bits")),
        }
        let bits = sections.read_u8()?;
        let biome = match bits {
            0 => {
                let id = sections.read_varint()?;
                if id < 0 {
                    return Err(invalid("negative biome ID"));
                }
                BiomePalette::SingleValue(id)
            }
            1..=32 => {
                let palette = if bits <= 3 {
                    let n = usize::try_from(sections.read_varint()?)
                        .map_err(|_| invalid("negative biome palette length"))?;
                    if n == 0 || n > (1usize << bits) {
                        return Err(invalid("biome palette size out of bounds"));
                    }
                    let mut ids = Vec::with_capacity(n);
                    for _ in 0..n {
                        let id = sections.read_varint()?;
                        if id < 0 {
                            return Err(invalid("negative biome palette ID"));
                        }
                        ids.push(id);
                    }
                    Some(ids)
                } else {
                    None
                };
                let per_word = 64 / usize::from(bits);
                let data = (0..BIOME_SECTION_VOLUME.div_ceil(per_word))
                    .map(|_| sections.read_u64())
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(palette) = palette {
                    let mask = (1u64 << bits) - 1;
                    for i in 0..BIOME_SECTION_VOLUME {
                        if ((data[i / per_word] >> ((i % per_word) * usize::from(bits))) & mask)
                            >= palette.len() as u64
                        {
                            return Err(invalid("biome palette index out of bounds"));
                        }
                    }
                    BiomePalette::Indirect {
                        bits_per_entry: bits,
                        palette,
                        data,
                    }
                } else {
                    BiomePalette::Direct {
                        bits_per_entry: bits,
                        data,
                    }
                }
            }
            _ => return Err(invalid("invalid biome container bits")),
        };
        result.push(biome);
    }
    if !sections.is_empty() {
        return Err(invalid(
            "unexpected trailing section data or dimension height",
        ));
    }
    Ok(result)
}

/// Both initial and rebuilt frames share the actual state/type boundary.
fn current_public_block_entities(
    chunk: &DecodedChunk,
    section_range: std::ops::Range<usize>,
) -> Vec<BlockEntityData> {
    let mut seen = std::collections::BTreeSet::new();
    chunk
        .block_entities
        .iter()
        .filter_map(|row| {
            let y = i32::from(row.y);
            let section = usize::try_from(y.div_euclid(16) - crate::types::MIN_SECTION_Y).ok()?;
            if row.local_x >= 16 || row.local_z >= 16 || !section_range.contains(&section) {
                return None;
            }
            let state = chunk.get_block(usize::from(row.local_x), y, usize::from(row.local_z));
            if crate::mutable::block_entity_type_for_state(state) != Some(row.block_entity_type)
                || !seen.insert((row.local_x, row.y, row.local_z))
            {
                return None;
            }
            Some(crate::mutable::public_block_entity_row(row))
        })
        .collect()
}

fn encode_decoded_chunk_with_light_btree(
    chunk: &DecodedChunk,
    light: LightUpdateData,
    biome_registry_map: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    original_biomes: Option<&[BiomePalette]>,
    section_range: std::ops::Range<usize>,
) -> WorldResult<Arc<Bytes>> {
    let heightmaps = ChunkHeightmaps::compute(chunk);
    let default_biome_id = resolve_biome_id_btree("minecraft:plains", biome_registry_map, 0);
    let biome_registry_size = biome_registry_map
        .values()
        .copied()
        .max()
        .map_or(64usize, |max_id| (max_id.max(0) as usize) + 1)
        .max(biome_registry_map.len())
        .max(1);

    let mut sections = Vec::with_capacity(SECTION_COUNT);
    for (index, sec) in chunk.sections[section_range.clone()].iter().enumerate() {
        let (non_empty_block_count, fluid_count) = sec.blocks.non_empty_and_fluid_counts();
        let block_states = match &sec.blocks {
            DecodedBlockSection::Uniform(id) => BlockStatePalette::SingleValue(*id as i32),
            DecodedBlockSection::Dense(arr) => {
                let mut states_i32 = [0i32; SECTION_VOLUME];
                for (dst, &src) in states_i32.iter_mut().zip(arr.iter()) {
                    *dst = src as i32;
                }
                BlockStatePalette::from_states(&states_i32)
            }
        };
        let biomes = if let Some(original) = original_biomes {
            original[index].clone()
        } else {
            match &sec.biomes {
                DecodedBiomeSection::Uniform(name) => BiomePalette::SingleValue(
                    resolve_biome_id_btree(name, biome_registry_map, default_biome_id),
                ),
                DecodedBiomeSection::Paletted { palette, indices } => {
                    let mut arr = [default_biome_id; BIOME_SECTION_VOLUME];
                    for (dst, &pidx) in arr.iter_mut().zip(indices.iter()) {
                        let name = palette
                            .get(usize::from(pidx))
                            .map_or("minecraft:plains", String::as_str);
                        *dst = resolve_biome_id_btree(name, biome_registry_map, default_biome_id);
                    }
                    BiomePalette::from_biomes(&arr, biome_registry_size)
                }
            }
        };
        sections.push(ChunkSectionData {
            non_empty_block_count,
            fluid_count,
            block_states,
            biomes,
        });
    }

    // Heightmaps use offsets relative to the real physical minimum.
    // Storage padding was validated as air before projection.
    let physical_height = (section_range.len() * 16) as u32;
    let offset = (section_range.start * 16) as u32;
    let pack = |longs: &[u64]| {
        let heights = std::array::from_fn(|i| {
            let packed = u32::from(crate::heightmap::unpack_heightmap_9bit(
                longs,
                i % 16,
                i / 16,
            ));
            packed.saturating_sub(offset)
        });
        arrow_protocol::packets::chunk::pack_heightmap(&heights, physical_height)
    };
    let wire_heightmaps = vec![
        (HeightmapType::WorldSurface, pack(&heightmaps.world_surface)),
        (
            HeightmapType::MotionBlocking,
            pack(&heightmaps.motion_blocking),
        ),
        (
            HeightmapType::MotionBlockingNoLeaves,
            pack(&heightmaps.motion_blocking_no_leaves),
        ),
    ];

    let packet = ChunkPacketData {
        chunk_x: chunk.chunk_x,
        chunk_z: chunk.chunk_z,
        heightmaps: wire_heightmaps,
        sections,
        block_entities: current_public_block_entities(chunk, section_range),
        light,
    };
    let mut framer: PacketFramer<Flate2Compressor> = PacketFramer::new();
    framer.set_compression_threshold(compression_threshold);
    let encoded = framer.encode_to_encoded(&packet)?;
    Ok(Arc::new(encoded.into_bytes()))
}

/// Encodes a single decoded chunk + computed heightmaps + baked light into a framed S2C
/// `minecraft:level_chunk_with_light` wire packet [`Bytes`].
pub fn encode_chunk_packet(
    chunk: &DecodedChunk,
    heightmaps: &ChunkHeightmaps,
    light: &ChunkLightData,
    biome_registry_map: &HashMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<Bytes> {
    let default_biome_id = resolve_biome_id("minecraft:plains", biome_registry_map, 0);
    let biome_registry_size = biome_registry_map
        .values()
        .copied()
        .max()
        .map_or(64usize, |max_id| (max_id.max(0) as usize) + 1)
        .max(biome_registry_map.len())
        .max(1);
    let mut framer: PacketFramer<Flate2Compressor> = PacketFramer::new();
    framer.set_compression_threshold(compression_threshold);
    encode_chunk_packet_with_framer(
        chunk,
        heightmaps,
        light,
        biome_registry_map,
        default_biome_id,
        biome_registry_size,
        &mut framer,
    )
}

fn encode_chunk_packet_with_framer(
    chunk: &DecodedChunk,
    heightmaps: &ChunkHeightmaps,
    light: &ChunkLightData,
    biome_registry_map: &HashMap<String, i32>,
    default_biome_id: i32,
    biome_registry_size: usize,
    framer: &mut PacketFramer<Flate2Compressor>,
) -> WorldResult<Bytes> {
    let mut sections = Vec::with_capacity(SECTION_COUNT);
    for sec in &chunk.sections {
        let (non_empty_block_count, fluid_count) = sec.blocks.non_empty_and_fluid_counts();
        let block_states = match &sec.blocks {
            DecodedBlockSection::Uniform(id) => BlockStatePalette::SingleValue(*id as i32),
            DecodedBlockSection::Dense(arr) => {
                let mut states_i32 = [0i32; SECTION_VOLUME];
                for (dst, &src) in states_i32.iter_mut().zip(arr.iter()) {
                    *dst = src as i32;
                }
                BlockStatePalette::from_states(&states_i32)
            }
        };

        let biomes = match &sec.biomes {
            DecodedBiomeSection::Uniform(name) => BiomePalette::SingleValue(resolve_biome_id(
                name,
                biome_registry_map,
                default_biome_id,
            )),
            DecodedBiomeSection::Paletted { palette, indices } => {
                let mut arr = [default_biome_id; BIOME_SECTION_VOLUME];
                for (dst, &pidx) in arr.iter_mut().zip(indices.iter()) {
                    let name = palette
                        .get(usize::from(pidx))
                        .map_or("minecraft:plains", String::as_str);
                    *dst = resolve_biome_id(name, biome_registry_map, default_biome_id);
                }
                BiomePalette::from_biomes(&arr, biome_registry_size)
            }
        };

        sections.push(ChunkSectionData {
            non_empty_block_count,
            fluid_count,
            block_states,
            biomes,
        });
    }

    let wire_heightmaps = vec![
        (
            HeightmapType::WorldSurface,
            heightmaps.world_surface.iter().map(|&v| v as i64).collect(),
        ),
        (
            HeightmapType::MotionBlocking,
            heightmaps
                .motion_blocking
                .iter()
                .map(|&v| v as i64)
                .collect(),
        ),
        (
            HeightmapType::MotionBlockingNoLeaves,
            heightmaps
                .motion_blocking_no_leaves
                .iter()
                .map(|&v| v as i64)
                .collect(),
        ),
    ];

    let wire_light = LightUpdateData {
        sky_y_mask: bitset_from_u64(light.sky_y_mask),
        block_y_mask: bitset_from_u64(light.block_y_mask),
        empty_sky_y_mask: bitset_from_u64(light.empty_sky_y_mask),
        empty_block_y_mask: bitset_from_u64(light.empty_block_y_mask),
        sky_updates: light.sky_update_arrays(),
        block_updates: light.block_update_arrays(),
    };

    let packet = ChunkPacketData {
        chunk_x: chunk.chunk_x,
        chunk_z: chunk.chunk_z,
        heightmaps: wire_heightmaps,
        sections,
        block_entities: current_public_block_entities(chunk, 0..SECTION_COUNT),
        light: wire_light,
    };

    let encoded = framer.encode_to_encoded(&packet)?;
    Ok(encoded.into_bytes())
}

#[inline]
fn bitset_from_u64(mask: u64) -> BitSet {
    if mask == 0 {
        BitSet::new()
    } else {
        BitSet::from_words(vec![mask])
    }
}

fn resolve_biome_id(name: &str, map: &HashMap<String, i32>, fallback: i32) -> i32 {
    if let Some(&id) = map.get(name) {
        return id;
    }
    if !name.contains(':') {
        let prefixed = format!("minecraft:{name}");
        if let Some(&id) = map.get(&prefixed) {
            return id;
        }
    }
    fallback
}

fn resolve_biome_id_btree(name: &str, map: &BTreeMap<String, i32>, fallback: i32) -> i32 {
    if let Some(&id) = map.get(name) {
        return id;
    }
    if !name.contains(':') {
        let prefixed = format!("minecraft:{name}");
        if let Some(&id) = map.get(&prefixed) {
            return id;
        }
    }
    fallback
}

// ============================================================================
// Walkable Lit Demo Courtyard Builder (Spawn at (0.5, 65.0, 0.5))
// ============================================================================

/// Builds a rich, walkable, well-lit 3x3-chunk test courtyard centered around `(0, 64, 0)`
/// so real Minecraft 26.3 clients can spawn onto solid ground at `(0.5, 65.0, 0.5)` and test
/// walking, step-up (slabs/stairs/snow/mud), walls/fences/doors, skylight/blocklight,
/// water/lava fluid contacts, barrier perimeters, and immutable block-edit reversion.
#[must_use]
pub fn build_demo_courtyard(compression_threshold: Option<usize>) -> LoadedDimension {
    build_demo_courtyard_with_biome("minecraft:plains", 0, compression_threshold)
}

/// Same as [`build_demo_courtyard`], filling every courtyard chunk with a specific biome
/// identifier & protocol registry ID (e.g. a custom dungeon biome like `sddun:floor01_demo`).
#[must_use]
pub fn build_demo_courtyard_with_biome(
    biome_id: &str,
    biome_registry_id: i32,
    compression_threshold: Option<usize>,
) -> LoadedDimension {
    let mut chunks: HashMap<(i32, i32), DecodedChunk> = HashMap::new();
    for cx in -1..=1 {
        for cz in -1..=1 {
            let mut ch = DecodedChunk::empty(cx, cz);
            ch.fill_biome(biome_id);
            chunks.insert((cx, cz), ch);
        }
    }

    let set_world = |chunks: &mut HashMap<(i32, i32), DecodedChunk>,
                     x: i32,
                     y: i32,
                     z: i32,
                     name: &str,
                     props: &[(&str, &str)]| {
        let state_id = match resolve_block_state_id(name, props) {
            Some(id) => id,
            None => {
                warn!(
                    block = name,
                    ?props,
                    x,
                    y,
                    z,
                    "Demo courtyard block failed to resolve; refusing to silently substitute air"
                );
                debug_assert!(
                    false,
                    "demo courtyard block `{name}` with props {props:?} failed to resolve"
                );
                arrow_protocol::generated::blocks::STONE as u32
            }
        };
        let cx = x >> 4;
        let cz = z >> 4;
        if let Some(ch) = chunks.get_mut(&(cx, cz)) {
            ch.set_block((x & 0xF) as usize, y, (z & 0xF) as usize, state_id);
        }
    };

    // 1. Courtyard foundation (x in -12..=12, z in -12..=12, y = 62..=64 -> top at y = 65.0).
    for x in -12..=12 {
        for z in -12..=12 {
            set_world(&mut chunks, x, 62, z, "minecraft:deepslate_bricks", &[]);
            set_world(&mut chunks, x, 63, z, "minecraft:stone", &[]);
            let floor_block = if (x + z).rem_euclid(2) == 0 {
                "minecraft:stone_bricks"
            } else {
                "minecraft:polished_andesite"
            };
            set_world(&mut chunks, x, 64, z, floor_block, &[]);
        }
    }

    // Highlight spawn tile at (0, 64, 0) with chiseled stone bricks.
    set_world(
        &mut chunks,
        0,
        64,
        0,
        "minecraft:chiseled_stone_bricks",
        &[],
    );

    // 2. Barrier perimeter around x = ±13 and z = ±13 (y = 65..=68) so players cannot fall off.
    for p in -13..=13 {
        for y in 65..=68 {
            set_world(&mut chunks, -13, y, p, "minecraft:barrier", &[]);
            set_world(&mut chunks, 13, y, p, "minecraft:barrier", &[]);
            set_world(&mut chunks, p, y, -13, "minecraft:barrier", &[]);
            set_world(&mut chunks, p, y, 13, "minecraft:barrier", &[]);
        }
        // Visual stone-brick curb at y = 64 right under the barrier ring.
        set_world(&mut chunks, -13, 64, p, "minecraft:polished_deepslate", &[]);
        set_world(&mut chunks, 13, 64, p, "minecraft:polished_deepslate", &[]);
        set_world(&mut chunks, p, 64, -13, "minecraft:polished_deepslate", &[]);
        set_world(&mut chunks, p, 64, 13, "minecraft:polished_deepslate", &[]);
    }

    // 3. East Raised Terrace (x in 6..=11, z in -4..=4) with Stairs & Slabs showcase.
    for x in 6..=11 {
        for z in -4..=4 {
            set_world(&mut chunks, x, 65, z, "minecraft:stone_bricks", &[]);
        }
    }
    // Stairs ascending East along x = 5, z in -2..=2.
    for z in -2..=2 {
        set_world(
            &mut chunks,
            5,
            65,
            z,
            "minecraft:stone_brick_stairs",
            &[
                ("facing", "east"),
                ("half", "bottom"),
                ("shape", "straight"),
            ],
        );
    }
    // Slab step showcase: bottom slab -> double slab -> top slab overhang.
    set_world(
        &mut chunks,
        4,
        65,
        3,
        "minecraft:stone_slab",
        &[("type", "bottom")],
    );
    set_world(
        &mut chunks,
        5,
        65,
        3,
        "minecraft:stone_slab",
        &[("type", "double")],
    );
    set_world(
        &mut chunks,
        4,
        67,
        3,
        "minecraft:stone_slab",
        &[("type", "top")],
    );

    // 4. North Shaded Alcove (x in -4..=4, z in -11..=-7): roofed skylight occlusion + hanging/standing lanterns and chains.
    for x in -4..=4 {
        for z in -11..=-7 {
            set_world(&mut chunks, x, 69, z, "minecraft:stone_bricks", &[]);
        }
    }
    // Four corner pillars (y = 65..=68)
    for &(px, pz) in &[(-4, -11), (4, -11), (-4, -7), (4, -7)] {
        for y in 65..=68 {
            set_world(
                &mut chunks,
                px,
                y,
                pz,
                "minecraft:deepslate_brick_wall",
                &[("up", "true")],
            );
        }
    }
    // Back wall of alcove so interior is truly shadowed from skylight on the north side.
    for x in -3..=3 {
        for y in 65..=68 {
            set_world(&mut chunks, x, y, -11, "minecraft:stone_bricks", &[]);
        }
    }
    // Hanging lantern on iron chain from the alcove ceiling + standing soul lantern + standing lantern.
    set_world(
        &mut chunks,
        -2,
        68,
        -9,
        "minecraft:iron_chain",
        &[("axis", "y")],
    );
    set_world(
        &mut chunks,
        -2,
        67,
        -9,
        "minecraft:lantern",
        &[("hanging", "true")],
    );
    set_world(
        &mut chunks,
        2,
        65,
        -9,
        "minecraft:soul_lantern",
        &[("hanging", "false")],
    );
    set_world(
        &mut chunks,
        0,
        65,
        -9,
        "minecraft:lantern",
        &[("hanging", "false")],
    );

    // 5. West Collision Showcase: Mud (14/16), Snow layers (1..=8), Wall, Fence, Door.
    for x in -8..=-6 {
        for z in -2..=0 {
            set_world(&mut chunks, x, 64, z, "minecraft:mud", &[]);
        }
    }
    // Snow layers 1..=8 running along x = -10, z in -4..=3 at y = 65.
    for (idx, z) in (-4..=3).enumerate() {
        let layer_str = (idx + 1).to_string();
        set_world(
            &mut chunks,
            -10,
            65,
            z,
            "minecraft:snow",
            &[("layers", &layer_str)],
        );
    }
    // Cobblestone wall + oak fence divider along x = -5 (leaving an opening at z = 0).
    set_world(
        &mut chunks,
        -5,
        65,
        -3,
        "minecraft:cobblestone_wall",
        &[("up", "true"), ("south", "low")],
    );
    set_world(
        &mut chunks,
        -5,
        65,
        -2,
        "minecraft:cobblestone_wall",
        &[("up", "true"), ("north", "low")],
    );
    set_world(
        &mut chunks,
        -5,
        65,
        2,
        "minecraft:oak_fence",
        &[("south", "true")],
    );
    set_world(
        &mut chunks,
        -5,
        65,
        3,
        "minecraft:oak_fence",
        &[("north", "true")],
    );
    // Door archway at (-5, 65..=66, -1)
    set_world(
        &mut chunks,
        -5,
        65,
        -1,
        "minecraft:oak_door",
        &[
            ("facing", "east"),
            ("half", "lower"),
            ("open", "false"),
            ("hinge", "left"),
        ],
    );
    set_world(
        &mut chunks,
        -5,
        66,
        -1,
        "minecraft:oak_door",
        &[
            ("facing", "east"),
            ("half", "upper"),
            ("open", "false"),
            ("hinge", "left"),
        ],
    );

    // 6. South Fluid & Hazard Showcase: Water pool (SW) and Lava pit (SE).
    for x in -7..=-5 {
        for z in 7..=9 {
            set_world(&mut chunks, x, 64, z, "minecraft:water", &[("level", "0")]);
        }
    }
    for x in 5..=7 {
        for z in 7..=9 {
            set_world(&mut chunks, x, 63, z, "minecraft:magma_block", &[]);
            set_world(&mut chunks, x, 64, z, "minecraft:lava", &[("level", "0")]);
        }
    }
    // Corner lanterns illuminating the courtyard plazas evenly.
    for &(lx, lz) in &[(-4, 4), (4, 4), (8, 0), (-8, 4)] {
        set_world(
            &mut chunks,
            lx,
            65,
            lz,
            "minecraft:lantern",
            &[("hanging", "false")],
        );
    }

    // 7. Passable decorative foliage (short_grass, poppy, pink_petals, stone_button).
    set_world(&mut chunks, -3, 65, 3, "minecraft:short_grass", &[]);
    set_world(&mut chunks, -2, 65, 3, "minecraft:poppy", &[]);
    set_world(&mut chunks, 3, 65, -3, "minecraft:pink_petals", &[]);
    set_world(
        &mut chunks,
        2,
        65,
        3,
        "minecraft:stone_button",
        &[("face", "floor"), ("facing", "north")],
    );

    for ch in chunks.values_mut() {
        ch.compact_sections();
    }

    let mut biome_map = HashMap::new();
    biome_map.insert("minecraft:plains".to_owned(), 0);
    biome_map.insert(biome_id.to_owned(), biome_registry_id);

    bake_decoded_dimension(chunks, Vec::new(), &biome_map, compression_threshold)
        .expect("demo courtyard chunk encoding must succeed")
}

#[cfg(test)]
mod w8_s3b_tests {
    use super::*;
    use crate::mutable::{
        BlockEntityReplacement, DerivedDataRequirement, MutableDimensionLayer, PendingBlockEdit,
    };
    use arrow_protocol::generated::{blocks as rb, registries::block_entity_type as bt};
    use arrow_protocol::nbt::{NbtCompound, NbtTag};
    use std::collections::BTreeSet;

    fn raw(name: &str) -> u32 {
        u32::try_from(rb::default_state_id(name).expect("registered block")).unwrap()
    }

    fn private_items() -> NbtTag {
        NbtTag::List(vec![NbtTag::Compound(
            NbtCompound::new()
                .with("id", NbtTag::String("minecraft:diamond".into()))
                .with("count", NbtTag::Int(1))
                .with("Slot", NbtTag::Byte(0)),
        )])
    }

    fn fixture(imported_chest: bool) -> MutableDimensionLayer {
        let mut base = DecodedChunk::empty(0, 0);
        for x in 0..16 {
            for z in 0..16 {
                base.set_block(x, 69, z, raw("minecraft:stone"));
            }
        }
        if imported_chest {
            base.set_block(13, 70, 2, raw("minecraft:chest"));
            // Deliberately private legacy sidecar input; the production
            // initial frame encoder must not leak it to a late viewer.
            base.block_entities.push(BlockEntityData {
                local_x: 13,
                y: 70,
                local_z: 2,
                block_entity_type: bt::CHEST,
                nbt: Some(NbtTag::Compound(
                    NbtCompound::new().with("Items", private_items()),
                )),
            });
        }
        // Existing native bake APIs own their input collection type.
        let biomes = [("minecraft:plains".to_owned(), 0)].into_iter().collect();
        let loaded = Arc::new(
            bake_decoded_dimension(
                [((0, 0), base)].into_iter().collect(),
                Vec::new(),
                &biomes,
                None,
            )
            .unwrap(),
        );
        MutableDimensionLayer::with_arrow_kernel(loaded)
    }

    fn encode_frame(layer: &MutableDimensionLayer) -> Arc<Bytes> {
        let mut post = DecodedChunk::empty(0, 0);
        for y in crate::types::MIN_Y..=crate::types::MAX_Y {
            for x in 0..16 {
                for z in 0..16 {
                    post.set_block(x, y, z, layer.get_block_state(x as i32, y, z as i32));
                }
            }
        }
        let baked = bake_world_lighting(&[((0, 0), post)].into_iter().collect());
        let light = &baked[&(0, 0)];
        let wire_light = LightUpdateData {
            sky_y_mask: bitset_from_u64(light.sky_y_mask),
            block_y_mask: bitset_from_u64(light.block_y_mask),
            empty_sky_y_mask: bitset_from_u64(light.empty_sky_y_mask),
            empty_block_y_mask: bitset_from_u64(light.empty_block_y_mask),
            sky_updates: light.sky_update_arrays(),
            block_updates: light.block_update_arrays(),
        };
        let profile = arrow_protocol::packets::play_s2c_world_blocks::LightProfile {
            section_min_y: -4,
            section_count: 24,
            has_sky: true,
        };
        encode_mutable_chunk_with_light(
            layer,
            0,
            0,
            wire_light,
            MutableChunkEncodeOptions {
                profile,
                biome_sections: None,
                biome_registry_map: &BTreeMap::from([("minecraft:plains".to_owned(), 0)]),
                compression_threshold: None,
            },
        )
        .unwrap()
    }

    fn decode_rows(framed: &Bytes) -> BTreeMap<(i32, i32, i32), (i32, Option<NbtTag>)> {
        let mut bytes = BytesMut::from(framed.as_ref());
        let packet = PacketFramer::<Flate2Compressor>::new()
            .try_decode_frame(&mut bytes)
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        assert_eq!(packet.id, ChunkPacketData::PACKET_ID);
        let mut r = PacketReader::new(&packet.payload);
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
        for _ in 0..r.read_varint().unwrap() {
            r.read_varint().unwrap();
            let n = r.read_varint().unwrap();
            r.read_bytes(usize::try_from(n).unwrap() * 8).unwrap();
        }
        r.read_prefixed_bytes(arrow_protocol::packets::chunk::MAX_CHUNK_SECTION_BUFFER_BYTES)
            .unwrap();
        let mut rows = BTreeMap::new();
        for _ in 0..r.read_varint().unwrap() {
            let packed = r.read_u8().unwrap();
            let y = i32::from(r.read_i16().unwrap());
            let typ = r.read_varint().unwrap();
            let tag = NbtTag::decode_optional_network(&mut r).unwrap();
            assert!(
                rows.insert(
                    (i32::from(packed >> 4), y, i32::from(packed & 15)),
                    (typ, tag)
                )
                .is_none()
            );
        }
        rows
    }

    #[test]
    fn w8_s3b_native_placed_replaced_removed_block_entities_public_frame() {
        let reports = std::env::var_os("ARROW_REPORTS_DIR").expect("pinned official 26.3 reports");
        let registries: serde_json::Value = serde_json::from_slice(
            &std::fs::read(std::path::PathBuf::from(reports).join("registries.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            registries["minecraft:block_entity_type"]["entries"]
                .as_object()
                .unwrap()
                .len(),
            49
        );
        let mut layer = fixture(true);
        let initial = layer.chunk_packet(0, 0).unwrap();
        assert_eq!(decode_rows(&initial)[&(13, 70, 2)], (bt::CHEST, None));
        let cases = [
            ("minecraft:furnace", "minecraft:furnace"),
            ("minecraft:chest", "minecraft:chest"),
            ("minecraft:oak_sign", "minecraft:sign"),
            ("minecraft:barrel", "minecraft:barrel"),
            ("minecraft:hopper", "minecraft:hopper"),
            ("minecraft:enchanting_table", "minecraft:enchanting_table"),
            ("minecraft:brewing_stand", "minecraft:brewing_stand"),
        ];
        let edits: Vec<_> = cases
            .iter()
            .enumerate()
            .map(|(i, (block, _))| PendingBlockEdit::new(2 + i as i32, 70, 2, raw(block)))
            .collect();
        let batch = layer.apply_atomic_checked_edits(&edits, &[]).unwrap();
        assert_eq!(batch.applied, cases.len());
        assert!(batch.dirty_chunks.contains(&(0, 0)));
        let rows = decode_rows(&encode_frame(&layer));
        assert_eq!(rows.len(), cases.len() + 1);
        for (i, (_, name)) in cases.iter().enumerate() {
            let pos = (2 + i as i32, 70, 2);
            let expected =
                registries["minecraft:block_entity_type"]["entries"][*name]["protocol_id"]
                    .as_i64()
                    .unwrap() as i32;
            assert_eq!(rows[&pos].0, expected);
            let full = layer.block_entity_full_nbt(pos).unwrap();
            assert_eq!(full.get_str("id"), Some(*name));
            assert_eq!(
                (full.get_int("x"), full.get_int("y"), full.get_int("z")),
                (Some(pos.0), Some(pos.1), Some(pos.2))
            );
        }
        assert_eq!(rows[&(13, 70, 2)], (bt::CHEST, None));
        let pos = (2, 70, 2);
        let chest = raw("minecraft:chest");
        layer
            .apply_atomic_checked_edits(&[PendingBlockEdit::new(pos.0, pos.1, pos.2, chest)], &[])
            .unwrap();
        let mut replacement = BlockEntityReplacement::vanilla_default(chest, pos)
            .unwrap()
            .unwrap();
        replacement.full.insert("Items", private_items());
        assert!(
            layer
                .set_block_with_entity(
                    PendingBlockEdit::new(pos.0, pos.1, pos.2, chest),
                    Some(replacement)
                )
                .unwrap()
                .changed()
        );
        layer.drain_tick_budget(0, &[]);
        assert_eq!(decode_rows(&encode_frame(&layer))[&pos], (bt::CHEST, None));
        assert!(
            matches!(layer.block_entity_full_nbt(pos).unwrap().get("Items"),Some(NbtTag::List(items)) if items.len()==1)
        );
        layer
            .apply_atomic_checked_edits(
                &[PendingBlockEdit::new(
                    pos.0,
                    pos.1,
                    pos.2,
                    raw("minecraft:air"),
                )],
                &[],
            )
            .unwrap();
        assert!(layer.block_entity_at(pos).is_none());
        assert!(layer.block_entity_full_nbt(pos).is_none());
        assert!(!decode_rows(&encode_frame(&layer)).contains_key(&pos));
        layer
            .apply_atomic_checked_edits(&[PendingBlockEdit::new(pos.0, pos.1, pos.2, chest)], &[])
            .unwrap();
        assert!(
            matches!(layer.block_entity_full_nbt(pos).unwrap().get("Items"),Some(NbtTag::List(items)) if items.is_empty())
        );
        assert_eq!(decode_rows(&encode_frame(&layer))[&pos], (bt::CHEST, None));
    }

    #[test]
    fn w8_s3b_native_sign_payload_dirty_receipt_and_reencoded_frame() {
        let mut layer = fixture(false);
        let pos = (4, 70, 4);
        let state = raw("minecraft:oak_sign");
        layer
            .apply_atomic_checked_edits(&[PendingBlockEdit::new(pos.0, pos.1, pos.2, state)], &[])
            .unwrap();
        let before = encode_frame(&layer);
        let tag_messages =
            |rows: &BTreeMap<(i32, i32, i32), (i32, Option<NbtTag>)>, side: &str, field: &str| {
                let (ty, tag) = &rows[&pos];
                assert_eq!(*ty, bt::SIGN);
                let Some(NbtTag::Compound(tag)) = tag else {
                    panic!("actual sign update tag missing")
                };
                tag.get_compound(side).unwrap().get(field).cloned()
            };
        let lines = |s: &str| [s.to_owned(), String::new(), String::new(), String::new()];
        let expected = |s: &str| {
            Some(NbtTag::List(
                lines(s).into_iter().map(NbtTag::String).collect(),
            ))
        };
        let old_rows = decode_rows(&before);
        assert_eq!(
            tag_messages(&old_rows, "front_text", "messages"),
            expected("")
        );
        let revision = layer.published_revision();
        let batch = layer
            .apply_atomic_sign_text(
                pos,
                revision,
                true,
                lines("native sign"),
                Some(lines("filtered sign")),
            )
            .unwrap();
        assert_eq!(
            (batch.from_revision, batch.to_revision, batch.applied),
            (revision, revision + 1, 1)
        );
        assert!(
            batch.sections.is_empty(),
            "payload edit did not change the raw block state"
        );
        assert_eq!(batch.dirty_chunks, BTreeSet::from([(0, 0)]));
        assert!(batch.derived_data_invalidated);
        assert_eq!(layer.get_block_state(pos.0, pos.1, pos.2), state);
        let plan = layer
            .build_chunk_packet_with_overrides(0, 0)
            .unwrap()
            .unwrap();
        assert_eq!(plan.revision, batch.to_revision);
        assert!(matches!(
            plan.derived_data,
            DerivedDataRequirement::ValidateOrRebuild
        ));
        let after = encode_frame(&layer);
        assert_ne!(before.as_ref(), after.as_ref());
        let rows = decode_rows(&after);
        assert_eq!(
            tag_messages(&rows, "front_text", "messages"),
            expected("native sign")
        );
        assert_eq!(
            tag_messages(&rows, "front_text", "filtered_messages"),
            expected("filtered sign")
        );
        assert_eq!(tag_messages(&rows, "back_text", "messages"), expected(""));
        assert!(
            layer
                .apply_atomic_sign_text(pos, revision, true, lines("stale text"), None)
                .is_err()
        );
        assert_eq!(
            tag_messages(
                &decode_rows(&encode_frame(&layer)),
                "front_text",
                "messages"
            ),
            expected("native sign")
        );
        // Real same-type replacement by a different registered sign block
        // resets the old payload. A break/re-place of the identical block
        // also cannot resurrect the text or filtered text.
        let birch = raw("minecraft:birch_sign");
        layer
            .apply_atomic_checked_edits(&[PendingBlockEdit::new(pos.0, pos.1, pos.2, birch)], &[])
            .unwrap();
        assert_eq!(
            tag_messages(
                &decode_rows(&encode_frame(&layer)),
                "front_text",
                "messages"
            ),
            expected("")
        );
        let revision = layer.published_revision();
        layer
            .apply_atomic_sign_text(pos, revision, false, lines("new back"), None)
            .unwrap();
        layer
            .apply_atomic_checked_edits(
                &[PendingBlockEdit::new(
                    pos.0,
                    pos.1,
                    pos.2,
                    raw("minecraft:air"),
                )],
                &[],
            )
            .unwrap();
        assert!(!decode_rows(&encode_frame(&layer)).contains_key(&pos));
        layer
            .apply_atomic_checked_edits(&[PendingBlockEdit::new(pos.0, pos.1, pos.2, birch)], &[])
            .unwrap();
        let final_rows = decode_rows(&encode_frame(&layer));
        assert_eq!(
            tag_messages(&final_rows, "front_text", "messages"),
            expected("")
        );
        assert_eq!(
            tag_messages(&final_rows, "back_text", "messages"),
            expected("")
        );
        assert_eq!(
            tag_messages(&final_rows, "front_text", "filtered_messages"),
            None
        );
    }
}
