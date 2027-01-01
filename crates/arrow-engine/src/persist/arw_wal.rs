//! CRC-framed coupled persistence intent. Region WAL and snapshot publication
//! are separate durable boundaries; committed intent is retained across both.
use super::region_store::{
    ArwRestoredChunk, ArwV2RegionStore, RestoredRegionChunk, WriterValidator,
};
use super::{
    format::{
        ChunkDeltaRecord, CoupledSaveOp, WorldStorageKey, check_regular_or_absent,
        ensure_durable_directory, io_error, read_record,
    },
    worker::{PersistError, PersistRecord},
};
use arrow_game::types::ChunkPos;
use arrow_world::arw::v2::{ArwV2ArchiveInput, CompactSection};
use arrow_world::arw::wal::{
    ArchiveWalValidator, CompactionPlan, DirectorySync, RegionCoord, RegionWalWriter,
    StdDirectorySync, WalBlockEdit, WalBlockEntityChange, WalError, WalOp, WalResult,
    WalSchemaBinding, WalValidation, open_region_v2, region_arw_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const BEGIN: &[u8; 8] = b"ARWCPW01";
const ENTRY: u8 = b'E';
const COMMIT: &[u8; 8] = b"COMMIT01";
const COMMIT_LEN: usize = 20;
pub(crate) const MAX_OPS: usize = 4096;
// Recovery may read historical multi-frame journals, but the live writer
// seals only one intent. Preserve the old independent frame-count ceiling.
const MAX_FRAMES: usize = 256;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_JOURNAL_BYTES: usize = 128 * 1024 * 1024;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0xedb88320
            } else {
                value >> 1
            };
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

// Preflight exact serialized size, including both header/footer and each
// entry envelope, before allocating a potentially large frame.
fn frame_len(payload_lens: impl ExactSizeIterator<Item = usize>) -> Result<usize, PersistError> {
    if !(1..=MAX_OPS).contains(&payload_lens.len()) {
        return Err(invalid("coupled WAL entry count"));
    }
    let mut size = 20 + COMMIT_LEN;
    for len in payload_lens {
        if len == 0 || len > MAX_ENTRY_BYTES {
            return Err(invalid("coupled WAL size limit"));
        }
        size = size
            .checked_add(13 + len)
            .filter(|&end| end <= MAX_JOURNAL_BYTES)
            .ok_or_else(|| invalid("coupled WAL size limit"))?;
    }
    Ok(size)
}

/// Every integer is little-endian. Begin = magic, tx_id:u64, count:u32;
/// Entry = E, index:u32, length:u32, payload_crc:u32, payload; Commit =
/// COMMIT01, tx_id:u64, CRC of exact Begin + all complete Entry bytes.
fn encode_frame(tx_id: u64, entries: &[Vec<u8>]) -> Result<Vec<u8>, PersistError> {
    let mut bytes = Vec::with_capacity(frame_len(entries.iter().map(Vec::len))?);
    bytes.extend_from_slice(BEGIN);
    bytes.extend_from_slice(&tx_id.to_le_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (index, payload) in entries.iter().enumerate() {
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

type ParsedFrame<'a> = (usize, CommittedFrame<'a>, bool);

/// Structurally parse exactly one complete frame. CRC checks are returned
/// separately so a recognizable committed but corrupted transaction cannot
/// be mistaken for a harmless incomplete write. A fully read out-of-bounds
/// count/length is corruption even if another incomplete tail follows it.
fn parse_frame(bytes: &[u8]) -> Option<Result<ParsedFrame<'_>, PersistError>> {
    let mut tail = bytes;
    if take::<8>(&mut tail)? != *BEGIN {
        return None;
    }
    let tx_id = u64::from_le_bytes(take(&mut tail)?);
    let count = u32::from_le_bytes(take(&mut tail)?) as usize;
    if count == 0 || count > MAX_OPS {
        return Some(Err(invalid("coupled WAL entry count")));
    }
    let mut entries = Vec::with_capacity(count);
    let mut valid = true;
    // Each declared entry needs its 13-byte envelope and >=1 payload byte.
    // Replace that minimum with each fully observed length before reading
    // its CRC/payload. A valid truncated prefix cannot exceed this bound.
    let mut minimum_frame_len = 20 + COMMIT_LEN + 14 * count;
    for index in 0..count {
        let [tag] = take(&mut tail)?;
        let actual_index = u32::from_le_bytes(take(&mut tail)?) as usize;
        let len = u32::from_le_bytes(take(&mut tail)?) as usize;
        if len == 0 || len > MAX_ENTRY_BYTES {
            return Some(Err(invalid("coupled WAL size limit")));
        }
        let Some(size) = minimum_frame_len
            .checked_add(len - 1)
            .filter(|&end| end <= MAX_JOURNAL_BYTES)
        else {
            return Some(Err(invalid("coupled WAL size limit")));
        };
        minimum_frame_len = size;
        let crc = u32::from_le_bytes(take(&mut tail)?);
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
    Some(Ok((
        bytes.len() - tail.len(),
        CommittedFrame { tx_id, entries },
        valid,
    )))
}

/// Only complete valid commit frames are eligible for replay. A trailing
/// truncated/uncommitted frame has no eligible entries. A recognizable
/// commit footer with a broken frame is instead quarantined fail-closed.
fn scan_frames(mut bytes: &[u8]) -> Result<Vec<CommittedFrame<'_>>, PersistError> {
    if bytes.len() > MAX_JOURNAL_BYTES {
        return Err(invalid("coupled WAL size limit"));
    }
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        // A torn recognized Begin is safe to discard; an unknown format
        // is not an incomplete transaction and must never be cleared.
        if !bytes.starts_with(BEGIN) && !BEGIN.starts_with(bytes) {
            return Err(invalid_format(
                "unrecognized coupled.wal frame; MC-N3-FIX-ARW-JOURNAL-BYTES requires exact legacy or versioned journal recovery",
            ));
        }
        let Some(parsed) = parse_frame(bytes) else {
            if bytes.len() >= COMMIT_LEN
                && &bytes[bytes.len() - COMMIT_LEN..bytes.len() - 12] == COMMIT
            {
                return Err(invalid("malformed committed coupled WAL"));
            }
            break;
        };
        let (consumed, frame, valid) = parsed?;
        if !valid {
            return Err(invalid("coupled WAL committed CRC/identity mismatch"));
        }
        if frames.len() >= MAX_FRAMES {
            return Err(invalid("coupled WAL frame count limit"));
        }
        frames.push(frame);
        bytes = &bytes[consumed..];
    }
    Ok(frames)
}

/// Build the exact full cumulative chunk overlay as one integer batch. Empty
/// overlays need no block op; SaveGen still belongs to the full intent.
fn chunk_wal_op(record: &ChunkDeltaRecord) -> Result<Option<WalOp>, PersistError> {
    record.validate()?;
    if record.blocks.is_empty() {
        return Ok(None);
    }
    let mut indices = BTreeMap::new();
    let mut palette = Vec::new();
    let mut edits = Vec::with_capacity(record.blocks.len());
    for (pos, state) in &record.blocks {
        let index = match indices.entry(state.0) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let index =
                    u16::try_from(palette.len()).map_err(|_| invalid("chunk WAL palette limit"))?;
                palette.push(state.0);
                entry.insert(index);
                index
            }
        };
        edits.push((pos.x, pos.y, pos.z, index));
    }
    let op = WalOp::SetBlockIdBatch {
        cx: record.chunk.x,
        cz: record.chunk.z,
        palette,
        edits,
    };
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
    fn writer_validator(&self) -> Option<Arc<dyn WalValidation>> {
        None
    }
    fn build_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<Vec<u8>>;
}

impl RegionArchiveCodec for ArchiveWalValidator {
    fn build_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<Vec<u8>> {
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
        Self {
            schema: config.schema,
            codec: config.validator,
            durability: config.durability,
            initial_regions: config.initial_regions,
            bootstrap: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WalIntent {
    schema: WalSchemaBinding,
    generation: u64,
    seq: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalEntry {
    op: CoupledSaveOp,
    wal: Option<WalIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<ExactDeltaIntent>,
}

/// Exact serialized tag12 op; recovery reuses these precise fields, not a
/// mutation recomputed from partially applied durable terrain.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactDeltaIntent {
    cx: i32,
    cz: i32,
    save_gen: u64,
    content_hash: [u8; 32],
    block_palette: Vec<String>,
    block_edits: Vec<WalBlockEdit>,
    be_changes: Vec<WalBlockEntityChange>,
}
impl ExactDeltaIntent {
    fn from_op(op: WalOp) -> Result<Self, PersistError> {
        let WalOp::CommitChunkDelta {
            cx,
            cz,
            save_gen,
            content_hash,
            block_palette,
            block_edits,
            be_changes,
        } = op
        else {
            return Err(invalid("not durable chunk intent"));
        };
        Ok(Self {
            cx,
            cz,
            save_gen,
            content_hash,
            block_palette,
            block_edits,
            be_changes,
        })
    }
    fn op(&self) -> WalOp {
        WalOp::CommitChunkDelta {
            cx: self.cx,
            cz: self.cz,
            save_gen: self.save_gen,
            content_hash: self.content_hash,
            block_palette: self.block_palette.clone(),
            block_edits: self.block_edits.clone(),
            be_changes: self.be_changes.clone(),
        }
    }
}

pub(super) type RegionKey = (WorldStorageKey, RegionCoord);

pub(super) struct ArwV2Bootstrap {
    pub(super) store: Arc<ArwV2RegionStore>,
    pub(super) baseline_regions: BTreeMap<RegionKey, ArwV2ArchiveInput>,
}

#[path = "arw_journal_delta.rs"]
mod arw_journal_delta;
use arw_journal_delta::{
    ARW_ENTRY_MAGIC, MODE, PreparedBootstrap, READY, decode_arw_entry, encode_arw_entry,
    guard_json, invalid_format, marker_present, prepare_bootstrap, scan_catalog, seal_marker,
};

// Exact bounds/charging from the merged ARWWAL02 writer. Preflight aggregate
// multi-chunk capacity before the coupled commit so normal backpressure can
// be resolved by explicit compaction without stranding a committed intent.
const REGION_BUDGET_LIMIT: &str = "region WAL full, compact before coupled save";
struct RegionBudget {
    seq: u64,
    bytes: u64,
    expanded: u64,
    records: usize,
}
impl RegionBudget {
    fn from_writer(writer: &RegionWalWriter) -> Self {
        Self {
            seq: writer.last_seq(),
            bytes: writer.wal_bytes(),
            expanded: writer.overlay().expanded_cost(),
            records: writer.overlay().pending_edit_count
                + usize::from(writer.overlay().compacted_through_seq > 0),
        }
    }
    fn reserve(&mut self, region: RegionCoord, op: &WalOp) -> Result<u64, PersistError> {
        self.bytes = self
            .bytes
            .checked_add(op.encoded_record_len(region)?)
            .ok_or(invalid("region WAL length"))?;
        self.expanded = self
            .expanded
            .checked_add(op.expanded_cost())
            .ok_or(invalid("region WAL expansion"))?;
        self.records += 1;
        if self.bytes > 128 * 1024 * 1024
            || self.expanded > 256 * 1024 * 1024
            || self.records > 262_144
        {
            return Err(PersistError::Wal(WalError::Limit(REGION_BUDGET_LIMIT)));
        }
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| invalid("region WAL sequence exhausted"))?;
        Ok(self.seq)
    }
}

struct BoundedPayload {
    data: Vec<u8>,
    limit: usize,
}
impl BoundedPayload {
    fn put(&mut self, bytes: &[u8]) -> Result<(), PersistError> {
        self.write_all(bytes).map_err(|e| invalid(&e.to_string()))
    }
    fn count(&mut self, count: usize) -> Result<(), PersistError> {
        self.put(
            &u32::try_from(count)
                .map_err(|_| invalid("coupled entry count"))?
                .to_le_bytes(),
        )
    }
    fn blob(&mut self, bytes: &[u8]) -> Result<(), PersistError> {
        self.count(bytes.len())?;
        self.put(bytes)
    }
}
impl Write for BoundedPayload {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.data.len().saturating_add(bytes.len()) > self.limit {
            return Err(std::io::Error::other("coupled WAL payload limit"));
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct JournalRegion {
    writer: RegionWalWriter,
    validator: Arc<dyn WalValidation>,
    durable: Option<Arc<WriterValidator>>,
}

pub(super) struct WalJournal {
    root: PathBuf,
    config: Option<WalCodecConfig>,
    regions: BTreeMap<RegionKey, JournalRegion>,
    v2_store: Option<Arc<ArwV2RegionStore>>,
    poisoned: bool,
}

impl WalJournal {
    pub(super) fn open(
        root: PathBuf,
        config: Option<WalCodecConfig>,
    ) -> Result<Self, PersistError> {
        let mut journal = Self {
            root,
            config,
            regions: BTreeMap::new(),
            v2_store: None,
            poisoned: false,
        };
        let prepared = if let Some(cfg) = &mut journal.config {
            if let Some(bootstrap) = cfg.bootstrap.take() {
                Some(prepare_bootstrap(&journal.root, cfg, bootstrap)?)
            } else {
                if marker_present(&journal.root)? {
                    return Err(invalid_format("ARW v2 bootstrap API required"));
                }
                None
            }
        } else {
            guard_json(&journal.root)?;
            None
        };
        // Recover all configured/discovered real writers and outstanding
        // intent before serving startup queries. No inferred SaveGen.
        let mut keys: BTreeSet<_> = journal
            .config
            .as_ref()
            .into_iter()
            .flat_map(|cfg| cfg.initial_regions.keys().cloned())
            .collect();
        if let Some(prepared) = &prepared {
            keys.extend(prepared.baseline.keys().cloned());
            journal.v2_store = Some(Arc::clone(&prepared.store));
        }
        for (world, region) in keys {
            journal.region(&world, region)?;
        }
        journal.recover()?;
        journal.verify_replayed_blocks()?;
        if let Some(prepared) = prepared {
            journal.finish_bootstrap(prepared)?;
        }
        Ok(journal)
    }

    pub(super) fn wal_enabled(&self) -> bool {
        self.config.is_some()
    }
    pub(super) fn tracked_regions(&self) -> Vec<RegionKey> {
        self.regions.keys().cloned().collect()
    }
    pub(super) fn read_region_sections(
        &self,
        world: &WorldStorageKey,
        region: RegionCoord,
    ) -> Result<Vec<RestoredRegionChunk>, PersistError> {
        self.healthy()?;
        if self.arw_only() {
            return Err(invalid_format(
                "ARW-only restore requires typed read_arw_region",
            ));
        }
        let store = self
            .v2_store
            .as_ref()
            .ok_or(invalid_format("ARW v2 startup restore unavailable"))?;
        let writer = &self
            .regions
            .get(&(world.clone(), region))
            .ok_or(invalid_format("region not tracked"))?
            .writer;
        Ok(store.read_region_sections(region, writer)?)
    }
    pub(super) fn arw_only(&self) -> bool {
        self.v2_store.is_some()
    }
    pub(super) fn read_arw_region(
        &self,
        world: &WorldStorageKey,
        region: RegionCoord,
    ) -> Result<Vec<ArwRestoredChunk>, PersistError> {
        self.healthy()?;
        let store = self
            .v2_store
            .as_ref()
            .ok_or(invalid_format("ARW-only storage required"))?;
        let writer = &self
            .regions
            .get(&(world.clone(), region))
            .ok_or(invalid_format("durable region not tracked"))?
            .writer;
        Ok(store.read_arw_region(region, writer)?)
    }
    fn finish_bootstrap(&self, prepared: PreparedBootstrap) -> Result<(), PersistError> {
        let catalog = scan_catalog(&self.root)?;
        if catalog.manifests.iter().ne(prepared.baseline.keys()) {
            return Err(invalid_format("published ARW region catalog mismatch"));
        }
        for ((world, region), baseline) in prepared.baseline {
            let actual = self.read_arw_region(&world, region)?;
            if actual.iter().map(|c| (c.pos, c.biome)).ne(baseline) {
                return Err(invalid_format("ARW restored chunk/biome catalog mismatch"));
            }
        }
        // Only delete staging files created by this invocation, after actual
        // immutable generation publication and full startup validation.
        for path in prepared.staged {
            fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
            self.sync()
                .sync_dir(path.parent().ok_or(invalid_format("stage parent"))?)?;
        }
        seal_marker(&self.root.join(MODE), &prepared.marker, self.sync())?;
        seal_marker(&self.root.join(READY), &prepared.marker, self.sync())
    }

    pub(super) fn healthy(&self) -> Result<(), PersistError> {
        if self.poisoned {
            Err(PersistError::JournalUncertain)
        } else {
            Ok(())
        }
    }
    fn sync(&self) -> &dyn DirectorySync {
        self.config
            .as_ref()
            .map_or(&StdDirectorySync as &dyn DirectorySync, |cfg| {
                cfg.durability.as_ref()
            })
    }
    fn path(&self) -> PathBuf {
        self.root.join("coupled.wal")
    }
    fn region_dir(&self, world: &WorldStorageKey) -> PathBuf {
        self.root
            .join("worlds")
            .join(world.directory_name())
            .join("region_wal")
    }

    fn region(
        &mut self,
        world: &WorldStorageKey,
        coord: RegionCoord,
    ) -> Result<&mut JournalRegion, PersistError> {
        let dir = self.region_dir(world);
        match self.regions.entry((world.clone(), coord)) {
            std::collections::btree_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let cfg = self
                    .config
                    .as_ref()
                    .ok_or_else(|| invalid("WAL intent requires open_with_wal"))?;
                ensure_durable_directory(&dir, cfg.durability.as_ref())?;
                let durable = self
                    .v2_store
                    .as_ref()
                    .map(|store| store.durable_writer_validator());
                let validator: Arc<dyn WalValidation> = match &durable {
                    Some(typed) => typed.clone(),
                    None => cfg
                        .codec
                        .writer_validator()
                        .unwrap_or_else(|| cfg.codec.clone()),
                };
                let (writer, _) = match open_region_v2(
                    &dir,
                    coord,
                    cfg.schema,
                    validator.clone(),
                    cfg.durability.clone(),
                ) {
                    Ok(value) => value,
                    Err(WalError::MissingManifest) => {
                        let base = cfg
                            .initial_regions
                            .get(entry.key())
                            .ok_or_else(|| invalid("no real base archive for region"))?;
                        let meta = fs::symlink_metadata(base).map_err(|e| io_error(base, e))?;
                        const MAX_BASE: u64 = 2 * 1024 * 1024 * 1024;
                        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BASE {
                            return Err(invalid("invalid initial archive file"));
                        }
                        let mut bytes = Vec::new();
                        File::open(base)
                            .and_then(|file| file.take(meta.len() + 1).read_to_end(&mut bytes))
                            .map_err(|e| io_error(base, e))?;
                        if bytes.len() as u64 != meta.len() {
                            return Err(invalid("initial archive changed"));
                        }
                        RegionWalWriter::create_v2(
                            &dir,
                            coord,
                            &bytes,
                            cfg.schema,
                            validator.clone(),
                            cfg.durability.clone(),
                        )?
                    }
                    Err(error) => return Err(error.into()),
                };
                Ok(entry.insert(JournalRegion {
                    writer,
                    validator,
                    durable,
                }))
            }
        }
    }

    /// WAL alone lacks generation metadata. Without an outstanding intent,
    /// its replayed integer postimages must already have a durable JSON cut.
    fn verify_replayed_blocks(&self) -> Result<(), PersistError> {
        use arrow_game::types::{BlockStateId, ChunkPos, LocalPos};
        for ((world, _), region) in &self.regions {
            let writer = &region.writer;
            if self.arw_only() {
                if writer
                    .overlay()
                    .ordered_records
                    .iter()
                    .any(|r| !matches!(&r.op, WalOp::CommitChunkDelta { .. }))
                {
                    return Err(invalid("legacy WAL record in ARW-only mode"));
                }
                continue;
            }
            if writer
                .overlay()
                .ordered_records
                .iter()
                .any(|r| !matches!(&r.op, WalOp::SetBlockIdBatch { .. }))
            {
                return Err(invalid("unsupported non-engine region WAL operation"));
            }
            for (&(x, z), edits) in &writer.overlay().block_id_edits {
                let key = super::worker::PersistKey::Chunk {
                    world: world.clone(),
                    chunk: ChunkPos::new(x, z),
                };
                let Some(PersistRecord::Chunk(record)) = read_record(&self.root, &key)? else {
                    return Err(invalid(
                        "orphan region WAL without durable snapshot or intent",
                    ));
                };
                if edits.iter().any(|(&(x, y, z), &state)| {
                    record.blocks.get(&LocalPos { x, y, z }) != Some(&BlockStateId(state))
                }) {
                    return Err(invalid("region WAL / durable snapshot mismatch"));
                }
            }
        }
        Ok(())
    }

    /// Validate the actual current generation before any target is modified.
    /// Never let a committed older intent overwrite a newer snapshot.
    fn current(&self, op: &CoupledSaveOp) -> Result<(bool, Option<PersistRecord>), PersistError> {
        if matches!(op, CoupledSaveOp::ArwChunk { .. })
            || (self.arw_only() && matches!(op, CoupledSaveOp::Chunk { .. }))
        {
            return Err(invalid_format(
                "ARW-only chunk cannot use legacy JSON snapshot path",
            ));
        }
        let (key, generation) = op.info();
        check_regular_or_absent(&key.path(&self.root))?;
        let disk = read_record(&self.root, &key)?;
        let equal = if let Some(record) = &disk {
            if record.generation() > generation {
                return Err(invalid("stale coupled save generation"));
            }
            if record.generation() == generation {
                if !op.matches(record)? {
                    return Err(invalid("equal generation with conflicting snapshot"));
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        Ok((equal, disk))
    }

    fn plan(&mut self, ops: &[CoupledSaveOp]) -> Result<Option<Vec<JournalEntry>>, PersistError> {
        if ops.is_empty() || ops.len() > MAX_OPS {
            return Err(invalid("coupled save count"));
        }
        let mut keys = BTreeSet::new();
        let mut equal = 0;
        let mut planned = Vec::with_capacity(ops.len());
        let mut sequences = BTreeMap::new();
        for op in ops {
            if !keys.insert(op.info().0) {
                return Err(invalid("duplicate coupled save key"));
            }
            if let CoupledSaveOp::ArwChunk { world, record } = op {
                let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
                let planned_delta =
                    self.plan_arw(world, record, &mut sequences)
                        .map_err(|error| {
                            // Match only the aggregate RegionBudget rejection from
                            // pre-intent planning, not codec bounds or post-intent
                            // failures. An already empty region cannot gain capacity
                            // by compaction: leave that permanent limit nonretryable.
                            if matches!(
                                &error,
                                PersistError::Wal(WalError::Limit(REGION_BUDGET_LIMIT))
                            ) && self.regions.get(&(world.clone(), coord)).is_some_and(
                                |region| region.writer.overlay().pending_edit_count != 0,
                            ) {
                                PersistError::RegionCompactionRequired {
                                    world: world.clone(),
                                    region: coord,
                                }
                            } else if matches!(&error, PersistError::Wal(WalError::Limit(_))) {
                                invalid(&format!("ARW chunk ({},{}) in {}: {error}; tag12 payload limit {} bytes; whole epoch retained", record.chunk.x, record.chunk.z, world.as_str(), arrow_world::arw::wal::MAX_PAYLOAD))
                            } else {
                                error
                            }
                        })?;
                let (wal, delta) = match planned_delta {
                    Some((wal, delta)) => (Some(wal), Some(delta)),
                    None => {
                        equal += 1;
                        (None, None)
                    }
                };
                planned.push(JournalEntry {
                    op: op.clone(),
                    wal,
                    delta,
                });
                continue;
            }
            op.validate()?;
            let (current, disk) = self.current(op)?;
            equal += usize::from(current);
            let mut wal = None;
            if !current
                && self.config.is_some()
                && let CoupledSaveOp::Chunk { world, record } = op
            {
                if let Some(PersistRecord::Chunk(old)) = disk
                    && old
                        .blocks
                        .keys()
                        .any(|pos| !record.blocks.contains_key(pos))
                {
                    return Err(invalid("WAL snapshot omitted cumulative block keys"));
                }
                if let Some(blocks) = chunk_wal_op(record)? {
                    let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
                    let schema = self
                        .config
                        .as_ref()
                        .map(|c| c.schema)
                        .ok_or_else(|| invalid("missing WAL config"))?;
                    let region = self.region(world, coord)?;
                    let writer = &region.writer;
                    let validator = &region.validator;
                    // All entries are unique chunks, so each block-only edit
                    // preflights against the same actual immutable cut.
                    validator.validate_op(
                        coord,
                        writer.active_base_path(),
                        writer.overlay(),
                        &blocks,
                    )?;
                    if let WalOp::SetBlockIdBatch { palette, .. } = &blocks {
                        for &state in palette {
                            validator.validate_block_state_id(schema, state)?;
                        }
                    }
                    let budget = sequences
                        .entry((world.clone(), coord))
                        .or_insert_with(|| RegionBudget::from_writer(writer));
                    let seq = budget.reserve(coord, &blocks)?;
                    wal = Some(WalIntent {
                        schema,
                        generation: writer.generation(),
                        seq,
                    });
                }
            }
            planned.push(JournalEntry {
                op: op.clone(),
                wal,
                delta: None,
            });
        }
        if equal == ops.len() {
            Ok(None)
        } else if equal != 0 {
            Err(invalid("mixed equal and new coupled save generations"))
        } else {
            Ok(Some(planned))
        }
    }

    pub(super) fn save(&mut self, tx_id: u64, ops: &[CoupledSaveOp]) -> Result<(), PersistError> {
        self.healthy()?;
        // Missing platform durability is reported before writing a Begin or
        // acknowledging an already-current (idempotent) coupled command.
        ensure_durable_directory(&self.root, self.sync())?;
        let entries = match self.plan(ops) {
            Ok(entries) => entries,
            Err(error) => {
                if matches!(
                    &error,
                    PersistError::Wal(WalError::Uncertain(_) | WalError::Poisoned)
                ) {
                    self.poisoned = true;
                }
                return Err(error);
            }
        };
        let Some(entries) = entries else {
            for op in ops {
                if let Err(error) = self.sync_target(op) {
                    if matches!(
                        &error,
                        PersistError::Wal(WalError::Uncertain(_) | WalError::Poisoned)
                    ) {
                        self.poisoned = true;
                    }
                    return Err(error);
                }
            }
            return Ok(());
        };
        let mut payloads = Vec::with_capacity(entries.len());
        let mut remaining = MAX_JOURNAL_BYTES - 20 - COMMIT_LEN;
        for entry in &entries {
            remaining = remaining.checked_sub(13).ok_or_else(|| {
                invalid(&format!(
                    "coupled WAL frame limit {} bytes before {:?}; whole epoch retained",
                    MAX_JOURNAL_BYTES,
                    entry.op.info().0
                ))
            })?;
            let mut payload = BoundedPayload {
                data: Vec::new(),
                limit: remaining.min(MAX_ENTRY_BYTES),
            };
            if let CoupledSaveOp::ArwChunk { world, record } = &entry.op {
                encode_arw_entry(entry, &mut payload).map_err(|error| invalid(&format!(
                    "ARW chunk ({},{}) in {}: coupled WAL entry limit {} bytes (available {} bytes): {error}; whole epoch retained",
                    record.chunk.x, record.chunk.z, world.as_str(), MAX_ENTRY_BYTES, payload.limit
                )))?;
            } else {
                serde_json::to_writer(&mut payload, entry).map_err(|e| invalid(&e.to_string()))?;
            }
            remaining -= payload.data.len();
            payloads.push(payload.data);
        }
        let bytes = encode_frame(tx_id, &payloads)?;
        let result = self
            .write_intent(&bytes)
            .and_then(|()| self.apply(&entries))
            .and_then(|()| self.clear());
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn write_intent(&self, bytes: &[u8]) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io_error(&path, e))?;
        if file.metadata().map_err(|e| io_error(&path, e))?.len() != 0 {
            return Err(invalid("active coupled intent must recover first"));
        }
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| io_error(&path, e))?;
        self.sync().sync_dir(&self.root)?;
        Ok(())
    }

    fn recover(&mut self) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io_error(&path, e)),
        };
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_JOURNAL_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_error(&path, e))?;
        if bytes.is_empty() {
            return Ok(());
        }
        // Parse/CRC verify and decode the entire durable prefix before replay.
        let frames = scan_frames(&bytes)?;
        let transactions = frames
            .iter()
            .map(|frame| {
                let entries = frame
                    .entries
                    .iter()
                    .map(|payload| {
                        if payload.starts_with(ARW_ENTRY_MAGIC) {
                            let store = self.v2_store.as_deref().ok_or(invalid_format(
                                "binary coupled chunk entry requires ARW-only storage",
                            ))?;
                            decode_arw_entry(payload, store)
                        } else {
                            // Keep the historical exact JSON form readable;
                            // unknown or malformed entries are never ignored.
                            serde_json::from_slice::<JournalEntry>(payload).map_err(|e| {
                                invalid_format(&format!(
                                    "legacy coupled journal decode failed after MC-N3-FIX-ARW-JOURNAL-BYTES: {e}; preserve journal for recovery"
                                ))
                            })
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                tracing::debug!(
                    tx_id = frame.tx_id,
                    entries = entries.len(),
                    "recovering committed coupled intent"
                );
                Ok(entries)
            })
            .collect::<Result<Vec<_>, PersistError>>()?;
        // A prior sync failure can leave a complete commit in page cache.
        // Re-seal it before touching any target on this recovery attempt.
        file.sync_all().map_err(|e| io_error(&path, e))?;
        self.sync().sync_dir(&self.root)?;
        drop(file);
        for entries in transactions {
            self.apply(&entries)?;
        }
        self.clear()
    }

    fn apply(&mut self, entries: &[JournalEntry]) -> Result<(), PersistError> {
        let mut keys = BTreeSet::new();
        let mut equal = Vec::with_capacity(entries.len());
        let mut sequences = BTreeMap::new();
        for entry in entries {
            if !keys.insert(entry.op.info().0) {
                return Err(invalid("duplicate committed coupled key"));
            }
            if let CoupledSaveOp::ArwChunk { world, record } = &entry.op {
                equal.push(self.preflight_arw(entry, world, record, &mut sequences)?);
                continue;
            }
            if entry.delta.is_some() {
                return Err(invalid("typed delta on a legacy coupled target"));
            }
            entry.op.validate()?;
            let (current, disk) = self.current(&entry.op)?;
            if entry.wal.is_some()
                && let (CoupledSaveOp::Chunk { record, .. }, Some(PersistRecord::Chunk(old))) =
                    (&entry.op, disk)
                && old
                    .blocks
                    .keys()
                    .any(|pos| !record.blocks.contains_key(pos))
            {
                return Err(invalid("committed WAL snapshot omitted cumulative keys"));
            }
            equal.push(current);
        }
        // Real region append receipts precede any snapshot rename. Replay
        // recognizes the precise sequence, schema and op, never guesses it.
        for entry in entries {
            if let CoupledSaveOp::ArwChunk { world, record } = &entry.op {
                self.append_arw(entry, world, record)?;
                continue;
            }
            if let Some(intent) = entry.wal {
                let CoupledSaveOp::Chunk { world, record } = &entry.op else {
                    return Err(invalid("non-chunk WAL intent"));
                };
                let blocks =
                    chunk_wal_op(record)?.ok_or_else(|| invalid("empty region WAL intent"))?;
                if self
                    .config
                    .as_ref()
                    .is_none_or(|config| config.schema != intent.schema)
                {
                    return Err(invalid("coupled WAL schema mismatch"));
                }
                let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
                let writer = &mut self.region(world, coord)?.writer;
                if writer.generation() != intent.generation {
                    return Err(invalid("coupled WAL generation mismatch"));
                }
                if writer.last_seq().checked_add(1) == Some(intent.seq) {
                    if writer.append(blocks)? != intent.seq {
                        return Err(invalid("unexpected region WAL receipt sequence"));
                    }
                } else if !writer
                    .overlay()
                    .ordered_records
                    .iter()
                    .any(|r| r.seq == intent.seq && r.op == blocks)
                {
                    return Err(invalid("coupled WAL replay sequence/op mismatch"));
                }
                writer.flush()?;
            }
        }
        for (entry, current) in entries.iter().zip(equal) {
            if matches!(&entry.op, CoupledSaveOp::ArwChunk { .. }) {
                continue;
            }
            if current {
                self.sync_target(&entry.op)?;
            } else {
                entry.op.write_durable(&self.root, self.sync())?;
            }
        }
        Ok(())
    }

    fn sync_target(&mut self, op: &CoupledSaveOp) -> Result<(), PersistError> {
        if let CoupledSaveOp::ArwChunk { world, record } = op {
            return self.sync_arw_target(world, record);
        }
        if self.arw_only() && matches!(op, CoupledSaveOp::Chunk { .. }) {
            return Err(invalid_format(
                "legacy chunk sync forbidden in ARW-only mode",
            ));
        }
        let path = op.info().0.path(&self.root);
        File::open(&path)
            .and_then(|f| f.sync_all())
            .map_err(|e| io_error(&path, e))?;
        self.sync().sync_dir(
            path.parent()
                .ok_or_else(|| invalid("target parent missing"))?,
        )?;
        Ok(())
    }

    fn clear(&self) -> Result<(), PersistError> {
        let path = self.path();
        check_regular_or_absent(&path)?;
        let file = OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(|e| io_error(&path, e))?;
        file.set_len(0)
            .and_then(|()| file.sync_all())
            .map_err(|e| io_error(&path, e))?;
        self.sync().sync_dir(&self.root)?;
        Ok(())
    }

    pub(super) fn compact(
        &mut self,
        world: &WorldStorageKey,
        coord: RegionCoord,
    ) -> Result<(), PersistError> {
        self.healthy()?;
        let codec = self
            .config
            .as_ref()
            .map(|c| c.codec.clone())
            .ok_or_else(|| invalid("region compaction requires WAL config"))?;
        let durable = self.v2_store.clone();
        if durable.is_some() && !self.regions.contains_key(&(world.clone(), coord)) {
            return Err(invalid_format("untracked durable compaction region"));
        }
        let logical = region_arw_path(&self.region_dir(world), coord);
        let writer = &mut self.region(world, coord)?.writer;
        if writer.overlay().pending_edit_count == 0 {
            return Ok(());
        }
        let plan = writer
            .begin_compaction()
            .ok_or_else(|| invalid("region compaction plan unavailable"))?;
        let candidate = if let Some(store) = durable {
            store.build_durable_compaction(coord, writer.active_base_path(), &plan)
        } else {
            codec.build_compaction(coord, writer.active_base_path(), &plan)
        };
        let result = candidate.and_then(|bytes| {
            writer.commit_compaction(&logical, &bytes, plan.snapshot_through_seq)
        });
        match result {
            Ok(_) => Ok(()),
            Err(error) => {
                self.poisoned = true;
                Err(error.into())
            }
        }
    }
}

#[cfg(test)]
mod coupled_frame_limit_tests {
    use super::*;

    #[test]
    fn coupled_frame_roundtrip_above_legacy_op_limit() {
        for count in [1, 256, 257, 300, 1301, MAX_OPS] {
            let entries: Vec<_> = (0..count)
                .map(|index| (index as u32).to_le_bytes().to_vec())
                .collect();
            let bytes = encode_frame(17, &entries).expect("actual coupled frame");
            let frames = scan_frames(&bytes).expect("actual committed frame");
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].tx_id, 17);
            assert_eq!(frames[0].entries.len(), count);
            assert!(
                frames[0]
                    .entries
                    .iter()
                    .copied()
                    .eq(entries.iter().map(Vec::as_slice))
            );
            assert!(scan_frames(&bytes[..bytes.len() - 1]).unwrap().is_empty());
        }
    }

    #[test]
    fn coupled_frame_count_and_byte_boundaries_fail_closed() {
        assert_eq!(MAX_OPS, 4096);
        assert_eq!(MAX_JOURNAL_BYTES, 128 * 1024 * 1024);
        assert!(encode_frame(19, &[]).is_err());
        let entries = vec![vec![0x5a]; MAX_OPS + 1];
        assert!(encode_frame(19, &entries).is_err());

        // Structurally complete, correctly CRC-sealed, but one operation
        // beyond the accepted cap. Exercise the independent replay guard.
        let mut bytes = encode_frame(19, &entries[..MAX_OPS]).unwrap();
        bytes.truncate(bytes.len() - COMMIT_LEN);
        bytes[16..20].copy_from_slice(&((MAX_OPS + 1) as u32).to_le_bytes());
        bytes.push(ENTRY);
        bytes.extend_from_slice(&(MAX_OPS as u32).to_le_bytes());
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&crc32(&entries[MAX_OPS]).to_le_bytes());
        bytes.extend_from_slice(&entries[MAX_OPS]);
        let aggregate = crc32(&bytes);
        bytes.extend_from_slice(COMMIT);
        bytes.extend_from_slice(&19_u64.to_le_bytes());
        bytes.extend_from_slice(&aggregate.to_le_bytes());
        assert!(scan_frames(&bytes).is_err());
        bytes.extend_from_slice(&BEGIN[..3]);
        assert!(scan_frames(&bytes).is_err());

        // Exercise the actual encoder's checked size calculation without
        // allocating hundreds of MiB just for arithmetic edge cases.
        let mut sizes = [MAX_ENTRY_BYTES; 8];
        sizes[7] -= 20 + 8 * 13 + COMMIT_LEN;
        assert_eq!(frame_len(sizes.into_iter()).unwrap(), MAX_JOURNAL_BYTES);
        sizes[7] += 1;
        assert!(frame_len(sizes.into_iter()).is_err());
        assert!(frame_len([MAX_ENTRY_BYTES + 1].into_iter()).is_err());
        assert!(frame_len([0].into_iter()).is_err());

        // A complete valid length with missing CRC is a normal torn prefix.
        // A complete impossible length is corruption even before the CRC.
        let mut prefix = encode_frame(23, &[vec![1]]).unwrap();
        prefix.truncate(29); // 20 Begin + tag + index:u32 + length:u32
        assert!(scan_frames(&prefix).unwrap().is_empty());
        prefix[25..29].copy_from_slice(&((MAX_ENTRY_BYTES + 1) as u32).to_le_bytes());
        assert!(scan_frames(&prefix).is_err());

        // Legacy multi-frame recovery retained its independent ceiling;
        // MAX_OPS grants more entries within a frame, not more frames.
        let frame = encode_frame(0, &[vec![1]]).unwrap();
        let mut journal = frame.repeat(MAX_FRAMES);
        assert_eq!(scan_frames(&journal).unwrap().len(), MAX_FRAMES);
        journal.extend_from_slice(&frame);
        assert!(scan_frames(&journal).is_err());
    }
}
