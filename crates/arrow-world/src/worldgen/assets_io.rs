use crate::block_props::{BlockStateTransforms, ExactBlockState};
use arrow_protocol::nbt::{NbtCompound, NbtTag, decode_named_compound};
use arrow_protocol::types::PacketReader;
use flate2::{Crc, bufread::GzDecoder, read::DeflateDecoder};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

pub(super) const OUTER: &str = "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64";
pub(super) const INNER: &str = "a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6";
pub(super) const BLOCKS: &str = "7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4";
pub(super) const BIOME_PARAMS: &str =
    "ca63573e405dba0ef1010d6b324feeaa7d6b5c4dc895ffb6daf0988f1e44ef79";
pub(super) const REGISTRIES: &str =
    "51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6";
pub(super) const MIB: usize = 1024 * 1024;
#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("asset invalid: {0}")]
    Invalid(String),
    #[error("NBT: {0}")]
    Nbt(String),
    #[error(transparent)]
    Block(#[from] crate::block_props::BlockTransformError),
}
pub type AssetResult<T> = Result<T, AssetError>;
pub(super) fn invalid(s: impl Into<String>) -> AssetError {
    AssetError::Invalid(s.into())
}
pub(super) fn checked(cond: bool, msg: &str) -> AssetResult<()> {
    if cond { Ok(()) } else { Err(invalid(msg)) }
}
pub(super) fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
pub(super) fn pinned(b: &[u8], sha: &str, name: &str) -> AssetResult<()> {
    if digest(b) != sha {
        Err(invalid(format!("{name} SHA256 mismatch")))
    } else {
        Ok(())
    }
}
pub(super) fn read_bounded(path: &Path, limit: usize) -> AssetResult<Vec<u8>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > limit as u64 {
        return Err(invalid(format!("{} exceeds file bound", path.display())));
    }
    let mut out = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut out)?;
    checked(out.len() <= limit, "file grew beyond bound")?;
    Ok(out)
}

#[derive(Clone, Debug)]
pub(super) struct ZipEntry {
    offset: usize,
    compressed: usize,
    expanded: usize,
    crc: u32,
    flags: u16,
    method: u16,
}
pub(super) struct ZipArchive<'a> {
    bytes: &'a [u8],
    directory: usize,
    pub(super) entries: BTreeMap<String, ZipEntry>,
}
pub(super) fn slice(b: &[u8], at: usize, len: usize) -> AssetResult<&[u8]> {
    let end = at
        .checked_add(len)
        .ok_or_else(|| invalid("ZIP offset overflow"))?;
    b.get(at..end).ok_or_else(|| invalid("ZIP truncated"))
}
pub(super) fn le16(b: &[u8], at: usize) -> AssetResult<u16> {
    Ok(u16::from_le_bytes(
        slice(b, at, 2)?
            .try_into()
            .map_err(|_| invalid("ZIP u16"))?,
    ))
}
pub(super) fn le32(b: &[u8], at: usize) -> AssetResult<u32> {
    Ok(u32::from_le_bytes(
        slice(b, at, 4)?
            .try_into()
            .map_err(|_| invalid("ZIP u32"))?,
    ))
}
pub(super) fn usize32(v: u32) -> AssetResult<usize> {
    usize::try_from(v).map_err(|_| invalid("ZIP size overflow"))
}
impl<'a> ZipArchive<'a> {
    // Single-disk ZIP32 only, as the two pinned official archives are. Entry
    // names, CRC, flags, central/local lengths and exact deflate consumption
    // all checked. No files extracted; filenames never used as OS paths.
    pub(super) fn open(bytes: &'a [u8]) -> AssetResult<Self> {
        checked(bytes.len() >= 22, "short ZIP")?;
        let min = bytes.len().saturating_sub(22 + 65535);
        let e = (min..=bytes.len() - 22)
            .rev()
            .find(|&i| {
                bytes.get(i..i + 4) == Some(b"PK\x05\x06")
                    && le16(bytes, i + 20).is_ok_and(|n| i + 22 + usize::from(n) == bytes.len())
            })
            .ok_or_else(|| invalid("ZIP EOCD missing"))?;
        checked(
            le16(bytes, e + 4)? == 0 && le16(bytes, e + 6)? == 0,
            "multi-disk ZIP unsupported",
        )?;
        let count = usize::from(le16(bytes, e + 10)?);
        checked(
            count == usize::from(le16(bytes, e + 8)?) && count < 65535,
            "ZIP count mismatch/ZIP64",
        )?;
        let directory = usize32(le32(bytes, e + 16)?)?;
        let length = usize32(le32(bytes, e + 12)?)?;
        checked(
            directory.checked_add(length) == Some(e),
            "ZIP central directory bounds",
        )?;
        let mut at = directory;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            checked(
                slice(bytes, at, 4)? == b"PK\x01\x02",
                "ZIP central header signature",
            )?;
            let flags = le16(bytes, at + 8)?;
            let method = le16(bytes, at + 10)?;
            checked(
                flags & !0x0808 == 0 && matches!(method, 0 | 8),
                "unsupported ZIP method/flags",
            )?;
            checked(le16(bytes, at + 34)? == 0, "multi-disk local entry")?;
            let crc = le32(bytes, at + 16)?;
            let compressed = usize32(le32(bytes, at + 20)?)?;
            let expanded = usize32(le32(bytes, at + 24)?)?;
            let offset = usize32(le32(bytes, at + 42)?)?;
            let name_len = usize::from(le16(bytes, at + 28)?);
            let extra = usize::from(le16(bytes, at + 30)?);
            let comment = usize::from(le16(bytes, at + 32)?);
            let name = std::str::from_utf8(slice(bytes, at + 46, name_len)?)
                .map_err(|_| invalid("ZIP invalid UTF8 name"))?;
            checked(
                !name.is_empty()
                    && !name.starts_with('/')
                    && !name.contains('\\')
                    && !name.split('/').any(|p| p == ".." || p == "."),
                "unsafe ZIP entry name",
            )?;
            checked(
                offset < directory && compressed <= bytes.len(),
                "ZIP local range",
            )?;
            at = at
                .checked_add(46 + name_len + extra + comment)
                .ok_or_else(|| invalid("ZIP directory overflow"))?;
            checked(at <= e, "ZIP central entry overflow")?;
            if entries
                .insert(
                    name.to_owned(),
                    ZipEntry {
                        offset,
                        compressed,
                        expanded,
                        crc,
                        flags,
                        method,
                    },
                )
                .is_some()
            {
                return Err(invalid(format!("duplicate ZIP entry {name}")));
            }
        }
        checked(at == e, "ZIP directory trailing bytes")?;
        Ok(Self {
            bytes,
            directory,
            entries,
        })
    }
    pub(super) fn member(&self, name: &str, limit: usize) -> AssetResult<Vec<u8>> {
        let ent = self
            .entries
            .get(name)
            .ok_or_else(|| invalid(format!("missing ZIP entry {name}")))?;
        checked(ent.expanded <= limit, "ZIP expanded member bound")?;
        let b = self.bytes;
        let at = ent.offset;
        checked(slice(b, at, 4)? == b"PK\x03\x04", "ZIP local header")?;
        checked(
            le16(b, at + 6)? == ent.flags && le16(b, at + 8)? == ent.method,
            "ZIP local method/flags mismatch",
        )?;
        let nl = usize::from(le16(b, at + 26)?);
        let ex = usize::from(le16(b, at + 28)?);
        checked(
            slice(b, at + 30, nl)? == name.as_bytes(),
            "ZIP local name mismatch",
        )?;
        let begin = at
            .checked_add(30 + nl + ex)
            .ok_or_else(|| invalid("ZIP local offset overflow"))?;
        let end = begin
            .checked_add(ent.compressed)
            .ok_or_else(|| invalid("ZIP local size overflow"))?;
        checked(end <= self.directory, "ZIP member intersects directory")?;
        let raw = slice(b, begin, ent.compressed)?;
        if ent.flags & 8 == 0 {
            checked(
                le32(b, at + 14)? == ent.crc
                    && usize32(le32(b, at + 18)?)? == ent.compressed
                    && usize32(le32(b, at + 22)?)? == ent.expanded,
                "ZIP local CRC/size mismatch",
            )?;
        } else {
            let d = if slice(b, end, 4)? == b"PK\x07\x08" {
                end + 4
            } else {
                end
            };
            checked(
                d + 12 <= self.directory
                    && le32(b, d)? == ent.crc
                    && usize32(le32(b, d + 4)?)? == ent.compressed
                    && usize32(le32(b, d + 8)?)? == ent.expanded,
                "ZIP descriptor mismatch",
            )?;
        }
        let data = if ent.method == 0 {
            raw.to_vec()
        } else {
            let mut decoder = DeflateDecoder::new(raw);
            let mut out = Vec::new();
            (&mut decoder)
                .take(ent.expanded as u64 + 1)
                .read_to_end(&mut out)?;
            checked(
                decoder.total_in() == raw.len() as u64,
                "ZIP deflate trailing bytes",
            )?;
            out
        };
        checked(data.len() == ent.expanded, "ZIP decompressed size mismatch")?;
        let mut crc = Crc::new();
        crc.update(&data);
        checked(crc.sum() == ent.crc, "ZIP CRC mismatch")?;
        Ok(data)
    }
}

#[derive(Debug, Clone)]
pub struct TemplateBlock {
    pub position: [i32; 3],
    pub palette_index: usize,
    pub block_entity: Option<NbtCompound>,
}
#[derive(Debug, Clone)]
pub struct TemplateEntity {
    pub position: [f64; 3],
    pub block_position: [i32; 3],
    pub nbt: NbtCompound,
}
#[derive(Debug, Clone)]
pub struct StructureTemplate {
    pub size: [i32; 3],
    pub data_version: i32,
    pub palettes: Vec<Vec<u32>>,
    pub blocks: Vec<TemplateBlock>,
    pub entities: Vec<TemplateEntity>,
    /// Original GZip+NBT, retains exact tag layout and any block/entity payload.
    pub compressed_nbt: Vec<u8>,
}
pub(super) fn compound(t: &NbtTag) -> AssetResult<&NbtCompound> {
    if let NbtTag::Compound(c) = t {
        Ok(c)
    } else {
        Err(invalid("expected NBT compound"))
    }
}
pub(super) fn list(t: &NbtTag) -> AssetResult<&[NbtTag]> {
    if let NbtTag::List(v) = t {
        Ok(v)
    } else {
        Err(invalid("expected NBT list"))
    }
}
pub(super) fn field<'a>(c: &'a NbtCompound, k: &str) -> AssetResult<&'a NbtTag> {
    c.get(k)
        .ok_or_else(|| invalid(format!("missing NBT field {k}")))
}
pub(super) fn nbt_int(t: &NbtTag) -> AssetResult<i32> {
    if let NbtTag::Int(n) = t {
        Ok(*n)
    } else {
        Err(invalid("expected NBT int"))
    }
}
pub(super) fn nbt_double(t: &NbtTag) -> AssetResult<f64> {
    if let NbtTag::Double(n) = t
        && n.is_finite()
    {
        return Ok(*n);
    }
    Err(invalid("expected finite NBT double"))
}
pub(super) fn nbt_str(t: &NbtTag) -> AssetResult<String> {
    if let NbtTag::String(s) = t {
        Ok(s.clone())
    } else {
        Err(invalid("expected NBT string"))
    }
}
pub(super) fn triple_i(t: &NbtTag) -> AssetResult<[i32; 3]> {
    let a = list(t)?;
    checked(a.len() == 3, "NBT position requires 3 ints")?;
    Ok([nbt_int(&a[0])?, nbt_int(&a[1])?, nbt_int(&a[2])?])
}
pub(super) fn triple_f(t: &NbtTag) -> AssetResult<[f64; 3]> {
    let a = list(t)?;
    checked(a.len() == 3, "NBT position requires 3 doubles")?;
    Ok([nbt_double(&a[0])?, nbt_double(&a[1])?, nbt_double(&a[2])?])
}
pub(super) fn verify_compound(c: &NbtCompound) -> AssetResult<()> {
    let mut seen = BTreeSet::new();
    for (k, v) in c.entries() {
        checked(seen.insert(k.as_str()), "duplicate NBT compound key")?;
        verify_tag(v)?;
    }
    Ok(())
}
pub(super) fn verify_tag(v: &NbtTag) -> AssetResult<()> {
    match v {
        NbtTag::Compound(c) => verify_compound(c),
        NbtTag::List(v) => {
            for x in v {
                verify_tag(x)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
pub(super) fn palette_state(t: &NbtTag, states: &BlockStateTransforms) -> AssetResult<u32> {
    let c = compound(t)?;
    let name = nbt_str(field(c, "id")?)?;
    let mut props = BTreeMap::new();
    if let Some(t) = c.get("properties") {
        for (k, v) in compound(t)?.entries() {
            props.insert(k.clone(), nbt_str(v)?);
        }
    }
    let desc = ExactBlockState {
        name,
        properties: props,
    };
    states
        .resolve_exact(&desc)
        .ok_or_else(|| invalid(format!("unknown/incomplete palette state {desc:?}")))
}
impl StructureTemplate {
    pub(super) fn parse(raw: Vec<u8>, states: &BlockStateTransforms) -> AssetResult<Self> {
        // Largest pinned decompressed template is ~1.03 MiB. This per-file
        // byte bound is deliberately ample, not a node/block-count truncation.
        let mut decode = GzDecoder::new(Cursor::new(raw.as_slice()));
        let mut binary = Vec::new();
        (&mut decode)
            .take((16 * MIB + 1) as u64)
            .read_to_end(&mut binary)?;
        checked(binary.len() <= 16 * MIB, "structure GZip bound")?;
        checked(
            decode.get_ref().position() == raw.len() as u64,
            "structure GZip trailing bytes",
        )?;
        let mut reader = PacketReader::new(&binary);
        let (root_name, root) =
            decode_named_compound(&mut reader).map_err(|e| AssetError::Nbt(e.to_string()))?;
        checked(
            root_name.is_empty() && reader.is_empty(),
            "structure root/trailing bytes",
        )?;
        verify_compound(&root)?;
        let size = triple_i(field(&root, "size")?)?;
        checked(
            size.iter().all(|n| *n >= 0 && *n <= 2048),
            "invalid structure size",
        )?;
        let data_version = nbt_int(field(&root, "DataVersion")?)?;
        let palettes = match (root.get("palette"), root.get("palettes")) {
            (Some(p), None) => vec![
                list(p)?
                    .iter()
                    .map(|t| palette_state(t, states))
                    .collect::<AssetResult<Vec<_>>>()?,
            ],
            (None, Some(ps)) => list(ps)?
                .iter()
                .map(|p| {
                    list(p)?
                        .iter()
                        .map(|t| palette_state(t, states))
                        .collect::<AssetResult<Vec<_>>>()
                })
                .collect::<AssetResult<Vec<_>>>()?,
            _ => return Err(invalid("structure must have palette XOR palettes")),
        };
        checked(
            !palettes.is_empty() && palettes.iter().all(|p| p.len() == palettes[0].len()),
            "empty/mismatched palettes",
        )?;
        let mut blocks = Vec::new();
        let mut occupied = BTreeSet::new();
        for b in list(field(&root, "blocks")?)? {
            let c = compound(b)?;
            let position = triple_i(field(c, "pos")?)?;
            checked(
                position.iter().zip(size).all(|(&v, n)| v >= 0 && v < n),
                "structure block out of bounds",
            )?;
            checked(occupied.insert(position), "duplicate placed block")?;
            let palette_index = usize::try_from(nbt_int(field(c, "state")?)?)
                .map_err(|_| invalid("negative palette index"))?;
            checked(
                palette_index < palettes[0].len(),
                "palette index out of bounds",
            )?;
            let block_entity = c.get("nbt").map(compound).transpose()?.cloned();
            blocks.push(TemplateBlock {
                position,
                palette_index,
                block_entity,
            });
        }
        let mut entities = Vec::new();
        for e in list(field(&root, "entities")?)? {
            let c = compound(e)?;
            let position = triple_f(field(c, "pos")?)?;
            let block_position = triple_i(field(c, "blockPos")?)?;
            let nbt = compound(field(c, "nbt")?)?.clone();
            entities.push(TemplateEntity {
                position,
                block_position,
                nbt,
            });
        }
        Ok(Self {
            size,
            data_version,
            palettes,
            blocks,
            entities,
            compressed_nbt: raw,
        })
    }
}

/// Small immutable planning index of the actual pinned NBT, retained at
/// validation time. The planner needs template sizes and Jigsaw block
/// metadata, not repeated decompression and scans of every ordinary block.
#[derive(Debug)]
pub(crate) struct TemplatePlanningData {
    pub size: [i32; 3],
    pub connector_palettes: Vec<Vec<TemplateConnectorSource>>,
}
#[derive(Debug)]
pub(crate) struct TemplateConnectorSource {
    pub position: [i32; 3],
    pub state: u32,
    pub nbt: Option<NbtCompound>,
}
impl TemplatePlanningData {
    pub(super) fn from_template(
        t: &StructureTemplate,
        states: &BlockStateTransforms,
    ) -> AssetResult<Self> {
        let mut connector_palettes = Vec::with_capacity(t.palettes.len());
        for palette in &t.palettes {
            let mut entries = Vec::new();
            for b in &t.blocks {
                let state = *palette
                    .get(b.palette_index)
                    .ok_or_else(|| invalid("connector palette index"))?;
                let desc = states
                    .describe(state)
                    .ok_or_else(|| invalid("connector state missing"))?;
                if desc.name == "minecraft:jigsaw" {
                    entries.push(TemplateConnectorSource {
                        position: b.position,
                        state,
                        nbt: b.block_entity.clone(),
                    });
                }
            }
            connector_palettes.push(entries);
        }
        Ok(Self {
            size: t.size,
            connector_palettes,
        })
    }
}

/// Immutable official compressed records are validated once while the JAR
/// is loaded and decompressed on demand. Only hot decoded templates are
/// retained; callers pin an Arc until their projection completes. The
/// budgets govern retention, never whether a template is valid or readable.
pub(super) const TEMPLATE_CACHE_ENTRIES: usize = 32;
pub(super) const TEMPLATE_CACHE_WEIGHT: usize = 100_000;

#[derive(Debug, Default)]
pub(super) struct TemplateCache {
    entries: BTreeMap<String, Arc<StructureTemplate>>,
    recent: std::collections::VecDeque<String>,
    weight: usize,
}
impl TemplateCache {
    fn weight(template: &StructureTemplate) -> usize {
        template.blocks.len() + template.entities.len()
    }
    fn touch(&mut self, key: &str) {
        self.recent.retain(|name| name != key);
        self.recent.push_back(key.to_owned());
    }
    fn get(&mut self, key: &str) -> Option<Arc<StructureTemplate>> {
        let found = Arc::clone(self.entries.get(key)?);
        self.touch(key);
        Some(found)
    }
    fn insert(&mut self, key: &str, value: Arc<StructureTemplate>) -> Arc<StructureTemplate> {
        if let Some(already) = self.get(key) {
            return already;
        }
        let weight = Self::weight(&value);
        if weight > TEMPLATE_CACHE_WEIGHT {
            return value;
        }
        while self.entries.len() >= TEMPLATE_CACHE_ENTRIES
            || self.weight + weight > TEMPLATE_CACHE_WEIGHT
        {
            if let Some(old) = self.recent.pop_front() {
                if let Some(removed) = self.entries.remove(&old) {
                    self.weight -= Self::weight(&removed);
                }
            } else {
                break;
            }
        }
        self.weight += weight;
        self.entries.insert(key.to_owned(), Arc::clone(&value));
        self.touch(key);
        value
    }
}

#[derive(Debug)]
pub struct TemplateStore {
    compressed: BTreeMap<String, Vec<u8>>,
    planning: BTreeMap<String, TemplatePlanningData>,
    native_payload_blocks: BTreeSet<String>,
    states: Arc<BlockStateTransforms>,
    decoded: Mutex<TemplateCache>,
}
impl TemplateStore {
    pub(super) fn new(
        compressed: BTreeMap<String, Vec<u8>>,
        planning: BTreeMap<String, TemplatePlanningData>,
        native_payload_blocks: BTreeSet<String>,
        states: Arc<BlockStateTransforms>,
    ) -> Self {
        Self {
            compressed,
            planning,
            native_payload_blocks,
            states,
            decoded: Mutex::new(TemplateCache::default()),
        }
    }
    /// Reject even NBT-less final-state replacements for block families
    /// that demonstrably own block-entity payloads in the official templates
    /// (e.g. a campfire Jigsaw final_state). Never substitute bare blocks
    /// for a known native block-entity family.
    pub(crate) fn has_observed_native_payload(&self, state: u32) -> AssetResult<bool> {
        let desc = self
            .states
            .describe(state)
            .ok_or_else(|| invalid("unknown template block state"))?;
        Ok(self.native_payload_blocks.contains(&desc.name))
    }
    pub(crate) fn planning(&self, name: &str) -> AssetResult<&TemplatePlanningData> {
        self.planning
            .get(name)
            .ok_or_else(|| invalid(format!("missing official template planning data {name}")))
    }
    pub fn len(&self) -> usize {
        self.compressed.len()
    }
    pub fn is_empty(&self) -> bool {
        self.compressed.is_empty()
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.compressed.contains_key(name)
    }
    pub fn get(&self, name: &str) -> AssetResult<Arc<StructureTemplate>> {
        if let Some(template) = self.decoded.lock().get(name) {
            return Ok(template);
        }
        let raw = self
            .compressed
            .get(name)
            .ok_or_else(|| invalid(format!("missing official template {name}")))?;
        let template = Arc::new(
            StructureTemplate::parse(raw.clone(), &self.states)
                .map_err(|err| invalid(format!("{name}: {err}")))?,
        );
        Ok(self.decoded.lock().insert(name, template))
    }
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, Arc<StructureTemplate>)> {
        self.compressed.keys().map(|key| {
            (
                key,
                self.get(key)
                    .expect("previously validated official template must decode"),
            )
        })
    }
}

#[cfg(test)]
mod template_cache_tests {
    use super::*;
    use crate::worldgen::WorldgenAssets;
    #[test]
    fn bounded_official_template_cache_retains_real_records() {
        let generated = std::env::var_os("ARROW_GENERATED_DIR")
            .map(std::path::PathBuf::from)
            .expect("ARROW_GENERATED_DIR must point to the official 26.3 assets");
        let assets =
            WorldgenAssets::load(&generated.join("server.jar"), &generated.join("reports"))
                .expect("official JAR must parse");
        assert_eq!(assets.structure_sets.len(), 21);
        assert_eq!(assets.structures.len(), 52);
        assert_eq!(assets.templates.len(), 1511);
        assert!(assets.templates.decoded.lock().entries.is_empty());
        let pinned = assets
            .templates
            .get("minecraft:igloo/top")
            .expect("real igloo");
        assert_eq!(pinned.size, [7, 5, 8]);
        assert_eq!(pinned.blocks.len(), 152);
        assert!(Arc::ptr_eq(
            &pinned,
            &assets.templates.get("minecraft:igloo/top").unwrap()
        ));
        let keys: Vec<_> = assets
            .templates
            .compressed
            .keys()
            .take(TEMPLATE_CACHE_ENTRIES * 3)
            .cloned()
            .collect();
        for key in keys {
            assert!(
                !assets
                    .templates
                    .get(&key)
                    .unwrap()
                    .compressed_nbt
                    .is_empty()
            );
            let cache = assets.templates.decoded.lock();
            assert!(cache.entries.len() <= TEMPLATE_CACHE_ENTRIES);
            assert!(cache.weight <= TEMPLATE_CACHE_WEIGHT);
        }
        assert_eq!(pinned.blocks.len(), 152);
        assert!(
            assets
                .templates
                .get("minecraft:not_a_real_template")
                .is_err()
        );
    }
}
