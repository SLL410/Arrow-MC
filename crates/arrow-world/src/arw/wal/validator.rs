use super::super::{container, display_scene};
use super::*;

// Concrete restricted archive validator. The WAL framing itself predates a
// documented raw replacement/display payload schema; those two operations
// are admitted only with the explicit existing ARW/DisplayScene profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockEntityNbtEncoding {
    NamedFull,
    NetworkPayload,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveMutationProfile {
    BlockAndExistingEntityEdits,
    ArwChunkAndDisplayScene,
}
pub struct ArchiveWalValidator {
    pub(super) compressor: Arc<dyn container::StreamCompressor>,
    pub(super) source_fingerprint: Hash,
    pub(super) biomes: BTreeSet<String>,
    pub(super) nbt: BlockEntityNbtEncoding,
    pub(super) profile: ArchiveMutationProfile,
}
impl ArchiveWalValidator {
    /// The caller supplies the actual pinned biome registry and world archive
    /// origin. Unknown registry fallback is never accepted for a writable WAL.
    pub fn new(
        compressor: Arc<dyn container::StreamCompressor>,
        source_fingerprint: Hash,
        biomes: BTreeSet<String>,
        nbt: BlockEntityNbtEncoding,
        profile: ArchiveMutationProfile,
    ) -> Result<Self> {
        if !arrow_protocol::generated::FROM_OFFICIAL_REPORTS
            || source_fingerprint == [0; 32]
            || biomes.is_empty()
            || biomes.len() > 65536
            || biomes
                .iter()
                .any(|s| s.is_empty() || s.len() > MAX_STATE_BYTES)
        {
            return invalid(
                "official block registry, actual biome registry and source fingerprint required",
            );
        }
        Ok(Self {
            compressor,
            source_fingerprint,
            biomes,
            nbt,
            profile,
        })
    }
    pub(super) fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        let n = regular(path)?;
        if n == 0 || n > MAX_BASE_BYTES {
            return Err(WalError::Limit("archive file bytes"));
        }
        let n = usize::try_from(n).map_err(|_| WalError::Limit("archive host bytes"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(n)
            .map_err(|_| WalError::Limit("archive allocation"))?;
        let mut f = File::open(path)?.take(n as u64 + 1);
        f.read_to_end(&mut bytes)?;
        if bytes.len() != n || regular(path)? != n as u64 {
            return corrupt("archive file changed");
        }
        Ok(bytes)
    }
    pub(super) fn decode(
        &self,
        region: RegionCoord,
        bytes: &[u8],
    ) -> Result<container::ArwArchiveInput> {
        use container::{ArwFlags, ArwReader};
        let reader = ArwReader::new(bytes, self.compressor.as_ref())
            .map_err(|_| WalError::Corrupt("ARW physical archive"))?;
        let header = reader.header();
        if header.data_version != 5023
            || header.section_min_y != -4
            || header.section_count != 24
            || header.flags & ArwFlags::SHARDED_REGION == 0
            || header.flags & ArwFlags::HAS_SOURCE_FINGERPRINT == 0
            || header.source_fingerprint != self.source_fingerprint
        {
            return invalid("ARW region registry/profile/lineage");
        }
        let data = reader
            .read_full_archive()
            .map_err(|_| WalError::Corrupt("ARW normalized streams"))?
            .into_input()
            .map_err(|_| WalError::Corrupt("ARW remap"))?;
        self.validate_input(region, &data)?;
        Ok(data)
    }
    pub(super) fn validate_input(
        &self,
        region: RegionCoord,
        a: &container::ArwArchiveInput,
    ) -> Result<()> {
        let mut coords = BTreeSet::new();
        for c in &a.chunks {
            chunk(region, c.cx, c.cz)?;
            if !coords.insert((c.cx, c.cz))
                || c.block_sections.len() != 24
                || c.biome_sections.len() != 24
                || c.block_palette.is_empty()
                || c.biome_palette.is_empty()
            {
                return invalid("ARW chunk shape/coordinate");
            }
            for s in &c.block_palette {
                exact_state(s)?;
            }
            if c.biome_palette.iter().any(|s| !self.biomes.contains(s)) {
                return invalid("unregistered archive biome");
            }
            let mut entities = BTreeSet::new();
            for e in &c.block_entities {
                be_pos(c.cx, c.cz, e.x, e.y, e.z)?;
                if !entities.insert((e.x, e.y, e.z)) {
                    return invalid("duplicate block entity coordinate");
                }
                self.validate_nbt(e)?;
            }
        }
        let roots = scene_roots(a.display_scene_bytes.as_deref())?;
        validate_display_roots(region, &roots)?;
        Ok(())
    }
    pub(super) fn validate_nbt(&self, e: &container::InternedBlockEntity) -> Result<()> {
        decode_archive_block_entity(e, self.nbt).map(|_| ())
    }
    pub(super) fn replay(
        &self,
        region: RegionCoord,
        base: &Path,
        overlay: &RegionWalOverlay,
    ) -> Result<container::ArwArchiveInput> {
        let bytes = self.read_file(base)?;
        let mut a = self.decode(region, &bytes)?;
        let mut last = overlay.compacted_through_seq;
        for rec in &overlay.ordered_records {
            if last.checked_add(1) != Some(rec.seq) {
                return corrupt("ordered replay sequence");
            }
            self.apply(region, &mut a, &rec.op)?;
            last = rec.seq;
        }
        if last != overlay.last_seq {
            return corrupt("ordered replay head");
        }
        Ok(a)
    }
    pub(super) fn apply(
        &self,
        region: RegionCoord,
        a: &mut container::ArwArchiveInput,
        op: &WalOp,
    ) -> Result<()> {
        use container::{ArwFlags, InternedBlockEntity};
        op.validate(region)?;
        match op {
            WalOp::SetBlock {
                cx,
                cz,
                lx,
                y,
                lz,
                block_state,
            } => {
                let c = find_chunk(a, *cx, *cz)?;
                set_archive_block(c, *lx, *y, *lz, block_state)?;
            }
            WalOp::SetBlockBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                for s in palette {
                    exact_state(s)?;
                }
                let c = find_chunk(a, *cx, *cz)?;
                let mut cells = BTreeSet::new();
                for &(lx, y, lz, i) in edits {
                    if !cells.insert((lx, y, lz)) {
                        return invalid("duplicate batch cell");
                    }
                    set_archive_block(
                        c,
                        lx,
                        y,
                        lz,
                        palette
                            .get(usize::from(i))
                            .ok_or(WalError::Invalid("batch palette"))?,
                    )?;
                }
            }
            WalOp::DeleteChunk { cx, cz } => {
                let index = a
                    .chunks
                    .iter()
                    .position(|c| c.cx == *cx && c.cz == *cz)
                    .ok_or(WalError::Invalid("delete absent chunk"))?;
                a.chunks.remove(index); // Display scene is independently owned.
            }
            WalOp::ReplaceChunkRaw { cx, cz, chunk_blob } => {
                if self.profile != ArchiveMutationProfile::ArwChunkAndDisplayScene {
                    return invalid("raw chunk blob encoding not bound by owner");
                }
                let mut replacement = self.decode(region, chunk_blob)?;
                if replacement.chunks.len() != 1
                    || replacement.chunks[0].cx != *cx
                    || replacement.chunks[0].cz != *cz
                    || replacement.display_scene_bytes.is_some()
                {
                    return invalid(
                        "replacement requires exact one-chunk ARW archive without independent scene",
                    );
                }
                let new = replacement
                    .chunks
                    .pop()
                    .ok_or(WalError::Invalid("missing replacement chunk"))?;
                if let Some(i) = a.chunks.iter().position(|c| c.cx == *cx && c.cz == *cz) {
                    a.chunks[i] = new;
                } else {
                    a.chunks.push(new);
                }
            }
            WalOp::SetBlockEntity {
                cx,
                cz,
                x,
                y,
                z,
                id,
                nbt_bytes,
            } => {
                let c = find_chunk(a, *cx, *cz)?;
                let prior = c
                    .block_entities
                    .iter_mut()
                    .find(|e| (e.x, e.y, e.z) == (*x, *y, *z))
                    .ok_or(WalError::Invalid(
                        "new BE needs native block/type compatibility contract",
                    ))?;
                if prior.id != *id {
                    return invalid("BE type change requires native block/type compatibility");
                }
                let next = InternedBlockEntity {
                    x: *x,
                    y: *y,
                    z: *z,
                    id: id.clone(),
                    nbt_payload: nbt_bytes.clone(),
                };
                self.validate_nbt(&next)?;
                *prior = next;
            }
            WalOp::RemoveBlockEntity { cx, cz, x, y, z } => {
                let c = find_chunk(a, *cx, *cz)?;
                let i = c
                    .block_entities
                    .iter()
                    .position(|e| (e.x, e.y, e.z) == (*x, *y, *z))
                    .ok_or(WalError::Invalid("remove absent BE"))?;
                c.block_entities.remove(i);
            }
            WalOp::UpsertDisplay { id, entity_bytes } => {
                if self.profile != ArchiveMutationProfile::ArwChunkAndDisplayScene {
                    return invalid("display payload encoding not bound by owner");
                }
                let mut incoming = scene_roots(Some(entity_bytes))?;
                if incoming.len() != 1 || incoming[0].uuid != Some(*id) {
                    return invalid("display upsert requires one exact scene root");
                }
                let next = incoming
                    .pop()
                    .ok_or(WalError::Invalid("missing display root"))?;
                let mut roots = scene_roots(a.display_scene_bytes.as_deref())?;
                if let Some(i) = roots.iter().position(|e| e.uuid == Some(*id)) {
                    roots[i] = next;
                } else {
                    roots.push(next);
                }
                validate_display_roots(region, &roots)?;
                a.display_scene_bytes = encode_scene_roots(roots)?;
            }
            WalOp::RemoveDisplay { id } => {
                let mut roots = scene_roots(a.display_scene_bytes.as_deref())?;
                let i = roots
                    .iter()
                    .position(|e| e.uuid == Some(*id))
                    .ok_or(WalError::Invalid("missing display root"))?;
                roots.remove(i);
                validate_display_roots(region, &roots)?;
                a.display_scene_bytes = encode_scene_roots(roots)?;
            }
            WalOp::SetBlockId {
                cx,
                cz,
                lx,
                y,
                lz,
                state_id,
            } => {
                let state = canonical_state_id(*state_id)?;
                set_archive_block(find_chunk(a, *cx, *cz)?, *lx, *y, *lz, &state)?;
            }
            WalOp::SetBlockIdBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                let palette = palette
                    .iter()
                    .map(|&id| canonical_state_id(id))
                    .collect::<Result<Vec<_>>>()?;
                let c = find_chunk(a, *cx, *cz)?;
                let mut cells = BTreeSet::new();
                for &(lx, y, lz, i) in edits {
                    if !cells.insert((lx, y, lz)) {
                        return invalid("duplicate batch cell");
                    }
                    set_archive_block(
                        c,
                        lx,
                        y,
                        lz,
                        palette
                            .get(usize::from(i))
                            .ok_or(WalError::Invalid("batch palette"))?,
                    )?;
                }
            }
            WalOp::CommitChunkDelta { .. } => {
                return invalid("durable chunk delta requires ARWWLD02 semantic owner");
            }
            WalOp::Checkpoint { .. } => return invalid("checkpoint is not an archive mutation"),
        }
        // No stale light/wire cache may survive any mutation; a native baker
        // will recompute dependencies from actual postimages after replay.
        a.flags &= !(ArwFlags::HAS_LIGHT | ArwFlags::HAS_WIRE_CACHE);
        for c in &mut a.chunks {
            c.light_payload = None;
            c.wire_payload = None;
        }
        if a.display_scene_bytes.is_some() {
            a.flags |= ArwFlags::HAS_DISPLAY_SCENE;
        } else {
            a.flags &= !ArwFlags::HAS_DISPLAY_SCENE;
        }
        Ok(())
    }
    /// Produce a real compacted candidate from the retained immutable base
    /// and exact ordered plan. RegionWalWriter independently replays it
    /// again before the fsynced manifest cutover.
    pub fn build_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> Result<Vec<u8>> {
        if plan.snapshot_through_seq != plan.overlay.last_seq {
            return invalid("compaction plan cut");
        }
        let bytes = self.read_file(base)?;
        if sha(&bytes) != plan.base_sha256 {
            return corrupt("compaction pinned base SHA");
        }
        let mut a = self.decode(region, &bytes)?;
        let mut last = plan.overlay.compacted_through_seq;
        for rec in &plan.overlay.ordered_records {
            if last.checked_add(1) != Some(rec.seq) {
                return corrupt("compaction ordered replay sequence");
            }
            self.apply(region, &mut a, &rec.op)?;
            last = rec.seq;
        }
        if last != plan.snapshot_through_seq {
            return corrupt("compaction replay head");
        }
        container::build_archive(&a, self.compressor.as_ref())
            .map(|(v, _)| v)
            .map_err(|_| WalError::Invalid("ARW compacted build"))
    }
}
impl WalValidation for ArchiveWalValidator {
    fn validate_base_bytes(&self, region: RegionCoord, bytes: &[u8]) -> Result<()> {
        self.decode(region, bytes).map(|_| ())
    }
    fn validate_base_file(&self, region: RegionCoord, path: &Path) -> Result<()> {
        self.validate_base_bytes(region, &self.read_file(path)?)
    }
    fn validate_op(
        &self,
        region: RegionCoord,
        base: &Path,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> Result<()> {
        // Conservative real replay; later owner may cache immutable decoded
        // bases/cut postimages. No unbound callback or accepting default.
        let mut a = self.replay(region, base, overlay)?;
        self.apply(region, &mut a, op)
    }
    fn validate_compaction(
        &self,
        region: RegionCoord,
        old_base: &Path,
        plan: &CompactionPlan,
        new_bytes: &[u8],
    ) -> Result<()> {
        if plan.snapshot_through_seq != plan.overlay.last_seq {
            return invalid("compaction plan cut");
        }
        let old = self.read_file(old_base)?;
        if sha(&old) != plan.base_sha256 {
            return corrupt("compaction base digest");
        }
        let mut expected = self.decode(region, &old)?;
        let mut last = plan.overlay.compacted_through_seq;
        for rec in &plan.overlay.ordered_records {
            if last.checked_add(1) != Some(rec.seq) {
                return corrupt("compaction ordered replay");
            }
            self.apply(region, &mut expected, &rec.op)?;
            last = rec.seq;
        }
        if last != plan.snapshot_through_seq {
            return corrupt("compaction replay head");
        }
        let actual = self.decode(region, new_bytes)?;
        if !same_archive(&expected, &actual)? {
            return corrupt("compaction semantic postimage mismatch");
        }
        Ok(())
    }
}

pub(crate) fn decode_archive_block_entity(
    e: &container::InternedBlockEntity,
    encoding: BlockEntityNbtEncoding,
) -> Result<arrow_protocol::NbtCompound> {
    use arrow_protocol::{NbtTag, PacketReader, generated::registries::block_entity_type};
    if block_entity_type::by_name(&e.id).is_none() {
        return invalid("unregistered block entity");
    }
    nonempty(&e.nbt_payload)?;
    let mut r = PacketReader::new(&e.nbt_payload);
    let tag = match encoding {
        BlockEntityNbtEncoding::NamedFull => NbtTag::decode_named(&mut r).map(|(_, v)| v),
        BlockEntityNbtEncoding::NetworkPayload => NbtTag::decode_network(&mut r),
    }
    .map_err(|_| WalError::Invalid("malformed block entity NBT"))?;
    let NbtTag::Compound(c) = &tag else {
        return invalid("block entity NBT root");
    };
    if r.remaining() != 0 {
        return invalid("trailing block entity bytes");
    }
    let mut pending = vec![&tag];
    let mut nodes = 0usize;
    while let Some(node) = pending.pop() {
        nodes = nodes
            .checked_add(1)
            .ok_or(WalError::Limit("NBT node count"))?;
        if nodes > 262144 {
            return Err(WalError::Limit("NBT node count"));
        }
        match node {
            NbtTag::Compound(c) => {
                let mut keys = BTreeSet::new();
                for (k, v) in c.entries() {
                    if !keys.insert(k) {
                        return invalid("duplicate NBT compound key");
                    }
                    pending.push(v);
                }
            }
            NbtTag::List(items) => pending.extend(items.iter()),
            _ => {}
        }
        if pending.len() > 262144 {
            return Err(WalError::Limit("NBT pending nodes"));
        }
    }
    let require = matches!(encoding, BlockEntityNbtEncoding::NamedFull);
    if (require || c.get("id").is_some()) && c.get_str("id") != Some(e.id.as_str()) {
        return invalid("block entity NBT type mismatch");
    }
    for (key, value) in [("x", e.x), ("y", e.y), ("z", e.z)] {
        if (require || c.get(key).is_some()) && c.get_int(key) != Some(value) {
            return invalid("block entity NBT coordinate mismatch");
        }
    }
    match tag {
        NbtTag::Compound(c) => Ok(c),
        _ => invalid("block entity NBT root"),
    }
}
pub(crate) fn exact_state(s: &str) -> Result<u32> {
    use arrow_protocol::generated::{block_state_info, resolve_block_state};
    text(s, MAX_STATE_BYTES)?;
    let (name, properties) = if let Some((name, raw)) = s.split_once('[') {
        let raw = raw
            .strip_suffix(']')
            .ok_or(WalError::Invalid("state property syntax"))?;
        if raw.is_empty() {
            return invalid("empty state property list");
        }
        (name, Some(raw))
    } else {
        (s, None)
    };
    if !name.contains(':') || name.is_empty() {
        return invalid("noncanonical state identifier");
    }
    let mut props = BTreeMap::new();
    if let Some(raw) = properties {
        for p in raw.split(',') {
            let (k, v) = p
                .split_once('=')
                .ok_or(WalError::Invalid("state property syntax"))?;
            if k.is_empty() || v.is_empty() || props.insert(k, v).is_some() {
                return invalid("duplicate/empty state property");
            }
        }
    }
    let rows: Vec<_> = props.iter().map(|(&k, &v)| (k, v)).collect();
    let id =
        resolve_block_state(name, &rows).ok_or(WalError::Invalid("unregistered block state"))?;
    let (actual, actual_props) =
        block_state_info(id).ok_or(WalError::Invalid("unregistered block state id"))?;
    if actual != name
        || actual_props.len() != props.len()
        || actual_props.iter().any(|(k, v)| props.get(k) != Some(v))
    {
        return invalid("incomplete or mismatched canonical block properties");
    }
    u32::try_from(id).map_err(|_| WalError::Invalid("block state id"))
}
pub(super) fn canonical_state_id(id: u32) -> Result<String> {
    let signed = i32::try_from(id).map_err(|_| WalError::Invalid("block state id"))?;
    let (name, properties) = arrow_protocol::generated::block_state_info(signed)
        .ok_or(WalError::Invalid("unregistered block state id"))?;
    let mut state = name.to_owned();
    if !properties.is_empty() {
        state.push('[');
        for (i, (k, v)) in properties.iter().enumerate() {
            if i != 0 {
                state.push(',');
            }
            state.push_str(k);
            state.push('=');
            state.push_str(v);
        }
        state.push(']');
    }
    if exact_state(&state)? != id {
        return invalid("generated block state identity");
    }
    Ok(state)
}
pub(super) fn find_chunk(
    a: &mut container::ArwArchiveInput,
    cx: i32,
    cz: i32,
) -> Result<&mut container::ArwChunkInput> {
    a.chunks
        .iter_mut()
        .find(|c| c.cx == cx && c.cz == cz)
        .ok_or(WalError::Invalid("edit absent chunk"))
}
pub(super) fn set_archive_block(
    c: &mut container::ArwChunkInput,
    lx: u8,
    y: i16,
    lz: u8,
    state: &str,
) -> Result<()> {
    use container::ChunkBlockSectionInput as S;
    exact_state(state)?;
    local(lx, y, lz)?;
    let sy = (i32::from(y).div_euclid(16) + 4) as usize;
    let i = crate::section_block_index(
        usize::from(lx),
        i32::from(y).rem_euclid(16) as usize,
        usize::from(lz),
    );
    let s = c
        .block_sections
        .get(sy)
        .ok_or(WalError::Invalid("archive section missing"))?;
    let prior = match s {
        S::Uniform(n) => *n,
        S::Dense(v) => v[i],
    };
    let prior_state = c
        .block_palette
        .get(prior)
        .ok_or(WalError::Corrupt("archive palette index"))?;
    if exact_state(prior_state)? == exact_state(state)? {
        return Ok(());
    }
    let x =
        c.cx.checked_mul(16)
            .and_then(|v| v.checked_add(i32::from(lx)))
            .ok_or(WalError::Invalid("absolute x overflow"))?;
    let z =
        c.cz.checked_mul(16)
            .and_then(|v| v.checked_add(i32::from(lz)))
            .ok_or(WalError::Invalid("absolute z overflow"))?;
    // The complete authoritative block-state/BE compatibility and lifecycle
    // table is not supplied. Do not infer compatibility from a block name.
    // Explicit prior removal or a native lifecycle-aware transaction needed.
    if c.block_entities
        .iter()
        .any(|e| (e.x, e.y, e.z) == (x, i32::from(y), z))
    {
        return invalid("block edit requires existing block entity lifecycle");
    }
    let index = if let Some(i) = c.block_palette.iter().position(|v| v == state) {
        i
    } else {
        if c.block_palette.len() >= MAX_PALETTE {
            return Err(WalError::Limit("archive block palette"));
        }
        let i = c.block_palette.len();
        c.block_palette.push(state.to_owned());
        i
    };
    let s = c
        .block_sections
        .get_mut(sy)
        .ok_or(WalError::Invalid("archive section missing"))?;
    match s {
        S::Uniform(n) => {
            let mut v = Box::new([*n; 4096]);
            v[i] = index;
            *s = S::Dense(v);
        }
        S::Dense(v) => v[i] = index,
    }
    Ok(())
}
pub(super) fn scene_roots(bytes: Option<&[u8]>) -> Result<Vec<display_scene::DisplaySceneEntity>> {
    let Some(bytes) = bytes else {
        return Ok(Vec::new());
    };
    let s = display_scene::DisplayScene::decode(bytes)
        .map_err(|_| WalError::Corrupt("display scene decode"))?;
    Ok(s.chunk_buckets
        .into_values()
        .flatten()
        .chain(s.macro_displays.into_iter().map(|m| m.entity))
        .collect())
}
pub(super) fn validate_display_roots(
    region: RegionCoord,
    roots: &[display_scene::DisplaySceneEntity],
) -> Result<()> {
    use display_scene::{live_anchor_chunk, validate_live};
    let mut ids = BTreeSet::new();
    for root in roots {
        let anchor =
            live_anchor_chunk(root).ok_or(WalError::Invalid("unindexable display anchor"))?;
        if RegionCoord::from_chunk(anchor.0, anchor.1) != region {
            return invalid("display root outside region");
        }
        validate_live(root).map_err(|_| WalError::Invalid("display live shape"))?;
        let mut stack = vec![root];
        while let Some(e) = stack.pop() {
            let id = e
                .uuid
                .ok_or(WalError::Invalid("display graph UUID missing"))?;
            if id == [0; 16] || !ids.insert(id) {
                return invalid("duplicate display graph UUID");
            }
            stack.extend(e.passengers.iter());
        }
    }
    Ok(())
}
pub(super) fn encode_scene_roots(
    roots: Vec<display_scene::DisplaySceneEntity>,
) -> Result<Option<Vec<u8>>> {
    if roots.is_empty() {
        return Ok(None);
    }
    display_scene::DisplayScene::from_entities(roots)
        .encode()
        .map(Some)
        .map_err(|_| WalError::Invalid("display scene encoding"))
}
pub(super) fn same_archive(
    a: &container::ArwArchiveInput,
    b: &container::ArwArchiveInput,
) -> Result<bool> {
    use container::{ChunkBiomeSectionInput as B, ChunkBlockSectionInput as S};
    if a.flags != b.flags
        || a.source_fingerprint != b.source_fingerprint
        || a.data_version != b.data_version
        || a.section_min_y != b.section_min_y
        || a.section_count != b.section_count
        || a.chunks.len() != b.chunks.len()
    {
        return Ok(false);
    }
    let by: BTreeMap<_, _> = b.chunks.iter().map(|c| ((c.cx, c.cz), c)).collect();
    for c in &a.chunks {
        let Some(d) = by.get(&(c.cx, c.cz)) else {
            return Ok(false);
        };
        if c.block_sections.len() != d.block_sections.len()
            || c.biome_sections.len() != d.biome_sections.len()
            || c.light_payload != d.light_payload
            || c.wire_payload != d.wire_payload
        {
            return Ok(false);
        }
        let cp = c
            .block_palette
            .iter()
            .map(|s| exact_state(s))
            .collect::<Result<Vec<_>>>()?;
        let dp = d
            .block_palette
            .iter()
            .map(|s| exact_state(s))
            .collect::<Result<Vec<_>>>()?;
        for (x, y) in c.block_sections.iter().zip(&d.block_sections) {
            for i in 0..4096 {
                let n = match x {
                    S::Uniform(n) => *n,
                    S::Dense(v) => v[i],
                };
                let m = match y {
                    S::Uniform(n) => *n,
                    S::Dense(v) => v[i],
                };
                if cp
                    .get(n)
                    .ok_or(WalError::Corrupt("canonical block palette"))?
                    != dp
                        .get(m)
                        .ok_or(WalError::Corrupt("canonical block palette"))?
                {
                    return Ok(false);
                }
            }
        }
        for (x, y) in c.biome_sections.iter().zip(&d.biome_sections) {
            for i in 0..64 {
                let n = match x {
                    B::Uniform(n) => *n,
                    B::Dense(v) => v[i],
                };
                let m = match y {
                    B::Uniform(n) => *n,
                    B::Dense(v) => v[i],
                };
                if c.biome_palette
                    .get(n)
                    .ok_or(WalError::Corrupt("canonical biome palette"))?
                    != d.biome_palette
                        .get(m)
                        .ok_or(WalError::Corrupt("canonical biome palette"))?
                {
                    return Ok(false);
                }
            }
        }
        let cx: BTreeMap<_, _> = c
            .block_entities
            .iter()
            .map(|e| ((e.x, e.y, e.z), e))
            .collect();
        let dx: BTreeMap<_, _> = d
            .block_entities
            .iter()
            .map(|e| ((e.x, e.y, e.z), e))
            .collect();
        if cx != dx {
            return Ok(false);
        }
    }
    Ok(
        encode_scene_roots(scene_roots(a.display_scene_bytes.as_deref())?)?
            == encode_scene_roots(scene_roots(b.display_scene_bytes.as_deref())?)?,
    )
}
