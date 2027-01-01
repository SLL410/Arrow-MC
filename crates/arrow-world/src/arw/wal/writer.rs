use super::*;

/// Directory durability is NOT established by sync_all on files alone.
pub trait DirectorySync: Send + Sync {
    fn sync_dir(&self, dir: &Path) -> WalResult<()>;
}
pub struct StdDirectorySync;
impl DirectorySync for StdDirectorySync {
    fn sync_dir(&self, dir: &Path) -> WalResult<()> {
        #[cfg(unix)]
        {
            File::open(dir)?.sync_all()?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            // Verify the target before reporting the missing platform
            // durability provider; no directory mutation has occurred.
            if !fs::symlink_metadata(dir)?.is_dir() {
                return Err(WalError::Invalid("WAL barrier target is not a directory"));
            }
            Err(WalError::DurabilityUnavailable(
                "native durable directory provider required",
            ))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub(super) magic: String,
    pub(super) version: u16,
    pub(super) coord: RegionCoord,
    pub(super) generation: u64,
    pub(super) attempt: u64,
    pub(super) through: u64,
    published_seq: u64,
    pub(super) base_len: u64,
    pub(super) base_sha: Hash,
    pub(super) wal_seed_len: u64,
    pub(super) wal_seed_sha: Hash,
    pub(super) ack_seed_len: u64,
    pub(super) ack_seed_sha: Hash,
    pub(super) parent_sha: Hash,
    // Omitted for legacy manifests so their exact checksum serialization
    // and parent hashes remain valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) schema: Option<WalSchemaBinding>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    pub(super) manifest: Manifest,
    pub(super) checksum: Hash,
}
#[derive(Clone)]
pub(super) struct Paths {
    pub(super) base: PathBuf,
    pub(super) wal: PathBuf,
    pub(super) ack: PathBuf,
}
pub(super) fn generation_paths(dir: &Path, c: RegionCoord, g: u64, a: u64) -> Paths {
    let base = if g == 0 {
        region_arw_path(dir, c)
    } else {
        dir.join(format!("{}.g{g:020}.{a:016x}.arw", stem(c)))
    };
    let wal = if g == 0 {
        region_wal_path(dir, c)
    } else {
        base.with_extension("arw.wal")
    };
    let ack = wal.with_extension("wal.ack");
    Paths { base, wal, ack }
}
pub(super) fn manifest_path(dir: &Path, c: RegionCoord, g: u64) -> PathBuf {
    dir.join(format!("{}.arw.g{g:020}.manifest", stem(c)))
}
pub(super) fn regular(p: &Path) -> Result<u64> {
    let m = fs::symlink_metadata(p)?;
    if !m.file_type().is_file() {
        return corrupt("not a regular region file");
    }
    Ok(m.len())
}
pub(super) fn existing(p: &Path) -> Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn manifest_bytes(m: &Manifest) -> Result<Vec<u8>> {
    let data = serde_json::to_vec(m).map_err(|_| WalError::Corrupt("manifest serialize"))?;
    let b = serde_json::to_vec(&Envelope {
        manifest: m.clone(),
        checksum: sha(&data),
    })
    .map_err(|_| WalError::Corrupt("manifest envelope"))?;
    limit(b.len(), MAX_MANIFEST_BYTES as usize, "manifest")?;
    Ok(b)
}
pub(super) fn read_manifest(p: &Path) -> Result<(Manifest, Hash)> {
    let n = regular(p)?;
    if n > MAX_MANIFEST_BYTES {
        return corrupt("manifest size");
    }
    let mut f = File::open(p)?;
    let b = read_exact_at(&mut f, 0, n as usize)?;
    let e: Envelope =
        serde_json::from_slice(&b).map_err(|_| WalError::Corrupt("manifest decode"))?;
    let data = serde_json::to_vec(&e.manifest)
        .map_err(|_| WalError::Corrupt("manifest checksum encode"))?;
    if e.checksum != sha(&data) {
        return corrupt("manifest checksum");
    }
    Ok((e.manifest, sha(&b)))
}
pub(super) fn latest(dir: &Path, c: RegionCoord) -> Result<Option<(Manifest, Hash)>> {
    let prefix = format!("{}.arw.g", stem(c));
    let mut gs = BTreeSet::new();
    for (idx, entry) in fs::read_dir(dir)?.enumerate() {
        if idx >= MAX_DIRECTORY_ENTRIES {
            return Err(WalError::Limit("region directory entries"));
        }
        let e = entry?;
        let name = e.file_name();
        if let Some(n) = name.to_str()
            && let Some(g) = n
                .strip_prefix(&prefix)
                .and_then(|v| v.strip_suffix(".manifest"))
        {
            if g.len() != 20 || !g.bytes().all(|b| b.is_ascii_digit()) {
                return corrupt("manifest name");
            }
            let g = g
                .parse::<u64>()
                .map_err(|_| WalError::Corrupt("manifest generation"))?;
            if g >= MAX_GENERATIONS {
                return Err(WalError::Limit("generation count"));
            }
            gs.insert(g);
        }
    }
    let mut prev: Option<(Manifest, Hash)> = None;
    for (i, g) in gs.into_iter().enumerate() {
        if g != i as u64 {
            return corrupt("manifest lineage gap");
        }
        let (m, h) = read_manifest(&manifest_path(dir, c, g))?;
        if m.magic != "ARWGEN01"
            || m.version != 1
            || m.coord != c
            || m.generation != g
            || m.published_seq < m.through
            || m.base_len == 0
            || m.base_len > MAX_BASE_BYTES
            || m.wal_seed_len < wal_header_len(m.schema) as u64
            || m.wal_seed_len > MAX_WAL_BYTES
            || m.ack_seed_len < ACK_HEADER as u64
            || m.ack_seed_len > ACK_HEADER as u64 + MAX_RECORDS as u64 * ACK_LEN as u64
            || !(m.ack_seed_len - ACK_HEADER as u64).is_multiple_of(ACK_LEN as u64)
        {
            return corrupt("manifest shape");
        }
        match &prev {
            None if m.through != 0
                || m.published_seq != 0
                || m.attempt != 0
                || m.parent_sha != [0; 32]
                || m.wal_seed_len != wal_header_len(m.schema) as u64
                || m.ack_seed_len != ACK_HEADER as u64 =>
            {
                return corrupt("invalid bootstrap");
            }
            Some((_, ph)) if m.parent_sha != *ph => return corrupt("manifest lineage"),
            Some((p, _)) if m.schema != p.schema => {
                // A schema-only generation is legal only at the identical
                // fully compacted logical cut, with no carried live records.
                let checkpoint = usize::from(m.through > 0);
                if m.schema.is_none()
                    || m.through != p.through
                    || m.published_seq != m.through
                    || p.published_seq != p.through
                    || m.wal_seed_len
                        != (wal_header_len(m.schema) + checkpoint * (REC_OVERHEAD + 8)) as u64
                    || m.ack_seed_len != (ACK_HEADER + checkpoint * ACK_LEN) as u64
                    || m.base_len != p.base_len
                    || m.base_sha != p.base_sha
                {
                    return corrupt("schema upgrade lineage");
                }
            }
            Some((p, _)) if m.through <= p.through || m.through < p.published_seq => {
                return corrupt("manifest lineage");
            }
            _ => {}
        }
        prev = Some((m, h));
    }
    Ok(prev)
}
pub(super) fn hash_prefix(p: &Path, n: u64) -> Result<Hash> {
    if regular(p)? < n {
        return corrupt("file shorter than manifest prefix");
    }
    let mut f = File::open(p)?;
    let mut left = n;
    let mut h = Sha256::new();
    let mut b = [0; 65536];
    while left > 0 {
        let n = left.min(b.len() as u64) as usize;
        f.read_exact(&mut b[..n])?;
        h.update(&b[..n]);
        left -= n as u64;
    }
    Ok(h.finalize().into())
}
pub(super) fn verify_base(p: &Path, m: &Manifest) -> Result<()> {
    if regular(p)? != m.base_len || hash_prefix(p, m.base_len)? != m.base_sha {
        return corrupt("base digest/length");
    }
    Ok(())
}
pub(super) fn write_new(p: &Path, b: &[u8]) -> Result<File> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(p)?;
    f.write_all(b)?;
    f.sync_all()?;
    Ok(f)
}
pub(super) struct GenerationIdentity {
    pub(super) coord: RegionCoord,
    pub(super) generation: u64,
    pub(super) attempt: u64,
}
pub(super) fn make_manifest(
    dir: &Path,
    p: &Paths,
    identity: GenerationIdentity,
    through: u64,
    last: u64,
    parent: Hash,
    schema: Option<WalSchemaBinding>,
) -> Result<Manifest> {
    let GenerationIdentity {
        coord: c,
        generation: g,
        attempt: a,
    } = identity;
    let base_len = regular(&p.base)?;
    let wal_seed_len = regular(&p.wal)?;
    let ack_seed_len = regular(&p.ack)?;
    let expected = generation_paths(dir, c, g, a);
    if p.base != expected.base || p.wal != expected.wal || p.ack != expected.ack {
        return Err(WalError::Conflict(
            "generation artifacts outside exact region namespace",
        ));
    }
    if through > last {
        return Err(WalError::Conflict(
            "published sequence before compacted cut",
        ));
    }
    if base_len == 0
        || base_len > MAX_BASE_BYTES
        || wal_seed_len < wal_header_len(schema) as u64
        || wal_seed_len > MAX_WAL_BYTES
        || ack_seed_len < ACK_HEADER as u64
        || ack_seed_len > ACK_HEADER as u64 + MAX_RECORDS as u64 * ACK_LEN as u64
        || !(ack_seed_len - ACK_HEADER as u64).is_multiple_of(ACK_LEN as u64)
    {
        return Err(WalError::Limit(
            "generation bytes or incomplete acknowledgement frame",
        ));
    }
    Ok(Manifest {
        magic: "ARWGEN01".into(),
        version: 1,
        coord: c,
        generation: g,
        attempt: a,
        through,
        published_seq: last,
        base_len,
        base_sha: hash_prefix(&p.base, base_len)?,
        wal_seed_len,
        wal_seed_sha: hash_prefix(&p.wal, wal_seed_len)?,
        ack_seed_len,
        ack_seed_sha: hash_prefix(&p.ack, ack_seed_len)?,
        parent_sha: parent,
        schema,
    })
}
pub(super) fn publish(dir: &Path, m: &Manifest, d: &dyn DirectorySync) -> Result<Hash> {
    let final_path = manifest_path(dir, m.coord, m.generation);
    let temp = dir.join(format!(
        "{}.arw.g{:020}.{:016x}.manifest.tmp",
        stem(m.coord),
        m.generation,
        m.attempt
    ));
    if existing(&final_path)? {
        return Err(WalError::Conflict("manifest generation already exists"));
    }
    let b = manifest_bytes(m)?;
    drop(write_new(&temp, &b)?);
    d.sync_dir(dir)?; // persist all immutable generation files+temp
    // Destination is NEW and owner lease is held; no Windows replace-existing
    // assumption, no remove-first. Atomic same-directory rename required.
    fs::rename(&temp, &final_path).map_err(|e| WalError::Uncertain(e.to_string()))?;
    d.sync_dir(dir)
        .map_err(|e| WalError::Uncertain(e.to_string()))?;
    Ok(sha(&b))
}
pub(super) fn lock_region(dir: &Path, c: RegionCoord, d: &dyn DirectorySync) -> Result<File> {
    d.sync_dir(dir)?; // unsupported durability fails BEFORE creating/modifying files
    let p = dir.join(format!("{}.arw.lock", stem(c)));
    if existing(&p)? {
        regular(&p)?;
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(p)?;
    f.try_lock()
        .map_err(|e| WalError::Lease(format!("{e:?}")))?;
    d.sync_dir(dir)?;
    Ok(f)
}
pub(super) fn choose_attempt(dir: &Path, c: RegionCoord, g: u64) -> Result<u64> {
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| WalError::Conflict("system clock"))?
        .as_nanos() as u64;
    for j in 0..1024u64 {
        let a = seed.wrapping_add(j);
        let p = generation_paths(dir, c, g, a);
        if !existing(&p.base)? && !existing(&p.wal)? && !existing(&p.ack)? {
            return Ok(a);
        }
    }
    Err(WalError::Conflict("orphan generation path capacity"))
}
pub(super) fn validate_transition(
    v: &dyn WalValidation,
    c: RegionCoord,
    base: &Path,
    o: &RegionWalOverlay,
    op: &WalOp,
) -> Result<()> {
    op.validate(c)?;
    o.precheck(op)?;
    match op {
        WalOp::SetBlockId { state_id, .. } => v.validate_block_state_id(
            o.schema.ok_or(WalError::Invalid(
                "integer WAL operation requires schema binding",
            ))?,
            *state_id,
        )?,
        WalOp::SetBlockIdBatch { palette, .. } => {
            let schema = o.schema.ok_or(WalError::Invalid(
                "integer WAL operation requires schema binding",
            ))?;
            for &id in palette {
                v.validate_block_state_id(schema, id)?;
            }
        }
        _ => {}
    }
    v.validate_op(c, base, o, op)
}
pub(super) fn read_receipt(b: &[u8]) -> Result<(u64, u64, Hash)> {
    if b.len() != ACK_LEN {
        return corrupt("receipt size");
    }
    let mut r = Reader { left: b };
    let s = r.u64()?;
    let end = r.u64()?;
    let hash = r.fixed()?;
    let crc = r.u32()?;
    if crc32(&b[..ACK_LEN - 4]) != crc {
        return corrupt("receipt CRC");
    }
    Ok((s, end, hash))
}
// Read at most the already-validated physical WAL extent, with bounded
// scratch space. A zero header alone is not proof that the suffix is torn.
fn all_zero_suffix(f: &mut File, start: u64, mut len: u64) -> Result<bool> {
    f.seek(SeekFrom::Start(start))?;
    let mut buffer = [0; 65_536];
    while len > 0 {
        let n = len.min(buffer.len() as u64) as usize;
        f.read_exact(&mut buffer[..n])?;
        if buffer[..n].iter().any(|&byte| byte != 0) {
            return Ok(false);
        }
        len -= n as u64;
    }
    Ok(true)
}

/// Validates a suffix that is provably NOT acknowledged. The single writer
/// stops at first IO error, so any additional record bytes are corruption.
pub(super) fn uncommitted_tail(
    f: &mut File,
    c: RegionCoord,
    start: u64,
    len: u64,
    next: u64,
    schema: Option<WalSchemaBinding>,
) -> Result<bool> {
    if len == 0 {
        return Ok(false);
    }
    if len < REC_HEAD as u64 {
        return Ok(true);
    }
    let h = read_exact_at(f, start, REC_HEAD)?;
    if h.iter().all(|&byte| byte == 0) && all_zero_suffix(f, start, len)? {
        // Beyond the last valid receipt, a wholly zero physical suffix
        // cannot contain a record identity. It is safe to discard.
        return Ok(true);
    }
    if len > MAX_PAYLOAD as u64 + REC_OVERHEAD as u64 {
        return corrupt("multiple/unbounded uncommitted records");
    }
    let mut r = Reader { left: &h };
    let seq = r.u64()?;
    let tag = r.u8()?;
    let n = r.count(MAX_PAYLOAD)?;
    if seq != next || !((1..=8).contains(&tag) || schema.is_some() && matches!(tag, 10..=12)) {
        return corrupt("uncommitted record identity");
    }
    let total = (REC_OVERHEAD + n) as u64;
    if len > total {
        return corrupt("corruption before physical end");
    }
    if len < total {
        return Ok(true);
    }
    let b = read_exact_at(f, start, total as usize)?;
    let expected = u32::from_le_bytes(
        b[b.len() - 4..]
            .try_into()
            .map_err(|_| WalError::Corrupt("tail CRC bytes"))?,
    );
    if crc32(&b[..b.len() - 4]) != expected {
        return Ok(true);
    }
    decode_record(c, &b)?;
    Ok(false)
}
// A CRC-valid receipt is binding evidence: a digest or bounds mismatch
// is not repairable. Only a CRC-invalid final receipt may be rebuilt from
// the exact single complete next record consuming the remaining WAL.
fn read_recovery_record(
    c: RegionCoord,
    wal: &mut File,
    off: u64,
    seq: u64,
    wal_len: u64,
    a: &[u8],
    allow_repair: bool,
) -> Result<(WalRecord, u64, Option<Vec<u8>>)> {
    let (s, end, hash) = match read_receipt(a) {
        Ok((s, end, hash)) => (s, end, Some(hash)),
        Err(WalError::Corrupt("receipt CRC")) if allow_repair => (seq, wal_len, None),
        Err(error) => return Err(error),
    };
    let n = end
        .checked_sub(off)
        .ok_or(WalError::Corrupt("receipt offset"))?;
    if s != seq
        || end > wal_len
        || n < REC_OVERHEAD as u64
        || n > MAX_PAYLOAD as u64 + REC_OVERHEAD as u64
    {
        return corrupt("acknowledged record bounds/sequence");
    }
    let b = read_exact_at(wal, off, n as usize)?;
    if hash.is_some_and(|hash| sha(&b) != hash) {
        return corrupt("acknowledged record digest");
    }
    let rec = decode_record(c, &b).map_err(|_| WalError::Corrupt("invalid acknowledged record"))?;
    if rec.seq != s {
        return corrupt("receipt sequence mismatch");
    }
    // The ordinary transition validator still checks the recovered op
    // before the caller may write these canonical receipt bytes.
    let repair = hash.is_none().then(|| receipt(s, end, &b));
    Ok((rec, end, repair))
}

pub(super) fn recover(
    c: RegionCoord,
    m: &Manifest,
    p: &Paths,
    v: &dyn WalValidation,
    requested_schema: Option<WalSchemaBinding>,
) -> Result<(File, File, RegionWalOverlay, WalReplayReport, u64, u64)> {
    let mismatch = m.schema != requested_schema;
    if mismatch && requested_schema.is_none() {
        return invalid("WAL v2 requires explicit schema binding");
    }
    verify_base(&p.base, m)?;
    if !mismatch {
        v.validate_base_file(c, &p.base)?;
    }
    let wal_len = regular(&p.wal)?;
    let ack_len = regular(&p.ack)?;
    if wal_len > MAX_WAL_BYTES || ack_len > ACK_HEADER as u64 + MAX_RECORDS as u64 * ACK_LEN as u64
    {
        return Err(WalError::Limit("WAL/receipt size"));
    }
    if hash_prefix(&p.wal, m.wal_seed_len)? != m.wal_seed_sha
        || hash_prefix(&p.ack, m.ack_seed_len)? != m.ack_seed_sha
    {
        return corrupt("generation seed digest");
    }
    let mut wal = OpenOptions::new().read(true).write(true).open(&p.wal)?;
    let mut ack = OpenOptions::new().read(true).write(true).open(&p.ack)?;
    if read_wal_schema(&mut wal, c)? != m.schema
        || read_exact_at(&mut ack, 0, ACK_HEADER)? != ack_header(c, m.generation)
    {
        return corrupt("header magic/version/region/generation/schema");
    }
    let count = ((ack_len - ACK_HEADER as u64) / ACK_LEN as u64) as usize;
    let ack_end = ACK_HEADER as u64 + count as u64 * ACK_LEN as u64;
    let mut off = wal_header_len(m.schema) as u64;
    let mut o = RegionWalOverlay::at(m.through, m.schema);
    let mut seq = if m.through == 0 { 1 } else { m.through };
    let mut last = m.through;
    if m.through != 0 && count == 0 {
        return corrupt("missing checkpoint receipt");
    }
    let mut repaired_receipt = None;
    for idx in 0..count {
        let receipt_offset = ACK_HEADER as u64 + idx as u64 * ACK_LEN as u64;
        let a = read_exact_at(&mut ack, receipt_offset, ACK_LEN)?;
        let allow_repair = !mismatch
            && idx + 1 == count
            && ack_end == ack_len
            && receipt_offset >= m.ack_seed_len
            && off >= m.wal_seed_len
            && last >= m.published_seq;
        let (rec, end, repair) =
            read_recovery_record(c, &mut wal, off, seq, wal_len, &a, allow_repair)?;
        if rec.op.requires_schema() && m.schema.is_none() {
            return corrupt("integer WAL operation without schema binding");
        }
        if idx == 0 && m.through > 0 {
            if rec.op
                != (WalOp::Checkpoint {
                    compacted_through_seq: m.through,
                })
            {
                return corrupt("checkpoint/base mismatch");
            }
        } else {
            if mismatch && matches!(&rec.op, WalOp::Checkpoint { .. }) {
                return corrupt("unexpected checkpoint");
            }
            last = rec.seq;
            // On a schema mismatch inspect the actual committed framing
            // only. Never interpret old IDs through a new validator.
            if !mismatch {
                validate_transition(v, c, &p.base, &o, &rec.op)?;
                o.apply(rec);
            }
        }
        if let Some(bytes) = repair {
            repaired_receipt = Some((receipt_offset, bytes));
        }
        off = end;
        if idx + 1 < count {
            seq = seq
                .checked_add(1)
                .ok_or(WalError::Corrupt("sequence overflow"))?;
        }
    }
    if last < m.published_seq || off < m.wal_seed_len || ack_end < m.ack_seed_len {
        return corrupt("missing published prefix");
    }
    if mismatch && last != m.through {
        return Err(WalError::SchemaUpgradeRequiresCompaction);
    }
    if mismatch {
        v.validate_base_file(c, &p.base)?;
    }
    let tail = wal_len - off;
    let ack_tail = ack_len - ack_end;
    if ack_tail > 0 && tail == 0 {
        return corrupt("receipt suffix without WAL record");
    }
    let torn = if tail > 0 {
        let next = last
            .checked_add(1)
            .ok_or(WalError::Corrupt("sequence overflow"))?;
        uncommitted_tail(&mut wal, c, off, tail, next, m.schema)?
    } else {
        false
    };
    // Empty schema upgrades preserve the old generation byte-for-byte,
    // including any provably uncommitted tail. Same-schema recovery retains
    // the original truncation protocol.
    if !mismatch {
        if let Some((offset, bytes)) = &repaired_receipt {
            // Preserve every WAL byte; publish a repaired receipt only
            // after the record and all preceding evidence were validated.
            // Preserve the existing WAL-before-receipt durability order.
            wal.sync_all()?;
            ack.seek(SeekFrom::Start(*offset))?;
            ack.write_all(bytes)?;
            ack.sync_all()?;
        }
        if ack_tail > 0 {
            ack.set_len(ack_end)?;
            ack.sync_all()?;
        }
        if tail > 0 {
            wal.set_len(off)?;
            wal.sync_all()?;
        }
    }
    let report = WalReplayReport {
        valid_records: count,
        last_seq: last,
        compacted_through_seq: m.through,
        truncated_tail_bytes: if mismatch { 0 } else { tail as usize },
        corrupt_tail_detected: torn || ack_tail > 0 || repaired_receipt.is_some(),
    };
    Ok((wal, ack, o, report, off, ack_end))
}

/// Exact flushed physical cut, minted only while RegionWalWriter owns the
/// process-exclusive region lease and its active WAL/ACK handles. SHA-256
/// commits to the versioned stream documented in flush_verified_digest.
#[derive(Debug)]
pub struct FlushedRegionCut {
    pub(super) region: RegionCoord,
    pub(super) generation: u64,
    pub(super) durable_seq: u64,
    pub(super) wal_bytes: u64,
    pub(super) ack_bytes: u64,
    pub(super) manifest_sha256: Hash,
    pub(super) base_sha256: Hash,
    pub(super) sha256: Hash,
}
impl FlushedRegionCut {
    pub fn region(&self) -> RegionCoord {
        self.region
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn durable_seq(&self) -> u64 {
        self.durable_seq
    }
    pub fn wal_bytes(&self) -> u64 {
        self.wal_bytes
    }
    pub fn ack_bytes(&self) -> u64 {
        self.ack_bytes
    }
    pub fn manifest_sha256(&self) -> Hash {
        self.manifest_sha256
    }
    pub fn base_sha256(&self) -> Hash {
        self.base_sha256
    }
    pub fn sha256(&self) -> Hash {
        self.sha256
    }
}
pub(super) fn hash_owned_prefix(file: &mut File, n: u64) -> Result<Hash> {
    if file.metadata()?.len() < n {
        return corrupt("owned file shorter than digest prefix");
    }
    file.seek(SeekFrom::Start(0))?;
    let mut left = n;
    let mut h = Sha256::new();
    let mut buf = [0; 65536];
    while left > 0 {
        let k = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..k])?;
        h.update(&buf[..k]);
        left -= k as u64;
    }
    Ok(h.finalize().into())
}

pub struct RegionWalWriter {
    pub(super) dir: PathBuf,
    pub(super) coord: RegionCoord,
    pub(super) paths: Paths,
    pub(super) m: Manifest,
    pub(super) manifest_sha: Hash,
    pub(super) _lease: File,
    pub(super) wal: File,
    pub(super) ack: File,
    pub(super) wal_end: u64,
    pub(super) ack_end: u64,
    pub(super) overlay: RegionWalOverlay,
    pub(super) poisoned: bool,
    pub(super) validator: Arc<dyn WalValidation>,
    pub(super) durability: Arc<dyn DirectorySync>,
    pub(super) plan: Mutex<Option<CompactionPlan>>,
}
impl RegionWalWriter {
    /// Explicit fresh bootstrap only. Existing legacy ARW/WAL without manifest
    /// needs a separate validated offline import; never infer through_seq=0.
    pub fn create(
        dir: &Path,
        c: RegionCoord,
        base_bytes: &[u8],
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> Result<(Self, WalReplayReport)> {
        Self::create_bound(dir, c, base_bytes, None, validator, durability)
    }
    pub fn create_v2(
        dir: &Path,
        c: RegionCoord,
        base_bytes: &[u8],
        schema: WalSchemaBinding,
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> WalResult<(Self, WalReplayReport)> {
        Self::create_bound(dir, c, base_bytes, Some(schema), validator, durability)
    }
    pub(super) fn create_bound(
        dir: &Path,
        c: RegionCoord,
        base_bytes: &[u8],
        schema: Option<WalSchemaBinding>,
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> Result<(Self, WalReplayReport)> {
        let dir = dir.canonicalize()?;
        let lease = lock_region(&dir, c, durability.as_ref())?;
        if latest(&dir, c)?.is_some() {
            return Err(WalError::Conflict("region already initialized"));
        }
        if base_bytes.is_empty() || base_bytes.len() as u64 > MAX_BASE_BYTES {
            return Err(WalError::Limit("base bytes"));
        }
        validator.validate_base_bytes(c, base_bytes)?;
        let p = generation_paths(&dir, c, 0, 0);
        if existing(&p.base)? || existing(&p.wal)? || existing(&p.ack)? {
            return Err(WalError::MissingManifest);
        }
        drop(write_new(&p.base, base_bytes)?);
        let wal = write_new(&p.wal, &bound_header(c, schema))?;
        let ack = write_new(&p.ack, &ack_header(c, 0))?;
        validator.validate_base_file(c, &p.base)?;
        let m = make_manifest(
            &dir,
            &p,
            GenerationIdentity {
                coord: c,
                generation: 0,
                attempt: 0,
            },
            0,
            0,
            [0; 32],
            schema,
        )?;
        let manifest_sha = publish(&dir, &m, durability.as_ref())?;
        let report = WalReplayReport {
            valid_records: 0,
            last_seq: 0,
            compacted_through_seq: 0,
            truncated_tail_bytes: 0,
            corrupt_tail_detected: false,
        };
        Ok((
            Self {
                dir,
                coord: c,
                paths: p,
                m,
                manifest_sha,
                _lease: lease,
                wal,
                ack,
                wal_end: wal_header_len(schema) as u64,
                ack_end: ACK_HEADER as u64,
                overlay: RegionWalOverlay::at(0, schema),
                poisoned: false,
                validator,
                durability,
                plan: Mutex::new(None),
            },
            report,
        ))
    }
    pub fn open(
        dir: &Path,
        c: RegionCoord,
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> Result<(Self, WalReplayReport)> {
        Self::open_bound(dir, c, None, validator, durability)
    }
    pub fn open_v2(
        dir: &Path,
        c: RegionCoord,
        schema: WalSchemaBinding,
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> WalResult<(Self, WalReplayReport)> {
        Self::open_bound(dir, c, Some(schema), validator, durability)
    }
    pub(super) fn open_bound(
        dir: &Path,
        c: RegionCoord,
        schema: Option<WalSchemaBinding>,
        validator: Arc<dyn WalValidation>,
        durability: Arc<dyn DirectorySync>,
    ) -> Result<(Self, WalReplayReport)> {
        let dir = dir.canonicalize()?;
        let lease = lock_region(&dir, c, durability.as_ref())?;
        let (m, manifest_sha) = latest(&dir, c)?.ok_or(WalError::MissingManifest)?;
        let p = generation_paths(&dir, c, m.generation, m.attempt);
        let (wal, ack, overlay, mut report, wal_end, ack_end) =
            recover(c, &m, &p, validator.as_ref(), schema)?;
        let mut writer = Self {
            dir,
            coord: c,
            paths: p,
            m,
            manifest_sha,
            _lease: lease,
            wal,
            ack,
            wal_end,
            ack_end,
            overlay,
            poisoned: false,
            validator,
            durability,
            plan: Mutex::new(None),
        };
        if writer.m.schema != schema {
            let schema =
                schema.ok_or(WalError::Invalid("WAL v2 requires explicit schema binding"))?;
            writer.upgrade_empty(schema)?;
            report.valid_records = usize::from(writer.m.through > 0);
        }
        Ok((writer, report))
    }
    /// Recover proved that the durable prefix contains only the compacted
    /// cut, with no live edits. Publish a new immutable generation under
    /// the same process lease; the original base, WAL, and ACK stay intact.
    pub(super) fn upgrade_empty(&mut self, schema: WalSchemaBinding) -> Result<()> {
        let through = self.m.through;
        if self.last_seq() != through
            || self.overlay.pending_edit_count != 0
            || self.m.published_seq != through
        {
            return Err(WalError::SchemaUpgradeRequiresCompaction);
        }
        let g = self
            .generation()
            .checked_add(1)
            .ok_or(WalError::Limit("generation"))?;
        if g >= MAX_GENERATIONS {
            return Err(WalError::Limit("generation retention"));
        }
        let a = choose_attempt(&self.dir, self.coord, g)?;
        let p = generation_paths(&self.dir, self.coord, g, a);
        verify_base(&self.paths.base, &self.m)?;
        let mut base = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p.base)?;
        let mut old = File::open(&self.paths.base)?.take(self.m.base_len + 1);
        if io::copy(&mut old, &mut base)? != self.m.base_len {
            return corrupt("schema upgrade base length");
        }
        base.sync_all()?;
        drop(base);
        verify_base(&p.base, &self.m)?;
        self.validator.validate_base_file(self.coord, &p.base)?;
        let schema = Some(schema);
        let mut wal = write_new(&p.wal, &bound_header(self.coord, schema))?;
        let mut ack = write_new(&p.ack, &ack_header(self.coord, g))?;
        let mut off = wal_header_len(schema) as u64;
        let mut aoff = ACK_HEADER as u64;
        if through > 0 {
            let checkpoint = WalRecord {
                seq: through,
                op: WalOp::Checkpoint {
                    compacted_through_seq: through,
                },
            };
            let bytes = encode_record(self.coord, &checkpoint)?;
            off += bytes.len() as u64;
            aoff += ACK_LEN as u64;
            wal.write_all(&bytes)?;
            ack.write_all(&receipt(through, off, &bytes))?;
        }
        wal.sync_all()?;
        ack.sync_all()?;
        let m = make_manifest(
            &self.dir,
            &p,
            GenerationIdentity {
                coord: self.coord,
                generation: g,
                attempt: a,
            },
            through,
            through,
            self.manifest_sha,
            schema,
        )?;
        let manifest_sha = publish(&self.dir, &m, self.durability.as_ref())?;
        self.paths = p;
        self.m = m;
        self.manifest_sha = manifest_sha;
        self.wal = wal;
        self.ack = ack;
        self.wal_end = off;
        self.ack_end = aoff;
        self.overlay = RegionWalOverlay::at(through, schema);
        Ok(())
    }
    pub fn schema_binding(&self) -> Option<WalSchemaBinding> {
        self.m.schema
    }
    pub fn overlay(&self) -> &RegionWalOverlay {
        &self.overlay
    }
    pub fn active_base_path(&self) -> &Path {
        &self.paths.base
    }
    pub fn active_wal_path(&self) -> &Path {
        &self.paths.wal
    }
    pub fn last_seq(&self) -> u64 {
        self.overlay.last_seq
    }
    pub fn generation(&self) -> u64 {
        self.m.generation
    }
    pub fn wal_bytes(&self) -> u64 {
        self.wal_end
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    pub(super) fn healthy(&self) -> Result<()> {
        if self.poisoned {
            Err(WalError::Poisoned)
        } else {
            Ok(())
        }
    }
    pub(super) fn uncertain<T>(&mut self, e: io::Error) -> Result<T> {
        self.poisoned = true;
        Err(WalError::Uncertain(e.to_string()))
    }
    /// Caller publishes live state only after the durable receipt. Each op
    /// is atomic individually; multi-record game transactions need their
    /// own native transaction/intent contract, not implied by this API.
    pub fn append(&mut self, op: WalOp) -> Result<u64> {
        self.healthy()?;
        validate_transition(
            self.validator.as_ref(),
            self.coord,
            &self.paths.base,
            &self.overlay,
            &op,
        )?;
        let seq = self
            .last_seq()
            .checked_add(1)
            .ok_or(WalError::Limit("sequence"))?;
        let rec = WalRecord { seq, op };
        let b = encode_record(self.coord, &rec)?;
        let end = self
            .wal_end
            .checked_add(b.len() as u64)
            .ok_or(WalError::Limit("WAL offset"))?;
        let ack_end = self
            .ack_end
            .checked_add(ACK_LEN as u64)
            .ok_or(WalError::Limit("receipt offset"))?;
        if end > MAX_WAL_BYTES || ack_end > ACK_HEADER as u64 + MAX_RECORDS as u64 * ACK_LEN as u64
        {
            return Err(WalError::Limit("WAL full, compact"));
        }
        let a = receipt(seq, end, &b);
        let io_result = (|| -> io::Result<()> {
            if self.wal.metadata()?.len() != self.wal_end
                || self.ack.metadata()?.len() != self.ack_end
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected region file growth/shrink",
                ));
            }
            self.wal.seek(SeekFrom::Start(self.wal_end))?;
            self.wal.write_all(&b)?;
            self.wal.sync_all()?;
            self.ack.seek(SeekFrom::Start(self.ack_end))?;
            self.ack.write_all(&a)?;
            self.ack.sync_all()?;
            Ok(())
        })();
        if let Err(e) = io_result {
            return self.uncertain(e);
        }
        self.wal_end = end;
        self.ack_end = ack_end;
        self.overlay.apply(rec);
        Ok(seq)
    }
    pub fn flush(&mut self) -> Result<u64> {
        self.healthy()?;
        let result = (|| -> io::Result<()> {
            if self.wal.metadata()?.len() != self.wal_end
                || self.ack.metadata()?.len() != self.ack_end
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected region length",
                ));
            }
            self.wal.sync_all()?;
            self.ack.sync_all()
        })();
        if let Err(e) = result {
            return self.uncertain(e);
        }
        Ok(self.last_seq())
    }
    /// Sync active WAL AND ACK before constructing evidence. The immutable
    /// base and manifest were published with file+directory durability; read
    /// and check their exact identities now under the same region lease.
    ///
    /// SHA256 stream, version 1:
    /// domain, region i32 LE, generation/seq/base-through u64 LE, fixed
    /// manifest SHA256, base length u64 LE, exact base bytes, WAL/ACK
    /// lengths u64 LE, exact WAL+ACK headers, then for every acknowledged
    /// record its length u64 LE, raw WAL record and exact raw ACK frame.
    /// No filesystem timestamp, path string or synthetic record content is
    /// included. Every physical frame is checked against its durable ACK
    /// and the actual in-memory ordered journal before it contributes.
    pub fn flush_verified_digest(&mut self) -> Result<FlushedRegionCut> {
        let seq = self.flush()?;
        let result = self.digest_flushed_cut(seq);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    pub(super) fn digest_flushed_cut(&mut self, seq: u64) -> Result<FlushedRegionCut> {
        let (active, manifest_sha) =
            latest(&self.dir, self.coord)?.ok_or(WalError::MissingManifest)?;
        if active.generation != self.m.generation
            || active.attempt != self.m.attempt
            || manifest_sha != self.manifest_sha
            || seq != self.last_seq()
            || seq < self.m.published_seq
        {
            return corrupt("flush manifest/generation/sequence changed");
        }
        if regular(&self.paths.base)? != self.m.base_len {
            return corrupt("flushed base length");
        }
        if self.wal.metadata()?.len() != self.wal_end || self.ack.metadata()?.len() != self.ack_end
        {
            return corrupt("flushed physical length");
        }
        if hash_owned_prefix(&mut self.wal, self.m.wal_seed_len)? != self.m.wal_seed_sha
            || hash_owned_prefix(&mut self.ack, self.m.ack_seed_len)? != self.m.ack_seed_sha
        {
            return corrupt("flush generation seed digest");
        }
        let mut digest = Sha256::new();
        digest.update(if self.m.schema.is_some() {
            b"ARW-REGION-FLUSH-v2\0"
        } else {
            b"ARW-REGION-FLUSH-v1\0"
        });
        digest.update(self.coord.rx.to_le_bytes());
        digest.update(self.coord.rz.to_le_bytes());
        digest.update(self.m.generation.to_le_bytes());
        digest.update(seq.to_le_bytes());
        digest.update(self.m.through.to_le_bytes());
        digest.update(manifest_sha);
        digest.update(self.m.base_len.to_le_bytes());
        let mut base = File::open(&self.paths.base)?;
        if base.metadata()?.len() != self.m.base_len {
            return corrupt("flush base handle length");
        }
        let mut base_hash = Sha256::new();
        let mut left = self.m.base_len;
        let mut buf = [0; 65536];
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            base.read_exact(&mut buf[..n])?;
            base_hash.update(&buf[..n]);
            digest.update(&buf[..n]);
            left -= n as u64;
        }
        let base_sha: Hash = base_hash.finalize().into();
        if base_sha != self.m.base_sha || base.metadata()?.len() != self.m.base_len {
            return corrupt("flush immutable base digest");
        }
        digest.update(self.wal_end.to_le_bytes());
        digest.update(self.ack_end.to_le_bytes());
        let wal_header = read_exact_at(&mut self.wal, 0, wal_header_len(self.m.schema))?;
        let ack_header_bytes = read_exact_at(&mut self.ack, 0, ACK_HEADER)?;
        if wal_header != bound_header(self.coord, self.m.schema)
            || ack_header_bytes != ack_header(self.coord, self.m.generation)
        {
            return corrupt("flush header identity");
        }
        digest.update(&wal_header);
        digest.update(&ack_header_bytes);
        let checkpoint = usize::from(self.m.through > 0);
        let count = self
            .overlay
            .ordered_records
            .len()
            .checked_add(checkpoint)
            .ok_or(WalError::Limit("flush frame count"))?;
        let expected_ack = ACK_HEADER as u64
            + (count as u64)
                .checked_mul(ACK_LEN as u64)
                .ok_or(WalError::Limit("flush ACK bytes"))?;
        if expected_ack != self.ack_end || count > MAX_RECORDS {
            return corrupt("flush ACK count");
        }
        let mut off = wal_header_len(self.m.schema) as u64;
        let mut last = self.m.through;
        for i in 0..count {
            let a = read_exact_at(
                &mut self.ack,
                ACK_HEADER as u64 + i as u64 * ACK_LEN as u64,
                ACK_LEN,
            )?;
            let (s, end, record_sha) = read_receipt(&a)?;
            let n = end
                .checked_sub(off)
                .ok_or(WalError::Corrupt("flush record bounds"))?;
            if n < REC_OVERHEAD as u64
                || n > MAX_PAYLOAD as u64 + REC_OVERHEAD as u64
                || end > self.wal_end
            {
                return corrupt("flush record length");
            }
            let record_bytes = read_exact_at(&mut self.wal, off, n as usize)?;
            if sha(&record_bytes) != record_sha {
                return corrupt("flush acknowledged record SHA");
            }
            let decoded = decode_record(self.coord, &record_bytes)?;
            if decoded.op.requires_schema() && self.m.schema.is_none() {
                return corrupt("integer WAL operation without schema binding");
            }
            if decoded.seq != s {
                return corrupt("flush ACK sequence");
            }
            if checkpoint == 1 && i == 0 {
                if decoded.seq != self.m.through
                    || decoded.op
                        != (WalOp::Checkpoint {
                            compacted_through_seq: self.m.through,
                        })
                {
                    return corrupt("flush checkpoint identity");
                }
            } else {
                let expected = self
                    .overlay
                    .ordered_records
                    .get(i - checkpoint)
                    .ok_or(WalError::Corrupt("flush ordered record missing"))?;
                if &decoded != expected || last.checked_add(1) != Some(s) {
                    return corrupt("flush journal postimage mismatch");
                }
                last = s;
            }
            // The length is part of the digest; raw bytes are from the
            // fsynced handles rather than any re-encoded journal record.
            digest.update(n.to_le_bytes());
            digest.update(&record_bytes);
            digest.update(&a);
            off = end;
        }
        if off != self.wal_end
            || last != seq
            || self.wal.metadata()?.len() != self.wal_end
            || self.ack.metadata()?.len() != self.ack_end
        {
            return corrupt("flush physical end/head mismatch");
        }
        let (current, current_sha) =
            latest(&self.dir, self.coord)?.ok_or(WalError::MissingManifest)?;
        if current.generation != self.m.generation || current_sha != manifest_sha {
            return corrupt("flush manifest changed during digest");
        }
        Ok(FlushedRegionCut {
            region: self.coord,
            generation: self.m.generation,
            durable_seq: seq,
            wal_bytes: self.wal_end,
            ack_bytes: self.ack_end,
            manifest_sha256: manifest_sha,
            base_sha256: base_sha,
            sha256: digest.finalize().into(),
        })
    }
    pub fn begin_compaction(&self) -> Option<CompactionPlan> {
        if self.poisoned || self.overlay.pending_edit_count == 0 {
            return None;
        }
        let mut slot = self.plan.lock().ok()?;
        if slot.is_some() {
            return None;
        }
        let plan = CompactionPlan {
            generation: self.generation(),
            snapshot_through_seq: self.last_seq(),
            base_sha256: self.m.base_sha,
            overlay: Arc::new(self.overlay.clone()),
        };
        *slot = Some(plan.clone());
        Some(plan)
    }
    pub fn cancel_compaction(&mut self, through: u64) -> Result<()> {
        self.healthy()?;
        let mut slot = self
            .plan
            .lock()
            .map_err(|_| WalError::Conflict("plan lock"))?;
        if slot
            .as_ref()
            .is_none_or(|p| p.snapshot_through_seq != through)
        {
            return Err(WalError::Conflict("not current plan"));
        }
        *slot = None;
        Ok(())
    }
    pub fn commit_compaction(
        &mut self,
        base_arw_path: &Path,
        new_arw_bytes: &[u8],
        snapshot_through_seq: u64,
    ) -> Result<CompactionResult> {
        self.healthy()?;
        // Compare logical region name; caller may supply the same path relative
        // to CWD, but parent must canonicalize to the leased directory.
        if base_arw_path.file_name() != region_arw_path(&self.dir, self.coord).file_name()
            || base_arw_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?
                != self.dir
        {
            return Err(WalError::Conflict("wrong logical base path"));
        }
        let plan = self
            .plan
            .lock()
            .map_err(|_| WalError::Conflict("plan lock"))?
            .clone()
            .ok_or(WalError::Conflict("no plan"))?;
        if plan.generation != self.generation()
            || plan.base_sha256 != self.m.base_sha
            || plan.snapshot_through_seq != snapshot_through_seq
            || snapshot_through_seq <= self.m.through
            || snapshot_through_seq > self.last_seq()
        {
            return Err(WalError::Conflict("stale snapshot fence"));
        }
        if new_arw_bytes.is_empty() || new_arw_bytes.len() as u64 > MAX_BASE_BYTES {
            return Err(WalError::Limit("base bytes"));
        }
        verify_base(&self.paths.base, &self.m)?;
        self.validator
            .validate_base_bytes(self.coord, new_arw_bytes)?;
        self.validator
            .validate_compaction(self.coord, &self.paths.base, &plan, new_arw_bytes)?;
        let g = self
            .generation()
            .checked_add(1)
            .ok_or(WalError::Limit("generation"))?;
        if g >= MAX_GENERATIONS {
            return Err(WalError::Limit("generation retention"));
        }
        let a = choose_attempt(&self.dir, self.coord, g)?;
        let p = generation_paths(&self.dir, self.coord, g, a);
        drop(write_new(&p.base, new_arw_bytes)?);
        self.validator.validate_base_file(self.coord, &p.base)?;
        let mut wal = write_new(&p.wal, &bound_header(self.coord, self.m.schema))?;
        let mut ack = write_new(&p.ack, &ack_header(self.coord, g))?;
        // Rotated leading checkpoint reuses covered logical S as marker;
        // following live records strictly increase from S+1, no live seq reuse.
        let first = WalRecord {
            seq: snapshot_through_seq,
            op: WalOp::Checkpoint {
                compacted_through_seq: snapshot_through_seq,
            },
        };
        let mut off = wal_header_len(self.m.schema) as u64;
        let mut aoff = ACK_HEADER as u64;
        let mut next = RegionWalOverlay::at(snapshot_through_seq, self.m.schema);
        // All appends are fenced by &mut self and process lease. Prior plan
        // could be built concurrently while S+1... accumulated. Copy exact
        // ordered tail, never use lossy collapsed maps as journal.
        for rec in std::iter::once(&first).chain(
            self.overlay
                .ordered_records
                .iter()
                .filter(|r| r.seq > snapshot_through_seq),
        ) {
            if rec.seq != first.seq {
                if Some(rec.seq) != next.last_seq.checked_add(1) {
                    return corrupt("compaction tail sequence");
                }
                validate_transition(self.validator.as_ref(), self.coord, &p.base, &next, &rec.op)?;
            }
            let b = encode_record(self.coord, rec)?;
            off = off
                .checked_add(b.len() as u64)
                .ok_or(WalError::Limit("rotate offset"))?;
            aoff = aoff
                .checked_add(ACK_LEN as u64)
                .ok_or(WalError::Limit("rotate receipt offset"))?;
            if off > MAX_WAL_BYTES || aoff > ACK_HEADER as u64 + MAX_RECORDS as u64 * ACK_LEN as u64
            {
                return Err(WalError::Limit("rotation size"));
            }
            wal.write_all(&b)?;
            ack.write_all(&receipt(rec.seq, off, &b))?;
            if rec.seq != first.seq {
                next.apply(rec.clone());
            }
        }
        if next.last_seq != self.last_seq() {
            return corrupt("lost compaction tail");
        }
        wal.sync_all()?;
        ack.sync_all()?;
        let m = make_manifest(
            &self.dir,
            &p,
            GenerationIdentity {
                coord: self.coord,
                generation: g,
                attempt: a,
            },
            snapshot_through_seq,
            next.last_seq,
            self.manifest_sha,
            self.m.schema,
        )?;
        let h = match publish(&self.dir, &m, self.durability.as_ref()) {
            Ok(h) => h,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        // Publication durable. Old base/WAL/ACK/manifests remain untouched.
        // No fallible IO after commit point; replace in-memory active handles.
        self.wal = wal;
        self.ack = ack;
        self.wal_end = off;
        self.ack_end = aoff;
        self.m = m;
        self.manifest_sha = h;
        self.paths = p;
        self.overlay = next;
        *self.plan.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(CompactionResult {
            generation: g,
            compacted_through_seq: snapshot_through_seq,
            last_seq: self.last_seq(),
            retained_records: self.overlay.pending_edit_count,
            active_base_path: self.paths.base.clone(),
            active_wal_path: self.paths.wal.clone(),
        })
    }
}

pub fn open_region_v2(
    dir: &Path,
    c: RegionCoord,
    schema: WalSchemaBinding,
    validator: Arc<dyn WalValidation>,
    durability: Arc<dyn DirectorySync>,
) -> WalResult<(RegionWalWriter, WalReplayReport)> {
    RegionWalWriter::open_v2(dir, c, schema, validator, durability)
}
