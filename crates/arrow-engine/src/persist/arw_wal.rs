//! CRC-framed coupled persistence intent. Region WAL and snapshot publication
//! are separate durable boundaries; committed intent is retained across both.
use std::{collections::{BTreeMap, BTreeSet}, fs::{self, File, OpenOptions}, io::{Read, Write}, path::{Path, PathBuf}, sync::Arc};
use arrow_game::types::ChunkPos;
use arrow_world::arw::v2::{ArwV2ArchiveInput, CompactSection};
use arrow_world::arw::wal::{ArchiveWalValidator, CompactionPlan, DirectorySync, RegionCoord, RegionWalWriter, StdDirectorySync, WalError, WalOp, WalResult, WalSchemaBinding, WalValidation, open_region_v2, region_arw_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use super::region_store::{ArwV2RegionStore, RestoredRegionChunk};
use super::{format::{ChunkDeltaRecord, CoupledSaveOp, WorldStorageKey, check_regular_or_absent, ensure_durable_directory, io_error, read_record}, worker::{PersistError, PersistKey, PersistRecord}};


const BEGIN: &[u8; 8] = b"ARWCPW01";
const ENTRY: u8 = b'E';
const COMMIT: &[u8; 8] = b"COMMIT01";
const COMMIT_LEN: usize = 20;
const MAX_OPS: usize = 256;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_JOURNAL_BYTES: usize = 64 * 1024 * 1024;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 { (value >> 1) ^ 0xedb88320 } else { value >> 1 };
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
}
const CRC_TABLE: [u32; 256] = crc_table();

// Same IEEE CRC-32 as arrow-world's crate-private arw::crc implementation.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc = (crc >> 8) ^ CRC_TABLE[((crc ^ u32::from(byte)) & 255) as usize];
    }
    !crc
}

fn invalid(message: &str) -> PersistError {
    PersistError::InvalidRecord(message.into())
}

/// Every integer is little-endian. Begin = magic, tx_id:u64, count:u32;
/// Entry = E, index:u32, length:u32, payload_crc:u32, payload; Commit =
/// COMMIT01, tx_id:u64, CRC of exact Begin + all complete Entry bytes.
fn encode_frame(tx_id: u64, entries: &[Vec<u8>]) -> Result<Vec<u8>, PersistError> {
    if entries.is_empty() || entries.len() > MAX_OPS {
        return Err(invalid("coupled WAL entry count"));
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(BEGIN);
    bytes.extend_from_slice(&tx_id.to_le_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (index, payload) in entries.iter().enumerate() {
        if payload.is_empty() || payload.len() > MAX_ENTRY_BYTES
            || bytes.len().checked_add(13 + payload.len() + COMMIT_LEN).is_none_or(|end| end > MAX_JOURNAL_BYTES)
        {
            return Err(invalid("coupled WAL size limit"));
        }
        bytes.push(ENTRY);
        bytes.extend_from_slice(&(index as u32).to_le_bytes());
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&crc32(payload).to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    let aggregate = crc32(&bytes);
    bytes.extend_from_slice(COMMIT);
    bytes.extend_from_slice(&tx_id.to_le_bytes());
    bytes.extend_from_slice(&aggregate.to_le_bytes());
    Ok(bytes)
}

struct CommittedFrame<'a> {
    tx_id: u64,
    entries: Vec<&'a [u8]>,
}

fn take<const N: usize>(remaining: &mut &[u8]) -> Option<[u8; N]> {
    let (head, tail) = remaining.split_at_checked(N)?;
    *remaining = tail;
    head.try_into().ok()
}

/// Structurally parse exactly one complete frame. CRC checks are returned
/// separately so a recognizable committed but corrupted transaction cannot
/// be mistaken for a harmless incomplete write.
fn parse_frame(bytes: &[u8]) -> Option<(usize, CommittedFrame<'_>, bool)> {
    let mut tail = bytes;
    if take::<8>(&mut tail)? != *BEGIN { return None; }
    let tx_id = u64::from_le_bytes(take(&mut tail)?);
    let count = u32::from_le_bytes(take(&mut tail)?) as usize;
    if count == 0 || count > MAX_OPS { return None; }
    let mut entries = Vec::with_capacity(count);
    let mut valid = true;
    for index in 0..count {
        let [tag] = take(&mut tail)?;
        let actual_index = u32::from_le_bytes(take(&mut tail)?) as usize;
        let len = u32::from_le_bytes(take(&mut tail)?) as usize;
        let crc = u32::from_le_bytes(take(&mut tail)?);
        if len == 0 || len > MAX_ENTRY_BYTES { return None; }
        let (payload, rest) = tail.split_at_checked(len)?;
        tail = rest;
        valid &= tag == ENTRY && actual_index == index && crc == crc32(payload);
        entries.push(payload);
    }
    let end = bytes.len() - tail.len();
    // A complete but damaged footer is corruption, not a truncated intent.
    valid &= take::<8>(&mut tail)? == *COMMIT;
    valid &= u64::from_le_bytes(take(&mut tail)?) == tx_id;
    valid &= u32::from_le_bytes(take(&mut tail)?) == crc32(&bytes[..end]);
    Some((bytes.len() - tail.len(), CommittedFrame { tx_id, entries }, valid))
}

/// Only complete valid commit frames are eligible for replay. A trailing
/// truncated/uncommitted frame has no eligible entries. A recognizable
/// commit footer with a broken frame is instead quarantined fail-closed.
fn scan_frames(mut bytes: &[u8]) -> Result<Vec<CommittedFrame<'_>>, PersistError> {
    if bytes.len() > MAX_JOURNAL_BYTES { return Err(invalid("coupled WAL size limit")); }
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        let Some((consumed, frame, valid)) = parse_frame(bytes) else {
            if bytes.len() >= COMMIT_LEN && &bytes[bytes.len() - COMMIT_LEN..bytes.len() - 12] == COMMIT {
                return Err(invalid("malformed committed coupled WAL"));
            }
            break;
        };
        if !valid { return Err(invalid("coupled WAL committed CRC/identity mismatch")); }
        if frames.len() >= MAX_OPS { return Err(invalid("coupled WAL frame count limit")); }
        frames.push(frame);
        bytes = &bytes[consumed..];
    }
    Ok(frames)
}

/// Build the exact full cumulative chunk overlay as one integer batch. Empty
/// overlays need no block op; SaveGen still belongs to the full intent.
fn chunk_wal_op(record: &ChunkDeltaRecord) -> Result<Option<WalOp>, PersistError> {
    record.validate()?;
    if record.blocks.is_empty() { return Ok(None); }
    let mut indices = BTreeMap::new();
    let mut palette = Vec::new();
    let mut edits = Vec::with_capacity(record.blocks.len());
    for (pos, state) in &record.blocks {
        let index = match indices.entry(state.0) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let index = u16::try_from(palette.len()).map_err(|_| invalid("chunk WAL palette limit"))?;
                palette.push(state.0);
                entry.insert(index);
                index
            }
        };
        edits.push((pos.x, pos.y, pos.z, index));
    }
    let op = WalOp::SetBlockIdBatch { cx: record.chunk.x, cz: record.chunk.z, palette, edits };
    op.validate(RegionCoord::from_chunk(record.chunk.x, record.chunk.z))
        .map_err(|error| PersistError::InvalidRecord(error.to_string()))?;
    Ok(Some(op))
}

/// Real archive provenance and platform directory durability supplied by the
/// storage owner. The base bytes are used only to initialize missing regions.
pub struct PersistWalConfig {
    pub schema: WalSchemaBinding,
    pub validator: Arc<ArchiveWalValidator>,
    pub durability: Arc<dyn DirectorySync>,
    pub initial_regions: BTreeMap<(WorldStorageKey, RegionCoord), PathBuf>,
}

/// Build a candidate from the writer's exact immutable active generation.
/// The writer still independently validates semantic replay and owns cutover.
pub trait RegionArchiveCodec: WalValidation + Send + Sync {
    /// Optional validator scoped to one leased writer, also used for intent preflight.
    fn writer_validator(&self) -> Option<Arc<dyn WalValidation>> { None }
    fn build_compaction(&self, region: RegionCoord, base: &Path, plan: &CompactionPlan) -> WalResult<Vec<u8>>;
}

impl RegionArchiveCodec for ArchiveWalValidator {
    fn build_compaction(&self, region: RegionCoord, base: &Path, plan: &CompactionPlan) -> WalResult<Vec<u8>> {
        ArchiveWalValidator::build_compaction(self, region, base, plan)
    }
}

/// Internal codec-erased configuration, preserving the original public V1
/// struct literal. Both adapters enter exactly the same WAL worker.
pub(super) struct WalCodecConfig {
    pub(super) schema: WalSchemaBinding,
    pub(super) codec: Arc<dyn RegionArchiveCodec>,
    pub(super) durability: Arc<dyn DirectorySync>,
    pub(super) initial_regions: BTreeMap<(WorldStorageKey, RegionCoord), PathBuf>,
    pub(super) bootstrap: Option<ArwV2Bootstrap>,
}

impl From<PersistWalConfig> for WalCodecConfig {
    fn from(config: PersistWalConfig) -> Self {
        Self { schema: config.schema, codec: config.validator, durability: config.durability,
            initial_regions: config.initial_regions, bootstrap: None }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WalIntent { schema: WalSchemaBinding, generation: u64, seq: u64 }

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalEntry { op: CoupledSaveOp, wal: Option<WalIntent> }

pub(super) type RegionKey = (WorldStorageKey, RegionCoord);

pub(super) struct ArwV2Bootstrap {
    pub(super) store: Arc<ArwV2RegionStore>,
    pub(super) baseline_regions: BTreeMap<RegionKey, ArwV2ArchiveInput>,
}

const MODE: &str = "arw_v2.mode";
const READY: &str = "arw_v2.ready";
const MAX_DISCOVERY_ENTRIES: usize = 1_048_576;

fn invalid_format(message: &str) -> PersistError { PersistError::InvalidFormat(message.into()) }
fn exists(path: &Path) -> Result<bool, PersistError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(path, error)),
    }
}
fn entries(path: &Path) -> Result<Option<fs::ReadDir>, PersistError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path).map(Some).map_err(|e| io_error(path,e)),
        Ok(_) => Err(invalid_format("non-directory persistence catalog")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path,error)),
    }
}
fn checked_entry(entry: std::io::Result<fs::DirEntry>, path: &Path, index: usize) -> Result<fs::DirEntry, PersistError> {
    if index >= MAX_DISCOVERY_ENTRIES { return Err(invalid_format("persistence catalog entry limit")); }
    entry.map_err(|e| io_error(path,e))
}
fn nonempty_dir(path: &Path) -> Result<bool, PersistError> {
    entries(path)?.and_then(|mut dir| dir.next()).transpose().map(|e| e.is_some()).map_err(|e| io_error(path,e))
}
fn marker_present(root: &Path) -> Result<bool, PersistError> {
    Ok(exists(&root.join(MODE))? || exists(&root.join(READY))?)
}
fn guard_json(root: &Path) -> Result<(), PersistError> {
    if marker_present(root)? || nonempty_dir(&root.join("regions"))? {
        return Err(invalid_format("ARW storage cannot be opened as JSON"));
    }
    let worlds = root.join("worlds");
    for (index, entry) in entries(&worlds)?.into_iter().flatten().enumerate() {
        let entry = checked_entry(entry, &worlds, index)?;
        if !entry.file_type().map_err(|e| io_error(&entry.path(),e))?.is_dir() {
            return Err(invalid_format("non-directory world storage"));
        }
        if nonempty_dir(&entry.path().join("region_wal"))? {
            return Err(invalid_format("region WAL cannot be opened as JSON"));
        }
    }
    Ok(())
}
fn world_key(name: &str) -> Result<WorldStorageKey, PersistError> {
    let bytes = hex::decode(name).map_err(|_| invalid_format("malformed world storage key"))?;
    let name_text = String::from_utf8(bytes).map_err(|_| invalid_format("invalid world key UTF-8"))?;
    let key = WorldStorageKey::new(name_text)?;
    if key.directory_name() != name { return Err(invalid_format("noncanonical world key")); }
    Ok(key)
}
fn coordinate(text: &str) -> Result<i32, PersistError> {
    let value = text.parse::<i32>().map_err(|_| invalid_format("invalid region/chunk coordinate"))?;
    if value.to_string() != text { return Err(invalid_format("noncanonical region/chunk coordinate")); }
    Ok(value)
}
fn generation(text: &str) -> bool {
    text.len() == 20 && text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<u64>().is_ok()
}
fn attempt(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
// Discover coordinate names only; the actual RegionWalWriter verifies every
// manifest's lineage, schema, digest, active paths and acknowledged WAL.
fn region_file(name: &str) -> Result<(RegionCoord, bool, bool), PersistError> {
    let mut parts = name.splitn(4,'.');
    if parts.next() != Some("r") { return Err(invalid_format("unexpected region artifact name")); }
    let rx = coordinate(parts.next().ok_or(invalid_format("missing region x"))?)?;
    let rz = coordinate(parts.next().ok_or(invalid_format("missing region z"))?)?;
    let suffix = parts.next().ok_or(invalid_format("missing region artifact suffix"))?;
    let coord = RegionCoord { rx, rz };
    if suffix == "arw.lock" { return Ok((coord,false,false)); }
    if matches!(suffix,"arw" | "arw.wal" | "arw.wal.ack") { return Ok((coord,false,true)); }
    if let Some(value) = suffix.strip_prefix("arw.g")
        && let Some((g,tail)) = value.split_once('.') && generation(g) {
        if tail == "manifest" { return Ok((coord,true,true)); }
        if let Some((a,kind)) = tail.split_once('.') && attempt(a) && kind == "manifest.tmp" {
            return Ok((coord,false,true));
        }
    }
    if let Some(value) = suffix.strip_prefix('g')
        && let Some((g,tail)) = value.split_once('.') && generation(g)
        && let Some((a,kind)) = tail.split_once('.') && attempt(a)
        && matches!(kind,"arw" | "arw.wal" | "arw.wal.ack")
    { return Ok((coord,false,true)); }
    Err(invalid_format("malformed region artifact name"))
}

#[derive(Default)]
struct DiskCatalog { manifests: BTreeSet<RegionKey>, json_chunks: Vec<PersistKey> }
fn scan_catalog(root: &Path) -> Result<DiskCatalog, PersistError> {
    if nonempty_dir(&root.join("regions"))? { return Err(invalid_format("unknown region storage layout")); }
    let worlds = root.join("worlds");
    let mut catalog = DiskCatalog::default();
    let mut artifacts = BTreeSet::new();
    for (index, entry) in entries(&worlds)?.into_iter().flatten().enumerate() {
        let entry = checked_entry(entry,&worlds,index)?;
        let path = entry.path();
        if !entry.file_type().map_err(|e| io_error(&path,e))?.is_dir() { return Err(invalid_format("non-directory world")); }
        let world = world_key(entry.file_name().to_str().ok_or(invalid_format("invalid world directory name"))?)?;
        let regions = path.join("region_wal");
        for (index, entry) in entries(&regions)?.into_iter().flatten().enumerate() {
            let entry = checked_entry(entry,&regions,index)?;
            if !entry.file_type().map_err(|e| io_error(&entry.path(),e))?.is_file() {
                return Err(invalid_format("nonregular region artifact"));
            }
            let (coord,manifest,artifact) = region_file(entry.file_name().to_str().ok_or(invalid_format("invalid region filename"))?)?;
            if manifest { catalog.manifests.insert((world.clone(),coord)); }
            if artifact { artifacts.insert((world.clone(),coord)); }
        }
        let chunks = path.join("chunks");
        for (index, entry) in entries(&chunks)?.into_iter().flatten().enumerate() {
            let entry = checked_entry(entry,&chunks,index)?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") { continue; }
            if !entry.file_type().map_err(|e| io_error(&path,e))?.is_file() {
                return Err(invalid_format("nonregular chunk JSON"));
            }
            let (x,z) = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.split_once('_'))
                .ok_or(invalid_format("malformed chunk JSON name"))?;
            let key = PersistKey::Chunk { world: world.clone(), chunk: ChunkPos::new(coordinate(x)?,coordinate(z)?) };
            if key.path(root) != path { return Err(invalid_format("chunk JSON identity")); }
            catalog.json_chunks.push(key);
        }
    }
    if artifacts.iter().any(|key| !catalog.manifests.contains(key)) {
        return Err(invalid_format("region artifacts without published manifest"));
    }
    for key in &catalog.json_chunks {
        if let PersistKey::Chunk { world, chunk } = key
            && !catalog.manifests.contains(&(world.clone(),RegionCoord::from_chunk(chunk.x,chunk.z))) {
            return Err(invalid_format("unmigrated JSON chunk without region manifest"));
        }
    }
    Ok(catalog)
}
fn check_marker(path: &Path, expected: &[u8]) -> Result<bool, PersistError> {
    if !exists(path)? { return Ok(false); }
    check_regular_or_absent(path)?;
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(expected.len() as u64+1).read_to_end(&mut bytes)).map_err(|e| io_error(path,e))?;
    if bytes != expected { return Err(invalid_format("ARWWLD02 marker/schema/catalog mismatch")); }
    Ok(true)
}
fn seal_marker(path: &Path, bytes: &[u8], durability: &dyn DirectorySync) -> Result<(), PersistError> {
    if !check_marker(path,bytes)? {
        let mut file = OpenOptions::new().create_new(true).write(true).open(path).map_err(|e| io_error(path,e))?;
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| io_error(path,e))?;
    } else { File::open(path).and_then(|file| file.sync_all()).map_err(|e| io_error(path,e))?; }
    durability.sync_dir(path.parent().ok_or(invalid_format("marker parent"))?)?;
    Ok(())
}

struct PreparedBootstrap {
    store: Arc<ArwV2RegionStore>,
    baseline: BTreeMap<RegionKey,Vec<(ChunkPos,u32)>>,
    marker: Vec<u8>,
    staged: Vec<PathBuf>,
}
fn prepare_bootstrap(root: &Path, config: &mut WalCodecConfig, bootstrap: ArwV2Bootstrap) -> Result<PreparedBootstrap,PersistError> {
    let catalog = scan_catalog(root)?;
    let keys: BTreeSet<_> = bootstrap.baseline_regions.keys().cloned().collect();
    if keys.is_empty() || keys.len() > MAX_DISCOVERY_ENTRIES || !catalog.manifests.is_subset(&keys) {
        return Err(invalid_format("ARW region catalog differs from startup baseline"));
    }
    // Binary marker binds the exact canonical baseline and schema, not a
    // competing JSON terrain snapshot. Partial boot cannot mix changed seeds.
    let mut marker = b"ARWWLD02".to_vec();
    marker.extend_from_slice(&config.schema.data_version.to_le_bytes());
    marker.extend_from_slice(&config.schema.palette_hash);
    marker.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    let mut baseline = BTreeMap::new();
    for (key,input) in &bootstrap.baseline_regions {
        if key.1 != input.region { return Err(invalid_format("baseline region identity")); }
        let image = bootstrap.store.baseline_sections(input.clone())?;
        let world = key.0.as_str().as_bytes();
        marker.extend_from_slice(&(world.len() as u16).to_le_bytes()); marker.extend_from_slice(world);
        marker.extend_from_slice(&key.1.rx.to_le_bytes()); marker.extend_from_slice(&key.1.rz.to_le_bytes());
        let mut digest = Sha256::new();
        digest.update((image.len() as u64).to_le_bytes());
        for chunk in &image {
            digest.update(chunk.chunk.x.to_le_bytes()); digest.update(chunk.chunk.z.to_le_bytes());
            digest.update(chunk.biome_registry_id.to_le_bytes());
            for section in &chunk.block_sections { match section.as_ref() {
                CompactSection::Uniform(id) => { digest.update([0]); digest.update(id.to_le_bytes()); }
                CompactSection::Dense(cells) => { digest.update([1]); for id in cells.iter() { digest.update(id.to_le_bytes()); } }
            }}
        }
        marker.extend_from_slice(&digest.finalize());
        if marker.len() > MAX_JOURNAL_BYTES { return Err(invalid_format("ARW marker size limit")); }
        baseline.insert(key.clone(),image.into_iter().map(|c| (c.chunk,c.biome_registry_id)).collect());
    }
    let started = check_marker(&root.join(MODE),&marker)?;
    let ready = check_marker(&root.join(READY),&marker)?;
    if !started && !catalog.manifests.is_empty() { return Err(invalid_format("unmarked region storage requires explicit migration")); }
    if ready && (!started || catalog.manifests != keys) { return Err(invalid_format("missing published region manifest or mode marker")); }
    ensure_durable_directory(root,config.durability.as_ref())?;
    seal_marker(&root.join(MODE),&marker,config.durability.as_ref())?;
    let stages = root.join("arw_v2_staging");
    let mut staged = Vec::new();
    for (key,input) in bootstrap.baseline_regions {
        if catalog.manifests.contains(&key) { continue; }
        ensure_durable_directory(&stages,config.durability.as_ref())?;
        let path = stages.join(format!("r.{}.{}.{}.arw",key.1.rx,key.1.rz,uuid::Uuid::new_v4()));
        bootstrap.store.write_region_snapshot(&path,input,config.durability.as_ref())?;
        config.initial_regions.insert(key,path.clone());
        staged.push(path);
    }
    Ok(PreparedBootstrap {store:bootstrap.store,baseline,marker,staged})
}


// Exact bounds/charging from the merged ARWWAL02 writer. Preflight aggregate
// multi-chunk capacity before the coupled commit so normal backpressure can
// be resolved by explicit compaction without stranding a committed intent.
struct RegionBudget { seq: u64, bytes: u64, expanded: u64, records: usize }
impl RegionBudget {
    fn reserve(&mut self, op: &WalOp) -> Result<u64, PersistError> {
        let WalOp::SetBlockIdBatch { palette, edits, .. } = op else { return Err(invalid("not integer chunk batch")); };
        self.bytes += 33 + 4 * palette.len() as u64 + 6 * edits.len() as u64;
        self.expanded += 256 + 4 * palette.len() as u64 + 164 * edits.len() as u64;
        self.records += 1;
        if self.bytes > 128 * 1024 * 1024 || self.expanded > 256 * 1024 * 1024 || self.records > 262_144 {
            return Err(PersistError::Wal(WalError::Limit("region WAL full, compact before coupled save")));
        }
        self.seq = self.seq.checked_add(1).ok_or_else(|| invalid("region WAL sequence exhausted"))?;
        Ok(self.seq)
    }
}

struct BoundedPayload { data: Vec<u8>, limit: usize }
impl Write for BoundedPayload {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.data.len().saturating_add(bytes.len()) > self.limit { return Err(std::io::Error::other("coupled WAL payload limit")); }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

struct JournalRegion { writer: RegionWalWriter, validator: Arc<dyn WalValidation> }

pub(super) struct WalJournal {
    root: PathBuf,
    config: Option<WalCodecConfig>,
    regions: BTreeMap<RegionKey, JournalRegion>,
    v2_store: Option<Arc<ArwV2RegionStore>>,
    poisoned: bool,
}

impl WalJournal {
    pub(super) fn open(root: PathBuf, config: Option<WalCodecConfig>) -> Result<Self, PersistError> {
        let mut journal = Self { root, config, regions: BTreeMap::new(), v2_store: None, poisoned: false };
        let prepared = if let Some(cfg) = &mut journal.config {
            if let Some(bootstrap) = cfg.bootstrap.take() {
                Some(prepare_bootstrap(&journal.root,cfg,bootstrap)?)
            } else {
                if marker_present(&journal.root)? { return Err(invalid_format("ARW v2 bootstrap API required")); }
                None
            }
        } else { guard_json(&journal.root)?; None };
        // Recover all configured/discovered real writers and outstanding
        // intent before serving startup queries. No inferred SaveGen.
        let mut keys: BTreeSet<_> = journal.config.as_ref().into_iter().flat_map(|cfg| cfg.initial_regions.keys().cloned()).collect();
        if let Some(prepared) = &prepared {
            keys.extend(prepared.baseline.keys().cloned());
            journal.v2_store = Some(Arc::clone(&prepared.store));
        }
        for (world,region) in keys { journal.region(&world,region)?; }
        journal.recover()?;
        journal.verify_replayed_blocks()?;
        if let Some(prepared) = prepared { journal.finish_bootstrap(prepared)?; }
        Ok(journal)
    }

    pub(super) fn wal_enabled(&self) -> bool { self.config.is_some() }
    pub(super) fn tracked_regions(&self) -> Vec<RegionKey> { self.regions.keys().cloned().collect() }
    pub(super) fn read_region_sections(&self, world: &WorldStorageKey, region: RegionCoord) -> Result<Vec<RestoredRegionChunk>,PersistError> {
        self.healthy()?;
        let store = self.v2_store.as_ref().ok_or(invalid_format("ARW v2 startup restore unavailable"))?;
        let writer = &self.regions.get(&(world.clone(),region)).ok_or(invalid_format("region not tracked"))?.writer;
        Ok(store.read_region_sections(region,writer)?)
    }
    fn finish_bootstrap(&self, prepared: PreparedBootstrap) -> Result<(),PersistError> {
        let catalog = scan_catalog(&self.root)?;
        if catalog.manifests.iter().ne(prepared.baseline.keys()) { return Err(invalid_format("published ARW region catalog mismatch")); }
        let mut mirrors = BTreeMap::new();
        for key in catalog.json_chunks {
            let Some(PersistRecord::Chunk(record)) = read_record(&self.root,&key)? else { return Err(invalid_format("durable chunk JSON disappeared")); };
            mirrors.insert(key,record);
        }
        for ((world,region),baseline) in prepared.baseline {
            let actual = self.read_region_sections(&world,region)?;
            if actual.iter().map(|c| (c.chunk,c.biome_registry_id))
                .ne(baseline) {
                return Err(invalid_format("ARW restored chunk/biome catalog mismatch"));
            }
            for chunk in actual {
                let key = PersistKey::Chunk {world:world.clone(),chunk:chunk.chunk};
                if let Some(record) = mirrors.remove(&key)
                    && record.blocks.iter().any(|(&pos,&state)| chunk.block_state(pos)!=Some(state)) {
                    return Err(invalid_format("ARW restored block / durable overlay mismatch"));
                }
            }
        }
        if !mirrors.is_empty() { return Err(invalid_format("durable overlay outside restored chunk catalog")); }
        // Only delete staging files created by this invocation, after actual
        // immutable generation publication and full startup validation.
        for path in prepared.staged {
            fs::remove_file(&path).map_err(|e| io_error(&path,e))?;
            self.sync().sync_dir(path.parent().ok_or(invalid_format("stage parent"))?)?;
        }
        seal_marker(&self.root.join(MODE),&prepared.marker,self.sync())?;
        seal_marker(&self.root.join(READY),&prepared.marker,self.sync())
    }

    pub(super) fn healthy(&self) -> Result<(), PersistError> {
        if self.poisoned { Err(PersistError::JournalUncertain) } else { Ok(()) }
    }
    fn sync(&self) -> &dyn DirectorySync {
        self.config.as_ref().map_or(&StdDirectorySync as &dyn DirectorySync, |cfg| cfg.durability.as_ref())
    }
    fn path(&self) -> PathBuf { self.root.join("coupled.wal") }
    fn region_dir(&self, world: &WorldStorageKey) -> PathBuf {
        self.root.join("worlds").join(world.directory_name()).join("region_wal")
    }

    fn region(&mut self, world: &WorldStorageKey, coord: RegionCoord) -> Result<&mut JournalRegion, PersistError> {
        let dir = self.region_dir(world);
        match self.regions.entry((world.clone(), coord)) {
            std::collections::btree_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let cfg = self.config.as_ref().ok_or_else(|| invalid("WAL intent requires open_with_wal"))?;
                ensure_durable_directory(&dir, cfg.durability.as_ref())?;
                let validator = cfg.codec.writer_validator().unwrap_or_else(|| cfg.codec.clone());
                let (writer, _) = match open_region_v2(&dir, coord, cfg.schema, validator.clone(), cfg.durability.clone()) {
                    Ok(value) => value,
                    Err(WalError::MissingManifest) => {
                        let base = cfg.initial_regions.get(entry.key()).ok_or_else(|| invalid("no real base archive for region"))?;
                        let meta = fs::symlink_metadata(base).map_err(|e| io_error(base, e))?;
                        const MAX_BASE: u64 = 2 * 1024 * 1024 * 1024;
                        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BASE { return Err(invalid("invalid initial archive file")); }
                        let mut bytes = Vec::new();
                        File::open(base).and_then(|file| file.take(meta.len() + 1).read_to_end(&mut bytes)).map_err(|e| io_error(base, e))?;
                        if bytes.len() as u64 != meta.len() { return Err(invalid("initial archive changed")); }
                        RegionWalWriter::create_v2(&dir, coord, &bytes, cfg.schema, validator.clone(), cfg.durability.clone())?
                    }
                    Err(error) => return Err(error.into()),
                };
                Ok(entry.insert(JournalRegion { writer, validator }))
            }
        }
    }

    /// WAL alone lacks generation metadata. Without an outstanding intent,
    /// its replayed integer postimages must already have a durable JSON cut.
    fn verify_replayed_blocks(&self) -> Result<(), PersistError> {
        use arrow_game::types::{BlockStateId, ChunkPos, LocalPos};
        for ((world, _), region) in &self.regions {
            let writer = &region.writer;
            if writer.overlay().ordered_records.iter().any(|r| !matches!(&r.op, WalOp::SetBlockIdBatch { .. })) {
                return Err(invalid("unsupported non-engine region WAL operation"));
            }
            for (&(x, z), edits) in &writer.overlay().block_id_edits {
                let key = super::worker::PersistKey::Chunk { world: world.clone(), chunk: ChunkPos::new(x, z) };
                let Some(PersistRecord::Chunk(record)) = read_record(&self.root, &key)? else { return Err(invalid("orphan region WAL without durable snapshot or intent")); };
                if edits.iter().any(|(&(x,y,z), &state)| record.blocks.get(&LocalPos { x,y,z }) != Some(&BlockStateId(state))) {
                    return Err(invalid("region WAL / durable snapshot mismatch"));
                }
            }
        }
        Ok(())
    }

    /// Validate the actual current generation before any target is modified.
    /// Never let a committed older intent overwrite a newer snapshot.
    fn current(&self, op: &CoupledSaveOp) -> Result<(bool, Option<PersistRecord>), PersistError> {
        let (key, generation) = op.info();
        check_regular_or_absent(&key.path(&self.root))?;
        let disk = read_record(&self.root, &key)?;
        let equal = if let Some(record) = &disk {
            if record.generation() > generation { return Err(invalid("stale coupled save generation")); }
            if record.generation() == generation {
                if !op.matches(record)? { return Err(invalid("equal generation with conflicting snapshot")); }
                true
            } else { false }
        } else { false };
        Ok((equal, disk))
    }

    fn plan(&mut self, ops: &[CoupledSaveOp]) -> Result<Option<Vec<JournalEntry>>, PersistError> {
        if ops.is_empty() || ops.len() > MAX_OPS { return Err(invalid("coupled save count")); }
        let mut keys = BTreeSet::new();
        let mut equal = 0;
        let mut planned = Vec::with_capacity(ops.len());
        let mut sequences = BTreeMap::new();
        for op in ops {
            op.validate()?;
            if !keys.insert(op.info().0) { return Err(invalid("duplicate coupled save key")); }
            let (current, disk) = self.current(op)?;
            equal += usize::from(current);
            let mut wal = None;
            if !current && self.config.is_some() && let CoupledSaveOp::Chunk { world, record } = op {
                if let Some(PersistRecord::Chunk(old)) = disk
                    && old.blocks.keys().any(|pos| !record.blocks.contains_key(pos)) {
                    return Err(invalid("WAL snapshot omitted cumulative block keys"));
                }
                if let Some(blocks) = chunk_wal_op(record)? {
                    let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
                    let schema = self.config.as_ref().map(|c| c.schema).ok_or_else(|| invalid("missing WAL config"))?;
                    let region = self.region(world, coord)?;
                    let writer = &region.writer;
                    let validator = &region.validator;
                    // All entries are unique chunks, so each block-only edit
                    // preflights against the same actual immutable cut.
                    validator.validate_op(coord, writer.active_base_path(), writer.overlay(), &blocks)?;
                    if let WalOp::SetBlockIdBatch { palette, .. } = &blocks {
                        for &state in palette { validator.validate_block_state_id(schema, state)?; }
                    }
                    let budget = sequences.entry((world.clone(),coord)).or_insert_with(|| RegionBudget {
                        seq: writer.last_seq(), bytes: writer.wal_bytes(), expanded: writer.overlay().expanded_cost(),
                        records: writer.overlay().pending_edit_count + usize::from(writer.overlay().compacted_through_seq > 0),
                    });
                    let seq = budget.reserve(&blocks)?;
                    wal = Some(WalIntent { schema, generation: writer.generation(), seq });
                }
            }
            planned.push(JournalEntry { op: op.clone(), wal });
        }
        if equal == ops.len() { Ok(None) }
        else if equal != 0 { Err(invalid("mixed equal and new coupled save generations")) }
        else { Ok(Some(planned)) }
    }

    pub(super) fn save(&mut self, tx_id: u64, ops: &[CoupledSaveOp]) -> Result<(), PersistError> {
        self.healthy()?;
        // Missing platform durability is reported before writing a Begin or
        // acknowledging an already-current (idempotent) coupled command.
        ensure_durable_directory(&self.root, self.sync())?;
        let entries = match self.plan(ops) {
            Ok(entries) => entries,
            Err(error) => {
                if matches!(&error, PersistError::Wal(WalError::Uncertain(_) | WalError::Poisoned)) { self.poisoned = true; }
                return Err(error);
            }
        };
        let Some(entries) = entries else {
            for op in ops { self.sync_target(op)?; }
            return Ok(());
        };
        let mut payloads = Vec::with_capacity(entries.len());
        let mut remaining = MAX_JOURNAL_BYTES - 20 - COMMIT_LEN;
        for entry in &entries {
            remaining = remaining.checked_sub(13).ok_or_else(|| invalid("coupled WAL frame limit"))?;
            let mut payload = BoundedPayload { data: Vec::new(), limit: remaining.min(MAX_ENTRY_BYTES) };
            serde_json::to_writer(&mut payload, entry).map_err(|e| invalid(&e.to_string()))?;
            remaining -= payload.data.len();
            payloads.push(payload.data);
        }
        let bytes = encode_frame(tx_id, &payloads)?;
        let result = self.write_intent(&bytes).and_then(|()| self.apply(&entries)).and_then(|()| self.clear());
        if result.is_err() { self.poisoned = true; }
        result
    }

    fn write_intent(&self, bytes: &[u8]) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| io_error(&path,e))?;
        if file.metadata().map_err(|e| io_error(&path,e))?.len() != 0 { return Err(invalid("active coupled intent must recover first")); }
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| io_error(&path,e))?;
        self.sync().sync_dir(&self.root)?;
        Ok(())
    }

    fn recover(&mut self) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io_error(&path,e)),
        };
        let mut bytes = Vec::new();
        (&mut file).take(MAX_JOURNAL_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|e| io_error(&path,e))?;
        if bytes.is_empty() { return Ok(()); }
        // Parse/CRC verify and decode the entire durable prefix before replay.
        let frames = scan_frames(&bytes)?;
        let transactions = frames.iter().map(|frame| {
            let entries = frame.entries.iter().map(|payload| serde_json::from_slice::<JournalEntry>(payload).map_err(|e| invalid(&e.to_string()))).collect::<Result<Vec<_>,_>>()?;
            tracing::debug!(tx_id = frame.tx_id, entries = entries.len(), "recovering committed coupled intent");
            Ok(entries)
        }).collect::<Result<Vec<_>,PersistError>>()?;
        // A prior sync failure can leave a complete commit in page cache.
        // Re-seal it before touching any target on this recovery attempt.
        file.sync_all().map_err(|e| io_error(&path,e))?;
        self.sync().sync_dir(&self.root)?;
        drop(file);
        for entries in transactions { self.apply(&entries)?; }
        self.clear()
    }

    fn apply(&mut self, entries: &[JournalEntry]) -> Result<(), PersistError> {
        let mut keys = BTreeSet::new();
        let mut equal = Vec::with_capacity(entries.len());
        for entry in entries {
            entry.op.validate()?;
            if !keys.insert(entry.op.info().0) { return Err(invalid("duplicate committed coupled key")); }
            let (current, disk) = self.current(&entry.op)?;
            if entry.wal.is_some() && let (CoupledSaveOp::Chunk { record, .. }, Some(PersistRecord::Chunk(old))) = (&entry.op, disk)
                && old.blocks.keys().any(|pos| !record.blocks.contains_key(pos)) {
                return Err(invalid("committed WAL snapshot omitted cumulative keys"));
            }
            equal.push(current);
        }
        // Real region append receipts precede any snapshot rename. Replay
        // recognizes the precise sequence, schema and op, never guesses it.
        for entry in entries {
            if let Some(intent) = entry.wal {
                let CoupledSaveOp::Chunk { world, record } = &entry.op else { return Err(invalid("non-chunk WAL intent")); };
                let blocks = chunk_wal_op(record)?.ok_or_else(|| invalid("empty region WAL intent"))?;
                if self.config.as_ref().is_none_or(|config| config.schema != intent.schema) { return Err(invalid("coupled WAL schema mismatch")); }
                let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
                let writer = &mut self.region(world, coord)?.writer;
                if writer.generation() != intent.generation { return Err(invalid("coupled WAL generation mismatch")); }
                if writer.last_seq().checked_add(1) == Some(intent.seq) {
                    if writer.append(blocks)? != intent.seq { return Err(invalid("unexpected region WAL receipt sequence")); }
                } else if !writer.overlay().ordered_records.iter().any(|r| r.seq == intent.seq && r.op == blocks) {
                    return Err(invalid("coupled WAL replay sequence/op mismatch"));
                }
                writer.flush()?;
            }
        }
        for (entry, current) in entries.iter().zip(equal) {
            if current { self.sync_target(&entry.op)?; }
            else { entry.op.write_durable(&self.root, self.sync())?; }
        }
        Ok(())
    }

    fn sync_target(&self, op: &CoupledSaveOp) -> Result<(), PersistError> {
        let path = op.info().0.path(&self.root);
        File::open(&path).and_then(|f| f.sync_all()).map_err(|e| io_error(&path,e))?;
        self.sync().sync_dir(path.parent().ok_or_else(|| invalid("target parent missing"))?)?;
        Ok(())
    }

    fn clear(&self) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let file = OpenOptions::new().write(true).open(&path).map_err(|e| io_error(&path,e))?;
        file.set_len(0).and_then(|()| file.sync_all()).map_err(|e| io_error(&path,e))?;
        self.sync().sync_dir(&self.root)?;
        Ok(())
    }

    pub(super) fn compact(&mut self, world: &WorldStorageKey, coord: RegionCoord) -> Result<(), PersistError> {
        self.healthy()?;
        let codec = self.config.as_ref().map(|c| c.codec.clone()).ok_or_else(|| invalid("region compaction requires WAL config"))?;
        let logical = region_arw_path(&self.region_dir(world), coord);
        let writer = &mut self.region(world, coord)?.writer;
        if writer.overlay().pending_edit_count == 0 { return Ok(()); }
        let plan = writer.begin_compaction().ok_or_else(|| invalid("region compaction plan unavailable"))?;
        let result = codec.build_compaction(coord, writer.active_base_path(), &plan)
            .and_then(|bytes| writer.commit_compaction(&logical, &bytes, plan.snapshot_through_seq));
        match result {
            Ok(_) => Ok(()),
            Err(error) => { self.poisoned = true; Err(error.into()) }
        }
    }
}
