//! ARW-only bootstrap catalog and durable format marker.
use super::*;

pub(super) const MODE: &str = "arw_v2.mode";
pub(super) const READY: &str = "arw_v2.ready";
const MAX_DISCOVERY_ENTRIES: usize = 1_048_576;

pub(super) fn invalid_format(message: &str) -> PersistError {
    PersistError::InvalidFormat(message.into())
}
fn exists(path: &Path) -> Result<bool, PersistError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(path, error)),
    }
}
fn entries(path: &Path) -> Result<Option<fs::ReadDir>, PersistError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path).map(Some).map_err(|e| io_error(path, e)),
        Ok(_) => Err(invalid_format("non-directory persistence catalog")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path, error)),
    }
}
fn checked_entry(
    entry: std::io::Result<fs::DirEntry>,
    path: &Path,
    index: usize,
) -> Result<fs::DirEntry, PersistError> {
    if index >= MAX_DISCOVERY_ENTRIES {
        return Err(invalid_format("persistence catalog entry limit"));
    }
    entry.map_err(|e| io_error(path, e))
}
fn nonempty_dir(path: &Path) -> Result<bool, PersistError> {
    entries(path)?
        .and_then(|mut dir| dir.next())
        .transpose()
        .map(|e| e.is_some())
        .map_err(|e| io_error(path, e))
}
pub(super) fn marker_present(root: &Path) -> Result<bool, PersistError> {
    Ok(exists(&root.join(MODE))? || exists(&root.join(READY))?)
}
pub(super) fn guard_json(root: &Path) -> Result<(), PersistError> {
    if marker_present(root)? || nonempty_dir(&root.join("regions"))? {
        return Err(invalid_format("ARW storage cannot be opened as JSON"));
    }
    let worlds = root.join("worlds");
    for (index, entry) in entries(&worlds)?.into_iter().flatten().enumerate() {
        let entry = checked_entry(entry, &worlds, index)?;
        if !entry
            .file_type()
            .map_err(|e| io_error(&entry.path(), e))?
            .is_dir()
        {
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
    let name_text =
        String::from_utf8(bytes).map_err(|_| invalid_format("invalid world key UTF-8"))?;
    let key = WorldStorageKey::new(name_text)?;
    if key.directory_name() != name {
        return Err(invalid_format("noncanonical world key"));
    }
    Ok(key)
}
fn coordinate(text: &str) -> Result<i32, PersistError> {
    let value = text
        .parse::<i32>()
        .map_err(|_| invalid_format("invalid region/chunk coordinate"))?;
    if value.to_string() != text {
        return Err(invalid_format("noncanonical region/chunk coordinate"));
    }
    Ok(value)
}
fn generation(text: &str) -> bool {
    text.len() == 20 && text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<u64>().is_ok()
}
fn attempt(text: &str) -> bool {
    text.len() == 16
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
// Discover coordinate names only; the actual RegionWalWriter verifies every
// manifest's lineage, schema, digest, active paths and acknowledged WAL.
fn region_file(name: &str) -> Result<(RegionCoord, bool, bool), PersistError> {
    let mut parts = name.splitn(4, '.');
    if parts.next() != Some("r") {
        return Err(invalid_format("unexpected region artifact name"));
    }
    let rx = coordinate(parts.next().ok_or(invalid_format("missing region x"))?)?;
    let rz = coordinate(parts.next().ok_or(invalid_format("missing region z"))?)?;
    let suffix = parts
        .next()
        .ok_or(invalid_format("missing region artifact suffix"))?;
    let coord = RegionCoord { rx, rz };
    if suffix == "arw.lock" {
        return Ok((coord, false, false));
    }
    if matches!(suffix, "arw" | "arw.wal" | "arw.wal.ack") {
        return Ok((coord, false, true));
    }
    if let Some(value) = suffix.strip_prefix("arw.g")
        && let Some((g, tail)) = value.split_once('.')
        && generation(g)
    {
        if tail == "manifest" {
            return Ok((coord, true, true));
        }
        if let Some((a, kind)) = tail.split_once('.')
            && attempt(a)
            && kind == "manifest.tmp"
        {
            return Ok((coord, false, true));
        }
    }
    if let Some(value) = suffix.strip_prefix('g')
        && let Some((g, tail)) = value.split_once('.')
        && generation(g)
        && let Some((a, kind)) = tail.split_once('.')
        && attempt(a)
        && matches!(kind, "arw" | "arw.wal" | "arw.wal.ack")
    {
        return Ok((coord, false, true));
    }
    Err(invalid_format("malformed region artifact name"))
}

#[derive(Default)]
pub(super) struct DiskCatalog {
    pub(super) manifests: BTreeSet<RegionKey>,
}
pub(super) fn scan_catalog(root: &Path) -> Result<DiskCatalog, PersistError> {
    if nonempty_dir(&root.join("regions"))? {
        return Err(invalid_format("unknown region storage layout"));
    }
    let worlds = root.join("worlds");
    let mut catalog = DiskCatalog::default();
    let mut artifacts = BTreeSet::new();
    for (index, entry) in entries(&worlds)?.into_iter().flatten().enumerate() {
        let entry = checked_entry(entry, &worlds, index)?;
        let path = entry.path();
        if !entry.file_type().map_err(|e| io_error(&path, e))?.is_dir() {
            return Err(invalid_format("non-directory world"));
        }
        let world = world_key(
            entry
                .file_name()
                .to_str()
                .ok_or(invalid_format("invalid world directory name"))?,
        )?;
        let regions = path.join("region_wal");
        for (index, entry) in entries(&regions)?.into_iter().flatten().enumerate() {
            let entry = checked_entry(entry, &regions, index)?;
            if !entry
                .file_type()
                .map_err(|e| io_error(&entry.path(), e))?
                .is_file()
            {
                return Err(invalid_format("nonregular region artifact"));
            }
            let (coord, manifest, artifact) = region_file(
                entry
                    .file_name()
                    .to_str()
                    .ok_or(invalid_format("invalid region filename"))?,
            )?;
            if manifest {
                catalog.manifests.insert((world.clone(), coord));
            }
            if artifact {
                artifacts.insert((world.clone(), coord));
            }
        }
        // ARW-only migration is explicit. Do not open, read, remove or
        // rewrite any legacy chunk record (including an unresolved temp).
        if nonempty_dir(&path.join("chunks"))? {
            return Err(invalid_format(
                "legacy chunk records require explicit ARW-only migration",
            ));
        }
    }
    if artifacts.iter().any(|key| !catalog.manifests.contains(key)) {
        return Err(invalid_format(
            "region artifacts without published manifest",
        ));
    }
    Ok(catalog)
}
fn check_marker(path: &Path, expected: &[u8]) -> Result<bool, PersistError> {
    if !exists(path)? {
        return Ok(false);
    }
    check_regular_or_absent(path)?;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(expected.len() as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| io_error(path, e))?;
    if bytes != expected {
        return Err(invalid_format("ARWWLD02 marker/schema/catalog mismatch"));
    }
    Ok(true)
}
pub(super) fn seal_marker(
    path: &Path,
    bytes: &[u8],
    durability: &dyn DirectorySync,
) -> Result<(), PersistError> {
    if !check_marker(path, bytes)? {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| io_error(path, e))?;
    } else {
        File::open(path)
            .and_then(|file| file.sync_all())
            .map_err(|e| io_error(path, e))?;
    }
    durability.sync_dir(path.parent().ok_or(invalid_format("marker parent"))?)?;
    Ok(())
}

pub(super) struct PreparedBootstrap {
    pub(super) store: Arc<ArwV2RegionStore>,
    pub(super) baseline: BTreeMap<RegionKey, Vec<(ChunkPos, u32)>>,
    pub(super) marker: Vec<u8>,
    pub(super) staged: Vec<PathBuf>,
}
pub(super) fn prepare_bootstrap(
    root: &Path,
    config: &mut WalCodecConfig,
    bootstrap: ArwV2Bootstrap,
) -> Result<PreparedBootstrap, PersistError> {
    let catalog = scan_catalog(root)?;
    let keys: BTreeSet<_> = bootstrap.baseline_regions.keys().cloned().collect();
    if keys.is_empty() || keys.len() > MAX_DISCOVERY_ENTRIES || !catalog.manifests.is_subset(&keys)
    {
        return Err(invalid_format(
            "ARW region catalog differs from startup baseline",
        ));
    }
    // Binary marker binds the exact canonical baseline and schema, not a
    // competing JSON terrain snapshot. Partial boot cannot mix changed seeds.
    let mut marker = b"ARWWLD02:durable-v1".to_vec();
    marker.extend_from_slice(&config.schema.data_version.to_le_bytes());
    marker.extend_from_slice(&config.schema.palette_hash);
    marker.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    let mut baseline = BTreeMap::new();
    for (key, input) in &bootstrap.baseline_regions {
        if key.1 != input.region {
            return Err(invalid_format("baseline region identity"));
        }
        let image = bootstrap.store.baseline_sections(input.clone())?;
        let world = key.0.as_str().as_bytes();
        marker.extend_from_slice(&(world.len() as u16).to_le_bytes());
        marker.extend_from_slice(world);
        marker.extend_from_slice(&key.1.rx.to_le_bytes());
        marker.extend_from_slice(&key.1.rz.to_le_bytes());
        let mut digest = Sha256::new();
        digest.update((image.len() as u64).to_le_bytes());
        for chunk in &image {
            digest.update(chunk.chunk.x.to_le_bytes());
            digest.update(chunk.chunk.z.to_le_bytes());
            digest.update(chunk.biome_registry_id.to_le_bytes());
            for section in &chunk.block_sections {
                match section.as_ref() {
                    CompactSection::Uniform(id) => {
                        digest.update([0]);
                        digest.update(id.to_le_bytes());
                    }
                    CompactSection::Dense(cells) => {
                        digest.update([1]);
                        for id in cells.iter() {
                            digest.update(id.to_le_bytes());
                        }
                    }
                }
            }
        }
        marker.extend_from_slice(&digest.finalize());
        if marker.len() > MAX_JOURNAL_BYTES {
            return Err(invalid_format("ARW marker size limit"));
        }
        baseline.insert(
            key.clone(),
            image
                .into_iter()
                .map(|c| (c.chunk, c.biome_registry_id))
                .collect(),
        );
    }
    let started = check_marker(&root.join(MODE), &marker)?;
    let ready = check_marker(&root.join(READY), &marker)?;
    if !started && !catalog.manifests.is_empty() {
        return Err(invalid_format(
            "unmarked region storage requires explicit migration",
        ));
    }
    if ready && (!started || catalog.manifests != keys) {
        return Err(invalid_format(
            "missing published region manifest or mode marker",
        ));
    }
    ensure_durable_directory(root, config.durability.as_ref())?;
    seal_marker(&root.join(MODE), &marker, config.durability.as_ref())?;
    let stages = root.join("arw_v2_staging");
    let mut staged = Vec::new();
    for (key, input) in bootstrap.baseline_regions {
        if catalog.manifests.contains(&key) {
            continue;
        }
        ensure_durable_directory(&stages, config.durability.as_ref())?;
        let path = stages.join(format!(
            "r.{}.{}.{}.arw",
            key.1.rx,
            key.1.rz,
            uuid::Uuid::new_v4()
        ));
        bootstrap
            .store
            .write_durable_region_snapshot(&path, input, config.durability.as_ref())?;
        config.initial_regions.insert(key, path.clone());
        staged.push(path);
    }
    Ok(PreparedBootstrap {
        store: bootstrap.store,
        baseline,
        marker,
        staged,
    })
}

// Typed ARW-only members of a coupled intent use the same outer CRC,
// file/directory barrier and recovery order as legacy members. No chunk
// JSON read, rename or fsync belongs to these paths.
use crate::persist::{ArwChunkDeltaRecord, PersistedBlockEntity, arw_be_codec::PAYLOAD_VERSION};
use arrow_game::types::{BlockStateId, LocalPos, SaveGen};
use arrow_world::arw::wal::{decode_commit_chunk_delta_payload, encode_commit_chunk_delta_payload};

// Entry version is independent of the CRC-framed ARWCPW01 transaction.
// Only changed cells are in the existing tag12 payload. Explicit original
// no-op cells are not represented by tag12, but ARE in the v1 input hash;
// store just that disjoint witness (including omitted deletion requests).
// Layout: magic, world blob, input schema u32, WAL schema u32+SHA256,
// generation u64, seq u64, tag12 blob, one u32 ID per tag12 palette name,
// original-only block count+rows, original-only BE count+rows.
// Integers are little endian; local position is x:u8,y:i16,z:u8.
// Optional BE is 0 or 1+version:u16+binary payload blob.
pub(super) const ARW_ENTRY_MAGIC: &[u8; 8] = b"ARWCPD02";
const MAX_INPUT_CELLS: usize = 98_304;

fn local(x: u8, y: i16, z: u8) -> Result<LocalPos, PersistError> {
    LocalPos::new(x, y, z).ok_or(invalid("invalid coupled input cell"))
}

fn put_local(out: &mut BoundedPayload, pos: LocalPos) -> Result<(), PersistError> {
    out.put(&[pos.x])?;
    out.put(&pos.y.to_le_bytes())?;
    out.put(&[pos.z])
}

fn block_witness(
    record: &ArwChunkDeltaRecord,
    delta: &ExactDeltaIntent,
) -> Result<(Vec<BlockStateId>, BTreeSet<LocalPos>), PersistError> {
    let mut ids = vec![None; delta.block_palette.len()];
    let mut changed = BTreeSet::new();
    for edit in &delta.block_edits {
        let pos = local(edit.x, edit.y, edit.z)?;
        let id = *record
            .blocks
            .get(&pos)
            .ok_or(invalid("tag12 block not in input"))?;
        let slot = ids
            .get_mut(edit.palette_index as usize)
            .ok_or(invalid("tag12 palette index"))?;
        if slot.is_some_and(|prior| prior != id) || !changed.insert(pos) {
            return Err(invalid("tag12 input palette witness conflict"));
        }
        *slot = Some(id);
    }
    let ids = ids
        .into_iter()
        .map(|id| id.ok_or(invalid("unused tag12 palette")))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((ids, changed))
}

fn encode_input_witness(
    out: &mut BoundedPayload,
    record: &ArwChunkDeltaRecord,
    delta: &ExactDeltaIntent,
) -> Result<(), PersistError> {
    let (ids, changed) = block_witness(record, delta)?;
    for id in ids {
        out.put(&id.0.to_le_bytes())?;
    }
    out.count(record.blocks.len() - changed.len())?;
    for (&pos, &id) in record
        .blocks
        .iter()
        .filter(|(pos, _)| !changed.contains(*pos))
    {
        put_local(out, pos)?;
        out.put(&id.0.to_le_bytes())?;
    }
    let mut changed = BTreeSet::new();
    for change in &delta.be_changes {
        let pos = local(change.x, change.y, change.z)?;
        if !record.block_entities.contains_key(&pos) || !changed.insert(pos) {
            return Err(invalid("tag12 BE not in input or duplicate"));
        }
    }
    out.count(record.block_entities.len() - changed.len())?;
    for (&pos, post) in record
        .block_entities
        .iter()
        .filter(|(pos, _)| !changed.contains(*pos))
    {
        put_local(out, pos)?;
        match post {
            None => out.put(&[0])?,
            Some(be) => {
                out.put(&[1])?;
                out.put(&PAYLOAD_VERSION.to_le_bytes())?;
                out.blob(&be.encode_payload()?)?;
            }
        }
    }
    Ok(())
}

pub(super) fn encode_arw_entry(
    entry: &JournalEntry,
    out: &mut BoundedPayload,
) -> Result<(), PersistError> {
    let CoupledSaveOp::ArwChunk { world, record } = &entry.op else {
        return Err(invalid("expected typed coupled chunk entry"));
    };
    let intent = entry
        .wal
        .ok_or(invalid("missing typed chunk WAL identity"))?;
    let delta = entry
        .delta
        .as_ref()
        .ok_or(invalid("missing tag12 payload"))?;
    out.put(ARW_ENTRY_MAGIC)?;
    out.blob(world.as_str().as_bytes())?;
    out.put(&record.schema_version.to_le_bytes())?;
    out.put(&intent.schema.data_version.to_le_bytes())?;
    out.put(&intent.schema.palette_hash)?;
    out.put(&intent.generation.to_le_bytes())?;
    out.put(&intent.seq.to_le_bytes())?;
    out.blob(&encode_commit_chunk_delta_payload(&delta.op())?)?;
    encode_input_witness(out, record, delta)
}

struct InputReader<'a>(&'a [u8]);
impl<'a> InputReader<'a> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], PersistError> {
        take(&mut self.0).ok_or(invalid("truncated binary coupled input"))
    }
    fn u32(&mut self) -> Result<u32, PersistError> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> Result<u64, PersistError> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    fn blob(&mut self, max: usize) -> Result<&'a [u8], PersistError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(invalid("binary coupled input blob limit"));
        }
        let (bytes, rest) = self
            .0
            .split_at_checked(len)
            .ok_or(invalid("truncated binary coupled input blob"))?;
        self.0 = rest;
        Ok(bytes)
    }
    fn local(&mut self) -> Result<LocalPos, PersistError> {
        let [x] = self.fixed()?;
        let y = i16::from_le_bytes(self.fixed()?);
        let [z] = self.fixed()?;
        local(x, y, z)
    }
    fn count(&mut self, already: usize) -> Result<usize, PersistError> {
        let n = self.u32()? as usize;
        if n > MAX_INPUT_CELLS.saturating_sub(already) {
            return Err(invalid("binary coupled input cell count"));
        }
        Ok(n)
    }
}

fn decode_tag12_input(
    reader: &mut InputReader<'_>,
    store: &ArwV2RegionStore,
    record: &mut ArwChunkDeltaRecord,
    delta: &ExactDeltaIntent,
) -> Result<(), PersistError> {
    let mut ids = Vec::with_capacity(delta.block_palette.len());
    for name in &delta.block_palette {
        let id = reader.u32()?;
        if store.state_name(id)? != *name {
            return Err(invalid("binary coupled input palette identity"));
        }
        ids.push(BlockStateId(id));
    }
    for edit in &delta.block_edits {
        let pos = local(edit.x, edit.y, edit.z)?;
        if record
            .blocks
            .insert(pos, ids[edit.palette_index as usize])
            .is_some()
        {
            return Err(invalid("duplicate tag12 block"));
        }
    }
    for change in &delta.be_changes {
        let pos = local(change.x, change.y, change.z)?;
        let post = change
            .postimage
            .as_ref()
            .map(|post| {
                let be = PersistedBlockEntity::decode_payload(
                    post.payload_version,
                    &post.payload_bytes,
                )?;
                if be.kind != post.kind || be.generation.0 != post.generation {
                    return Err(invalid("binary coupled BE identity mismatch"));
                }
                Ok(be)
            })
            .transpose()?;
        if record.block_entities.insert(pos, post).is_some() {
            return Err(invalid("duplicate tag12 BE"));
        }
    }
    Ok(())
}

fn decode_input_witness(
    reader: &mut InputReader<'_>,
    record: &mut ArwChunkDeltaRecord,
) -> Result<(), PersistError> {
    for _ in 0..reader.count(record.blocks.len())? {
        let pos = reader.local()?;
        let id = BlockStateId(reader.u32()?);
        if record.blocks.insert(pos, id).is_some() {
            return Err(invalid("duplicate original-only block"));
        }
    }
    for _ in 0..reader.count(record.block_entities.len())? {
        let pos = reader.local()?;
        let post = match reader.fixed::<1>()? {
            [0] => None,
            [1] => {
                let version = u16::from_le_bytes(reader.fixed()?);
                Some(PersistedBlockEntity::decode_payload(
                    version,
                    reader.blob(MAX_ENTRY_BYTES)?,
                )?)
            }
            _ => return Err(invalid("binary coupled input BE option")),
        };
        if record.block_entities.insert(pos, post).is_some() {
            return Err(invalid("duplicate original-only BE"));
        }
    }
    Ok(())
}

pub(super) fn decode_arw_entry(
    payload: &[u8],
    store: &ArwV2RegionStore,
) -> Result<JournalEntry, PersistError> {
    let mut reader = InputReader(
        payload
            .strip_prefix(ARW_ENTRY_MAGIC)
            .ok_or(invalid("binary coupled entry version"))?,
    );
    let world = WorldStorageKey::new(
        std::str::from_utf8(reader.blob(100)?)
            .map_err(|_| invalid("binary coupled world UTF-8"))?,
    )?;
    let schema_version = reader.u32()?;
    let schema = WalSchemaBinding {
        data_version: reader.u32()?,
        palette_hash: reader.fixed()?,
    };
    let wal = WalIntent {
        schema,
        generation: reader.u64()?,
        seq: reader.u64()?,
    };
    if schema != store.schema_binding() || wal.seq == 0 {
        return Err(invalid("binary coupled WAL identity"));
    }
    let delta = ExactDeltaIntent::from_op(decode_commit_chunk_delta_payload(
        reader.blob(MAX_ENTRY_BYTES)?,
    )?)?;
    let mut record = ArwChunkDeltaRecord {
        schema_version,
        chunk: ChunkPos::new(delta.cx, delta.cz),
        save_gen: SaveGen(delta.save_gen),
        blocks: BTreeMap::new(),
        block_entities: BTreeMap::new(),
    };
    decode_tag12_input(&mut reader, store, &mut record, &delta)?;
    decode_input_witness(&mut reader, &mut record)?;
    if !reader.0.is_empty() || record.content_hash()? != delta.content_hash {
        return Err(invalid("binary coupled input hash or trailing bytes"));
    }
    Ok(JournalEntry {
        op: CoupledSaveOp::ArwChunk { world, record },
        wal: Some(wal),
        delta: Some(delta),
    })
}

fn exact_record(writer: &RegionWalWriter, seq: u64, op: &WalOp) -> bool {
    let overlay = writer.overlay();
    let index = seq
        .checked_sub(overlay.compacted_through_seq)
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| usize::try_from(n).ok());
    index
        .and_then(|i| overlay.ordered_records.get(i))
        .is_some_and(|r| r.seq == seq && r.op == *op)
}
impl WalJournal {
    fn durable_region(
        &self,
        world: &WorldStorageKey,
        coord: RegionCoord,
    ) -> Result<&JournalRegion, PersistError> {
        if !self.arw_only() {
            return Err(invalid_format("typed ARW chunk requires ARW-only mode"));
        }
        self.regions
            .get(&(world.clone(), coord))
            .ok_or(invalid_format("untracked durable region"))
    }
    fn durable_region_mut(
        &mut self,
        world: &WorldStorageKey,
        coord: RegionCoord,
    ) -> Result<&mut JournalRegion, PersistError> {
        if !self.arw_only() {
            return Err(invalid_format("typed ARW chunk requires ARW-only mode"));
        }
        self.regions
            .get_mut(&(world.clone(), coord))
            .ok_or(invalid_format("untracked durable region"))
    }
    pub(super) fn plan_arw(
        &self,
        world: &WorldStorageKey,
        record: &ArwChunkDeltaRecord,
        sequences: &mut BTreeMap<RegionKey, RegionBudget>,
    ) -> Result<Option<(WalIntent, ExactDeltaIntent)>, PersistError> {
        let hash = record.content_hash()?;
        let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
        let region = self.durable_region(world, coord)?;
        let writer = &region.writer;
        let validator = region
            .durable
            .as_ref()
            .ok_or(invalid("missing durable region validator"))?;
        let schema = writer
            .schema_binding()
            .ok_or(invalid("durable WAL missing schema"))?;
        let Some(op) = validator.plan_delta(writer, record, hash)? else {
            return Ok(None);
        };
        let budget = sequences
            .entry((world.clone(), coord))
            .or_insert_with(|| RegionBudget::from_writer(writer));
        let seq = budget.reserve(coord, &op)?;
        Ok(Some((
            WalIntent {
                schema,
                generation: writer.generation(),
                seq,
            },
            ExactDeltaIntent::from_op(op)?,
        )))
    }
    pub(super) fn preflight_arw(
        &self,
        entry: &JournalEntry,
        world: &WorldStorageKey,
        record: &ArwChunkDeltaRecord,
        sequences: &mut BTreeMap<RegionKey, RegionBudget>,
    ) -> Result<bool, PersistError> {
        let hash = record.content_hash()?;
        let intent = entry
            .wal
            .ok_or(invalid("durable chunk missing WAL receipt identity"))?;
        let delta = entry
            .delta
            .as_ref()
            .ok_or(invalid("durable chunk missing exact tag12 intent"))?;
        if (delta.cx, delta.cz) != (record.chunk.x, record.chunk.z)
            || delta.save_gen != record.save_gen.0
            || delta.content_hash != hash
        {
            return Err(invalid("durable chunk intent input mismatch"));
        }
        let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
        let region = self.durable_region(world, coord)?;
        let writer = &region.writer;
        if writer.schema_binding() != Some(intent.schema)
            || writer.generation() != intent.generation
        {
            return Err(invalid("durable chunk intent generation/schema mismatch"));
        }
        let validator = region
            .durable
            .as_ref()
            .ok_or(invalid("missing durable region validator"))?;
        let meta = validator.chunk_meta(writer, record.chunk)?;
        let op = delta.op();
        op.validate(coord)?;
        if meta.save_gen > record.save_gen.0 {
            return Err(invalid("stale committed durable chunk generation"));
        }
        if meta.save_gen == record.save_gen.0 {
            if meta.last_input_sha256 != hash || !exact_record(writer, intent.seq, &op) {
                return Err(invalid("durable chunk committed receipt/input mismatch"));
            }
            // Already committed. No reconstruction and no reapplication.
            return Ok(true);
        }
        validator.verify_pending_delta(writer, record, hash, &op)?;
        let budget = sequences
            .entry((world.clone(), coord))
            .or_insert_with(|| RegionBudget::from_writer(writer));
        if budget.reserve(coord, &op)? != intent.seq {
            return Err(invalid("durable chunk committed sequence mismatch"));
        }
        Ok(false)
    }
    pub(super) fn append_arw(
        &mut self,
        entry: &JournalEntry,
        world: &WorldStorageKey,
        record: &ArwChunkDeltaRecord,
    ) -> Result<(), PersistError> {
        let intent = entry
            .wal
            .ok_or(invalid("durable chunk missing WAL intent"))?;
        let op = entry
            .delta
            .as_ref()
            .ok_or(invalid("durable chunk missing exact delta"))?
            .op();
        let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
        let writer = &mut self.durable_region_mut(world, coord)?.writer;
        if writer.schema_binding() != Some(intent.schema)
            || writer.generation() != intent.generation
        {
            return Err(invalid("durable append generation/schema mismatch"));
        }
        if writer.last_seq().checked_add(1) == Some(intent.seq) {
            if writer.append(op)? != intent.seq {
                return Err(invalid("unexpected durable append receipt"));
            }
        } else if !exact_record(writer, intent.seq, &op) {
            return Err(invalid("durable chunk replay sequence/op mismatch"));
        }
        writer.flush()?;
        Ok(())
    }
    pub(super) fn sync_arw_target(
        &mut self,
        world: &WorldStorageKey,
        record: &ArwChunkDeltaRecord,
    ) -> Result<(), PersistError> {
        let coord = RegionCoord::from_chunk(record.chunk.x, record.chunk.z);
        let writer = &mut self.durable_region_mut(world, coord)?.writer;
        writer.flush()?;
        Ok(())
    }
}
