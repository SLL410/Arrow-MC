//! Immutable, SHA-pinned official Protocol 777 configuration capture (R-283).
//!
//! The capture was produced by the official server with empty selected known
//! packs. Keep those exact payloads and derive typed values and dynamic IDs
//! from the captured wire order, never from JSON resource enumeration.
use super::{
    OfficialError, PACKETS_SHA, RegistryReport, SERVER_SHA, invalid, jar_reader::Jar, parse_json,
    validate_hash,
};
use arrow_protocol::{
    ClientboundPacket, NbtTag, PROTOCOL_VERSION, PacketReader, ProtocolError,
    packets::config::{
        KnownPack, RegistryData, RegistryEntry, RegistryTags, SYNCHRONIZED_REGISTRIES_26_3,
        TagEntry, UpdateEnabledFeatures, UpdateTags,
    },
};
use bytes::BytesMut;
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
};

const GZIP_SHA: &str = "fc3ef04d8be26c25efd276a2eaba583b2c3e9d4a35a5c6130247a2f8b515caff";
const JSON_SHA: &str = "045b3e5dd9d205ef789b2956ae45d59c067e36910053f7188f1055a7613b3f5e";
const GZIP_LEN: usize = 65_878;
const JSON_LEN: usize = 305_938;
const MAX_ENTRIES: usize = 65_536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    schema: String,
    protocol_version: i32,
    server_jar_sha256: String,
    packets_json_sha256: String,
    known_packs_offered: Vec<CapturedPack>,
    enabled_features: Vec<String>,
    enabled_features_wire_b64: String,
    config_packet_order: Vec<String>,
    registry_count: usize,
    registries: Vec<CapturedRegistry>,
    update_tags: Vec<CapturedPayload>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapturedPack {
    namespace: String,
    id: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapturedRegistry {
    registry: String,
    entries: Vec<String>,
    wire_payload_sha256: String,
    wire_payload_len: usize,
    wire_payload_b64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapturedPayload {
    wire_payload_sha256: String,
    wire_payload_len: usize,
    wire_payload_b64: String,
}

type RegistryIndices = BTreeMap<String, BTreeMap<String, u32>>;

pub(super) struct ConfigData {
    pub(super) registries: Vec<RegistryData>,
    pub(super) registry_payloads: Vec<Vec<u8>>,
    pub(super) tags: UpdateTags,
    pub(super) tags_payloads: Vec<Vec<u8>>,
    pub(super) features: UpdateEnabledFeatures,
    pub(super) features_payload: Vec<u8>,
    pub(super) known_packs: Vec<KnownPack>,
    indices: RegistryIndices,
}

fn protocol(error: ProtocolError) -> OfficialError {
    invalid(format!("official configuration wire: {error}"))
}

/// Decode strict padded RFC4648 base64: no whitespace, alternate alphabet,
/// interior padding, extra padding, or nonzero unused tail bits.
pub(super) fn decode_base64(input: &str) -> Result<Vec<u8>, OfficialError> {
    fn digit(c: u8) -> Result<u8, OfficialError> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(invalid("invalid official capture base64 digit")),
        }
    }
    let (chunks, remainder) = input.as_bytes().as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(invalid("invalid official capture base64 length"));
    }
    let mut bytes = Vec::with_capacity(chunks.len() * 3);
    for (i, [a, b, c, d]) in chunks.iter().copied().enumerate() {
        let (a, b) = (digit(a)?, digit(b)?);
        let last = i + 1 == chunks.len();
        bytes.push((a << 2) | (b >> 4));
        if c == b'=' {
            if !last || d != b'=' || b & 15 != 0 {
                return Err(invalid("invalid official capture base64 padding"));
            }
            continue;
        }
        let c = digit(c)?;
        bytes.push((b << 4) | (c >> 2));
        if d == b'=' {
            if !last || c & 3 != 0 {
                return Err(invalid("invalid official capture base64 padding"));
            }
        } else {
            bytes.push((c << 6) | digit(d)?);
        }
    }
    Ok(bytes)
}

fn payload(label: &str, b64: &str, length: usize, sha: &str) -> Result<Vec<u8>, OfficialError> {
    let bytes = decode_base64(b64)?;
    if bytes.len() != length {
        return Err(invalid(format!("capture payload length mismatch: {label}")));
    }
    validate_hash(label, &bytes, sha)?;
    Ok(bytes)
}

pub(super) fn capture_json(gzip: &[u8]) -> Result<Vec<u8>, OfficialError> {
    if gzip.len() != GZIP_LEN {
        return Err(invalid(
            "official configuration capture gzip length mismatch",
        ));
    }
    validate_hash("official configuration capture gzip", gzip, GZIP_SHA)?;
    let mut raw = Vec::with_capacity(JSON_LEN);
    GzDecoder::new(gzip)
        .take((JSON_LEN + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| invalid(format!("official configuration capture gzip: {e}")))?;
    if raw.len() != JSON_LEN {
        return Err(invalid(
            "official configuration capture JSON length mismatch",
        ));
    }
    validate_hash("official configuration capture JSON", &raw, JSON_SHA)?;
    Ok(raw)
}

fn read_capture(path: &Path) -> Result<Capture, OfficialError> {
    let mut gzip = Vec::with_capacity(GZIP_LEN);
    File::open(path)
        .and_then(|file| file.take((GZIP_LEN + 1) as u64).read_to_end(&mut gzip))
        .map_err(|source| OfficialError::Read {
            path: path.to_owned(),
            source,
        })?;
    parse_json("official configuration capture", &capture_json(&gzip)?)
}

fn verify_encoding(
    packet: &impl ClientboundPacket,
    original: &[u8],
    label: &str,
) -> Result<(), OfficialError> {
    let mut encoded = BytesMut::new();
    packet.encode(&mut encoded).map_err(protocol)?;
    if encoded.as_ref() != original {
        return Err(invalid(format!(
            "official configuration wire roundtrip mismatch: {label}"
        )));
    }
    Ok(())
}

fn decode_registry(bytes: &[u8]) -> Result<RegistryData, OfficialError> {
    let mut reader = PacketReader::new(bytes);
    let registry_id = reader.read_identifier().map_err(protocol)?;
    let entries = reader
        .read_vec(MAX_ENTRIES, |r| {
            Ok(RegistryEntry {
                id: r.read_identifier()?,
                data: r.read_option(NbtTag::decode_network)?,
            })
        })
        .map_err(protocol)?;
    if !reader.is_empty() || entries.is_empty() || entries.iter().any(|entry| entry.data.is_none())
    {
        return Err(invalid(
            "registry capture must contain complete full-NBT entries and no trailing bytes",
        ));
    }
    Ok(RegistryData {
        registry_id,
        entries,
    })
}

fn decode_tags(bytes: &[u8]) -> Result<UpdateTags, OfficialError> {
    let mut reader = PacketReader::new(bytes);
    let registries = reader
        .read_vec(128, |r| {
            Ok(RegistryTags {
                registry_id: r.read_identifier()?,
                tags: r.read_vec(MAX_ENTRIES, |r| {
                    Ok(TagEntry {
                        name: r.read_identifier()?,
                        entries: r.read_vec(MAX_ENTRIES, PacketReader::read_varint)?,
                    })
                })?,
            })
        })
        .map_err(protocol)?;
    if !reader.is_empty() || registries.is_empty() {
        return Err(invalid("invalid official update_tags payload"));
    }
    Ok(UpdateTags { registries })
}

fn decode_features(bytes: &[u8]) -> Result<UpdateEnabledFeatures, OfficialError> {
    let mut reader = PacketReader::new(bytes);
    let features = reader
        .read_vec(64, PacketReader::read_identifier)
        .map_err(protocol)?;
    if !reader.is_empty() || features.is_empty() {
        return Err(invalid("invalid official enabled features payload"));
    }
    Ok(UpdateEnabledFeatures { features })
}

fn validate_tag_ids(
    tags: &UpdateTags,
    dynamic: &RegistryIndices,
    static_reports: &BTreeMap<String, RegistryReport>,
) -> Result<(), OfficialError> {
    let mut seen_registries = BTreeSet::new();
    for registry in &tags.registries {
        let key = registry.registry_id.as_str();
        if !seen_registries.insert(key) {
            return Err(invalid(format!("duplicate tag registry {key}")));
        }
        let ids = if let Some(indices) = dynamic.get(key) {
            indices.values().copied().collect::<BTreeSet<_>>()
        } else {
            let report = static_reports
                .get(key)
                .ok_or_else(|| invalid(format!("unknown tag registry {key}")))?;
            report
                .entries
                .values()
                .map(|entry| entry.protocol_id)
                .collect::<BTreeSet<_>>()
        };
        let mut seen_tags = BTreeSet::new();
        for tag in &registry.tags {
            if !seen_tags.insert(tag.name.as_str()) {
                return Err(invalid(format!(
                    "duplicate tag in {key}: {}",
                    tag.name.as_str()
                )));
            }
            let mut seen_ids = BTreeSet::new();
            for &id in &tag.entries {
                let id =
                    u32::try_from(id).map_err(|_| invalid("negative official tag member ID"))?;
                if !ids.contains(&id) || !seen_ids.insert(id) {
                    return Err(invalid(format!(
                        "invalid or duplicate member {id} in {key}/{}",
                        tag.name.as_str()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Cross-check the recorded ordering table against the actual pinned JAR's
/// resource names/definitions where the N2 consumers require dynamic IDs.
fn verify_definitions(
    jar: &Jar<'_>,
    registry: &str,
    index: &BTreeMap<String, u32>,
    expected_count: usize,
) -> Result<(), OfficialError> {
    let path = registry
        .strip_prefix("minecraft:")
        .ok_or_else(|| invalid("unexpected dynamic registry namespace"))?;
    let prefix = format!("data/minecraft/{path}/");
    let mut names = BTreeSet::new();
    for entry in jar.names() {
        let Some(name) = entry
            .strip_prefix(prefix.as_str())
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        let definition: serde_json::Value = parse_json(entry, &jar.read(entry, 4 * 1024 * 1024)?)?;
        if !definition.is_object() || !names.insert(format!("minecraft:{name}")) {
            return Err(invalid(format!("invalid dynamic definition {entry}")));
        }
    }
    if names.len() != expected_count || names.iter().ne(index.keys()) {
        return Err(invalid(format!(
            "official capture/JAR dynamic entries mismatch: {registry}"
        )));
    }
    Ok(())
}

impl ConfigData {
    pub(super) fn load(
        path: &Path,
        jar: &Jar<'_>,
        static_reports: &BTreeMap<String, RegistryReport>,
    ) -> Result<Self, OfficialError> {
        let capture = read_capture(path)?;
        if capture.schema != "arrow-mc-official-26.3-config-capture-v1"
            || capture.protocol_version != PROTOCOL_VERSION
            || capture.server_jar_sha256 != SERVER_SHA
            || capture.packets_json_sha256 != PACKETS_SHA
            || capture.registry_count != SYNCHRONIZED_REGISTRIES_26_3.len()
            || capture.registries.len() != capture.registry_count
        {
            return Err(invalid(
                "official configuration capture provenance/count mismatch",
            ));
        }
        let expected_order = [
            "minecraft:custom_payload",
            "minecraft:update_enabled_features",
            "minecraft:select_known_packs",
        ]
        .into_iter()
        .chain(std::iter::repeat_n(
            "minecraft:registry_data",
            capture.registry_count,
        ))
        .chain(["minecraft:update_tags", "minecraft:finish_configuration"]);
        if capture
            .config_packet_order
            .iter()
            .map(String::as_str)
            .ne(expected_order)
        {
            return Err(invalid(
                "official configuration capture packet order mismatch",
            ));
        }
        let known_packs = capture
            .known_packs_offered
            .into_iter()
            .map(|p| KnownPack {
                namespace: p.namespace,
                id: p.id,
                version: p.version,
            })
            .collect::<Vec<_>>();
        if known_packs != [KnownPack::minecraft_core_26_3()] {
            return Err(invalid("unexpected official known packs"));
        }

        let features_payload = decode_base64(&capture.enabled_features_wire_b64)?;
        let features = decode_features(&features_payload)?;
        if capture.enabled_features != ["minecraft:vanilla"]
            || features
                .features
                .iter()
                .map(|f| f.as_str())
                .ne(capture.enabled_features.iter().map(String::as_str))
        {
            return Err(invalid("official enabled feature list/wire mismatch"));
        }
        verify_encoding(&features, &features_payload, "update_enabled_features")?;

        let mut registries = Vec::with_capacity(capture.registry_count);
        let mut registry_payloads = Vec::with_capacity(capture.registry_count);
        let mut indices = RegistryIndices::new();
        for (row, expected_id) in capture
            .registries
            .into_iter()
            .zip(SYNCHRONIZED_REGISTRIES_26_3.iter().copied())
        {
            if row.registry != expected_id {
                return Err(invalid("official synchronized registry order mismatch"));
            }
            let bytes = payload(
                &row.registry,
                &row.wire_payload_b64,
                row.wire_payload_len,
                &row.wire_payload_sha256,
            )?;
            let registry = decode_registry(&bytes)?;
            if registry.registry_id.as_str() != row.registry
                || registry
                    .entries
                    .iter()
                    .map(|entry| entry.id.as_str())
                    .ne(row.entries.iter().map(String::as_str))
            {
                return Err(invalid(format!(
                    "registry capture metadata/wire mismatch: {expected_id}"
                )));
            }
            let mut index = BTreeMap::new();
            for (id, entry) in registry.entries.iter().enumerate() {
                let id = u32::try_from(id).map_err(|_| invalid("registry entry id overflow"))?;
                if index.insert(entry.id.as_str().to_owned(), id).is_some() {
                    return Err(invalid(format!(
                        "duplicate registry entry in {expected_id}"
                    )));
                }
            }
            verify_encoding(&registry, &bytes, expected_id)?;
            if indices.insert(row.registry, index).is_some() {
                return Err(invalid("duplicate synchronized registry"));
            }
            registries.push(registry);
            registry_payloads.push(bytes);
        }
        for (registry, count) in [
            ("minecraft:enchantment", 43),
            ("minecraft:worldgen/biome", 67),
            ("minecraft:dimension_type", 4),
        ] {
            let index = indices
                .get(registry)
                .ok_or_else(|| invalid(format!("missing synchronized {registry}")))?;
            verify_definitions(jar, registry, index, count)?;
        }

        let [tag_row]: [CapturedPayload; 1] = capture
            .update_tags
            .try_into()
            .map_err(|_| invalid("unexpected update_tags frame count"))?;
        let tags_payload = payload(
            "update_tags",
            &tag_row.wire_payload_b64,
            tag_row.wire_payload_len,
            &tag_row.wire_payload_sha256,
        )?;
        let tags = decode_tags(&tags_payload)?;
        validate_tag_ids(&tags, &indices, static_reports)?;
        verify_encoding(&tags, &tags_payload, "update_tags")?;
        Ok(Self {
            registries,
            registry_payloads,
            tags,
            tags_payloads: vec![tags_payload],
            features,
            features_payload,
            known_packs,
            indices,
        })
    }

    pub(super) fn entry_id(&self, registry: &str, name: &str) -> Option<u32> {
        let entries = self.indices.get(registry)?;
        super::with_namespace(name, |name| entries.get(name).copied())
    }

    pub(super) fn registry_size(&self, registry: &str) -> usize {
        self.indices.get(registry).map_or(0, BTreeMap::len)
    }
}
