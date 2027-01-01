//! N2 authoritative Overworld chunk snapshot → Protocol 777 wire frames.
//!
//! The engine supplies the complete currently loaded snapshot set and actual
//! dynamic biome registry from its immutable OfficialData owner. This adapter
//! owns neither world state nor disk/registry I/O. It rejects invalid input
//! before calling the legacy baker/encoder, instead of falling back to air,
//! default biome IDs or synthetic light/block-entity rows.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use arrow_protocol::types::Identifier;
use bytes::Bytes;

use crate::anvil::{DecodedBiomeSection, DecodedBlockSection, DecodedChunk, DecodedChunkSection};
use crate::block_props::try_block_meta;
use crate::heightmap::ChunkHeightmaps;
use crate::light::{ChunkLightData, LightingChunkRead, bake_target_lighting, bake_world_lighting};
use crate::map::encode_chunk_packet;
use crate::types::{LIGHT_SECTION_COUNT, SECTION_COUNT, SECTION_VOLUME};

/// Current authoritative blocks, ordered from world Y=-64 to 319, and one
/// uniform, actual dynamic biome ID for this N2 chunk. No unsupported block
/// entity can be encoded through this snapshot-only boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V5ChunkSnapshot {
    pub sections: Vec<[u32; SECTION_VOLUME]>,
    pub biome_registry_id: i32,
    pub has_unsupported_block_entities: bool,
}

fn biome_names(registry: &BTreeMap<String, i32>) -> Result<BTreeMap<i32, &str>, String> {
    if !registry.contains_key("minecraft:plains") {
        return Err("complete official biome registry missing minecraft:plains".into());
    }
    let mut by_id = BTreeMap::new();
    for (name, &id) in registry {
        let identifier =
            Identifier::parse(name).map_err(|error| format!("invalid biome {name}: {error}"))?;
        if identifier.as_str() != name.as_str()
            || id < 0
            || by_id.insert(id, name.as_str()).is_some()
        {
            return Err(format!(
                "noncanonical biome name, negative or duplicate registry ID: {name}={id}"
            ));
        }
    }
    for (expected, &id) in by_id.keys().enumerate() {
        if i32::try_from(expected).ok() != Some(id) {
            return Err(format!(
                "incomplete biome registry: expected ID {expected}, found {id}"
            ));
        }
    }
    Ok(by_id)
}

fn validate_block_state(
    state: u32,
    validated: &mut BTreeSet<u32>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<(), String> {
    if validated.contains(&state) {
        return Ok(());
    }
    if try_block_meta(state).is_none() {
        return Err(format!("unknown official block state ID {state}"));
    }
    // A state requiring a known block entity cannot safely be emitted with
    // an empty entity table even if the supplied owner flag was inconsistent.
    if block_entity_states.contains(&state) {
        return Err(format!(
            "unsupported block entity for block state ID {state}"
        ));
    }
    validated.insert(state);
    Ok(())
}

fn decode_snapshot(
    coord: (i32, i32),
    snapshot: &V5ChunkSnapshot,
    names: &BTreeMap<i32, &str>,
    validated: &mut BTreeSet<u32>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<DecodedChunk, String> {
    if snapshot.has_unsupported_block_entities {
        return Err(format!("chunk {coord:?} has unsupported block entities"));
    }
    if snapshot.sections.len() != SECTION_COUNT {
        return Err(format!(
            "chunk {coord:?} has {} block sections, expected {SECTION_COUNT}",
            snapshot.sections.len()
        ));
    }
    let biome_name = names.get(&snapshot.biome_registry_id).ok_or_else(|| {
        format!(
            "chunk {coord:?} has unknown or negative biome ID {}",
            snapshot.biome_registry_id
        )
    })?;
    let mut sections = Vec::with_capacity(SECTION_COUNT);
    for (index, states) in snapshot.sections.iter().enumerate() {
        let invalid = |error| format!("chunk {coord:?}, section {index}: {error}");
        let first = states[0];
        let blocks = if states.iter().all(|&state| state == first) {
            validate_block_state(first, validated, block_entity_states).map_err(invalid)?;
            DecodedBlockSection::Uniform(first)
        } else {
            for &state in states {
                validate_block_state(state, validated, block_entity_states).map_err(invalid)?;
            }
            DecodedBlockSection::Dense(Box::new(*states))
        };
        sections.push(DecodedChunkSection {
            blocks,
            // This exact name exists in the same authoritative registry map
            // passed into the encoder. Its legacy fallback is never selected.
            biomes: DecodedBiomeSection::Uniform((*biome_name).to_owned()),
        });
    }
    Ok(DecodedChunk {
        chunk_x: coord.0,
        chunk_z: coord.1,
        sections: sections
            .try_into()
            .map_err(|_| format!("chunk {coord:?} section conversion failed"))?,
        inline_displays: Vec::new(),
        block_entities: Vec::new(), // explicitly verified unsupported state/owner absence
    })
}

fn validate_lighting(coord: (i32, i32), light: &ChunkLightData) -> Result<(), String> {
    let all = (1u64 << LIGHT_SECTION_COUNT) - 1;
    for (set, empty, sections) in [
        (
            light.sky_y_mask,
            light.empty_sky_y_mask,
            &light.sky_sections,
        ),
        (
            light.block_y_mask,
            light.empty_block_y_mask,
            &light.block_sections,
        ),
    ] {
        if (set | empty) != all
            || set & empty != 0
            || sections
                .iter()
                .enumerate()
                .any(|(i, section)| section.is_some() != (set & (1 << i) != 0))
        {
            return Err(format!(
                "chunk {coord:?} has incomplete or inconsistent baked light masks"
            ));
        }
    }
    Ok(())
}

/// Bake all supplied loaded snapshots together and encode each actual chunk.
/// The biome_registry is the complete authoritative ordered name-to-ID map.
/// block_entity_states is the complete state-ID set supplied by OfficialData.
pub fn encode_world_chunks_with_lighting(
    chunks: &BTreeMap<(i32, i32), V5ChunkSnapshot>,
    biome_registry: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<BTreeMap<(i32, i32), Bytes>, String> {
    if compression_threshold.is_some_and(|value| i32::try_from(value).is_err()) {
        return Err("compression threshold outside negotiated protocol i32 range".into());
    }
    let names = biome_names(biome_registry)?;
    let mut validated = BTreeSet::new();
    let mut decoded = HashMap::with_capacity(chunks.len());
    for (&coord, snapshot) in chunks {
        decoded.insert(
            coord,
            decode_snapshot(coord, snapshot, &names, &mut validated, block_entity_states)?,
        );
    }
    // Legacy world-only HashMaps are confined beneath this boundary. The
    // actual baker propagates across every loaded neighbor; no missing chunk
    // or 24-to-26 light mask is synthesized by this adapter.
    let lights = bake_world_lighting(&decoded);
    let registry = biome_registry
        .iter()
        .map(|(name, &id)| (name.clone(), id))
        .collect::<HashMap<_, _>>();
    let mut frames = BTreeMap::new();
    for &coord in chunks.keys() {
        let chunk = decoded
            .get(&coord)
            .ok_or_else(|| format!("missing decoded chunk {coord:?}"))?;
        let light = lights
            .get(&coord)
            .ok_or_else(|| format!("missing baked lighting for chunk {coord:?}"))?;
        validate_lighting(coord, light)?;
        let heightmaps = ChunkHeightmaps::compute(chunk);
        let frame =
            encode_chunk_packet(chunk, &heightmaps, light, &registry, compression_threshold)
                .map_err(|error| format!("chunk {coord:?} wire encode: {error}"))?;
        frames.insert(coord, frame);
    }
    Ok(frames)
}

/// Bake the supplied loaded neighborhood with the same cross-border light
/// propagation, but compute heightmaps and encode a frame for one target only.
/// Uses the same complete authoritative block_entity_states set.
pub fn encode_world_chunk_with_lighting(
    chunks: &BTreeMap<(i32, i32), V5ChunkSnapshot>,
    target: (i32, i32),
    biome_registry: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<Bytes, String> {
    encode_world_chunk_with_lighting_and_light(
        chunks,
        target,
        biome_registry,
        compression_threshold,
        block_entity_states,
    )
    .map(|(frame, _)| frame)
}

/// Encode and return the owned, validated 26-layer bake used by that exact
/// frame. The authoritative engine consumes its 24 inner layers directly.
pub fn encode_world_chunk_with_lighting_and_light(
    chunks: &BTreeMap<(i32, i32), V5ChunkSnapshot>,
    target: (i32, i32),
    biome_registry: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<(Bytes, ChunkLightData), String> {
    if !chunks.contains_key(&target) {
        return Err(format!("missing target chunk {target:?}"));
    }
    if compression_threshold.is_some_and(|value| i32::try_from(value).is_err()) {
        return Err("compression threshold outside negotiated protocol i32 range".into());
    }
    let names = biome_names(biome_registry)?;
    let mut validated = BTreeSet::new();
    // Validate every loaded neighbor and feed them all into the same real
    // baker, including cross-border light sources outside the target itself.
    let decoded = chunks
        .iter()
        .map(|(&coord, snapshot)| {
            decode_snapshot(coord, snapshot, &names, &mut validated, block_entity_states)
                .map(|chunk| (coord, chunk))
        })
        .collect::<Result<_, String>>()?;
    let mut lights = bake_world_lighting(&decoded);
    let chunk = decoded
        .get(&target)
        .ok_or_else(|| format!("missing decoded chunk {target:?}"))?;
    let light = lights
        .remove(&target)
        .ok_or_else(|| format!("missing baked lighting for chunk {target:?}"))?;
    validate_lighting(target, &light)?;
    let registry = biome_registry
        .iter()
        .map(|(name, &id)| (name.clone(), id))
        .collect();
    let heightmaps = ChunkHeightmaps::compute(chunk);
    let frame = encode_chunk_packet(chunk, &heightmaps, &light, &registry, compression_threshold)
        .map_err(|error| format!("chunk {target:?} wire encode: {error}"))?;
    Ok((frame, light))
}

/// Immutable, authoritative section read. A uniform hint must describe all
/// 4096 cells exactly; otherwise the adapter validates each real cell and
/// derives its own logical uniform hint. The engine delegates to its sealed
/// CoW ChunkSection rather than copying its palette or block image.
pub trait V5SectionRead: Sync {
    fn is_uniform(&self) -> Option<u32>;
    fn get(&self, index: usize) -> u32;
}

pub struct V5BorrowedChunkSnapshot<'a, S> {
    pub sections: Vec<&'a S>,
    pub biome_registry_id: i32,
    pub has_unsupported_block_entities: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum BorrowedChunkWireError {
    #[error("missing target chunk {0:?}")]
    MissingTarget((i32, i32)),
    #[error("compression threshold outside negotiated protocol i32 range")]
    CompressionThreshold,
    #[error("{0}")]
    BiomeRegistry(String),
    #[error("chunk {0:?} has unsupported block entities")]
    UnsupportedBlockEntities((i32, i32)),
    #[error(
        "chunk {coord:?} has {count} block sections, expected {}",
        SECTION_COUNT
    )]
    SectionCount { coord: (i32, i32), count: usize },
    #[error("chunk {coord:?} has unknown or negative biome ID {id}")]
    UnknownBiome { coord: (i32, i32), id: i32 },
    #[error("chunk {coord:?}, section {section}: {detail}")]
    InvalidBlock {
        coord: (i32, i32),
        section: usize,
        detail: String,
    },
    #[error("missing baked lighting for chunk {0:?}")]
    MissingLighting((i32, i32)),
    #[error("{0}")]
    InvalidLighting(String),
    #[error("chunk {coord:?} wire encode: {detail}")]
    Encode { coord: (i32, i32), detail: String },
}

struct ValidatedBorrowedChunk<'a, S> {
    sections: [&'a S; SECTION_COUNT],
    uniform: [Option<u32>; SECTION_COUNT],
    biome_name: &'a str,
}

impl<S: V5SectionRead> LightingChunkRead for ValidatedBorrowedChunk<'_, S> {
    fn section_is_all_air(&self, section: usize) -> bool {
        self.uniform[section] == Some(0)
    }

    fn section_block(&self, section: usize, index: usize) -> u32 {
        self.uniform[section].unwrap_or_else(|| self.sections[section].get(index))
    }
}

impl<S: V5SectionRead> ValidatedBorrowedChunk<'_, S> {
    /// Only the target needs the legacy owned heightmap/wire representation.
    /// Uniform sections are kept compact, and nonuniform sections are
    /// materialized once directly into their final dense box.
    fn materialize_target(&self, coord: (i32, i32)) -> DecodedChunk {
        DecodedChunk {
            chunk_x: coord.0,
            chunk_z: coord.1,
            sections: std::array::from_fn(|section| DecodedChunkSection {
                blocks: match self.uniform[section] {
                    Some(state) => DecodedBlockSection::Uniform(state),
                    None => DecodedBlockSection::Dense(Box::new(std::array::from_fn(|index| {
                        self.sections[section].get(index)
                    }))),
                },
                biomes: DecodedBiomeSection::Uniform(self.biome_name.to_owned()),
            }),
            inline_displays: Vec::new(),
            block_entities: Vec::new(),
        }
    }
}

/// Borrow the complete loaded neighborhood; validate the same no-BE state
/// rules and dynamic biome registry as the legacy dense snapshot boundary.
/// The shared baker propagates across every real supplied neighbor before
/// finalizing the target; neither neighbor blocks nor empty light sections
/// are expanded into an extra wire-input image. The explicit BE path below
/// remains separate and retains its complete row validation contract.
pub fn encode_borrowed_world_chunk_with_lighting<S: V5SectionRead>(
    chunks: &BTreeMap<(i32, i32), V5BorrowedChunkSnapshot<'_, S>>,
    target: (i32, i32),
    biome_registry: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<(Bytes, ChunkLightData), BorrowedChunkWireError> {
    use BorrowedChunkWireError as E;
    if !chunks.contains_key(&target) {
        return Err(E::MissingTarget(target));
    }
    if compression_threshold.is_some_and(|value| i32::try_from(value).is_err()) {
        return Err(E::CompressionThreshold);
    }
    let names = biome_names(biome_registry).map_err(E::BiomeRegistry)?;
    let mut validated = BTreeSet::new();
    let mut views = BTreeMap::new();
    for (&coord, snapshot) in chunks {
        if snapshot.has_unsupported_block_entities {
            return Err(E::UnsupportedBlockEntities(coord));
        }
        let sections: [&S; SECTION_COUNT] =
            snapshot
                .sections
                .as_slice()
                .try_into()
                .map_err(|_| E::SectionCount {
                    coord,
                    count: snapshot.sections.len(),
                })?;
        let biome_name = *names
            .get(&snapshot.biome_registry_id)
            .ok_or(E::UnknownBiome {
                coord,
                id: snapshot.biome_registry_id,
            })?;
        let mut uniform = [None; SECTION_COUNT];
        for (section, source) in sections.iter().enumerate() {
            let invalid = |detail| E::InvalidBlock {
                coord,
                section,
                detail,
            };
            if let Some(state) = source.is_uniform() {
                validate_block_state(state, &mut validated, block_entity_states)
                    .map_err(invalid)?;
                uniform[section] = Some(state);
            } else {
                let first = source.get(0);
                let mut same = true;
                for index in 0..SECTION_VOLUME {
                    let state = source.get(index);
                    validate_block_state(state, &mut validated, block_entity_states)
                        .map_err(invalid)?;
                    same &= state == first;
                }
                uniform[section] = same.then_some(first);
            }
        }
        views.insert(
            coord,
            ValidatedBorrowedChunk {
                sections,
                uniform,
                biome_name,
            },
        );
    }
    let light = bake_target_lighting(&views, target).ok_or(E::MissingLighting(target))?;
    validate_lighting(target, &light).map_err(E::InvalidLighting)?;
    let chunk = views
        .get(&target)
        .ok_or(E::MissingTarget(target))?
        .materialize_target(target);
    let registry = biome_registry
        .iter()
        .map(|(name, &id)| (name.clone(), id))
        .collect();
    let heightmaps = ChunkHeightmaps::compute(&chunk);
    let frame = encode_chunk_packet(
        &chunk,
        &heightmaps,
        &light,
        &registry,
        compression_threshold,
    )
    .map_err(|error| E::Encode {
        coord: target,
        detail: error.to_string(),
    })?;
    Ok((frame, light))
}

/// Explicit block-entity input from the authoritative current chunk owner.
/// nbt_bytes is one complete optional anonymous Network NBT value: [TAG_END]
/// denotes no tag, otherwise a validated compound. The existing encoder
/// still projects the type-specific public update tag (not private inventory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V5WireBlockEntity {
    pub local_x: u8,
    pub y: i32,
    pub local_z: u8,
    pub block_entity_type_id: i32,
    pub nbt_bytes: Vec<u8>,
}

fn validated_block_entities(
    coord: (i32, i32),
    chunk: &DecodedChunk,
    rows: &[V5WireBlockEntity],
    block_entity_states: &BTreeSet<u32>,
) -> Result<Vec<arrow_protocol::packets::chunk::BlockEntityData>, String> {
    use crate::nbt::TypedNbtCompound;
    use crate::types::{MAX_Y, MIN_Y};
    use arrow_protocol::nbt::{NbtTag, TAG_END};
    use arrow_protocol::packets::chunk::BlockEntityData;

    if rows.len() > SECTION_COUNT * SECTION_VOLUME {
        return Err(format!("chunk {coord:?} has too many block entities"));
    }
    // The key is also the canonical requested (y,z,x) wire ordering.
    let mut indexed = BTreeMap::new();
    for row in rows {
        let pos = (row.y, row.local_z, row.local_x);
        if row.local_x >= 16
            || row.local_z >= 16
            || !(MIN_Y..=MAX_Y).contains(&row.y)
            || row.block_entity_type_id < 0
        {
            return Err(format!(
                "chunk {coord:?} invalid block entity coordinate/type at {pos:?}"
            ));
        }
        if indexed.contains_key(&pos) {
            return Err(format!("chunk {coord:?} duplicate block entity at {pos:?}"));
        }
        let state = chunk.get_block(usize::from(row.local_x), row.y, usize::from(row.local_z));
        if !block_entity_states.contains(&state) {
            return Err(format!(
                "chunk {coord:?} unexpected block entity at {pos:?} for state {state}"
            ));
        }
        // encode_chunk_packet's existing world encoder filters this exact
        // state/type relation. Reject incompatibility here instead of letting
        // a validated required row silently disappear. The supplied state set
        // remains authoritative; this is an encoder compatibility check.
        if crate::mutable::block_entity_type_for_state(state) != Some(row.block_entity_type_id) {
            return Err(format!(
                "chunk {coord:?} incompatible wire block entity type at {pos:?} for state {state}"
            ));
        }
        let nbt = if row.nbt_bytes.as_slice() == [TAG_END] {
            None
        } else {
            let compound = TypedNbtCompound::decode_network(&row.nbt_bytes).map_err(|error| {
                format!("chunk {coord:?} invalid block entity NBT at {pos:?}: {error}")
            })?;
            Some(NbtTag::Compound(compound.to_protocol()))
        };
        let y = i16::try_from(row.y)
            .map_err(|_| format!("chunk {coord:?} block entity Y outside i16"))?;
        indexed.insert(
            pos,
            BlockEntityData {
                local_x: row.local_x,
                y,
                local_z: row.local_z,
                block_entity_type: row.block_entity_type_id,
                nbt,
            },
        );
    }

    // Do not cache the per-position presence check by block state: the
    // same required state may occupy a different cell without a BE record.
    for (section_index, section) in chunk.sections.iter().enumerate() {
        if matches!(&section.blocks, DecodedBlockSection::Uniform(state) if !block_entity_states.contains(state))
        {
            continue;
        }
        for index in 0..SECTION_VOLUME {
            let state = section.get_block_by_index(index);
            if block_entity_states.contains(&state) {
                let pos = (
                    MIN_Y + (section_index * 16 + index / 256) as i32,
                    (index / 16 % 16) as u8,
                    (index % 16) as u8,
                );
                if !indexed.contains_key(&pos) {
                    return Err(format!(
                        "chunk {coord:?} missing block entity at {pos:?} for state {state}"
                    ));
                }
            }
        }
    }
    Ok(indexed.into_values().collect())
}

/// Additive supported block-entity path. Every loaded snapshot must have an
/// exact, complete explicit record for each required BE state; unsupported,
/// orphan, duplicate, malformed or encoder-incompatible rows fail closed.
/// The old snapshot-only paths continue rejecting all BE-requiring states.
pub fn encode_world_chunk_with_block_entities_and_light(
    chunks: &BTreeMap<(i32, i32), V5ChunkSnapshot>,
    block_entities: &BTreeMap<(i32, i32), Vec<V5WireBlockEntity>>,
    target: (i32, i32),
    biome_registry: &BTreeMap<String, i32>,
    compression_threshold: Option<usize>,
    block_entity_states: &BTreeSet<u32>,
) -> Result<(Bytes, ChunkLightData), String> {
    if !chunks.contains_key(&target) {
        return Err(format!("missing target chunk {target:?}"));
    }
    if compression_threshold.is_some_and(|value| i32::try_from(value).is_err()) {
        return Err("compression threshold outside negotiated protocol i32 range".into());
    }
    if let Some(coord) = block_entities
        .keys()
        .find(|coord| !chunks.contains_key(*coord))
    {
        return Err(format!(
            "block entities supplied for absent chunk {coord:?}"
        ));
    }
    let names = biome_names(biome_registry)?;
    // Never share the two validation caches: a state validated in the
    // explicit-BE path must not bypass the old no-BE rejection in a neighbor.
    let mut validated_no_be = BTreeSet::new();
    let mut validated_known = BTreeSet::new();
    let known_states_only = BTreeSet::new();
    let mut decoded = HashMap::with_capacity(chunks.len());
    for (&coord, snapshot) in chunks {
        let rows = block_entities.get(&coord).map_or(&[][..], Vec::as_slice);
        let chunk = if rows.is_empty() {
            decode_snapshot(
                coord,
                snapshot,
                &names,
                &mut validated_no_be,
                block_entity_states,
            )?
        } else {
            // The old decoder verifies section/biome/state validity and
            // the unsupported-owner flag. BE presence is checked separately
            // for every cell below before the chunk can enter the baker.
            let mut chunk = decode_snapshot(
                coord,
                snapshot,
                &names,
                &mut validated_known,
                &known_states_only,
            )?;
            chunk.block_entities =
                validated_block_entities(coord, &chunk, rows, block_entity_states)?;
            chunk
        };
        decoded.insert(coord, chunk);
    }
    let mut lights = bake_world_lighting(&decoded);
    let chunk = decoded
        .get(&target)
        .ok_or_else(|| format!("missing decoded chunk {target:?}"))?;
    let light = lights
        .remove(&target)
        .ok_or_else(|| format!("missing baked lighting for chunk {target:?}"))?;
    validate_lighting(target, &light)?;
    let registry = biome_registry
        .iter()
        .map(|(name, &id)| (name.clone(), id))
        .collect();
    let heightmaps = ChunkHeightmaps::compute(chunk);
    let frame = encode_chunk_packet(chunk, &heightmaps, &light, &registry, compression_threshold)
        .map_err(|error| format!("chunk {target:?} wire encode: {error}"))?;
    Ok((frame, light))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_props::resolve_block_state_id;
    use crate::heightmap::unpack_heightmap_9bit;
    use crate::light::read_nibble;
    use crate::types::{LIGHT_ARRAY_LEN, LIGHT_MIN_SECTION_Y, MIN_Y, section_block_index};
    use arrow_protocol::framing::PacketFramer;
    use arrow_protocol::packets::ClientboundPacket;
    use arrow_protocol::packets::chunk::{
        ChunkPacketData, HeightmapType, MAX_CHUNK_SECTION_BUFFER_BYTES,
    };
    use arrow_protocol::types::{BitSet, PacketReader};
    use bytes::BytesMut;
    use flate2::read::GzDecoder;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::io::Read;

    // Test-only actual SHA-pinned live MC 26.3 ordered dynamic registry
    // capture checked into the approved base. Production receives the map
    // from its existing OfficialData owner and never reads this asset.
    fn captured_biomes() -> BTreeMap<String, i32> {
        let captured = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../abi/official_26_3_config_capture.json.gz"
        ));
        assert_eq!(
            format!("{:x}", Sha256::digest(captured)),
            "fc3ef04d8be26c25efd276a2eaba583b2c3e9d4a35a5c6130247a2f8b515caff"
        );
        let mut raw = Vec::new();
        GzDecoder::new(&captured[..]).read_to_end(&mut raw).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&raw)),
            "045b3e5dd9d205ef789b2956ae45d59c067e36910053f7188f1055a7613b3f5e"
        );
        let value: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(value["protocol_version"], 777);
        let biomes = value["registries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|registry| registry["registry"] == "minecraft:worldgen/biome")
            .unwrap();
        biomes["entries"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                (
                    entry.as_str().unwrap().to_owned(),
                    i32::try_from(index).unwrap(),
                )
            })
            .collect()
    }

    // The world crate cannot depend on arrow-engine. This test-only input
    // covers the official BE relation exercised here (all chest states), not a
    // production registry. The actual 26.3 chest registration is audited in
    // OfficialBlockEntities@v1; the integration contracts use OfficialData.
    fn captured_test_be_states() -> BTreeSet<u32> {
        use arrow_protocol::generated::blocks::{BLOCK_STATE_COUNT, block_name_for_state};
        (0..u32::try_from(BLOCK_STATE_COUNT).unwrap())
            .filter(|&state| {
                block_name_for_state(i32::try_from(state).unwrap()) == Some("minecraft:chest")
            })
            .collect()
    }

    fn empty_snapshot(biome: i32) -> V5ChunkSnapshot {
        let air = resolve_block_state_id("minecraft:air", &[]).expect("real official air");
        V5ChunkSnapshot {
            sections: vec![[air; SECTION_VOLUME]; SECTION_COUNT],
            biome_registry_id: biome,
            has_unsupported_block_entities: false,
        }
    }

    fn set_block(snapshot: &mut V5ChunkSnapshot, x: usize, y: i32, z: usize, state: u32) {
        let offset = usize::try_from(y - MIN_Y).unwrap();
        snapshot.sections[offset / 16][section_block_index(x, offset % 16, z)] = state;
    }

    struct WireWitness {
        payload: Bytes,
        heightmaps: BTreeMap<i32, Vec<u64>>,
        section_counts: Vec<(i16, i16)>,
        biomes: Vec<i32>,
        sky: BTreeMap<usize, [u8; LIGHT_ARRAY_LEN]>,
        block: BTreeMap<usize, [u8; LIGHT_ARRAY_LEN]>,
    }

    // Decode the actual produced frame rather than comparing a copy of the
    // internal baker's output. The 26.3 paletted long array omits its length.
    fn read_block_palette(reader: &mut PacketReader<'_>) {
        let bits = reader.read_u8().unwrap();
        if bits == 0 {
            assert!(reader.read_varint().unwrap() >= 0);
            return;
        }
        assert!((4..=32).contains(&bits));
        if bits <= 8 {
            let count = usize::try_from(reader.read_varint().unwrap()).unwrap();
            assert!((1..=(1usize << bits)).contains(&count));
            for _ in 0..count {
                assert!(reader.read_varint().unwrap() >= 0);
            }
        }
        reader
            .read_bytes(SECTION_VOLUME.div_ceil(64 / usize::from(bits)) * 8)
            .unwrap();
    }

    fn read_light_layer(
        reader: &mut PacketReader<'_>,
        present: &BitSet,
        empty: &BitSet,
    ) -> BTreeMap<usize, [u8; LIGHT_ARRAY_LEN]> {
        for i in 0..LIGHT_SECTION_COUNT {
            assert_ne!(
                present.get(i),
                empty.get(i),
                "light section {i} must be present or empty"
            );
        }
        for i in LIGHT_SECTION_COUNT..64 {
            assert!(!present.get(i) && !empty.get(i));
        }
        let count = (0..LIGHT_SECTION_COUNT).filter(|&i| present.get(i)).count();
        assert_eq!(reader.read_varint().unwrap(), i32::try_from(count).unwrap());
        (0..LIGHT_SECTION_COUNT)
            .filter(|&i| present.get(i))
            .map(|i| {
                let layer: [u8; LIGHT_ARRAY_LEN] = reader
                    .read_prefixed_bytes(LIGHT_ARRAY_LEN)
                    .unwrap()
                    .try_into()
                    .unwrap();
                assert!(
                    layer.iter().any(|&value| value != 0),
                    "nonempty mask with empty layer"
                );
                (i, layer)
            })
            .collect()
    }

    fn decode_witness(frame: &Bytes, compression: Option<usize>, coord: (i32, i32)) -> WireWitness {
        let mut framed = BytesMut::from(frame.as_ref());
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let packet = framer.try_decode_frame(&mut framed).unwrap().unwrap();
        assert!(framed.is_empty());
        assert_eq!(packet.id, ChunkPacketData::PACKET_ID);
        let mut reader = PacketReader::new(&packet.payload);
        assert_eq!(
            (reader.read_i32().unwrap(), reader.read_i32().unwrap()),
            coord
        );
        assert_eq!(reader.read_varint().unwrap(), 3);
        let mut heightmaps = BTreeMap::new();
        for _ in 0..3 {
            let kind = reader.read_varint().unwrap();
            let count = usize::try_from(reader.read_varint().unwrap()).unwrap();
            assert_eq!(count, crate::heightmap::HEIGHTMAP_LONGS_LEN);
            let longs = (0..count).map(|_| reader.read_u64().unwrap()).collect();
            assert!(heightmaps.insert(kind, longs).is_none());
        }
        let mut sections = PacketReader::new(
            reader
                .read_prefixed_bytes(MAX_CHUNK_SECTION_BUFFER_BYTES)
                .unwrap(),
        );
        let mut section_counts = Vec::new();
        let mut biomes = Vec::new();
        for _ in 0..SECTION_COUNT {
            section_counts.push((sections.read_i16().unwrap(), sections.read_i16().unwrap()));
            read_block_palette(&mut sections);
            assert_eq!(sections.read_u8().unwrap(), 0, "uniform N2 biome palette");
            biomes.push(sections.read_varint().unwrap());
        }
        assert!(sections.is_empty());
        assert_eq!(
            reader.read_varint().unwrap(),
            0,
            "no unsupported entity rows"
        );
        let sky_mask = reader.read_bitset_bytes(8).unwrap();
        let block_mask = reader.read_bitset_bytes(8).unwrap();
        let empty_sky = reader.read_bitset_bytes(8).unwrap();
        let empty_block = reader.read_bitset_bytes(8).unwrap();
        let sky = read_light_layer(&mut reader, &sky_mask, &empty_sky);
        let block = read_light_layer(&mut reader, &block_mask, &empty_block);
        assert!(reader.is_empty());
        WireWitness {
            payload: packet.payload,
            heightmaps,
            section_counts,
            biomes,
            sky,
            block,
        }
    }

    #[test]
    fn v5_chunk_wire_bakes_cross_border_lighting_and_encodes_deterministically() {
        let registry = captured_biomes();
        let block_entity_states = captured_test_be_states();
        let plains = registry["minecraft:plains"];
        let forest = registry["minecraft:forest"];
        assert_ne!(plains, forest);
        let mut snapshots = BTreeMap::new();
        for x in -1..=1 {
            for z in -1..=1 {
                snapshots.insert(
                    (x, z),
                    empty_snapshot(if (x, z) == (1, 0) { forest } else { plains }),
                );
            }
        }
        let torch = resolve_block_state_id("minecraft:torch", &[]).unwrap();
        let stone = resolve_block_state_id("minecraft:stone", &[]).unwrap();
        let emission = try_block_meta(torch).unwrap().light_emission;
        assert_eq!(emission, 14);
        let center = snapshots.get_mut(&(0, 0)).unwrap();
        set_block(center, 15, 65, 5, torch);
        set_block(center, 5, 64, 5, stone);

        // Same authoritative input, independently allocated internal baker
        // maps and reversed input insertion; framed bytes must be identical.
        let compression = Some(256);
        let encoded = encode_world_chunks_with_lighting(
            &snapshots,
            &registry,
            compression,
            &block_entity_states,
        )
        .unwrap();
        let reversed: BTreeMap<_, _> = snapshots
            .iter()
            .rev()
            .map(|(&coord, snapshot)| (coord, snapshot.clone()))
            .collect();
        let repeated = encode_world_chunks_with_lighting(
            &reversed,
            &registry,
            compression,
            &block_entity_states,
        )
        .unwrap();
        assert_eq!(encoded, repeated);
        assert_eq!(
            encoded.keys().copied().collect::<Vec<_>>(),
            snapshots.keys().copied().collect::<Vec<_>>()
        );
        assert_eq!(encoded.len(), 9);
        let central = decode_witness(&encoded[&(0, 0)], compression, (0, 0));
        let eastern = decode_witness(&encoded[&(1, 0)], compression, (1, 0));
        assert_eq!(central.biomes, vec![plains; SECTION_COUNT]);
        assert_eq!(eastern.biomes, vec![forest; SECTION_COUNT]);
        let section = usize::try_from((64 - MIN_Y) / 16).unwrap();
        assert_eq!(central.section_counts[section], (2, 0));
        assert!(
            eastern
                .section_counts
                .iter()
                .all(|&counts| counts == (0, 0))
        );
        for kind in [
            HeightmapType::WorldSurface,
            HeightmapType::MotionBlocking,
            HeightmapType::MotionBlockingNoLeaves,
        ] {
            // The stone at Y64 is the actual highest matching block here.
            assert_eq!(
                unpack_heightmap_9bit(&central.heightmaps[&(kind as i32)], 5, 5),
                u16::try_from(65 - MIN_Y).unwrap()
            );
        }
        let light_section = usize::try_from((65 >> 4) - LIGHT_MIN_SECTION_Y).unwrap();
        assert_eq!(
            read_nibble(
                &central.block[&light_section],
                section_block_index(15, 1, 5)
            ),
            emission
        );
        assert_eq!(
            read_nibble(&eastern.block[&light_section], section_block_index(0, 1, 5)),
            emission - 1
        );
        assert_eq!(
            read_nibble(&eastern.block[&light_section], section_block_index(1, 1, 5)),
            emission - 2
        );
        assert_eq!(read_nibble(&eastern.sky[&0], 0), 15);
        assert_eq!(read_nibble(&eastern.sky[&(LIGHT_SECTION_COUNT - 1)], 0), 15);
        // Negotiated compression changes framing, not the actual chunk data.
        let uncompressed =
            encode_world_chunks_with_lighting(&snapshots, &registry, None, &block_entity_states)
                .unwrap();
        assert_eq!(
            decode_witness(&uncompressed[&(1, 0)], None, (1, 0)).payload,
            eastern.payload
        );
    }

    #[test]
    fn v5_chunk_wire_rejects_negative_biome_and_unsupported_block_entities() {
        let registry = captured_biomes();
        let block_entity_states = captured_test_be_states();
        let plains = registry["minecraft:plains"];
        let mut chunks = BTreeMap::from([((0, 0), empty_snapshot(-1))]);
        let negative =
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err();
        assert!(negative.contains("unknown or negative biome ID -1"));
        let unknown = i32::try_from(registry.len()).unwrap();
        chunks.get_mut(&(0, 0)).unwrap().biome_registry_id = unknown;
        assert!(
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err()
                .contains("unknown or negative biome")
        );
        let snapshot = chunks.get_mut(&(0, 0)).unwrap();
        snapshot.biome_registry_id = plains;
        snapshot.has_unsupported_block_entities = true;
        assert!(
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err()
                .contains("unsupported block entities")
        );
        let snapshot = chunks.get_mut(&(0, 0)).unwrap();
        snapshot.has_unsupported_block_entities = false;
        let last = snapshot.sections.pop().unwrap();
        assert!(
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err()
                .contains("block sections")
        );
        let snapshot = chunks.get_mut(&(0, 0)).unwrap();
        snapshot.sections.push(last);
        snapshot.sections[0][0] = u32::MAX;
        assert!(
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err()
                .contains("unknown official block state")
        );
        let chest = resolve_block_state_id("minecraft:chest", &[]).unwrap();
        chunks.get_mut(&(0, 0)).unwrap().sections[0][0] = chest;
        assert!(
            encode_world_chunks_with_lighting(&chunks, &registry, None, &block_entity_states)
                .unwrap_err()
                .contains("unsupported block entity")
        );
        // A missing/corrupt registry cannot accidentally activate the
        // legacy encoder's plains/zero fallback.
        let incomplete = BTreeMap::from([("minecraft:plains".to_owned(), plains)]);
        assert!(
            encode_world_chunks_with_lighting(&chunks, &incomplete, None, &block_entity_states)
                .unwrap_err()
                .contains("incomplete biome registry")
        );
    }
}
