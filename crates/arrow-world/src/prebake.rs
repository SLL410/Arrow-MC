//! Compact pre-baked `.arrowmap` binary cache format for instant server boots.
//!
//! Layout:
//! - Header (uncompressed, 20 bytes):
//!   - Magic: `b"ARWMAP01"` (8 bytes)
//!   - Format version: `u32` LE (`1`)
//!   - Minecraft Data Version: `i32` LE (`5023`)
//!   - Compression threshold: `i32` LE (`-1` = disabled, `>= 0` = threshold bytes)
//! - Payload (Zlib-compressed binary stream):
//!   1. Pre-encoded `LevelChunkWithLight` chunks: `count: u32`, then `(cx: i32, cz: i32, len: u32, [u8; len])`
//!   2. Compact collision grid: `chunk_count: u32`, then per chunk `(cx: i32, cz: i32)` + 24 sections:
//!      - `tag = 0`: `Uniform(state_id: u32)`
//!      - `tag = 1`: `Paletted { palette_len: u16, palette: [u32; palette_len], indices: [u16; 4096] }`
//!        (or packed byte indices when `palette_len <= 256` — `tag = 2`!)
//!   3. Extracted Display Entities: `len: u32` + JSON bytes (`Vec<ExtractedDisplayProp>`)

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use arrow_protocol::nbt::NbtTag;
use arrow_protocol::packets::chunk::BlockEntityData;
use arrow_protocol::types::PacketReader;
use bytes::{Bytes, BytesMut};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::anvil::ExtractedDisplayProp;
use crate::collision::{ChunkCollisionData, CollisionSection, WorldCollisionGrid};
use crate::map::{LoadedDimension, load_anvil_dimension};
use crate::types::{DATA_VERSION_26_3, SECTION_COUNT, SECTION_VOLUME, WorldError, WorldResult};

/// 8-byte file magic identifying an Arrow v1 pre-baked map archive.
pub const ARROWMAP_MAGIC: &[u8; 8] = b"ARWMAP01";

/// Binary archive v1 schema version.
pub const ARROWMAP_FORMAT_VERSION: u32 = 1;

/// 8-byte file magic identifying an Arrow v2 fingerprinted pre-baked map archive.
pub const ARROWMAP_V2_MAGIC: &[u8; 8] = b"ARWMAP02";

/// Binary archive v2 schema version (includes source fingerprint + block entities).
pub const ARROWMAP_V2_FORMAT_VERSION: u32 = 2;

const HEADER_LEN: usize = 8 + 4 + 4 + 4;
const HEADER_V2_LEN: usize = 8 + 4 + 4 + 4 + 32;
static CACHE_TMP_NONCE: AtomicU64 = AtomicU64::new(0);

const SEC_TAG_UNIFORM: u8 = 0;
const SEC_TAG_PALETTED_U8: u8 = 1;
const SEC_TAG_PALETTED_U16: u8 = 2;
const SEC_TAG_RAW_U32: u8 = 3;

/// Saves a [`LoadedDimension`] to a compact `.arrowmap` binary file on disk.
pub fn save_arrowmap(path: &Path, dim: &LoadedDimension) -> WorldResult<()> {
    let bytes = encode_arrowmap_bytes(dim)?;
    atomic_write_file(path, &bytes)
}

/// Loads a [`LoadedDimension`] from a compact `.arrowmap` binary file on disk.
pub fn load_arrowmap(path: &Path) -> WorldResult<LoadedDimension> {
    let bytes = fs::read(path)?;
    decode_arrowmap_bytes(&bytes)
}

/// Serializes a [`LoadedDimension`] into an in-memory `.arrowmap` byte buffer.
pub fn encode_arrowmap_bytes(dim: &LoadedDimension) -> WorldResult<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_LEN + 4096);
    out.extend_from_slice(ARROWMAP_MAGIC);
    out.extend_from_slice(&ARROWMAP_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&DATA_VERSION_26_3.to_le_bytes());
    let threshold_i32 = dim
        .compression_threshold
        .map_or(-1i32, |v| i32::try_from(v).unwrap_or(i32::MAX));
    out.extend_from_slice(&threshold_i32.to_le_bytes());

    let mut raw_body = Vec::with_capacity(64 * 1024);

    // 1. Pre-encoded chunk packets (sorted deterministically by (cx, cz)).
    let mut chunk_keys: Vec<(i32, i32)> = dim.chunks.keys().copied().collect();
    chunk_keys.sort_unstable();
    write_u32(&mut raw_body, chunk_keys.len() as u32);
    for (cx, cz) in chunk_keys {
        let payload = &dim.chunks[&(cx, cz)];
        write_i32(&mut raw_body, cx);
        write_i32(&mut raw_body, cz);
        write_u32(&mut raw_body, payload.len() as u32);
        raw_body.extend_from_slice(payload);
    }

    // 2. Compact collision grid (sorted deterministically by (cx, cz)).
    let mut col_keys: Vec<(i32, i32)> = dim.collision.chunks().keys().copied().collect();
    col_keys.sort_unstable();
    write_u32(&mut raw_body, col_keys.len() as u32);
    for (cx, cz) in col_keys {
        let col_chunk = &dim.collision.chunks()[&(cx, cz)];
        write_i32(&mut raw_body, cx);
        write_i32(&mut raw_body, cz);
        for sec in &col_chunk.sections {
            encode_collision_section(sec, &mut raw_body);
        }
    }

    // 3. Extracted Display Entities.
    let displays_json = serde_json::to_vec(&dim.displays)?;
    write_u32(&mut raw_body, displays_json.len() as u32);
    raw_body.extend_from_slice(&displays_json);

    // Compress body with fast Zlib.
    let mut enc = ZlibEncoder::new(out, Compression::fast());
    enc.write_all(&raw_body)?;
    Ok(enc.finish()?)
}

/// Deserializes a [`LoadedDimension`] from an in-memory `.arrowmap` byte buffer.
pub fn decode_arrowmap_bytes(bytes: &[u8]) -> WorldResult<LoadedDimension> {
    if bytes.len() < HEADER_LEN {
        return Err(WorldError::InvalidArrowMap(format!(
            "buffer too short ({} bytes, need at least {HEADER_LEN})",
            bytes.len()
        )));
    }
    if &bytes[0..8] != ARROWMAP_MAGIC {
        return Err(WorldError::InvalidArrowMap(
            "invalid magic header (expected ARWMAP01)".into(),
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != ARROWMAP_FORMAT_VERSION {
        return Err(WorldError::InvalidArrowMap(format!(
            "unsupported format version {version} (expected {ARROWMAP_FORMAT_VERSION})"
        )));
    }
    let data_version = i32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if data_version != DATA_VERSION_26_3 {
        return Err(WorldError::DataVersionMismatch {
            expected: DATA_VERSION_26_3,
            found: data_version,
        });
    }
    let threshold_i32 = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let compression_threshold = if threshold_i32 < 0 {
        None
    } else {
        Some(threshold_i32 as usize)
    };

    let mut dec = ZlibDecoder::new(&bytes[HEADER_LEN..]);
    let mut body = Vec::new();
    dec.read_to_end(&mut body)?;

    let mut cur = body.as_slice();

    // 1. Pre-encoded chunk packets.
    let chunk_count = read_u32(&mut cur)? as usize;
    let mut chunks: HashMap<(i32, i32), Arc<Bytes>> = HashMap::with_capacity(chunk_count);
    for _ in 0..chunk_count {
        let cx = read_i32(&mut cur)?;
        let cz = read_i32(&mut cur)?;
        let len = read_u32(&mut cur)? as usize;
        let payload = read_slice(&mut cur, len)?;
        chunks.insert((cx, cz), Arc::new(Bytes::copy_from_slice(payload)));
    }

    // 2. Collision grid.
    let col_count = read_u32(&mut cur)? as usize;
    let mut collision = WorldCollisionGrid::new();
    for _ in 0..col_count {
        let cx = read_i32(&mut cur)?;
        let cz = read_i32(&mut cur)?;
        let mut sections: Vec<CollisionSection> = Vec::with_capacity(SECTION_COUNT);
        for _ in 0..SECTION_COUNT {
            sections.push(decode_collision_section(&mut cur)?);
        }
        let sections_arr: [CollisionSection; SECTION_COUNT] = sections
            .try_into()
            .map_err(|_| WorldError::InvalidArrowMap("section count mismatch".into()))?;
        collision.insert_chunk(cx, cz, ChunkCollisionData { sections: sections_arr });
    }

    // 3. Extracted Display Entities.
    let displays_len = read_u32(&mut cur)? as usize;
    let displays_bytes = read_slice(&mut cur, displays_len)?;
    let displays: Vec<ExtractedDisplayProp> = serde_json::from_slice(displays_bytes)?;

    Ok(LoadedDimension {
        chunks,
        collision: Arc::new(collision),
        displays,
        block_entities: HashMap::new(),
        compression_threshold,
    })
}

fn encode_collision_section(sec: &CollisionSection, out: &mut Vec<u8>) {
    match sec {
        CollisionSection::Uniform(id) => {
            out.push(SEC_TAG_UNIFORM);
            write_u32(out, *id);
        }
        CollisionSection::Dense16(_) | CollisionSection::Dense32(_) => {
            // Build compact palette for disk serialization.
            let mut palette: Vec<u32> = Vec::new();
            let mut map: HashMap<u32, u16> = HashMap::new();
            let mut indices = [0u16; SECTION_VOLUME];
            let mut palette_overflow = false;

            for (i, slot) in indices.iter_mut().enumerate() {
                let id = sec.get(i);
                if let Some(&pidx) = map.get(&id) {
                    *slot = pidx;
                } else if palette.len() < SECTION_VOLUME {
                    let pidx = palette.len() as u16;
                    palette.push(id);
                    map.insert(id, pidx);
                    *slot = pidx;
                } else {
                    palette_overflow = true;
                    break;
                }
            }

            if palette_overflow {
                out.push(SEC_TAG_RAW_U32);
                for i in 0..SECTION_VOLUME {
                    write_u32(out, sec.get(i));
                }
            } else if palette.len() == 1 {
                out.push(SEC_TAG_UNIFORM);
                write_u32(out, palette[0]);
            } else if palette.len() <= 256 {
                out.push(SEC_TAG_PALETTED_U8);
                write_u16(out, palette.len() as u16);
                for &id in &palette {
                    write_u32(out, id);
                }
                for &pidx in &indices {
                    out.push(pidx as u8);
                }
            } else {
                out.push(SEC_TAG_PALETTED_U16);
                write_u16(out, palette.len() as u16);
                for &id in &palette {
                    write_u32(out, id);
                }
                for &pidx in &indices {
                    write_u16(out, pidx);
                }
            }
        }
    }
}

fn decode_collision_section(cur: &mut &[u8]) -> WorldResult<CollisionSection> {
    let tag = read_u8(cur)?;
    match tag {
        SEC_TAG_UNIFORM => Ok(CollisionSection::Uniform(read_u32(cur)?)),
        SEC_TAG_PALETTED_U8 => {
            let pal_len = usize::from(read_u16(cur)?);
            let mut palette = Vec::with_capacity(pal_len);
            for _ in 0..pal_len {
                palette.push(read_u32(cur)?);
            }
            let raw_idx = read_slice(cur, SECTION_VOLUME)?;
            let mut arr = [0u32; SECTION_VOLUME];
            for (dst, &b) in arr.iter_mut().zip(raw_idx.iter()) {
                *dst = palette.get(usize::from(b)).copied().unwrap_or(0);
            }
            Ok(CollisionSection::from_dense_u32(&arr))
        }
        SEC_TAG_PALETTED_U16 => {
            let pal_len = usize::from(read_u16(cur)?);
            let mut palette = Vec::with_capacity(pal_len);
            for _ in 0..pal_len {
                palette.push(read_u32(cur)?);
            }
            let mut arr = [0u32; SECTION_VOLUME];
            for dst in &mut arr {
                let idx = usize::from(read_u16(cur)?);
                *dst = palette.get(idx).copied().unwrap_or(0);
            }
            Ok(CollisionSection::from_dense_u32(&arr))
        }
        SEC_TAG_RAW_U32 => {
            let mut arr = [0u32; SECTION_VOLUME];
            for dst in &mut arr {
                *dst = read_u32(cur)?;
            }
            Ok(CollisionSection::from_dense_u32(&arr))
        }
        other => Err(WorldError::InvalidArrowMap(format!(
            "unknown collision section tag {other}"
        ))),
    }
}

#[inline]
fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn read_u8(cur: &mut &[u8]) -> WorldResult<u8> {
    if cur.is_empty() {
        return Err(WorldError::InvalidArrowMap("unexpected EOF reading u8".into()));
    }
    let v = cur[0];
    *cur = &cur[1..];
    Ok(v)
}

fn read_u16(cur: &mut &[u8]) -> WorldResult<u16> {
    let s = read_slice(cur, 2)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(cur: &mut &[u8]) -> WorldResult<u32> {
    let s = read_slice(cur, 4)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_i32(cur: &mut &[u8]) -> WorldResult<i32> {
    let s = read_slice(cur, 4)?;
    Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_slice<'a>(cur: &mut &'a [u8], len: usize) -> WorldResult<&'a [u8]> {
    if cur.len() < len {
        return Err(WorldError::InvalidArrowMap(format!(
            "unexpected EOF: needed {len} bytes, had {}",
            cur.len()
        )));
    }
    let (head, tail) = cur.split_at(len);
    *cur = tail;
    Ok(head)
}

fn read_i16(cur: &mut &[u8]) -> WorldResult<i16> {
    let s = read_slice(cur, 2)?;
    Ok(i16::from_le_bytes([s[0], s[1]]))
}

/// Computes a deterministic SHA-256 fingerprint over an Anvil dimension's `.mca`/`.mcc`
/// metadata (`region/` or root + `entities/`), biome registry mapping, `DATA_VERSION_26_3`,
/// and `compression_threshold`. Any added, removed, resized, or modified region file or
/// changed biome registry immediately invalidates the cache.
pub fn fingerprint_anvil_dimension(
    dir: &Path,
    biome_registry_map: &HashMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<[u8; 32]> {
    let mut entries: Vec<(String, u64, i64, u32)> = Vec::new();
    let region_sub = dir.join("region");
    if region_sub.is_dir() {
        collect_anvil_stats(&region_sub, "region", &mut entries)?;
    } else {
        collect_anvil_stats(dir, "", &mut entries)?;
    }
    let entities_sub = dir.join("entities");
    if entities_sub.is_dir() {
        collect_anvil_stats(&entities_sub, "entities", &mut entries)?;
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut biome_entries: Vec<(&String, &i32)> = biome_registry_map.iter().collect();
    biome_entries.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then(x.cmp(y)));

    let mut sha = Sha256::new();
    sha.update(b"ARWMAP02-fingerprint\0");
    sha.update(DATA_VERSION_26_3.to_le_bytes());
    let thresh = compression_threshold.map_or(-1i32, |v| i32::try_from(v).unwrap_or(i32::MAX));
    sha.update(thresh.to_le_bytes());

    sha.update((entries.len() as u64).to_le_bytes());
    for (rel, len, secs, nanos) in entries {
        sha.update((rel.len() as u64).to_le_bytes());
        sha.update(rel.as_bytes());
        sha.update(len.to_le_bytes());
        sha.update(secs.to_le_bytes());
        sha.update(nanos.to_le_bytes());
    }

    sha.update((biome_entries.len() as u64).to_le_bytes());
    for (name, id) in biome_entries {
        sha.update((name.len() as u64).to_le_bytes());
        sha.update(name.as_bytes());
        sha.update(id.to_le_bytes());
    }

    Ok(sha.finalize().into())
}

fn collect_anvil_stats(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, u64, i64, u32)>,
) -> WorldResult<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !matches!(path.extension().and_then(|s| s.to_str()), Some("mca" | "mcc")) {
            continue;
        }
        let meta = fs::metadata(&path)?;
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let (secs, nanos) = match meta.modified()?.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                (-(d.as_secs() as i64), d.subsec_nanos())
            }
        };
        out.push((rel, meta.len(), secs, nanos));
    }
    Ok(())
}

/// Encodes a [`LoadedDimension`] into an `ARWMAP02` fingerprinted binary buffer
/// (preserving pre-encoded chunks, collision grid, display entities, AND block entities).
pub fn encode_arrowmap_v2_bytes(
    dim: &LoadedDimension,
    fingerprint: &[u8; 32],
) -> WorldResult<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_V2_LEN + 8192);
    out.extend_from_slice(ARROWMAP_V2_MAGIC);
    out.extend_from_slice(&ARROWMAP_V2_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&DATA_VERSION_26_3.to_le_bytes());
    let threshold_i32 = dim
        .compression_threshold
        .map_or(-1i32, |v| i32::try_from(v).unwrap_or(i32::MAX));
    out.extend_from_slice(&threshold_i32.to_le_bytes());
    out.extend_from_slice(fingerprint);

    let mut raw_body = Vec::with_capacity(128 * 1024);

    // 1. Pre-encoded chunk packets.
    let mut chunk_keys: Vec<(i32, i32)> = dim.chunks.keys().copied().collect();
    chunk_keys.sort_unstable();
    write_u32(&mut raw_body, chunk_keys.len() as u32);
    for (cx, cz) in chunk_keys {
        let payload = &dim.chunks[&(cx, cz)];
        write_i32(&mut raw_body, cx);
        write_i32(&mut raw_body, cz);
        write_u32(&mut raw_body, payload.len() as u32);
        raw_body.extend_from_slice(payload);
    }

    // 2. Compact collision grid.
    let mut col_keys: Vec<(i32, i32)> = dim.collision.chunks().keys().copied().collect();
    col_keys.sort_unstable();
    write_u32(&mut raw_body, col_keys.len() as u32);
    for (cx, cz) in col_keys {
        let col_chunk = &dim.collision.chunks()[&(cx, cz)];
        write_i32(&mut raw_body, cx);
        write_i32(&mut raw_body, cz);
        for sec in &col_chunk.sections {
            encode_collision_section(sec, &mut raw_body);
        }
    }

    // 3. Extracted Display Entities.
    let displays_json = serde_json::to_vec(&dim.displays)?;
    write_u32(&mut raw_body, displays_json.len() as u32);
    raw_body.extend_from_slice(&displays_json);

    // 4. Block Entities (preserving exact 26.3 Network NBT).
    let mut be_keys: Vec<(i32, i32)> = dim.block_entities.keys().copied().collect();
    be_keys.sort_unstable();
    write_u32(&mut raw_body, be_keys.len() as u32);
    let mut nbt_buf = BytesMut::with_capacity(256);
    for (cx, cz) in be_keys {
        let list = &dim.block_entities[&(cx, cz)];
        write_i32(&mut raw_body, cx);
        write_i32(&mut raw_body, cz);
        write_u32(&mut raw_body, list.len() as u32);
        for be in list {
            raw_body.push(be.local_x);
            raw_body.extend_from_slice(&be.y.to_le_bytes());
            raw_body.push(be.local_z);
            write_i32(&mut raw_body, be.block_entity_type);
            nbt_buf.clear();
            NbtTag::encode_optional_network(be.nbt.as_ref(), &mut nbt_buf)
                .map_err(|e| WorldError::InvalidArrowMap(format!("block entity NBT encode: {e}")))?;
            write_u32(&mut raw_body, nbt_buf.len() as u32);
            raw_body.extend_from_slice(&nbt_buf);
        }
    }

    let mut enc = ZlibEncoder::new(out, Compression::fast());
    enc.write_all(&raw_body)?;
    Ok(enc.finish()?)
}

/// Decodes an `ARWMAP02` binary buffer, verifying `expected_fingerprint` before inflating
/// so stale caches are rejected in O(1) header time (~52 bytes).
pub fn decode_arrowmap_v2_bytes(
    bytes: &[u8],
    expected_fingerprint: Option<&[u8; 32]>,
) -> WorldResult<(LoadedDimension, [u8; 32])> {
    if bytes.len() < HEADER_V2_LEN {
        return Err(WorldError::InvalidArrowMap(format!(
            "v2 buffer too short ({} bytes, need at least {HEADER_V2_LEN})",
            bytes.len()
        )));
    }
    if &bytes[0..8] != ARROWMAP_V2_MAGIC {
        return Err(WorldError::InvalidArrowMap(
            "invalid v2 magic header (expected ARWMAP02)".into(),
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != ARROWMAP_V2_FORMAT_VERSION {
        return Err(WorldError::InvalidArrowMap(format!(
            "unsupported v2 format version {version}"
        )));
    }
    let data_version = i32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if data_version != DATA_VERSION_26_3 {
        return Err(WorldError::DataVersionMismatch {
            expected: DATA_VERSION_26_3,
            found: data_version,
        });
    }
    let threshold_i32 = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let compression_threshold = if threshold_i32 < 0 {
        None
    } else {
        Some(threshold_i32 as usize)
    };
    let mut stored_fp = [0u8; 32];
    stored_fp.copy_from_slice(&bytes[20..52]);
    if let Some(exp) = expected_fingerprint
        && &stored_fp != exp
    {
        return Err(WorldError::InvalidArrowMap(
            "ARWMAP02 source fingerprint mismatch (stale cache)".into(),
        ));
    }

    let mut dec = ZlibDecoder::new(&bytes[HEADER_V2_LEN..]);
    let mut body = Vec::new();
    dec.read_to_end(&mut body)?;

    let mut cur = body.as_slice();

    // 1. Pre-encoded chunk packets.
    let chunk_count = read_u32(&mut cur)? as usize;
    let mut chunks: HashMap<(i32, i32), Arc<Bytes>> = HashMap::with_capacity(chunk_count);
    for _ in 0..chunk_count {
        let cx = read_i32(&mut cur)?;
        let cz = read_i32(&mut cur)?;
        let len = read_u32(&mut cur)? as usize;
        let payload = read_slice(&mut cur, len)?;
        chunks.insert((cx, cz), Arc::new(Bytes::copy_from_slice(payload)));
    }

    // 2. Collision grid.
    let col_count = read_u32(&mut cur)? as usize;
    let mut collision = WorldCollisionGrid::new();
    for _ in 0..col_count {
        let cx = read_i32(&mut cur)?;
        let cz = read_i32(&mut cur)?;
        let mut sections: Vec<CollisionSection> = Vec::with_capacity(SECTION_COUNT);
        for _ in 0..SECTION_COUNT {
            sections.push(decode_collision_section(&mut cur)?);
        }
        let sections_arr: [CollisionSection; SECTION_COUNT] = sections
            .try_into()
            .map_err(|_| WorldError::InvalidArrowMap("section count mismatch".into()))?;
        collision.insert_chunk(cx, cz, ChunkCollisionData { sections: sections_arr });
    }

    // 3. Extracted Display Entities.
    let displays_len = read_u32(&mut cur)? as usize;
    let displays_bytes = read_slice(&mut cur, displays_len)?;
    let displays: Vec<ExtractedDisplayProp> = serde_json::from_slice(displays_bytes)?;

    // 4. Block Entities.
    let be_chunk_count = read_u32(&mut cur)? as usize;
    let mut block_entities: HashMap<(i32, i32), Vec<BlockEntityData>> =
        HashMap::with_capacity(be_chunk_count);
    for _ in 0..be_chunk_count {
        let cx = read_i32(&mut cur)?;
        let cz = read_i32(&mut cur)?;
        let count = read_u32(&mut cur)? as usize;
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            let local_x = read_u8(&mut cur)?;
            let y = read_i16(&mut cur)?;
            let local_z = read_u8(&mut cur)?;
            let block_entity_type = read_i32(&mut cur)?;
            let nbt_len = read_u32(&mut cur)? as usize;
            let nbt_slice = read_slice(&mut cur, nbt_len)?;
            let mut reader = PacketReader::new(nbt_slice);
            let nbt = NbtTag::decode_optional_network(&mut reader).map_err(|e| {
                WorldError::InvalidArrowMap(format!("block entity NBT decode: {e}"))
            })?;
            list.push(BlockEntityData {
                local_x,
                y,
                local_z,
                block_entity_type,
                nbt,
            });
        }
        block_entities.insert((cx, cz), list);
    }

    Ok((
        LoadedDimension {
            chunks,
            collision: Arc::new(collision),
            displays,
            block_entities,
            compression_threshold,
        },
        stored_fp,
    ))
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> WorldResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "cache file name required")
    })?;
    let nonce = CACHE_TMP_NONCE.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| std::io::Error::other("cache temporary file nonce exhausted"))?;
    let mut temp_name = name.to_os_string();
    temp_name.push(format!(".tmp.{}.{nonce}", std::process::id()));
    let tmp_path: PathBuf = parent.join(temp_name);
    // Only this call's successfully created temporary file is eligible for cleanup.
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp_path)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(error) = written {
        return Err(cache_cleanup_error(&tmp_path, error).into());
    }
    // Same-directory rename is the only publication. A failed replacement
    // must never unlink/truncate a prior good map (including Windows).
    if let Err(error) = fs::rename(&tmp_path, path) {
        return Err(cache_cleanup_error(&tmp_path, error).into());
    }
    // This cache is rebuildable, not the authoritative WAL. On Unix also
    // sync its containing directory; a barrier failure is reported, never
    // followed by a destructive rollback of the published name.
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn cache_cleanup_error(temporary: &Path, publication: std::io::Error) -> std::io::Error {
    match fs::remove_file(temporary) {
        Ok(()) => publication,
        Err(cleanup) if cleanup.kind() == std::io::ErrorKind::NotFound => publication,
        Err(cleanup) => std::io::Error::new(publication.kind(),
            format!("cache write/publication failed: {publication}; temporary cleanup failed: {cleanup}")),
    }
}

/// Loads an Anvil dimension using a fingerprinted `ARWMAP02` binary cache at `cache_path`.
///
/// - On cache hit (matching source `.mca`/`.mcc` metadata, biome registry, `DATA_VERSION_26_3`,
///   and `compression_threshold`), loads directly from `cache_path` in tens of milliseconds.
/// - On cache miss, stale fingerprint, or corrupt file, falls back transparently to
///   [`load_anvil_dimension`] and atomically refreshes `cache_path` (best-effort; read-only
///   cache directories never fail world loading).
///
/// Returns `(loaded_dimension, cache_hit)`.
pub fn load_anvil_dimension_cached(
    dir: &Path,
    cache_path: &Path,
    biome_registry_map: &HashMap<String, i32>,
    compression_threshold: Option<usize>,
) -> WorldResult<(LoadedDimension, bool)> {
    let fingerprint = fingerprint_anvil_dimension(dir, biome_registry_map, compression_threshold)?;

    if cache_path.is_file() {
        // Fast header-only fingerprint check before reading the entire cache file.
        let header_matches = File::open(cache_path)
            .ok()
            .and_then(|mut f| {
                let mut hdr = [0u8; HEADER_V2_LEN];
                f.read_exact(&mut hdr).ok()?;
                Some(&hdr[0..8] == ARROWMAP_V2_MAGIC && &hdr[20..52] == &fingerprint)
            })
            .unwrap_or(false);

        if header_matches {
            match fs::read(cache_path)
                .map_err(WorldError::Io)
                .and_then(|raw| decode_arrowmap_v2_bytes(&raw, Some(&fingerprint)))
            {
                Ok((loaded, _)) => {
                    info!(
                        dir = %dir.display(),
                        cache = %cache_path.display(),
                        chunks = loaded.chunk_count(),
                        block_entities = loaded.block_entity_count(),
                        "Loaded dimension from ARWMAP02 fingerprinted cache (HIT)"
                    );
                    return Ok((loaded, true));
                }
                Err(err) => {
                    warn!(
                        cache = %cache_path.display(),
                        error = %err,
                        "ARWMAP02 cache decode failed; falling back to cold Anvil load"
                    );
                }
            }
        }
    }

    let loaded = load_anvil_dimension(dir, biome_registry_map, compression_threshold)?;
    match encode_arrowmap_v2_bytes(&loaded, &fingerprint)
        .and_then(|encoded| atomic_write_file(cache_path, &encoded))
    {
        Ok(()) => {
            info!(
                dir = %dir.display(),
                cache = %cache_path.display(),
                chunks = loaded.chunk_count(),
                "Saved ARWMAP02 fingerprinted cold-boot cache"
            );
        }
        Err(err) => {
            warn!(
                cache = %cache_path.display(),
                error = %err,
                "Failed to persist ARWMAP02 cache (non-fatal; world loaded from Anvil)"
            );
        }
    }
    Ok((loaded, false))
}

#[cfg(test)]
mod v2_tests {
    use super::*;
    use crate::map::build_demo_courtyard;
    use arrow_protocol::nbt::NbtCompound;

    #[test]
    fn arrowmap_v2_roundtrip_preserves_chunks_collision_displays_and_block_entities() {
        let mut dim = build_demo_courtyard(Some(256));
        let mut be_tag = NbtCompound::new();
        be_tag.insert("id", NbtTag::String("minecraft:sign".into()));
        dim.block_entities.insert(
            (0, 0),
            vec![BlockEntityData {
                local_x: 3,
                y: 65,
                local_z: 7,
                block_entity_type: 7,
                nbt: Some(NbtTag::Compound(be_tag)),
            }],
        );
        let fp = [0xABu8; 32];
        let encoded = encode_arrowmap_v2_bytes(&dim, &fp).unwrap();
        let (decoded, decoded_fp) = decode_arrowmap_v2_bytes(&encoded, Some(&fp)).unwrap();
        assert_eq!(decoded_fp, fp);
        assert_eq!(decoded.chunk_count(), dim.chunk_count());
        assert_eq!(decoded.block_entity_count(), 1);
        assert_eq!(decoded.chunk_block_entities(0, 0)[0].y, 65);
        assert_eq!(decoded.compression_threshold, Some(256));

        // Stale fingerprint rejected immediately.
        let wrong_fp = [0xCDu8; 32];
        assert!(decode_arrowmap_v2_bytes(&encoded, Some(&wrong_fp)).is_err());
    }
}
