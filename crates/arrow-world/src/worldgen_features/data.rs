use super::*;
use crate::block_props::ExactBlockState;
use crate::worldgen::{WorldgenAssets, WorldgenRandom};
use flate2::{Crc, read::DeflateDecoder};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub(super) const OUTER_SHA: &str =
    "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64";
pub(super) const INNER_SHA: &str =
    "a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6";
pub(super) const BLOCKS_SHA: &str =
    "7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4";
pub(super) const REGISTRIES_SHA: &str =
    "51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6";
pub(super) const BIOME_PARAMS_SHA: &str =
    "ca63573e405dba0ef1010d6b324feeaa7d6b5c4dc895ffb6daf0988f1e44ef79";
pub(super) const MIB: usize = 1024 * 1024;
pub(super) const MAX_ATTEMPT_WRITES: usize = 65_536;
pub(super) const MAX_RECURSION: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum FeatureError {
    #[error("feature IO: {0}")]
    Io(#[from] std::io::Error),
    #[error("feature JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid official feature data: {0}")]
    Invalid(String),
    #[error("deferred MC 26.3 feature rule: {0}")]
    DeferredFeatureRule(String),
    #[error("missing generated chunk at {0:?}")]
    MissingChunk((i32, i32)),
    #[error("feature coordinate outside generated height: {0:?}")]
    Outside(Pos),
    #[error("block entity disposition required at {0:?}")]
    BlockEntity(Pos),
    #[error("feature attempt exceeded bounded work: {0}")]
    Capacity(&'static str),
}
pub type FeatureResult<T> = Result<T, FeatureError>;
pub(super) fn invalid(s: impl Into<String>) -> FeatureError {
    FeatureError::Invalid(s.into())
}
pub(super) fn missing(s: impl Into<String>) -> FeatureError {
    FeatureError::DeferredFeatureRule(s.into())
}
pub(super) fn read_pinned(path: &Path, limit: usize, sha: &str) -> FeatureResult<Vec<u8>> {
    let f = File::open(path)?;
    if f.metadata()?.len() > limit as u64 {
        return Err(invalid("official file bound"));
    }
    let mut b = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut b)?;
    if b.len() > limit || format!("{:x}", Sha256::digest(&b)) != sha {
        return Err(invalid(format!("official pin mismatch {}", path.display())));
    }
    Ok(b)
}
pub(super) fn bytes(b: &[u8], i: usize, n: usize) -> FeatureResult<&[u8]> {
    i.checked_add(n)
        .and_then(|e| b.get(i..e))
        .ok_or_else(|| invalid("ZIP bounds"))
}
pub(super) fn le16(b: &[u8], i: usize) -> FeatureResult<u16> {
    Ok(u16::from_le_bytes(
        bytes(b, i, 2)?.try_into().map_err(|_| invalid("ZIP u16"))?,
    ))
}
pub(super) fn le32(b: &[u8], i: usize) -> FeatureResult<u32> {
    Ok(u32::from_le_bytes(
        bytes(b, i, 4)?.try_into().map_err(|_| invalid("ZIP u32"))?,
    ))
}
#[derive(Clone, Debug)]
pub(super) struct ZipRow {
    local: usize,
    compressed: usize,
    expanded: usize,
    crc: u32,
    method: u16,
    flags: u16,
}
// WorldgenAssets currently does not retain block tags. Read only the needed
// extra assets directly from the same SHA-pinned nested archive. No extraction.
pub(super) struct PinnedZip<'a> {
    bytes: &'a [u8],
    directory: usize,
    entries: BTreeMap<String, ZipRow>,
}
impl<'a> PinnedZip<'a> {
    fn open(b: &'a [u8]) -> FeatureResult<Self> {
        if b.len() < 22 {
            return Err(invalid("ZIP short"));
        }
        let start = b.len().saturating_sub(22 + 65535);
        let end = (start..=b.len() - 22)
            .rev()
            .find(|&i| {
                b.get(i..i + 4) == Some(b"PK\x05\x06")
                    && le16(b, i + 20).is_ok_and(|n| i + 22 + usize::from(n) == b.len())
            })
            .ok_or_else(|| invalid("ZIP EOCD"))?;
        let count = usize::from(le16(b, end + 10)?);
        if le16(b, end + 4)? != 0
            || le16(b, end + 6)? != 0
            || usize::from(le16(b, end + 8)?) != count
            || count >= 65535
        {
            return Err(invalid("ZIP multi-disk or ZIP64"));
        }
        let directory = le32(b, end + 16)? as usize;
        if directory.checked_add(le32(b, end + 12)? as usize) != Some(end) {
            return Err(invalid("ZIP directory bound"));
        }
        let mut at = directory;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            if bytes(b, at, 4)? != b"PK\x01\x02" {
                return Err(invalid("ZIP central signature"));
            }
            let flags = le16(b, at + 8)?;
            let method = le16(b, at + 10)?;
            if flags & !0x0808 != 0 || !matches!(method, 0 | 8) || le16(b, at + 34)? != 0 {
                return Err(invalid("ZIP unsupported flags/method"));
            }
            let n = usize::from(le16(b, at + 28)?);
            let extra = usize::from(le16(b, at + 30)?);
            let comment = usize::from(le16(b, at + 32)?);
            let name =
                std::str::from_utf8(bytes(b, at + 46, n)?).map_err(|_| invalid("ZIP name utf8"))?;
            if name.is_empty()
                || name.starts_with('/')
                || name.contains('\\')
                || name.split('/').any(|v| v == ".." || v == ".")
            {
                return Err(invalid("ZIP unsafe member"));
            }
            let row = ZipRow {
                local: le32(b, at + 42)? as usize,
                compressed: le32(b, at + 20)? as usize,
                expanded: le32(b, at + 24)? as usize,
                crc: le32(b, at + 16)?,
                method,
                flags,
            };
            if row.local >= directory || row.compressed > b.len() {
                return Err(invalid("ZIP local row bounds"));
            }
            if entries.insert(name.to_owned(), row).is_some() {
                return Err(invalid("ZIP duplicate member"));
            }
            at = at
                .checked_add(46 + n + extra + comment)
                .ok_or_else(|| invalid("ZIP directory overflow"))?;
            if at > end {
                return Err(invalid("ZIP directory overrun"));
            }
        }
        if at != end {
            return Err(invalid("ZIP directory trailing data"));
        }
        Ok(Self {
            bytes: b,
            directory,
            entries,
        })
    }
    fn member(&self, name: &str, limit: usize) -> FeatureResult<Vec<u8>> {
        let r = self
            .entries
            .get(name)
            .ok_or_else(|| invalid(format!("ZIP missing {name}")))?;
        if r.expanded > limit {
            return Err(invalid("ZIP expanded limit"));
        }
        let b = self.bytes;
        let at = r.local;
        if bytes(b, at, 4)? != b"PK\x03\x04"
            || le16(b, at + 6)? != r.flags
            || le16(b, at + 8)? != r.method
        {
            return Err(invalid("ZIP local signature/flags"));
        }
        let n = usize::from(le16(b, at + 26)?);
        let extra = usize::from(le16(b, at + 28)?);
        if bytes(b, at + 30, n)? != name.as_bytes() {
            return Err(invalid("ZIP local name"));
        }
        if r.flags & 8 == 0
            && (le32(b, at + 14)? != r.crc
                || le32(b, at + 18)? as usize != r.compressed
                || le32(b, at + 22)? as usize != r.expanded)
        {
            return Err(invalid("ZIP local size/CRC"));
        }
        let start = at
            .checked_add(30 + n + extra)
            .ok_or_else(|| invalid("ZIP member offset"))?;
        if start
            .checked_add(r.compressed)
            .is_none_or(|e| e > self.directory)
        {
            return Err(invalid("ZIP member overlaps directory"));
        }
        let end = start + r.compressed;
        if r.flags & 8 != 0 {
            let d = if bytes(b, end, 4)? == b"PK\x07\x08" {
                end + 4
            } else {
                end
            };
            if d.checked_add(12).is_none_or(|n| n > self.directory)
                || le32(b, d)? != r.crc
                || le32(b, d + 4)? as usize != r.compressed
                || le32(b, d + 8)? as usize != r.expanded
            {
                return Err(invalid("ZIP descriptor mismatch"));
            }
        }
        let compressed = bytes(b, start, r.compressed)?;
        let out = if r.method == 0 {
            if r.compressed != r.expanded {
                return Err(invalid("ZIP stored size"));
            }
            compressed.to_vec()
        } else {
            let mut reader = DeflateDecoder::new(compressed);
            let mut out = Vec::with_capacity(r.expanded);
            (&mut reader)
                .take(r.expanded as u64 + 1)
                .read_to_end(&mut out)?;
            if reader.total_in() != r.compressed as u64 {
                return Err(invalid("ZIP trailing deflate bytes"));
            }
            out
        };
        let mut crc = Crc::new();
        crc.update(&out);
        if out.len() != r.expanded || crc.sum() != r.crc {
            return Err(invalid("ZIP member size/CRC mismatch"));
        }
        Ok(out)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BlockTagFile {
    values: Vec<String>,
}
#[derive(Deserialize)]
pub(super) struct ReportBlock {
    states: Vec<ReportState>,
}
#[derive(Deserialize)]
pub(super) struct ReportState {
    id: u32,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureAssetCounts {
    pub configured: usize,
    pub placed: usize,
    pub block_tags: usize,
    pub feature_types: usize,
    pub trunk_types: usize,
    pub foliage_types: usize,
    pub provider_types: usize,
    pub decorator_types: usize,
    pub modifier_types: usize,
}
pub struct OfficialFeatureData<'a> {
    pub(super) assets: &'a WorldgenAssets,
    defaults: BTreeMap<String, u32>,
    tags: BTreeMap<String, BTreeSet<String>>,
    types: BTreeMap<String, BTreeSet<String>>,
    pub(super) tag_order: BTreeMap<String, Vec<String>>,
    pub(super) domains: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    pub(super) overworld_biomes: Vec<String>,
    pub(super) feature_noise: parking_lot::Mutex<BTreeMap<(i64, String), LegacyFeatureNoise>>,
    pub(super) biome_info: LegacyGradient,
    pub counts: FeatureAssetCounts,
}
pub(super) fn obj(v: &Value) -> FeatureResult<&serde_json::Map<String, Value>> {
    v.as_object().ok_or_else(|| invalid("expected object"))
}
pub(super) fn get<'a>(v: &'a Value, k: &str) -> FeatureResult<&'a Value> {
    v.get(k).ok_or_else(|| invalid(format!("missing {k}")))
}
pub(super) fn string(v: &Value) -> FeatureResult<&str> {
    v.as_str().ok_or_else(|| invalid("expected string"))
}
pub(super) fn array(v: &Value) -> FeatureResult<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("expected array"))
}
pub(super) fn int(v: &Value) -> FeatureResult<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| invalid("expected i32"))
}
pub(super) fn bool_field(v: &Value, k: &str, default: bool) -> FeatureResult<bool> {
    v.get(k).map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| invalid(format!("invalid boolean {k}")))
    })
}
pub(super) fn int_field(v: &Value, k: &str, default: i32) -> FeatureResult<i32> {
    v.get(k).map_or(Ok(default), int)
}
pub(super) fn probability(v: &Value) -> FeatureResult<f32> {
    v.as_f64()
        .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
        .map(|n| n as f32)
        .ok_or_else(|| invalid("invalid probability"))
}
impl<'a> OfficialFeatureData<'a> {
    pub fn load(
        assets: &'a WorldgenAssets,
        server_jar: &Path,
        reports_dir: &Path,
    ) -> FeatureResult<Self> {
        let outer = read_pinned(server_jar, 128 * MIB, OUTER_SHA)?;
        let inner =
            PinnedZip::open(&outer)?.member("META-INF/versions/26.3/server-26.3.jar", 64 * MIB)?;
        if format!("{:x}", Sha256::digest(&inner)) != INNER_SHA {
            return Err(invalid("inner JAR pin"));
        }
        let archive = PinnedZip::open(&inner)?;
        let report = read_pinned(&reports_dir.join("blocks.json"), 16 * MIB, BLOCKS_SHA)?;
        let values: BTreeMap<String, ReportBlock> = serde_json::from_slice(&report)?;
        let mut defaults = BTreeMap::new();
        let mut domains = BTreeMap::new();
        let mut total = 0usize;
        for (name, row) in values {
            let mut default = None;
            let mut domain = BTreeMap::<String, BTreeSet<String>>::new();
            for s in row.states {
                let state = assets
                    .transforms
                    .describe(s.id)
                    .ok_or_else(|| invalid("state absent from WorldgenAssets"))?;
                if state.name != name || state.properties != s.properties {
                    return Err(invalid("WorldgenAssets state mismatch"));
                }
                for (k, v) in &s.properties {
                    domain.entry(k.clone()).or_default().insert(v.clone());
                }
                total += 1;
                if s.default && default.replace(s.id).is_some() {
                    return Err(invalid("multiple block defaults"));
                }
            }
            domains.insert(name.clone(), domain);
            defaults.insert(
                name,
                default.ok_or_else(|| invalid("block default absent"))?,
            );
        }
        if total != assets.transforms.len() {
            return Err(invalid("WorldgenAssets state count mismatch"));
        }
        let mut raw = BTreeMap::new();
        for name in archive.entries.keys() {
            if let Some(id) = name
                .strip_prefix("data/minecraft/tags/block/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                let v: BlockTagFile = serde_json::from_slice(&archive.member(name, MIB)?)?;
                if raw.insert(format!("minecraft:{id}"), v.values).is_some() {
                    return Err(invalid("duplicate block tag"));
                }
            }
        }
        fn expand(
            id: &str,
            raw: &BTreeMap<String, Vec<String>>,
            defaults: &BTreeMap<String, u32>,
            resolved: &mut BTreeMap<String, BTreeSet<String>>,
            active: &mut BTreeSet<String>,
        ) -> FeatureResult<BTreeSet<String>> {
            if let Some(v) = resolved.get(id) {
                return Ok(v.clone());
            }
            if active.len() >= MAX_RECURSION || !active.insert(id.to_owned()) {
                return Err(invalid("cyclic/overdeep block tag"));
            }
            let mut out = BTreeSet::new();
            for value in raw
                .get(id)
                .ok_or_else(|| invalid(format!("unknown block tag {id}")))?
            {
                if let Some(tag) = value.strip_prefix('#') {
                    out.extend(expand(tag, raw, defaults, resolved, active)?);
                } else if defaults.contains_key(value) {
                    out.insert(value.clone());
                } else {
                    return Err(invalid(format!("unknown tag block {value}")));
                }
            }
            active.remove(id);
            resolved.insert(id.to_owned(), out.clone());
            Ok(out)
        }
        let mut tags = BTreeMap::new();
        for id in raw.keys() {
            expand(id, &raw, &defaults, &mut tags, &mut BTreeSet::new())?;
        }
        // TagLoader.tryBuildTag uses LinkedHashSet and List.copyOf. Preserve
        // the flattened encounter order for HolderSet random selection.
        fn ordered(
            id: &str,
            raw: &BTreeMap<String, Vec<String>>,
            memo: &mut BTreeMap<String, Vec<String>>,
            active: &mut BTreeSet<String>,
        ) -> FeatureResult<Vec<String>> {
            if let Some(v) = memo.get(id) {
                return Ok(v.clone());
            }
            if active.len() >= MAX_RECURSION || !active.insert(id.to_owned()) {
                return Err(invalid("cyclic ordered block tag"));
            }
            let mut out = Vec::new();
            let mut seen = BTreeSet::new();
            for value in raw
                .get(id)
                .ok_or_else(|| invalid(format!("unknown ordered block tag {id}")))?
            {
                let members = if let Some(tag) = value.strip_prefix('#') {
                    ordered(tag, raw, memo, active)?
                } else {
                    vec![value.clone()]
                };
                for name in members {
                    if seen.insert(name.clone()) {
                        out.push(name);
                    }
                }
            }
            active.remove(id);
            memo.insert(id.to_owned(), out.clone());
            Ok(out)
        }
        let mut tag_order = BTreeMap::new();
        for id in raw.keys() {
            ordered(id, &raw, &mut tag_order, &mut BTreeSet::new())?;
        }
        let biome_params: Value = serde_json::from_slice(&read_pinned(
            &reports_dir.join("biome_parameters/minecraft/overworld.json"),
            16 * MIB,
            BIOME_PARAMS_SHA,
        )?)?;
        let mut overworld_biomes = Vec::new();
        let mut seen = BTreeSet::new();
        for row in array(get(&biome_params, "biomes")?)? {
            let id = string(get(row, "biome")?)?;
            if !assets.registries["biome"].contains_key(id) {
                return Err(invalid(format!("unknown official parameter biome {id}")));
            }
            if seen.insert(id.to_owned()) {
                overworld_biomes.push(id.to_owned());
            }
        }
        let registry: Value = serde_json::from_slice(&read_pinned(
            &reports_dir.join("registries.json"),
            4 * MIB,
            REGISTRIES_SHA,
        )?)?;
        let mut types = BTreeMap::new();
        for k in [
            "feature_type",
            "trunk_placer_type",
            "foliage_placer_type",
            "block_state_provider_type",
            "tree_decorator_type",
            "placement_modifier_type",
        ] {
            let key = format!("minecraft:worldgen/{k}");
            let set = obj(get(get(&registry, &key)?, "entries")?)?
                .keys()
                .cloned()
                .collect::<BTreeSet<_>>();
            types.insert(k.to_owned(), set);
        }
        // The caller can construct WorldgenAssets manually; bind the exact
        // raw registries used by this module to the same pinned archive.
        for registry_name in ["feature", "placed_feature", "block_state_provider", "biome"] {
            let stored = assets
                .registries
                .get(registry_name)
                .ok_or_else(|| invalid(format!("missing {registry_name} registry")))?;
            let prefix = format!("data/minecraft/worldgen/{registry_name}/");
            let mut count = 0usize;
            for path in archive.entries.keys() {
                if let Some(id) = path
                    .strip_prefix(&prefix)
                    .and_then(|s| s.strip_suffix(".json"))
                {
                    let json: Value = serde_json::from_slice(&archive.member(path, 4 * MIB)?)?;
                    if stored.get(&format!("minecraft:{id}")) != Some(&json) {
                        return Err(invalid(format!(
                            "WorldgenAssets registry differs from pinned JAR: {path}"
                        )));
                    }
                    count += 1;
                }
            }
            if count != stored.len() {
                return Err(invalid(format!(
                    "WorldgenAssets {registry_name} count differs from JAR"
                )));
            }
        }
        let configured = assets
            .registries
            .get("feature")
            .ok_or_else(|| invalid("actual feature registry missing"))?;
        let placed = assets
            .registries
            .get("placed_feature")
            .ok_or_else(|| invalid("placed feature registry missing"))?;
        for (id, row) in configured {
            if !types["feature_type"].contains(string(get(row, "type")?)?) {
                return Err(invalid(format!("unknown feature type {id}")));
            }
        }
        for (id, row) in placed {
            if !configured.contains_key(string(get(row, "feature")?)?) {
                return Err(invalid(format!("unresolved placed feature {id}")));
            }
            for m in array(get(row, "placement")?)? {
                if !types["placement_modifier_type"].contains(string(get(m, "type")?)?) {
                    return Err(invalid(format!("unknown placement modifier {id}")));
                }
            }
        }
        let counts = FeatureAssetCounts {
            configured: configured.len(),
            placed: placed.len(),
            block_tags: tags.len(),
            feature_types: types["feature_type"].len(),
            trunk_types: types["trunk_placer_type"].len(),
            foliage_types: types["foliage_placer_type"].len(),
            provider_types: types["block_state_provider_type"].len(),
            decorator_types: types["tree_decorator_type"].len(),
            modifier_types: types["placement_modifier_type"].len(),
        };
        Ok(Self {
            assets,
            defaults,
            tags,
            types,
            tag_order,
            domains,
            overworld_biomes,
            feature_noise: parking_lot::Mutex::new(BTreeMap::new()),
            biome_info: LegacyGradient::new(&mut LegacyNoiseRandom::new(2345), 0.0),
            counts,
        })
    }
    pub fn registered_types(&self, registry: &str) -> Option<&BTreeSet<String>> {
        self.types.get(registry)
    }
    pub fn block_tags(&self) -> &BTreeMap<String, BTreeSet<String>> {
        &self.tags
    }
    pub(super) fn state(&self, id: u32) -> FeatureResult<&ExactBlockState> {
        self.assets
            .transforms
            .describe(id)
            .ok_or_else(|| invalid(format!("unknown block state {id}")))
    }
    pub(super) fn default(&self, name: &str) -> FeatureResult<u32> {
        self.defaults
            .get(name)
            .copied()
            .ok_or_else(|| invalid(format!("unknown block {name}")))
    }
    pub(super) fn with_properties(
        &self,
        id: u32,
        props: impl IntoIterator<Item = (String, String)>,
    ) -> FeatureResult<u32> {
        let mut state = self.state(id)?.clone();
        for (k, v) in props {
            if !state.properties.contains_key(&k) {
                return Err(invalid(format!("{} missing property {k}", state.name)));
            }
            state.properties.insert(k, v);
        }
        self.assets
            .transforms
            .resolve_exact(&state)
            .ok_or_else(|| invalid(format!("unresolved exact block {state:?}")))
    }
    pub(super) fn property(&self, id: u32, k: &str, v: &str) -> FeatureResult<u32> {
        self.with_properties(id, [(k.to_owned(), v.to_owned())])
    }
    pub(super) fn state_spec(&self, v: &Value) -> FeatureResult<u32> {
        if let Some(n) = v.as_str() {
            return self.default(n);
        }
        let id = self.default(string(get(v, "id")?)?)?;
        if let Some(props) = v.get("properties") {
            self.with_properties(
                id,
                obj(props)?
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), string(v)?.to_owned())))
                    .collect::<FeatureResult<Vec<_>>>()?,
            )
        } else {
            Ok(id)
        }
    }
    pub(super) fn in_tag(&self, id: u32, tag: &str) -> FeatureResult<bool> {
        let name = &self.state(id)?.name;
        Ok(self
            .tags
            .get(tag.trim_start_matches('#'))
            .ok_or_else(|| invalid(format!("unknown actual block tag {tag}")))?
            .contains(name))
    }
    pub(super) fn air(&self, id: u32) -> FeatureResult<bool> {
        Ok(matches!(
            self.state(id)?.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ))
    }
    pub(super) fn tree_replaceable(&self, id: u32) -> FeatureResult<bool> {
        Ok(self.air(id)? || self.in_tag(id, "minecraft:replaceable_by_trees")?)
    }
    pub(super) fn configured(&self, id: &str) -> FeatureResult<&Value> {
        self.assets.registries["feature"]
            .get(id)
            .ok_or_else(|| invalid(format!("unknown configured feature {id}")))
    }
    pub(super) fn placed(&self, id: &str) -> FeatureResult<&Value> {
        self.assets.registries["placed_feature"]
            .get(id)
            .ok_or_else(|| invalid(format!("unknown placed feature {id}")))
    }
}

// ChunkGenerator constructs WorldgenRandom over XoroshiroRandomSource;
// its inherited BitRandomSource methods consume HIGH bits of each nextLong.
// In particular, nextInt(bound) is NOT WorldgenRandom::next_bounded from the
// direct Xoroshiro source. Match Java wrapping arithmetic for the seed.
#[derive(Clone, Debug)]
pub struct FeatureRandom {
    pub(super) source: WorldgenRandom,
    /// Second value of the last Gaussian pair. Vanilla keeps it when a chunk's
    /// decoration random is re-seeded for the next feature.
    gaussian_spare: Option<f64>,
}
impl FeatureRandom {
    pub fn from_seed(seed: i64) -> Self {
        Self {
            source: WorldgenRandom::from_seed(seed),
            gaussian_spare: None,
        }
    }
    /// `WorldgenRandom.setSeed`: new bits, same pending Gaussian value.
    pub(super) fn reseed(&mut self, seed: i64) {
        self.source = WorldgenRandom::from_seed(seed);
    }
    pub(super) fn next_gaussian(&mut self) -> f64 {
        if let Some(v) = self.gaussian_spare.take() {
            return v;
        }
        loop {
            let a = 2.0 * self.next_double() - 1.0;
            let b = 2.0 * self.next_double() - 1.0;
            let s = a * a + b * b;
            if s < 1.0 && s != 0.0 {
                let m = (-2.0 * s.ln() / s).sqrt();
                self.gaussian_spare = Some(b * m);
                return a * m;
            }
        }
    }
    pub(super) fn bits(&mut self, n: u32) -> i32 {
        (self.source.next_long() >> (64 - n)) as i32
    }
    pub fn next_long(&mut self) -> i64 {
        (i64::from(self.bits(32)) << 32).wrapping_add(i64::from(self.bits(32)))
    }
    pub fn next_int(&mut self, bound: i32) -> FeatureResult<i32> {
        if bound <= 0 {
            return Err(invalid("random positive bound"));
        }
        if bound & (bound - 1) == 0 {
            return Ok(((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32);
        }
        loop {
            let bits = self.bits(31);
            let val = bits % bound;
            if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                return Ok(val);
            }
        }
    }
    pub fn next_float(&mut self) -> f32 {
        self.bits(24) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_double(&mut self) -> f64 {
        ((i64::from(self.bits(26)) << 27) + i64::from(self.bits(27))) as f64
            * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn decoration_seed(world_seed: i64, block_x: i32, block_z: i32) -> i64 {
        let mut r = Self::from_seed(world_seed);
        let a = r.next_long() | 1;
        let b = r.next_long() | 1;
        i64::from(block_x)
            .wrapping_mul(a)
            .wrapping_add(i64::from(block_z).wrapping_mul(b))
            ^ world_seed
    }
    pub fn feature_seed(decoration_seed: i64, feature_index: i32, step_index: i32) -> i64 {
        decoration_seed
            .wrapping_add(i64::from(feature_index))
            .wrapping_add(i64::from(step_index.wrapping_mul(10_000)))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
impl Pos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
    pub(super) fn offset(self, dx: i32, dy: i32, dz: i32) -> FeatureResult<Self> {
        Ok(Self {
            x: self
                .x
                .checked_add(dx)
                .ok_or_else(|| invalid("x coordinate overflow"))?,
            y: self
                .y
                .checked_add(dy)
                .ok_or_else(|| invalid("y coordinate overflow"))?,
            z: self
                .z
                .checked_add(dz)
                .ok_or_else(|| invalid("z coordinate overflow"))?,
        })
    }
    pub(super) fn chunk(self) -> (i32, i32) {
        (self.x.div_euclid(16), self.z.div_euclid(16))
    }
    pub(super) fn local(self) -> (usize, usize) {
        (
            self.x.rem_euclid(16) as usize,
            self.z.rem_euclid(16) as usize,
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Face {
    Down,
    Up,
    North,
    South,
    West,
    East,
}
impl Face {
    pub fn offset(self, p: Pos) -> FeatureResult<Pos> {
        let (x, y, z) = match self {
            Self::Down => (0, -1, 0),
            Self::Up => (0, 1, 0),
            Self::North => (0, 0, -1),
            Self::South => (0, 0, 1),
            Self::West => (-1, 0, 0),
            Self::East => (1, 0, 0),
        };
        p.offset(x, y, z)
    }
    pub const fn opposite(self) -> Self {
        match self {
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }
    pub const fn key(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Up => "up",
            Self::North => "north",
            Self::South => "south",
            Self::East => "east",
            Self::West => "west",
        }
    }
}
pub(super) const SIX: [Face; 6] = [
    Face::Down,
    Face::Up,
    Face::North,
    Face::South,
    Face::West,
    Face::East,
];
pub(super) const TREE_VINES: [Face; 4] = [Face::West, Face::East, Face::North, Face::South];
