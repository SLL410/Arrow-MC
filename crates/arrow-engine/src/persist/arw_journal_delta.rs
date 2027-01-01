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
use crate::persist::ArwChunkDeltaRecord;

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
